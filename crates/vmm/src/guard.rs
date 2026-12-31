//! The guard: one small process between the daemon and each VMM process on Unix, so the VMM
//! ends when the daemon dies, also by SIGKILL. Unix has no kill-on-close job object (the Windows
//! daemon's) and macOS has no parent-death signal.
//!
//! ```text
//! daemon --spawn--> sekimore-vm __guard <out> <lock> <console> <exe> <args...> --spawn--> exe (vfkit, gvproxy)
//!   stdin   the lifeline: a pipe only the daemon writes. EOF (the daemon closed it or died):
//!           SIGTERM to the child, SIGKILL after GRACE. A byte 'k': SIGKILL now; 't': SIGTERM.
//!   stdout  one line: "pid <n>" once the child runs, or "error <why>"
//!   stderr  the child's stderr too (the daemon gives the guard its log file)
//! ```
//!
//! `<lock>` (`-` for none): a file the guard locks (flock, exclusive) before it starts the child,
//! waiting up to [`LOCK_WAIT`]. The child inherits the locked descriptor, so the lock lasts while
//! either lives: a vfkit left running by a daemon that was killed (it has up to [`GRACE`] to stop)
//! or by a guard that was killed keeps the next vfkit off the same disk. The lock file holds the
//! child's pid, for the message.
//!
//! `<console>` (`-` for none): the first file of the VM's console ([`crate::console`]). The guard
//! makes a pipe, puts its writing end where the child's arguments say [`CONSOLE`], and takes what
//! comes to the disk. It is the guard and not the daemon that reads, since it lives as long as
//! the child: a daemon that died leaves no pipe that is open and not read, which stops the whole
//! guest under vfkit, its disks too. A pipe whose reader is gone (a guard that was killed) does
//! not: the guest goes on, and what it writes is dropped (both seen with spike/vz-wiring/console.sh).
//!
//! The guard exits with the child's exit code (128 + the signal when it was killed). The guard
//! and the child stay in the daemon's process group, so ending that group also ends them.

use std::path::Path;
use std::time::Duration;

/// The hidden first argument that makes the CLI binary a guard.
pub const ARG: &str = "__guard";

/// In the child's arguments: the path of the console's pipe.
pub const CONSOLE: &str = "@console-pipe@";

/// After the lifeline's EOF, how long the child has after SIGTERM before SIGKILL. vfkit asks the
/// guest to stop and waits 5 s for it before it stops the VM itself.
pub const GRACE: Duration = Duration::from_secs(8);

/// How long the guard waits for its lock: longer than a leftover vfkit takes to stop (GRACE, and
/// vfkit's own 5 s for the guest).
pub const LOCK_WAIT: Duration = Duration::from_secs(30);

/// The guard's command line after [`ARG`].
pub fn args(
    out: &Path,
    lock: Option<&Path>,
    console: Option<&Path>,
    exe: &Path,
    child_args: &[String],
) -> Vec<String> {
    let or_none = |p: Option<&Path>| p.map_or_else(|| "-".into(), |p| p.display().to_string());
    let mut v = vec![
        out.display().to_string(),
        or_none(lock),
        or_none(console),
        exe.display().to_string(),
    ];
    v.extend(child_args.iter().cloned());
    v
}

#[cfg(unix)]
pub use unix::{lock, main, spawn, Guarded};

#[cfg(unix)]
mod unix {
    use std::fs::{File, OpenOptions};
    use std::io::{self, BufRead, BufReader, Read, Seek, Write};
    use std::os::unix::io::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use super::{CONSOLE, GRACE, LOCK_WAIT};
    use crate::console::{self, Recorder};

