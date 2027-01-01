//! OpenVMM (`openvmm.exe`), the Windows adapter. One process per VM, started as the user.
//!
//! - UEFI (mu_msvm firmware), or the image's kernel and initrd directly ([`crate::boot`]).
//!   `--no-vmbus`: PCIe and virtio only, every device on its own root
//!   port of one root complex (the layout spike/win-cable ran).
//! - vsock: the guest's connect to host port P becomes a connect to the AF_UNIX socket
//!   `<vsock>_<P>`; the host reaches guest port P through `<vsock>` (hybrid vsock).
//! - The VM runs in a worker process below openvmm.exe, which holds its memory and disk and may
//!   outlive it by some seconds. The VM has ended when both have.
//! - Guest poweroff or reset ends the process (`--guest-*-action exit`), so the owner notices.
//! - The serial console is an AF_UNIX socket OpenVMM listens on, and the daemon reads it from the
//!   start ([`crate::console`]). Before somebody connects, what the guest writes is dropped; once
//!   connected it must be read, or the guest's serial port stops.
//! - stdin is held open and never closed: OpenVMM's REPL reads it and quits the VM at EOF. It is
//!   also how [`VmProcess::quit`] asks it to quit.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(windows)]
use uds_windows::UnixStream;

use crate::boot::{Boot, Direct};
use crate::console::{self, Recorder};
use crate::{pin, Verified, VmProcess, VmSpec, Vmm, VmmError};

/// A path in an OpenVMM argument. OpenVMM splits its option values at `,` (`file:<path>,ro`), so a
/// path with a comma would be misread: refuse it.
fn arg_path<'a>(p: &'a Path, what: &str) -> Result<&'a str, VmmError> {
    let s = p.to_str().ok_or_else(|| {
        VmmError::Spec(format!(
            "the {what} path is not valid Unicode: {}",
            p.display()
        ))
    })?;
    if s.contains(',') {
        return Err(VmmError::Spec(format!(
            "the {what} path has a comma, which openvmm cannot take: {s}"
        )));
    }
    Ok(s)
}

