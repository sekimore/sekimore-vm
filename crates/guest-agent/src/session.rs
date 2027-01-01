//! One session: `incus exec` as a child, its streams as records on the connection. The session
//! ends with the command, or with the connection.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sekimore_vm_proto::enter::{
    Start, ToGuest, ToHost, Work, GIT_VAR, KEEPALIVE, RECORD_MAX, WINDOW,
};

use crate::env::{self, Vars};
use crate::login::{self, Login};
use crate::{sys, Config};

/// How long a command has after the host is gone, from the hang-up to the kill.
const GRACE: Duration = Duration::from_secs(2);
/// How long the host has to close the connection after the command's end.
const LINGER: Duration = Duration::from_secs(10);
/// How long Incus has to answer a question before a session starts; the host waits 15 s for that.
const ANSWER: Duration = Duration::from_secs(3);

/// The gateway's variables for the zone of `s`, and why there are none when they cannot be had.
fn vars(s: &Start, cfg: &Config) -> (Vars, Option<String>) {
    let zone = s.zone.as_str();
    let with_own = |mut vars: Vars| {
        if vars.iter().any(|(n, _)| n == GIT_VAR) {
            // the image's or the container's own, which --env would replace
            let key = format!("environment.{GIT_VAR}");
            let have = ask(&cfg.incus, &["config", "get", "--expanded", zone, &key])?;
            env::join(&mut vars, have.trim());
        }
        Ok(vars)
    };
    match env::read(&cfg.files.join(format!("{zone}.env"))).and_then(with_own) {
        Ok(v) => (v, None),
        Err(e) => (Vars::new(), Some(e)),
    }
}

/// What a short question to Incus prints. Nobody waits longer than [`ANSWER`] for a session because
/// of it.
pub fn ask(incus: &Path, args: &[&str]) -> Result<String, String> {
    let mut c = Command::new(incus)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("incus: {e}"))?;
    let end = Instant::now() + ANSWER;
    let code = loop {
        match c.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = c.kill();
                let _ = c.wait();
                return Err(format!("incus does not answer in {} s", ANSWER.as_secs()));
            }
        }
    };
    if !code.success() {
        return Err(format!("incus {}: {code}", args[0]));
    }
    // it has ended, but a child of it could hold the pipe: only what is there
    let mut b = vec![0; 8 * 1024];
    let mut out = c.stdout.take().expect("piped");
    let _ = sys::nonblocking(&out);
    let n = out.read(&mut b).unwrap_or(0);
    Ok(String::from_utf8_lossy(&b[..n]).into_owned())
}