    /// Locks `path` (flock, exclusive), waiting up to `wait`. With `inherit` the descriptor
    /// stays open across exec, so a child started next holds the lock too (the guard's use);
    /// without, the lock ends when the file is dropped (a caller that only waits for it).
    pub fn lock(path: &str, wait: Duration, inherit: bool) -> Result<File, String> {
        use std::os::unix::fs::OpenOptionsExt;
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("{path}: {e}"))?;
        let end = Instant::now() + wait;
        loop {
            // SAFETY: flock on a descriptor this function owns
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break;
            }
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Err(format!("{path}: {e}"));
            }
            if Instant::now() >= end {
                let holder = std::fs::read_to_string(path).unwrap_or_default();
                return Err(format!(
                    "in use: {path} stays locked after {}s, by pid {} (a VMM left from an earlier run?)",
                    wait.as_secs(),
                    holder.trim()
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if !inherit {
            return Ok(f);
        }
        inherit_fd(&f);
        Ok(f)
    }

    /// Keeps `f` open across exec.
    fn inherit_fd(f: &impl AsRawFd) {
        // SAFETY: fcntl on an open descriptor; clears close-on-exec only
        unsafe {
            let fl = libc::fcntl(f.as_raw_fd(), libc::F_GETFD);
            libc::fcntl(f.as_raw_fd(), libc::F_SETFD, fl & !libc::FD_CLOEXEC);
        }
    }

    fn report(line: &str) -> bool {
        let mut so = io::stdout();
        writeln!(so, "{line}").and_then(|_| so.flush()).is_ok()
    }

    /// Waits for the child's end and leaves it unreaped: its pid stays its own, so that a signal
    /// meanwhile cannot meet another process.
    fn wait_unreaped(pid: u32) {
        loop {
            // SAFETY: waitid fills the zeroed siginfo it is given; WNOWAIT changes nothing
            let r = unsafe {
                let mut i: libc::siginfo_t = std::mem::zeroed();
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut i,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if r == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return;
            }
        }
    }

    /// Callers have shown that `pid` is still the guarded process's: [`Unreaped`] or [`holds`].
    fn signal(pid: u32, sig: i32) {
        // SAFETY: kill(2) only sends a signal
        unsafe {
            libc::kill(pid as libc::pid_t, sig);
        }
    }

    /// The guard's child until it is reaped; `None` after that, when its pid may be another's.
    #[derive(Clone)]
    struct Unreaped(Arc<Mutex<Option<u32>>>);

    impl Unreaped {
        fn signal(&self, sig: i32) {
            if let Some(pid) = *self.0.lock().unwrap_or_else(PoisonError::into_inner) {
                signal(pid, sig);
            }
        }

        /// Reaps the child, which has ended: this does not wait long.
        fn reap(&self, child: &mut Child) -> io::Result<std::process::ExitStatus> {
            let mut pid = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let r = child.wait();
            *pid = None;
            r
        }
    }

    /// Whether `pid` is what keeps `at` locked, still after `wait`: then it lives, and is the
    /// process the guard started.
    fn holds(at: &Path, pid: u32, wait: Duration) -> bool {
        lock(&at.display().to_string(), wait, false).is_err()
            && std::fs::read_to_string(at).is_ok_and(|p| p.trim() == pid.to_string())
    }

    /// The guard's body: `args` is what follows [`super::ARG`]. Returns the exit code.
    pub fn main(args: &[String]) -> i32 {
        let [out, lock_at, console, exe, rest @ ..] = args else {
            eprintln!(
                "sekimore-vm guard: usage: {} <out> <lock|-> <console|-> <exe> [args...]",
                super::ARG
            );
            return 2;
        };
        let fail = |m: String| {
            eprintln!("sekimore-vm guard: {m}");
            report(&format!("error {}", m.replace('\n', " ")));
            127
        };
        let out = match OpenOptions::new().create(true).append(true).open(out) {
            Ok(f) => f,
            Err(e) => return fail(format!("{out}: {e}")),
        };
        let mut lockf = None;
        if lock_at != "-" {
            match lock(lock_at, LOCK_WAIT, true) {
                Ok(f) => {
                    // no longer the last holder's pid: a signal meant for it is not for ours
                    let _ = f.set_len(0);
                    lockf = Some(f);
                }
                Err(m) => return fail(m),
            }
        }
        let mut rest = rest.to_vec();
        let (mut recorder, mut writes) = (None, None);
        // after the lock: the files may still be those of a VM that is ending
        if console != "-" {
            let (r, w) = match io::pipe() {
                Ok(p) => p,
                Err(e) => return fail(format!("the console's pipe: {e}")),
            };
            inherit_fd(&w);
            for a in &mut rest {
                *a = a.replace(CONSOLE, &format!("/dev/fd/{}", w.as_raw_fd()));
            }
            recorder = Some(Recorder::start(Path::new(console), move |_| Ok(r)));
            writes = Some(w);
        }
        let mut child = match Command::new(exe)
            .args(rest)
            .stdin(Stdio::null())
            .stdout(out)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return fail(format!("{exe}: {e}")),
        };
        // the child's alone from here: its end is the console's end
        drop(writes);
        let pid = child.id();
        if let Some(f) = lockf.as_mut() {
            let _ = f
                .set_len(0)
                .and_then(|_| f.rewind())
                .and_then(|_| writeln!(f, "{pid}"));
        }
        if !report(&format!("pid {pid}")) {
            // nobody reads: the daemon is gone already
            signal(pid, libc::SIGKILL);
        }
        let ours = Unreaped(Arc::new(Mutex::new(Some(pid))));
        let vm = ours.clone();
        std::thread::spawn(move || {
            let mut stdin = io::stdin();
            let mut b = [0u8; 64];
            loop {
                match stdin.read(&mut b) {
                    Ok(0) => break,
                    Ok(n) => {
                        for &c in &b[..n] {
                            match c {
                                b'k' => vm.signal(libc::SIGKILL),
                                b't' => vm.signal(libc::SIGTERM),
                                _ => {}
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            // the daemon has closed the lifeline or died: end the child
            vm.signal(libc::SIGTERM);
            std::thread::sleep(GRACE);
            vm.signal(libc::SIGKILL);
        });
        wait_unreaped(pid);
        if let Some(r) = recorder {
            r.finish(console::END);
        }
        match ours.reap(&mut child) {
            Ok(s) => {
                use std::os::unix::process::ExitStatusExt;
                s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0))
            }
            Err(e) => {
                eprintln!("sekimore-vm guard: waiting for {exe}: {e}");
                1
            }
        }
    }

    /// A process started under a guard.
    pub struct Guarded {
        guard: Child,
        /// The lifeline; `None` once closed.
        lifeline: Option<ChildStdin>,
        /// The guarded process (not the guard).
        pid: u32,
        /// What the guarded process keeps locked while it lives.
        lock: Option<PathBuf>,
    }

    /// Starts `exe` with `args` under the guard binary `guard`: stdout to `out`, stderr to `err`.
    /// Returns once the guard has reported the child's pid.
    pub fn spawn(
        guard: &Path,
        out: &Path,
        err: &Path,
        lock: Option<&Path>,
        console: Option<&Path>,
        exe: &Path,
        args: &[String],
    ) -> io::Result<Guarded> {
        let errf = OpenOptions::new().create(true).append(true).open(err)?;
        let mut cmd = Command::new(guard);
        cmd.arg(super::ARG)
            .args(super::args(out, lock, console, exe, args))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(errf);
        let mut child = cmd.spawn()?;
        let lifeline = child.stdin.take();
        let line = child.stdout.take().map(|so| {
            let mut l = String::new();
            let r = BufReader::new(so).read_line(&mut l);
            r.map(|_| l)
        });
        let line = match line {
            Some(Ok(l)) => l.trim().to_string(),
            _ => String::new(),
        };
        let pid = line
            .strip_prefix("pid ")
            .and_then(|p| p.parse::<u32>().ok());
        let Some(pid) = pid else {
            drop(lifeline);
            let _ = child.kill();
            let code = child.wait().ok().and_then(|s| s.code());
            let why = line
                .strip_prefix("error ")
                .map(String::from)
                .unwrap_or_else(|| format!("guard exit {code:?}; see {}", err.display()));
            return Err(io::Error::other(format!(
                "{} did not start: {why}",
                exe.display()
            )));
        };
        Ok(Guarded {
            guard: child,
            lifeline,
            pid,
            lock: lock.map(Path::to_path_buf),
        })
    }

    impl Guarded {
        pub fn pid(&self) -> u32 {
            self.pid
        }

        /// `Some(code)` once the guarded process has exited (the guard exits with its code).
        pub fn try_wait(&mut self) -> io::Result<Option<i32>> {
            let r = self.guard.try_wait()?;
            // killed (no code) or panicked (101): its child may live on
            if r.is_some_and(|s| matches!(s.code(), None | Some(101))) {
                self.end_orphan();
            }
            Ok(r.map(|s| s.code().unwrap_or(-1)))
        }

        /// Ends the child of a guard that was killed, as the guard would have. The console's pipe
        /// has no reader then, so the VM's console is lost. Only while the lock is held, and by
        /// it: else the child is gone, and its pid may be another's.
        fn end_orphan(&mut self) {
            let Some(at) = self.lock.take() else { return };
            let pid = self.pid;
            std::thread::spawn(move || {
                if holds(&at, pid, Duration::ZERO) {
                    signal(pid, libc::SIGTERM);
                    if holds(&at, pid, GRACE) {
                        signal(pid, libc::SIGKILL);
                    }
                }
            });
        }

        fn send(&mut self, c: u8) -> io::Result<()> {
            match self.lifeline.as_mut() {
                Some(l) => l.write_all(&[c]),
                None => Err(io::Error::other("the guard's lifeline is closed")),
            }
        }

        /// SIGTERM to the guarded process.
        pub fn terminate(&mut self) -> io::Result<()> {
            self.send(b't')
        }

        /// Waits up to `d` for the guard to exit.
        pub fn wait_for(&mut self, d: Duration) -> bool {
            let end = Instant::now() + d;
            loop {
                if matches!(self.try_wait(), Ok(Some(_))) {
                    return true;
                }
                if Instant::now() >= end {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        /// SIGKILL to the guarded process, then waits for the guard. A guard that does not exit
        /// is killed, and the process with it, directly.
        pub fn kill(&mut self) -> io::Result<()> {
            if matches!(self.try_wait(), Ok(Some(_))) {
                self.lifeline = None;
                return Ok(());
            }
            if self.send(b'k').is_err() {
                self.lifeline = None;
            }
            if self.wait_for(Duration::from_secs(10)) {
                self.lifeline = None;
                return Ok(());
            }
            // the guard is stuck
            let _ = self.guard.kill();
            if let Some(at) = self.lock.take() {
                if holds(&at, self.pid, Duration::ZERO) {
                    signal(self.pid, libc::SIGKILL);
                }
            }
            if self.wait_for(Duration::from_secs(5)) {
                return Ok(());
            }
            Err(io::Error::other(format!(
                "the guard of process {} was killed, and is not gone",
                self.pid
            )))
        }

        /// Closes the lifeline: the guard ends the process (SIGTERM, SIGKILL after
        /// [`GRACE`]). Waits up to `d` for it.
        pub fn end(&mut self, d: Duration) -> bool {
            self.lifeline = None;
            self.wait_for(d)
        }
    }

    impl Drop for Guarded {
        fn drop(&mut self) {
            // closing the lifeline ends the process; reap the guard when it is quick
            self.lifeline = None;
            let _ = self.wait_for(Duration::from_millis(200));
        }
    }
}