fn valid_mac(m: &str) -> bool {
    let parts: Vec<&str> = m.split(':').collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The command line for `spec`. `direct`: the checked kernel and initrd; `None`: UEFI.
pub fn args(spec: &VmSpec, direct: Option<&Direct>) -> Result<Vec<String>, VmmError> {
    if spec.disks.is_empty() {
        return Err(VmmError::Spec(format!("{}: no disk", spec.name)));
    }
    let mut a: Vec<String> = match direct {
        // --hv: the hypervisor's clock and enlightenments, which UEFI boot has by default.
        // OpenVMM puts "panic=-1 debug" before our command line; the console is ours to name.
        Some(d) => vec![
            "--hv".into(),
            "--kernel".into(),
            arg_path(d.kernel(), "kernel")?.into(),
            "--initrd".into(),
            arg_path(d.initrd(), "initrd")?.into(),
            "--cmdline".into(),
            format!("console=ttyS0 {}", d.cmdline()),
        ],
        None => vec![
            "--uefi".into(),
            format!(
                "firmware={},default_boot_always_attempt",
                arg_path(&spec.firmware, "firmware")?
            ),
        ],
    };
    a.extend([
        "--no-vmbus".into(),
        "-p".into(),
        spec.cpus.max(1).to_string(),
        "-m".into(),
        spec.mem.clone(),
        "--pcie-root-complex".into(),
        "rc0".into(),
    ]);
    for i in 0..spec.disks.len() {
        a.extend(["--pcie-root-port".into(), format!("rc0:rp{i}")]);
    }
    a.extend(["--pcie-root-port".into(), "rc0:vsock".into()]);
    if spec.nic_mac.is_some() {
        a.extend(["--pcie-root-port".into(), "rc0:net".into()]);
    }
    for (i, d) in spec.disks.iter().enumerate() {
        let p = arg_path(d, "disk")?;
        let ro = if p.to_ascii_lowercase().ends_with(".iso") {
            ",ro"
        } else {
            ""
        };
        a.extend([
            "--virtio-blk".into(),
            format!("file:{p}{ro},pcie_port=rp{i}"),
        ]);
    }
    a.extend([
        "--virtio-vsock-path".into(),
        arg_path(&spec.vsock, "vsock")?.into(),
        "--virtio-vsock-bus".into(),
        "pcie:vsock".into(),
    ]);
    if let Some(mac) = &spec.nic_mac {
        if !valid_mac(mac) {
            return Err(VmmError::Spec(format!("{}: not a MAC: {mac}", spec.name)));
        }
        a.extend([
            "--virtio-net".into(),
            format!("mac={}:pcie_port=net:consomme", mac.replace(':', "-")),
        ]);
    }
    a.extend([
        "--com1".into(),
        format!("listen={}", arg_path(&spec.console_sock, "console socket")?),
        "--guest-shutdown-action".into(),
        "exit".into(),
        "--guest-reset-action".into(),
        "exit".into(),
    ]);
    Ok(a)
}

/// How long OpenVMM has to listen for its console's reader.
const CONSOLE_START: Duration = Duration::from_secs(30);

/// Connects to the console as soon as OpenVMM listens: before the guest runs, so that nothing of
/// its boot is dropped.
fn connect(sock: &Path, stop: &AtomicBool) -> io::Result<UnixStream> {
    let end = Instant::now() + CONSOLE_START;
    loop {
        match UnixStream::connect(sock) {
            Err(e) if stop.load(Ordering::Relaxed) || Instant::now() >= end => {
                return Err(io::Error::new(e.kind(), format!("{}: {e}", sock.display())))
            }
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
            r => return r,
        }
    }
}

/// How long the worker may outlive openvmm.exe before it is ended.
const LINGER: Duration = Duration::from_secs(20);
/// How long processes that were ended may take to be gone.
const GONE: Duration = Duration::from_secs(10);
/// How long an earlier VMM may still hold a VM's disk, before its next start is refused.
const FREE: Duration = Duration::from_secs(30);

pub struct OpenVmm {
    exe: PathBuf,
    pin: pin::Pin,
    target: String,
}

impl OpenVmm {
    pub fn new(exe: PathBuf) -> OpenVmm {
        OpenVmm {
            exe,
            pin: pin::openvmm(),
            target: pin::host_target(),
        }
    }

    pub fn commit(&self) -> &str {
        &self.pin.commit
    }
}

impl Vmm for OpenVmm {
    fn name(&self) -> &'static str {
        "openvmm"
    }

    fn describe(&self) -> String {
        format!("openvmm {}", self.pin.commit)
    }

    fn hybrid_vsock(&self) -> bool {
        true
    }

    fn verify(&self) -> Result<Verified, VmmError> {
        Ok(self.pin.verify(&self.target, &self.exe)?)
    }

    /// The worker of a daemon that was killed is ended with it, but not at once.
    fn wait_free(&self, spec: &VmSpec) -> Result<(), VmmError> {
        wait_free(&spec.disks, FREE).map_err(|e| VmmError::Spec(format!("{}: {e}", spec.name)))
    }

    fn start(
        &self,
        verified: &Verified,
        spec: &VmSpec,
        direct: Option<Direct>,
        log: &Path,
    ) -> Result<Box<dyn VmProcess>, VmmError> {
        let argv = args(spec, direct.as_ref())?;
        if direct.is_none() && !spec.firmware.is_file() {
            return Err(VmmError::Spec(format!(
                "no firmware at {}",
                spec.firmware.display()
            )));
        }
        for d in &spec.disks {
            if !d.is_file() {
                return Err(VmmError::Spec(format!(
                    "{}: no disk at {}",
                    spec.name,
                    d.display()
                )));
            }
        }
        let open = |ext: &str| {
            let p = log.with_extension(ext);
            File::create(&p).map_err(|e| VmmError::Io(p, e))
        };
        let (out, err) = (open("out")?, open("err")?);
        // left by one that was killed: OpenVMM could not bind it again
        match std::fs::remove_file(&spec.console_sock) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(VmmError::Io(spec.console_sock.clone(), e))
            }
            _ => {}
        }
        let mut cmd = Command::new(&verified.path);
        cmd.args(&argv)
            .stdin(Stdio::piped())
            .stdout(out)
            .stderr(err);
        no_window(&mut cmd);
        let mut p = OpenVmmProcess::spawn(&mut cmd, direct)
            .map_err(|e| VmmError::Io(verified.path.clone(), e))?;
        // after the job: the worker must not start outside it
        let sock = spec.console_sock.clone();
        p.console = Some(Recorder::start(&spec.console, move |stop| {
            connect(&sock, stop)
        }));
        Ok(Box::new(p))
    }
}