/// The arguments of `incus` for a session. The command itself is behind `--` as it came: nothing
/// here goes through a shell.
pub fn incus_args(s: &Start, vars: &Vars, login: Option<&Login>) -> Vec<String> {
    let (user, home, shell) = match login {
        // a person's image may have no bash; for root, sh is what docker's RUN needs too
        Some(_) if s.root => ("root", "/root", "/bin/sh"),
        None if s.root => ("root", "/root", "/bin/bash"),
        Some(l) => (l.name.as_str(), l.home.as_str(), l.shell.as_str()),
        None => ("dev", "/home/dev", "/bin/bash"),
    };
    let lang = login.and_then(|l| l.lang.as_deref());
    let mut a: Vec<String> = ["exec", s.zone.as_str(), "--cwd", "/work"]
        .map(String::from)
        .to_vec();
    a.push(if s.tty.is_some() { "-t" } else { "-T" }.into());
    if let (Some(l), false) = (login, s.root) {
        // the image may have no setpriv. The user's other groups are missing so; docker's socket is
        // the user's own there
        a.extend([format!("--user={}", l.uid), format!("--group={}", l.gid)]);
    }
    let mut env = vec![
        format!("HOME={home}"),
        format!("USER={user}"),
        format!("LOGNAME={user}"),
        format!("SHELL={shell}"),
        format!("LANG={}", lang.unwrap_or("C.UTF-8")),
    ];
    if let Some(t) = &s.tty {
        env.push(format!("TERM={}", t.term));
    }
    let vars = vars.iter().map(|(n, v)| format!("{n}={v}"));
    for e in vars.chain(env) {
        a.extend(["--env".into(), e]);
    }
    a.push("--".into());
    if !s.root && login.is_none() {
        // not incus exec --user: that leaves out the user's other groups (docker)
        a.extend(
            [
                "setpriv",
                "--reuid=dev",
                "--regid=dev",
                "--init-groups",
                "--",
            ]
            .map(String::from),
        );
    }
    if s.argv.is_empty() {
        a.extend(Login::shell_args(shell));
    } else {
        a.extend(s.argv.iter().cloned());
    }
    a
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The child, or `None` once it was waited for: a pid is only signalled while it is the child's.
struct Kid(Mutex<Option<Child>>);

impl Kid {
    fn signal(&self, sig: i32) {
        if let Some(c) = lock(&self.0).as_ref() {
            sys::kill(c.id(), sig);
        }
    }

    fn wait(&self) -> io::Result<i32> {
        loop {
            {
                let mut g = lock(&self.0);
                let Some(c) = g.as_mut() else {
                    return Err(io::Error::other("waited for already"));
                };
                if let Some(s) = c.try_wait()? {
                    *g = None;
                    return Ok(s
                        .code()
                        .unwrap_or_else(|| 128 + s.signal().unwrap_or_default()));
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

enum Input {
    Bytes(Vec<u8>),
    End,
}

/// The record an output's bytes go into.
type Wrap = fn(Vec<u8>) -> ToHost;

/// What a session has open on this side.
struct Ends {
    stdin: File,
    /// stdout, and stderr when they are apart.
    out: Vec<(File, Wrap)>,
    /// Our end of the terminal.
    tty: Option<OwnedFd>,
}

/// The arguments of `ct-build.sh`.
fn build_args(s: &Start) -> Vec<String> {
    let option = match s.work {
        Work::BuildLog => "--log",
        Work::BuildImage => "--image",
        Work::BuildStart => "--start",
        _ => "--live",
    };
    let mut a = vec![option.to_owned(), s.zone.as_str().to_owned()];
    a.extend(s.argv.iter().cloned());
    a
}

fn spawn(
    start: &Start,
    vars: &Vars,
    login: Option<&Login>,
    cfg: &Config,
) -> io::Result<(Child, Ends)> {
    let mut cmd;
    if start.work == Work::Exec {
        cmd = Command::new(&cfg.incus);
        cmd.args(incus_args(start, vars, login));
    } else {
        cmd = Command::new(&cfg.build);
        cmd.args(build_args(start));
    }
    sys::own_session(&mut cmd, start.tty.is_some());
    if let Some(t) = &start.tty {
        let (ours, theirs) = sys::pty(t.size)?;
        cmd.stdin(theirs.try_clone()?)
            .stdout(theirs.try_clone()?)
            .stderr(theirs);
        let child = cmd.spawn()?;
        let ends = Ends {
            stdin: File::from(ours.try_clone()?),
            out: vec![(File::from(ours.try_clone()?), ToHost::Stdout)],
            tty: Some(ours),
        };
        // `cmd` goes here, and with it our copies of the program's end
        return Ok((child, ends));
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let (Some(i), Some(o), Some(e)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(io::Error::other("no pipes"));
    };
    let ends = Ends {
        stdin: File::from(OwnedFd::from(i)),
        out: vec![
            (File::from(OwnedFd::from(o)), ToHost::Stdout),
            (File::from(OwnedFd::from(e)), ToHost::Stderr),
        ],
        tty: None,
    };
    Ok((child, ends))
}

/// Copies one output of the command to the host.
fn pump(mut from: File, wrap: Wrap, to: &Mutex<&UnixStream>) {
    let mut b = vec![0u8; RECORD_MAX];
    loop {
        let n = match from.read(&mut b) {
            // a terminal whose program is gone reads as an error (EIO)
            Ok(0) => return,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                sys::wait_readable(&from);
                continue;
            }
            Err(_) => return,
        };
        if wrap(b[..n].to_vec()).write(&mut *lock(to)).is_err() {
            return;
        }
    }
}

/// Writes all of it, unless the command closed its stdin or the session is over. A program that
/// does not read would block a plain write for good, also after its own end.
fn write_unless(to: &mut File, mut b: &[u8], over: &AtomicBool) -> io::Result<()> {
    while !b.is_empty() {
        match to.write(b) {
            Ok(n) => b = &b[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if over.load(Ordering::SeqCst) {
                    return Err(e);
                }
                // not for longer: `over` is looked at in between
                sys::wait_writable(to, Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Gives the command its stdin and tells the host how much of it is gone.
fn feed(
    from: mpsc::Receiver<Input>,
    stdin: File,
    tty: bool,
    waiting: &AtomicUsize,
    over: &AtomicBool,
    to: &Mutex<&UnixStream>,
) {
    let mut stdin = Some(stdin);
    for m in from {
        match m {
            Input::Bytes(b) => {
                // a command that closed its stdin: the rest is taken and dropped
                if stdin
                    .as_mut()
                    .is_some_and(|s| write_unless(s, &b, over).is_err())
                {
                    stdin = None;
                }
                waiting.fetch_sub(b.len(), Ordering::SeqCst);
                let _ = ToHost::Taken(b.len() as u32).write(&mut *lock(to));
            }
            Input::End => {
                if let (true, Some(s)) = (tty, stdin.as_mut()) {
                    let _ = write_unless(s, b"\x04", over);
                }
                stdin = None;
            }
        }
    }
}

/// Reads the host's records until the connection ends or breaks a rule.
fn listen(
    mut conn: &UnixStream,
    to: mpsc::Sender<Input>,
    tty: Option<&OwnedFd>,
    waiting: &AtomicUsize,
) {
    while let Ok(Some(m)) = ToGuest::read(&mut conn) {
        match m {
            ToGuest::Stdin(b) => {
                if waiting.fetch_add(b.len(), Ordering::SeqCst) + b.len() > WINDOW {
                    return;
                }
                let _ = to.send(Input::Bytes(b));
            }
            ToGuest::StdinEnd => {
                let _ = to.send(Input::End);
            }
            ToGuest::Resize(s) => {
                if let Some(t) = tty {
                    sys::resize(t, s);
                }
            }
        }
    }
}

pub fn run(conn: &UnixStream, start: &Start, cfg: &Config) {
    let out = Mutex::new(conn);
    let exec = start.work == Work::Exec;
    let (mut who, mut set) = (None, (Vars::new(), None));
    if exec {
        match login::of(&cfg.incus, start.zone.as_str()) {
            Ok(l) => who = l,
            Err(e) => {
                let _ = ToHost::Failed(e).write(&mut *lock(&out));
                return;
            }
        }
        set = vars(start, cfg);
    }
    let (login, (vars, without)) = (who, set);
    let what = if exec { "incus exec" } else { "the build" };
    let (child, ends) = match spawn(start, &vars, login.as_ref(), cfg) {
        Ok(x) => x,
        Err(e) => {
            let _ = ToHost::Failed(format!("{what}: {e}")).write(&mut *lock(&out));
            return;
        }
    };
    let _ = ToHost::Started.write(&mut *lock(&out));
    if let Some(why) = without {
        let m = format!("sekimore-vm: without the gateway's variables: {why}\n");
        let _ = ToHost::Stderr(m.into()).write(&mut *lock(&out));
    }
    // the terminal's reading end is the same open file; the pipes' stay blocking
    let _ = sys::nonblocking(&ends.stdin);
    let over = AtomicBool::new(false);
    let kid = Kid(Mutex::new(Some(child)));
    let waiting = AtomicUsize::new(0);
    let is_tty = ends.tty.is_some();
    std::thread::scope(|s| {
        let (tx, rx) = mpsc::channel();
        let (gone, host_gone) = mpsc::channel::<()>();
        let (out, kid, waiting, tty) = (&out, &kid, &waiting, ends.tty.as_ref());
        let over = &over;
        s.spawn(move || {
            listen(conn, tx, tty, waiting);
            over.store(true, Ordering::SeqCst);
            drop(gone);
            // the host is gone, or the command is (then this does nothing)
            let id = lock(&kid.0).as_ref().map(Child::id);
            if let (false, Some(id)) = (exec, id) {
                // it ends what runs in the container too, and says how it ended in its state
                let _ = Command::new(&cfg.build)
                    .args(["--cancel", start.zone.as_str(), &id.to_string()])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            kid.signal(sys::SIGHUP);
            for _ in 0..20 {
                if lock(&kid.0).is_none() {
                    return;
                }
                std::thread::sleep(GRACE / 20);
            }
            kid.signal(sys::SIGKILL);
        });
        s.spawn(move || feed(rx, ends.stdin, is_tty, waiting, over, out));
        let (ended, wait) = mpsc::channel::<()>();
        let beat = s.spawn(move || {
            while wait.recv_timeout(KEEPALIVE) == Err(mpsc::RecvTimeoutError::Timeout) {
                if ToHost::ALIVE.write(&mut *lock(out)).is_err() {
                    // ends `listen`, which ends the command
                    let _ = conn.shutdown(std::net::Shutdown::Both);
                    return;
                }
            }
        });
        let pumps: Vec<_> = ends
            .out
            .into_iter()
            .map(|(f, wrap)| s.spawn(move || pump(f, wrap, out)))
            .collect();
        for p in pumps {
            let _ = p.join();
        }
        let code = kid.wait();
        over.store(true, Ordering::SeqCst);
        // before the last record: one after it could fail, and cut that one off
        drop(ended);
        let _ = beat.join();
        let last = match code {
            Ok(code) => ToHost::Exit(code),
            Err(e) => ToHost::Failed(format!("{what}: {e}")),
        };
        let _ = last.write(&mut *lock(out));
        // the host closes when it has read that. Closed first from here, with stdin still coming
        // in, the connection would be reset and the last records lost
        let _ = conn.shutdown(std::net::Shutdown::Write);
        let _ = host_gone.recv_timeout(LINGER);
        // ends `listen`, and with it `feed`
        let _ = conn.shutdown(std::net::Shutdown::Both);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use sekimore_vm_proto::enter::{Size, Tty, Zone};

    fn args(root: bool, tty: bool, argv: &[&str]) -> String {
        args_of(None, root, tty, argv)
    }

    fn args_of(login: Option<&Login>, root: bool, tty: bool, argv: &[&str]) -> String {
        incus_args(
            &Start {
                work: Work::Exec,
                zone: Zone::Sandbox,
                root,
                tty: tty.then(|| Tty {
                    size: Size { rows: 1, cols: 1 },
                    term: "xterm".into(),
                }),
                argv: argv.iter().map(|s| s.to_string()).collect(),
            },
            &vec![("A".into(), "$x y".into())],
            login,
        )
        .join(" ")
    }

    #[test]
    fn the_command_is_the_users_and_behind_the_dashes() {
        let a = args(false, false, &["--help", "a b"]);
        assert!(a.starts_with("exec sandbox --cwd /work -T --env A=$x y --env HOME=/home/dev "));
        assert!(a.ends_with(" -- setpriv --reuid=dev --regid=dev --init-groups -- --help a b"));
        assert!(!a.contains("TERM="));
    }

    #[test]
    fn a_shell_as_root() {
        let a = args(true, true, &[]);
        assert!(a.contains(" -t ") && a.contains(" --env TERM=xterm "));
        assert!(a.contains("HOME=/root") && a.ends_with(" -- /bin/bash -l"));
    }

    #[test]
    fn in_a_persons_image_it_is_that_images_user_and_shell() {
        let mut l = Login {
            uid: 1234,
            gid: 5,
            name: "vs".into(),
            home: "/home/vs".into(),
            shell: "/usr/bin/zsh".into(),
            lang: None,
        };
        let a = args_of(Some(&l), false, true, &[]);
        assert!(a.starts_with("exec sandbox --cwd /work -t --user=1234 --group=5 --env "));
        assert!(a.contains(
            " HOME=/home/vs --env USER=vs --env LOGNAME=vs --env SHELL=/usr/bin/zsh --env LANG=C.UTF-8 "
        ));
        assert!(a.ends_with(" -- /usr/bin/zsh -l"));
        assert!(args_of(Some(&l), false, false, &["id"]).ends_with(" -- id"));
        l.lang = Some("ja_JP.UTF-8".into());
        let a = args_of(Some(&l), true, false, &[]);
        assert!(!a.contains("--user") && a.contains(" LANG=ja_JP.UTF-8 "));
        assert!(a.contains("HOME=/root") && a.ends_with(" -- /bin/sh -l"));
    }
}