/// Waits until no process can write one of `disks`, up to `limit` for all. One that only reads (a
/// backup, a scanner) may take long, and does not stop a VM.
#[cfg(windows)]
fn wait_free(disks: &[PathBuf], limit: Duration) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
    let end = Instant::now() + limit;
    for d in disks {
        loop {
            // not sharing writes: refused while anyone has it open for writing, or shares nothing
            let r = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                .open(d);
            // any other error is for the start to tell
            if !r.is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)) {
                break;
            }
            if Instant::now() >= end {
                return Err(format!(
                    "in use: another process still uses {} after {} s (openvmm.exe left from an earlier run?)",
                    d.display(),
                    limit.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn wait_free(_: &[PathBuf], _: Duration) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_window(_: &mut Command) {}

struct OpenVmmProcess {
    /// `None` once the VM's end is on the disk.
    console: Option<Recorder>,
    child: Child,
    /// Held open: OpenVMM's REPL quits the VM when its stdin reaches EOF.
    stdin: Option<ChildStdin>,
    /// The process tree; dropping it kills what is left.
    tree: tree::Tree,
    /// openvmm.exe's own end, and when it was seen.
    exited: Option<(i32, Instant)>,
    /// How long the worker may take after that ([`LINGER`]).
    linger: Duration,
    /// The worker took longer and was ended.
    overdue: bool,
    /// The kernel and initrd it booted, held against replacement.
    direct: Option<Direct>,
}

impl OpenVmmProcess {
    fn spawn(cmd: &mut Command, direct: Option<Direct>) -> io::Result<OpenVmmProcess> {
        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take();
        // openvmm runs the VM in a worker child: a job of its own lets kill() take the whole tree.
        // Without one only openvmm.exe would die while the daemon lives on.
        let tree = match tree::Tree::of(&child) {
            Ok(t) => t,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        Ok(OpenVmmProcess {
            console: None,
            child,
            stdin,
            tree,
            exited: None,
            linger: LINGER,
            overdue: false,
            direct,
        })
    }

    /// After all its processes have ended: until then the console must be read.
    fn end_console(&mut self) {
        if let Some(c) = self.console.take() {
            c.finish(console::END);
        }
    }
}

impl VmProcess for OpenVmmProcess {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn boot(&self) -> Boot {
        self.direct.as_ref().map(Direct::boot).unwrap_or_default()
    }

    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        // also while openvmm.exe runs: a process is known from when it was first seen
        let left = self.tree.left()?;
        if self.exited.is_none() {
            let Some(s) = self.child.try_wait()? else {
                return Ok(None);
            };
            self.exited = Some((s.code().unwrap_or(-1), Instant::now()));
        }
        let Some((code, at)) = self.exited else {
            return Ok(None);
        };
        if left.is_empty() {
            self.end_console();
            return Ok(Some(code));
        }
        if !self.overdue && at.elapsed() >= self.linger {
            self.overdue = true;
            self.tree.kill();
        }
        Ok(None)
    }

    fn ending(&self) -> bool {
        self.exited.is_some()
    }

    fn quit(&mut self) -> io::Result<()> {
        match self.stdin.as_mut() {
            Some(s) => {
                s.write_all(b"quit\n")?;
                s.flush()
            }
            None => Err(io::Error::other("openvmm's stdin is closed")),
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        self.tree.kill();
        // the job may already be ending it: an error here is not one if wait() returns
        let _ = self.child.kill();
        self.child.wait()?;
        let end = Instant::now() + GONE;
        loop {
            let left = self.tree.left()?;
            if left.is_empty() {
                self.end_console();
                return Ok(());
            }
            if Instant::now() >= end {
                return Err(io::Error::other(format!(
                    "ended by force, but not gone after {} s, and it still has the VM's memory and disk: process {}",
                    GONE.as_secs(),
                    left.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
                )));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn note(&self) -> Option<String> {
        self.overdue.then(|| {
            format!(
                "openvmm.exe ended, but not the VM's own process within {} s: stopped by force; what it had not written may be lost",
                self.linger.as_secs()
            )
        })
    }
}

/// openvmm.exe and the processes it starts, in a kill-on-close job of their own (Windows). The
/// job is nested in the daemon's. A worker started in the moment between spawn and assignment
/// would escape it, but not the daemon's job.
#[cfg(windows)]
mod tree {
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectBasicProcessIdList,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    pub struct Tree {
        job: HANDLE,
        /// The processes seen in the job and not yet gone. The job stops counting a process while
        /// it is still giving back its memory and files; its handle tells when that is done.
        seen: Vec<(u32, HANDLE)>,
    }

    // SAFETY: a job handle may be used and closed from any thread
    unsafe impl Send for Tree {}

    impl Tree {
        pub fn of(child: &Child) -> io::Result<Tree> {
            // SAFETY: an unnamed job configured with a correctly sized struct; closed in drop
            unsafe {
                let job = CreateJobObjectW(null(), null());
                if job.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let t = Tree {
                    job,
                    seen: Vec::new(),
                };
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                if SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const std::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ) == 0
                    || AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(t)
            }
        }

        pub fn kill(&mut self) {
            // first: the job forgets what it ends before that has let go of its files
            let _ = self.left();
            // SAFETY: the handle is open until drop
            unsafe {
                TerminateJobObject(self.job, 1);
            }
        }

        /// The processes that are not gone.
        pub fn left(&mut self) -> io::Result<Vec<u32>> {
            self.seen.retain(|&(_, h)| {
                // SAFETY: a process handle this struct owns; closed as it leaves the list
                unsafe {
                    let gone = WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
                    if gone {
                        CloseHandle(h);
                    }
                    !gone
                }
            });
            let mut left: Vec<u32> = self.seen.iter().map(|s| s.0).collect();
            for pid in self.listed()? {
                if left.contains(&pid) {
                    continue;
                }
                left.push(pid);
                // SAFETY: the handle is owned by `seen` or closed; a pid that has become another
                // process's since is not in the job
                unsafe {
                    let rights = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
                    let h = OpenProcess(rights, 0, pid);
                    if h.is_null() {
                        continue;
                    }
                    let mut ours = 0;
                    if IsProcessInJob(h, self.job, &mut ours) != 0 && ours != 0 {
                        self.seen.push((pid, h));
                    } else {
                        CloseHandle(h);
                    }
                }
            }
            Ok(left)
        }

        /// The job's own list.
        fn listed(&self) -> io::Result<Vec<u32>> {
            // JOBOBJECT_BASIC_PROCESS_ID_LIST: two u32 counts, then the ids, pointer-sized. A tree
            // of more than 63 is told in part, which is as good: it is not empty
            let mut b = [0usize; 64];
            // SAFETY: the buffer is as long as said, and aligned for the struct
            let ok = unsafe {
                QueryInformationJobObject(
                    self.job,
                    JobObjectBasicProcessIdList,
                    b.as_mut_ptr().cast(),
                    std::mem::size_of_val(&b) as u32,
                    null_mut(),
                )
            };
            if ok == 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(ERROR_MORE_DATA as i32) {
                    return Err(e);
                }
            }
            // the second u32, on a little-endian 64-bit system
            let n = (b[0] >> 32).min(b.len() - 1);
            Ok(b[1..=n].iter().map(|&p| p as u32).collect())
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            // SAFETY: each closed once; kill-on-close ends whatever is left in the job
            unsafe {
                for &(_, h) in &self.seen {
                    CloseHandle(h);
                }
                CloseHandle(self.job);
            }
        }
    }
}

/// Elsewhere (tests, development) killing openvmm itself is all there is.
#[cfg(not(windows))]
mod tree {
    pub struct Tree;

    impl Tree {
        pub fn of(_: &std::process::Child) -> std::io::Result<Tree> {
            Ok(Tree)
        }
        pub fn kill(&mut self) {}
        pub fn left(&mut self) -> std::io::Result<Vec<u32>> {
            Ok(Vec::new())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> VmSpec {
        VmSpec {
            name: "zone".into(),
            firmware: PathBuf::from(r"C:\fw\MSVM.fd"),
            boot: PathBuf::from(r"C:\vm\boot"),
            disks: vec![
                PathBuf::from(r"C:\vm\disk.raw"),
                PathBuf::from(r"C:\vm\seed.ISO"),
            ],
            mem: "6G".into(),
            cpus: 4,
            vsock: PathBuf::from(r"C:\run\zone.sock"),
            ctl_port: 1025,
            vsock_listen: vec![(1024, PathBuf::from(r"C:\run\zone.sock_1024"))],
            nic_mac: Some("02:5e:c0:00:00:01".into()),
            nat_dir: PathBuf::from(r"C:\net"),
            api: PathBuf::from(r"C:\run\zone-vmm.sock"),
            console: PathBuf::from(r"C:\r\com1.log"),
            console_sock: PathBuf::from(r"C:\run\zone-com1.sock"),
            machine_id: None,
            restore: None,
        }
    }

    // the spike's TestVmSpecArgs (UEFI boot), ported
    #[test]
    fn the_command_line_is_the_one_the_spike_ran() {
        let got = args(&spec(), None).unwrap().join(" ");
        for want in [
            r"--uefi firmware=C:\fw\MSVM.fd,default_boot_always_attempt --no-vmbus -p 4 -m 6G --pcie-root-complex rc0",
            "--pcie-root-port rc0:rp0 --pcie-root-port rc0:rp1 --pcie-root-port rc0:vsock --pcie-root-port rc0:net",
            r"--virtio-blk file:C:\vm\disk.raw,pcie_port=rp0 --virtio-blk file:C:\vm\seed.ISO,ro,pcie_port=rp1",
            r"--virtio-vsock-path C:\run\zone.sock --virtio-vsock-bus pcie:vsock",
            "--virtio-net mac=02-5e-c0-00-00-01:pcie_port=net:consomme",
            r"--com1 listen=C:\run\zone-com1.sock --guest-shutdown-action exit --guest-reset-action exit",
        ] {
            assert!(got.contains(want), "args lack {want:?}:\n{got}");
        }
    }

    #[cfg(unix)]
    use std::os::unix::net::UnixListener;
    #[cfg(windows)]
    use uds_windows::UnixListener;

    // OpenVMM listens a moment after it was started; the guest's output comes once it runs
    #[test]
    fn the_console_is_read_from_a_socket_that_comes_later() {
        let d = std::env::temp_dir().join(format!("svo-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (sock, log) = (d.join("zone-com1.sock"), d.join("zone-com1.log"));
        let at = sock.clone();
        let r = Recorder::start(&log, move |stop| connect(&at, stop));
        std::thread::sleep(Duration::from_millis(200));
        let l = UnixListener::bind(&sock).unwrap();
        let (mut c, _) = l.accept().unwrap();
        c.write_all(b"Booting\nPower down\n").unwrap();
        drop(c);
        r.finish(Duration::from_secs(5));
        assert_eq!(std::fs::read(&log).unwrap(), b"Booting\nPower down\n");

        // one that never listens is given up with the VM, and the file says why
        let at = d.join("none.sock");
        let r = Recorder::start(&log, move |stop| connect(&at, stop));
        std::thread::sleep(Duration::from_millis(100));
        let t = Instant::now();
        r.finish(Duration::from_secs(5));
        assert!(t.elapsed() < Duration::from_secs(4));
        let said = std::fs::read_to_string(&log).unwrap();
        assert!(said.contains("the console cannot be read:"), "{said}");
        assert!(said.contains("none.sock"), "{said}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Any program that ends by itself.
    fn ends() -> Command {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.arg("--list").stdout(Stdio::null()).stderr(Stdio::null());
        c
    }

    // the last lines come through the socket a moment after the process's end
    #[test]
    fn a_vm_has_ended_once_its_last_line_is_on_the_disk() {
        struct Late(u8);
        impl io::Read for Late {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                self.0 += 1;
                if self.0 > 1 {
                    return Ok(0);
                }
                std::thread::sleep(Duration::from_millis(500));
                b[..5].copy_from_slice(b"last\n");
                Ok(5)
            }
        }
        let d = std::env::temp_dir().join(format!("svo-last-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for by_kill in [false, true] {
            let log = d.join("zone-com1.log");
            let mut p = OpenVmmProcess::spawn(&mut ends(), None).unwrap();
            p.child.wait().unwrap();
            p.console = Some(Recorder::start(&log, |_| Ok(Late(0))));
            if by_kill {
                p.kill().unwrap();
            } else {
                while p.try_wait().unwrap().is_none() {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            assert_eq!(std::fs::read(&log).unwrap(), b"last\n", "{by_kill}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_console_socket_left_by_a_killed_one_is_removed() {
        let d = std::env::temp_dir().join(format!("svo-stale-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut s = spec();
        s.firmware = d.join("fw");
        s.disks = vec![d.join("disk.raw")];
        s.vsock = d.join("zone.sock");
        s.console = d.join("zone-com1.log");
        s.console_sock = d.join("zone-com1.sock");
        for f in [&s.firmware, &s.disks[0], &s.console_sock] {
            std::fs::write(f, b"").unwrap();
        }
        // stands in for openvmm.exe: it refuses the arguments and ends
        let exe = std::env::current_exe().unwrap();
        let v = Verified::unchecked_for_tests(exe.clone(), File::open(&exe).unwrap());
        let mut p = OpenVmm::new(exe)
            .start(&v, &s, None, &d.join("zone-openvmm.log"))
            .unwrap();
        assert!(!s.console_sock.exists());
        p.kill().unwrap();
        drop(p);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn direct_boot_replaces_only_the_firmware() {
        let d = std::env::temp_dir().join(format!("svm-openvmm-boot-{}", std::process::id()));
        crate::boot::pinned_for_tests(&d);
        let b = crate::boot::resolve(&d, None).unwrap().unwrap();
        let got = args(&spec(), Some(&b)).unwrap();
        let (k, r) = (d.join(crate::boot::KERNEL), d.join(crate::boot::INITRD));
        assert_eq!(
            got[..7],
            [
                "--hv",
                "--kernel",
                k.to_str().unwrap(),
                "--initrd",
                r.to_str().unwrap(),
                "--cmdline",
                &format!("console=ttyS0 {}", b.cmdline())
            ]
        );
        assert_eq!(got[7..], args(&spec(), None).unwrap()[2..]);
        assert!(!got.contains(&"--uefi".to_string()));
    }

    #[test]
    fn no_nic_unless_asked() {
        let mut s = spec();
        s.nic_mac = None;
        let got = args(&s, None).unwrap().join(" ");
        assert!(
            !got.contains("rc0:net") && !got.contains("--virtio-net"),
            "{got}"
        );
    }

    #[test]
    fn paths_with_a_comma_and_bad_macs_are_refused() {
        let mut s = spec();
        s.disks[0] = PathBuf::from(r"C:\a,b\disk.raw");
        assert!(matches!(args(&s, None), Err(VmmError::Spec(_))));
        let mut s = spec();
        s.nic_mac = Some("02:5e:c0:00:00".into());
        assert!(matches!(args(&s, None), Err(VmmError::Spec(_))));
        let mut s = spec();
        s.disks.clear();
        assert!(matches!(args(&s, None), Err(VmmError::Spec(_))));
    }
}

/// The end of a tree of processes, with this test program as the stand-in for openvmm.exe and its
/// worker: the parent ends at once, the child holds the VM's disk for some seconds more.
#[cfg(all(test, windows))]
mod tree_tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};

    const ROLE: &str = "SEKIMORE_VM_TEST_TREE";

    fn me(role: &str) -> Command {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", "openvmm::tree_tests::stand_in"])
            .env(ROLE, role)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    }

    /// Not a test by itself. `<parent|child> <seconds> <disk>`
    // the parent ends before its child: that is the point
    #[allow(clippy::zombie_processes)]
    #[test]
    fn stand_in() {
        let Ok(role) = std::env::var(ROLE) else {
            return;
        };
        let w: Vec<&str> = role.splitn(3, ' ').collect();
        let (secs, disk) = (w[1].parse().unwrap(), Path::new(w[2]));
        let held = disk.with_extension("held");
        if w[0] == "child" {
            let _f = OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(disk)
                .unwrap();
            std::fs::write(held, b"").unwrap();
            std::thread::sleep(Duration::from_secs(secs));
            return;
        }
        me(&format!("child {secs} {}", disk.display()))
            .spawn()
            .unwrap();
        while !held.exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn free(disk: &Path) -> bool {
        OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(disk)
            .is_ok()
    }

    /// The tree, once openvmm.exe itself has ended and only the worker is left.
    fn left_worker(name: &str, secs: u32) -> (OpenVmmProcess, PathBuf) {
        let d = std::env::temp_dir().join(format!("svm-tree-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let disk = d.join("disk.raw");
        std::fs::write(&disk, b"disk").unwrap();
        let mut p =
            OpenVmmProcess::spawn(&mut me(&format!("parent {secs} {}", disk.display())), None)
                .unwrap();
        assert!(p.child.wait().unwrap().success());
        assert!(!free(&disk), "the stand-in's worker does not hold the disk");
        (p, disk)
    }

    #[test]
    fn a_vm_has_ended_only_when_its_worker_has() {
        let (mut p, disk) = left_worker("waits", 3);
        let t = Instant::now();
        let code = loop {
            if let Some(c) = p.try_wait().unwrap() {
                break c;
            }
            assert!(t.elapsed() < Duration::from_secs(15), "never ended");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(code, 0);
        assert!(free(&disk), "said to have ended, and the disk is in use");
        drop(p);
        std::fs::remove_dir_all(disk.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_worker_that_does_not_end_is_ended_and_told() {
        let (mut p, disk) = left_worker("overdue", 60);
        p.linger = Duration::from_secs(1);
        let t = Instant::now();
        assert!(p.note().is_none());
        assert!(p.try_wait().unwrap().is_none() && p.ending());
        while p.try_wait().unwrap().is_none() {
            assert!(t.elapsed() < Duration::from_secs(15), "never ended");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(t.elapsed() >= Duration::from_secs(1));
        assert!(free(&disk));
        assert!(p.note().unwrap().contains("stopped by force"));
        drop(p);
        std::fs::remove_dir_all(disk.parent().unwrap()).unwrap();
    }

    // the worker of a daemon that was killed: nobody has its job any more
    #[test]
    fn a_disk_in_use_is_waited_for_and_then_refused() {
        let (p, disk) = left_worker("free", 4);
        let disks = [disk.clone(), disk.with_file_name("none.raw")];
        let e = wait_free(&disks, Duration::from_millis(300)).unwrap_err();
        assert!(e.contains("in use") && e.contains("disk.raw"), "{e}");
        wait_free(&disks, Duration::from_secs(20)).unwrap();
        assert!(free(&disk));
        drop(p);
        std::fs::remove_dir_all(disk.parent().unwrap()).unwrap();
    }

    #[test]
    fn who_only_reads_a_disk_is_not_waited_for_and_who_writes_is() {
        let disk = std::env::temp_dir().join(format!("svm-read-{}.raw", std::process::id()));
        std::fs::write(&disk, b"disk").unwrap();
        let disks = [disk.clone()];
        let reads = std::fs::File::open(&disk).unwrap();
        wait_free(&disks, Duration::ZERO).unwrap();
        drop(reads);
        // sharing everything, as a VMM may
        let writes = OpenOptions::new().write(true).open(&disk).unwrap();
        wait_free(&disks, Duration::ZERO).unwrap_err();
        drop(writes);
        std::fs::remove_file(&disk).unwrap();
    }

    #[test]
    fn kill_returns_when_the_worker_is_gone_too() {
        for i in 0..5 {
            let (mut p, disk) = left_worker(&format!("kill{i}"), 60);
            let t = Instant::now();
            p.kill().unwrap();
            assert!(free(&disk), "killed, and the disk is in use");
            assert!(t.elapsed() < Duration::from_secs(10));
            drop(p);
            std::fs::remove_dir_all(disk.parent().unwrap()).unwrap();
        }
    }
}
