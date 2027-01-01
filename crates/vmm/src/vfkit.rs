//! vfkit, the macOS adapter (Virtualization.framework). One vfkit process per VM, started as the
//! user (vfkit carries the virtualization entitlement), each under a [`crate::guard`].
//!
//! - UEFI from the disk (`--bootloader efi`), the variable store next to the disk; or the image's
//!   kernel and initrd directly (`--bootloader linux`, [`crate::boot`]).
//! - One virtio-vsock device. The control port is `connect`: vfkit binds a socket and each
//!   connection to it is a stream to that guest port, with no handshake. Each port a guest may
//!   connect to is `listen`: vfkit dials the host socket the host listens on (a wire's relay). No
//!   other host port is reachable from the guest.
//! - The NIC, when there is one: `virtio-net` on gvproxy's unixgram socket ([`crate::gvproxy`]),
//!   gvproxy started with the VM and ended with it.
//! - The REST endpoint only on a unix socket ([`VmSpec::api`]); [`crate::VmProcess::quit`] asks it to
//!   stop the VM (`HardStop`), vfkit then exits.
//!
//! The binary is checked against `third_party/vfkit/pin.json`. Until a built vfkit is pinned
//! there, the expected sha256 may be given at start (`SEKIMORE_VM_VFKIT_SHA256` in the daemon);
//! once the pin has a build, for whatever target, that value has no effect. gvproxy is always
//! checked against its pin.

use std::path::{Path, PathBuf};

use crate::boot::Direct;
use crate::{pin, Verified, VmSpec, VmmError};

/// A path in a vfkit option. vfkit splits its option values at `,`, so a path with a comma would
/// be misread: refuse it.
fn arg_path<'a>(p: &'a Path, what: &str) -> Result<&'a str, VmmError> {
    let s = p.to_str().ok_or_else(|| {
        VmmError::Spec(format!(
            "the {what} path is not valid Unicode: {}",
            p.display()
        ))
    })?;
    if s.contains(',') {
        return Err(VmmError::Spec(format!(
            "the {what} path has a comma, which vfkit cannot take: {s}"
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

/// Memory in MiB from `<n>G`, `<n>M` or a plain number of MiB.
pub fn mem_mib(mem: &str) -> Option<u64> {
    let m = mem.trim();
    let (num, mul) = match m.as_bytes().last()? {
        b'G' | b'g' => (&m[..m.len() - 1], 1024),
        b'M' | b'm' => (&m[..m.len() - 1], 1),
        _ => (m, 1),
    };
    num.parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .and_then(|n| n.checked_mul(mul))
}

/// The command line for `spec`. `nat`: gvproxy's socket for the NIC (required when the spec has
/// one). `create_vars`: the EFI variable store does not exist yet. `direct`: the checked kernel
/// and initrd; `None`: UEFI.
pub fn args(
    spec: &VmSpec,
    nat: Option<&Path>,
    create_vars: bool,
    direct: Option<&Direct>,
) -> Result<Vec<String>, VmmError> {
    if spec.disks.is_empty() {
        return Err(VmmError::Spec(format!("{}: no disk", spec.name)));
    }
    let mib = mem_mib(&spec.mem)
        .ok_or_else(|| VmmError::Spec(format!("{}: not a memory size: {}", spec.name, spec.mem)))?;
    let mut a: Vec<String> = vec![
        "--cpus".into(),
        spec.cpus.max(1).to_string(),
        "--memory".into(),
        mib.to_string(),
        "--bootloader".into(),
        match direct {
            // the command line has no comma (boot.rs builds it)
            Some(d) => format!(
                "linux,kernel={},initrd={},cmdline=console=hvc0 {}",
                arg_path(d.kernel(), "kernel")?,
                arg_path(d.initrd(), "initrd")?,
                d.cmdline()
            ),
            None => format!(
                "efi,variable-store={}{}",
                arg_path(&spec.firmware, "EFI variable store")?,
                if create_vars { ",create" } else { "" }
            ),
        },
    ];
    for d in &spec.disks {
        let p = arg_path(d, "disk")?;
        let ro = if p.to_ascii_lowercase().ends_with(".iso") {
            ",readonly"
        } else {
            ""
        };
        a.extend(["--device".into(), format!("virtio-blk,path={p}{ro}")]);
    }
    if let Some(mac) = &spec.nic_mac {
        if !valid_mac(mac) {
            return Err(VmmError::Spec(format!("{}: not a MAC: {mac}", spec.name)));
        }
        let sock = nat.ok_or_else(|| {
            VmmError::Spec(format!("{}: a NIC needs the NAT's socket", spec.name))
        })?;
        a.extend([
            "--device".into(),
            format!(
                "virtio-net,unixSocketPath={},mac={mac}",
                arg_path(sock, "NAT socket")?
            ),
        ]);
    }
    // a VM whose state may be saved goes without an entropy device: the spike's saved zone VM did,
    // as tart's suspendable VMs do (whether vz would save one is not known). The guest's kernel has
    // entropy of its own
    if spec.machine_id.is_none() {
        a.extend(["--device".into(), "virtio-rng".into()]);
    }
    a.extend([
        "--device".into(),
        // a pipe the guard makes and takes to spec.console
        format!("virtio-serial,logFilePath={}", crate::guard::CONSOLE),
        "--device".into(),
        format!(
            "virtio-vsock,port={},socketURL={},connect",
            spec.ctl_port,
            arg_path(&spec.vsock, "vsock")?
        ),
    ]);
    for (port, sock) in &spec.vsock_listen {
        if *port == spec.ctl_port {
            return Err(VmmError::Spec(format!(
                "{}: vsock port {port} is the control port",
                spec.name
            )));
        }
        a.extend([
            "--device".into(),
            format!(
                "virtio-vsock,port={port},socketURL={},listen",
                arg_path(sock, "vsock")?
            ),
        ]);
    }
    let api = arg_path(&spec.api, "REST socket")?;
    // vfkit parses the endpoint as a URL: these would end or escape its path
    if api.contains(['#', '?', '%']) {
        return Err(VmmError::Spec(format!(
            "the REST socket path has '#', '?' or '%', which vfkit's URL would misread: {api}"
        )));
    }
    a.extend(["--restful-uri".into(), format!("unix://{api}")]);
    if let Some(m) = &spec.machine_id {
        a.extend([
            "--machine-id".into(),
            arg_path(m, "machine identifier")?.into(),
        ]);
    }
    if let Some(r) = &spec.restore {
        if spec.machine_id.is_none() {
            return Err(VmmError::Spec(format!(
                "{}: a restore needs the machine identifier of the save",
                spec.name
            )));
        }
        a.extend(["--restore-from".into(), arg_path(r, "saved state")?.into()]);
    }
    Ok(a)
}

/// The lock that keeps a second vfkit off a VM's disk: next to its first disk.
pub fn lock_path(spec: &VmSpec) -> PathBuf {
    let d = &spec.disks[0];
    d.with_file_name(format!(
        "{}.lock",
        d.file_name().and_then(|n| n.to_str()).unwrap_or("disk")
    ))
}

/// The lock that keeps a second gvproxy off a VM's NAT.
pub fn gvproxy_lock(spec: &VmSpec) -> PathBuf {
    spec.nat_dir.join(format!("{}-gvproxy.lock", spec.name))
}

/// The vfkit adapter.
pub struct Vfkit {
    exe: PathBuf,
    gvproxy: PathBuf,
    /// The binary that runs [`crate::guard`] (the daemon's own).
    #[cfg_attr(not(unix), allow(dead_code))]
    guard: PathBuf,
    /// A folder open to the user only: the checked copies of vfkit and gvproxy, which run.
    exec_dir: PathBuf,
    pin: pin::Pin,
    gvproxy_pin: pin::Pin,
    target: String,
    /// The expected sha256 of vfkit, used only while the pin has no build at all.
    dev_sha256: Option<String>,
    /// The sha256s of vfkit and gvproxy signed again by whoever packaged this binary, from the
    /// fixed place beside it ([`crate::packaged`]); an error when a list is there but cannot count.
    packaged: Result<Option<crate::packaged::Packaged>, String>,
}

impl Vfkit {
    pub fn new(
        exe: PathBuf,
        gvproxy: PathBuf,
        guard: PathBuf,
        exec_dir: PathBuf,
        dev_sha256: Option<String>,
    ) -> Vfkit {
        Vfkit {
            exe,
            gvproxy,
            // the guard is this binary: the list is beside it
            packaged: crate::packaged::load(&guard),
            guard,
            exec_dir,
            pin: pin::vfkit(),
            gvproxy_pin: pin::gvproxy(),
            target: pin::host_target(),
            dev_sha256: dev_sha256.map(|s| s.trim().to_ascii_lowercase()),
        }
    }

    /// Another vfkit pin, for tests: a build with this sha256, or none. Tests set it because what
    /// `third_party/vfkit/pin.json` holds changes when a build is pinned.
    #[doc(hidden)]
    pub fn with_vfkit_pin_for_tests(mut self, sha256: Option<&str>) -> Vfkit {
        self.pin.artifacts = sha256
            .map(|s| pin::Artifact {
                target: self.target.clone(),
                ci_artifact: String::new(),
                file: "vfkit".into(),
                sha256: s.into(),
            })
            .into_iter()
            .collect();
        self
    }

    /// Another gvproxy pin, for tests that start a stand-in.
    #[doc(hidden)]
    pub fn with_gvproxy_pin_for_tests(mut self, sha256: &str) -> Vfkit {
        self.gvproxy_pin.artifacts = vec![pin::Artifact {
            target: self.target.clone(),
            ci_artifact: String::new(),
            file: "gvproxy".into(),
            sha256: sha256.into(),
        }];
        self
    }

    /// Said in a refusal and in the daemon's log when a sha256 was given though a build is
    /// pinned: whoever set it expects it to work.
    fn ignored(&self) -> &'static str {
        if self.dev_sha256.is_some() && !self.pin.artifacts.is_empty() {
            "; SEKIMORE_VM_VFKIT_SHA256 is ignored, a build is pinned"
        } else {
            ""
        }
    }

    /// The error with that note, when there is one.
    fn refused(&self, e: pin::PinError) -> VmmError {
        match self.ignored() {
            "" => VmmError::Pin(e),
            note => VmmError::Spec(format!("{e}{note}")),
        }
    }

    /// The sha256 vfkit must have: the pin's for the target, else the one given at start.
    fn want(&self) -> Result<(String, bool), VmmError> {
        match self.pin.artifact(&self.target) {
            Ok(a) => Ok((a.sha256.clone(), true)),
            Err(e) if !self.pin.artifacts.is_empty() => Err(self.refused(e)),
            Err(e) => match &self.dev_sha256 {
                Some(s) if pin::is_sha256(s) => Ok((s.clone(), false)),
                Some(s) => Err(VmmError::Spec(format!(
                    "SEKIMORE_VM_VFKIT_SHA256 is not a sha256 (64 lowercase hex digits): {s:?}"
                ))),
                None => Err(VmmError::Spec(format!(
                    "{e}; until one is, set SEKIMORE_VM_VFKIT_SHA256 to the sha256 of the vfkit to start"
                ))),
            },
        }
    }

    fn check(&self) -> Result<Verified, VmmError> {
        let packaged = self
            .packaged
            .as_ref()
            .map_err(|e| VmmError::Spec(e.clone()))?
            .as_ref();
        let (want, pinned) = self.want()?;
        let extra = packaged.and_then(|p| p.sha256("vfkit"));
        let wants: Vec<&str> = std::iter::once(want.as_str()).chain(extra).collect();
        let mut v = self
            .pin
            .verify_any_copy(&wants, &self.exe, &self.exec_dir)
            .map_err(|e| self.refused(e))?;
        v.pinned_by = if pinned {
            format!(
                "third_party/vfkit/pin.json ({}){}",
                self.pin.version(),
                self.ignored()
            )
        } else {
            "SEKIMORE_VM_VFKIT_SHA256 (no pinned vfkit build)".into()
        };
        signed_again(&mut v, packaged, &want, &self.exe)?;
        let gv_want = self.gvproxy_pin.artifact(&self.target)?.sha256.clone();
        let extra = packaged.and_then(|p| p.sha256("gvproxy"));
        let wants: Vec<&str> = std::iter::once(gv_want.as_str()).chain(extra).collect();
        let mut gv = self
            .gvproxy_pin
            .verify_any_copy(&wants, &self.gvproxy, &self.exec_dir)?;
        gv.pinned_by = format!(
            "third_party/gvproxy/pin.json ({})",
            self.gvproxy_pin.version()
        );
        signed_again(&mut gv, packaged, &gv_want, &self.gvproxy)?;
        v.helpers.push(("gvproxy", gv));
        Ok(v)
    }
}

/// A helper that matched the packager's sha256, not the pinned one: it has to be where only root
/// or this user can change it, like the list; the log names the list.
fn signed_again(
    v: &mut Verified,
    packaged: Option<&crate::packaged::Packaged>,
    pinned: &str,
    path: &Path,
) -> Result<(), VmmError> {
    let Some(p) = packaged.filter(|_| v.sha256 != pinned) else {
        return Ok(());
    };
    crate::packaged::safe(path).map_err(|why| {
        VmmError::Spec(format!(
            "{}: {why}; a helper accepted by {} must be where only root or you can change it",
            path.display(),
            p.path.display()
        ))
    })?;
    v.pinned_by = format!("{} (signed again by the packager)", p.path.display());
    Ok(())
}

#[cfg(unix)]
mod run {
    use std::fs::File;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use crate::boot::{self, Boot, Direct};

    use super::{args, gvproxy_lock, lock_path, Vfkit};
    use crate::guard::{self, Guarded};
    use crate::{gvproxy, Verified, VmProcess, VmSpec, Vmm, VmmError};

    fn io_err(p: &Path, e: io::Error) -> VmmError {
        VmmError::Io(p.to_path_buf(), e)
    }

    fn remove_stale(p: &Path) -> Result<(), VmmError> {
        match std::fs::remove_file(p) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io_err(p, e)),
            _ => Ok(()),
        }
    }

    fn write_private(p: &Path, content: &[u8]) -> Result<(), VmmError> {
        use std::os::unix::fs::OpenOptionsExt;
        remove_stale(p)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(p)
            .and_then(|mut f| f.write_all(content))
            .map_err(|e| io_err(p, e))
    }

    fn random32() -> io::Result<[u8; 32]> {
        let mut b = [0u8; 32];
        File::open("/dev/urandom")?.read_exact(&mut b)?;
        Ok(b)
    }

    /// The last lines of a log, for an error message.
    fn tail(p: &Path) -> String {
        std::fs::read_to_string(p)
            .map(|s| {
                let l: Vec<&str> = s.lines().rev().take(3).collect();
                l.into_iter().rev().collect::<Vec<_>>().join(" | ")
            })
            .unwrap_or_default()
    }

    /// Starts gvproxy for the NIC of `spec` and waits for its socket.
    fn start_nat(
        guard_exe: &Path,
        gvproxy_exe: &Path,
        spec: &VmSpec,
        mac: &str,
        log: &Path,
    ) -> Result<(Guarded, gvproxy::Files), VmmError> {
        let f = gvproxy::files(&spec.nat_dir, &spec.name);
        remove_stale(&f.socket)?;
        if let Ok(rd) = std::fs::read_dir(&spec.nat_dir) {
            for e in rd.flatten() {
                if e.file_name().to_str().is_some_and(gvproxy::is_vfkit_end) {
                    remove_stale(&e.path())?;
                }
            }
        }
        let tok = random32().map_err(|e| io_err(Path::new("/dev/urandom"), e))?;
        write_private(&f.token, gvproxy::token(&tok).as_bytes())?;
        let glog = log.with_file_name(format!("{}-gvproxy.log", spec.name));
        let cfg = gvproxy::config(&f, mac, &glog);
        write_private(&f.config, cfg.to_string().as_bytes())?;
        let (out, err) = (glog.with_extension("out"), glog.with_extension("err"));
        let lock = gvproxy_lock(spec);
        let mut g = guard::spawn(
            guard_exe,
            &out,
            &err,
            Some(&lock),
            None,
            gvproxy_exe,
            &gvproxy::args(&f),
        )
        .map_err(|e| io_err(gvproxy_exe, e))?;
        let end = Instant::now() + Duration::from_secs(10);
        while !f.socket.exists() {
            if let Ok(Some(code)) = g.try_wait() {
                return Err(VmmError::Spec(format!(
                    "gvproxy exited with {code}: {}",
                    tail(&err)
                )));
            }
            if Instant::now() >= end {
                let _ = g.kill();
                return Err(VmmError::Spec(format!(
                    "gvproxy made no socket at {} within 10s: {}",
                    f.socket.display(),
                    tail(&err)
                )));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok((g, f))
    }

    impl Vmm for Vfkit {
        fn name(&self) -> &'static str {
            "vfkit"
        }

        fn describe(&self) -> String {
            match self.want() {
                Ok((_, true)) => format!("vfkit {}", self.pin.version()),
                Ok((s, false)) => format!(
                    "vfkit sha256 {} (SEKIMORE_VM_VFKIT_SHA256; no pinned build yet)",
                    &s[..12]
                ),
                Err(_) => "vfkit (no pinned build)".into(),
            }
        }

        fn hybrid_vsock(&self) -> bool {
            false
        }

        fn verify(&self) -> Result<Verified, VmmError> {
            self.check()
        }

        /// A vfkit or gvproxy left by a daemon that was killed is still ending (its guard gives
        /// it GRACE): wait for their locks. The guards then take them for good; only this daemon
        /// starts VMs, so nothing comes between.
        fn wait_free(&self, spec: &VmSpec) -> Result<(), VmmError> {
            let mut locks = vec![lock_path(spec)];
            if spec.nic_mac.is_some() {
                locks.push(gvproxy_lock(spec));
            }
            // no folder, no disk: nothing ran there, and start says what is missing
            for l in locks
                .iter()
                .filter(|l| l.parent().is_some_and(Path::is_dir))
            {
                guard::lock(&l.display().to_string(), guard::LOCK_WAIT, false)
                    .map_err(|e| VmmError::Spec(format!("{}: {e}", spec.name)))?;
            }
            Ok(())
        }

        /// Copies, in the folder vfkit itself runs from.
        fn prepare_boot(&self, spec: &VmSpec) -> Result<Option<Direct>, VmmError> {
            boot::resolve(&spec.boot, Some((&self.exec_dir, &spec.name)))
        }

        fn start(
            &self,
            verified: &Verified,
            spec: &VmSpec,
            direct: Option<Direct>,
            log: &Path,
        ) -> Result<Box<dyn VmProcess>, VmmError> {
            for d in &spec.disks {
                if !d.is_file() {
                    return Err(VmmError::Spec(format!(
                        "{}: no disk at {}",
                        spec.name,
                        d.display()
                    )));
                }
            }
            self.wait_free(spec)?;
            // a restore takes the variable store of the save: never a new one
            let create_vars = spec.restore.is_none() && !spec.firmware.exists();
            let nat_sock = spec
                .nic_mac
                .as_ref()
                .map(|_| gvproxy::files(&spec.nat_dir, &spec.name).socket);
            let argv = args(spec, nat_sock.as_deref(), create_vars, direct.as_ref())?;
            // a vfkit that was killed leaves the sockets it bound, and binding again would fail
            remove_stale(&spec.vsock)?;
            remove_stale(&spec.api)?;
            let nat = match &spec.nic_mac {
                Some(mac) => {
                    let gv = verified.helper("gvproxy").ok_or_else(|| {
                        VmmError::Spec(format!("{}: the NIC needs a checked gvproxy", spec.name))
                    })?;
                    Some(start_nat(&self.guard, &gv.path, spec, mac, log)?.0)
                }
                None => None,
            };
            let (out, err) = (log.with_extension("out"), log.with_extension("err"));
            // one vfkit per disk: the guard locks this for as long as vfkit lives
            let vm = guard::spawn(
                &self.guard,
                &out,
                &err,
                Some(&lock_path(spec)),
                Some(&spec.console),
                &verified.path,
                &argv,
            )
            .map_err(|e| VmmError::Spec(format!("{}: {e}", spec.name)))?;
            Ok(Box::new(VfkitProcess {
                vm,
                nat,
                api: spec.api.clone(),
                direct,
                saveable: spec.machine_id.is_some(),
            }))
        }
    }

    struct VfkitProcess {
        vm: Guarded,
        /// gvproxy, for a VM with a NIC; ended with the VM.
        nat: Option<Guarded>,
        api: std::path::PathBuf,
        /// The kernel and initrd it booted: their copies go with it.
        direct: Option<Direct>,
        /// Started with a machine identifier: its state may be saved.
        saveable: bool,
    }

    /// `POST /vm/state` on vfkit's REST socket.
    fn rest_state(api: &Path, state: &str) -> io::Result<()> {
        let mut s = UnixStream::connect(api)?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        let body = format!(r#"{{"state":"{state}"}}"#);
        write!(
            s,
            "POST /vm/state HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
        let mut line = String::new();
        BufReader::new(s.take(4096)).read_line(&mut line)?;
        let code = line.split_whitespace().nth(1).unwrap_or("");
        if code.starts_with('2') {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "vfkit's REST answered {:?}",
                line.trim()
            )))
        }
    }

    /// How long vfkit may take to save a VM: its memory goes to the disk (the spike: 0.7 s for
    /// 750 MiB).
    const SAVE_TIMEOUT: Duration = Duration::from_secs(600);

    /// `POST /vm/save` on vfkit's REST socket (vfkit-suspend.patch): pauses the VM, saves it to
    /// `path` and, after the answer, stops it, so vfkit exits. A failed save resumes the VM.
    fn rest_save(api: &Path, path: &Path) -> io::Result<()> {
        let path = path
            .to_str()
            .ok_or_else(|| io::Error::other("the saved state's path is not valid Unicode"))?;
        let mut s = UnixStream::connect(api)?;
        s.set_read_timeout(Some(SAVE_TIMEOUT))?;
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        let body = serde_json::json!({ "path": path }).to_string();
        write!(
            s,
            "POST /vm/save HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
        let mut answer = Vec::new();
        s.take(65536).read_to_end(&mut answer)?;
        let answer = String::from_utf8_lossy(&answer);
        let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
        let code = head.split_whitespace().nth(1).unwrap_or("");
        if code.starts_with('2') {
            return Ok(());
        }
        let v: serde_json::Value = serde_json::from_str(body.trim()).unwrap_or_default();
        let why = match v["error"].as_str() {
            Some(e) => e.to_string(),
            None if code.is_empty() => "no answer".into(),
            None => format!("it answered {code}"),
        };
        let runs = match v["resumed"].as_bool() {
            Some(false) => format!("; {}", crate::STAYS_PAUSED),
            _ => String::new(),
        };
        Err(io::Error::other(format!(
            "vfkit did not save the VM: {why}{runs}"
        )))
    }

    impl VmProcess for VfkitProcess {
        fn pid(&self) -> u32 {
            self.vm.pid()
        }

        fn boot(&self) -> Boot {
            self.direct.as_ref().map(Direct::boot).unwrap_or_default()
        }

        fn try_wait(&mut self) -> io::Result<Option<i32>> {
            let r = self.vm.try_wait()?;
            if r.is_some() {
                if let Some(mut n) = self.nat.take() {
                    n.end(Duration::from_secs(2));
                }
            }
            Ok(r)
        }

        fn quit(&mut self) -> io::Result<()> {
            match rest_state(&self.api, "HardStop") {
                Ok(()) => Ok(()),
                // no REST answer: vfkit's own signal handler stops the VM and exits
                Err(_) => self.vm.terminate(),
            }
        }

        fn save(&mut self, path: &Path) -> io::Result<()> {
            if !self.saveable {
                // the gw VM: what it keeps in memory never goes to a disk
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "this VM was not started to be saved",
                ));
            }
            rest_save(&self.api, path)
        }

        fn kill(&mut self) -> io::Result<()> {
            let r = self.vm.kill();
            if let Some(mut n) = self.nat.take() {
                let _ = n.kill();
            }
            r
        }
    }
}

#[cfg(not(unix))]
impl crate::Vmm for Vfkit {
    fn name(&self) -> &'static str {
        "vfkit"
    }
    fn describe(&self) -> String {
        "vfkit".into()
    }
    fn hybrid_vsock(&self) -> bool {
        false
    }
    fn verify(&self) -> Result<Verified, VmmError> {
        self.check()
    }
    fn start(
        &self,
        _: &Verified,
        _: &VmSpec,
        _: Option<Direct>,
        _: &Path,
    ) -> Result<Box<dyn crate::VmProcess>, VmmError> {
        Err(VmmError::Unsupported("vfkit runs on macOS".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> VmSpec {
        VmSpec {
            name: "gw".into(),
            firmware: PathBuf::from("/h/vm/gw/efi-vars"),
            boot: PathBuf::from("/h/vm/gw/boot"),
            disks: vec![
                PathBuf::from("/h/vm/gw/disk.raw"),
                PathBuf::from("/h/vm/gw/seed.ISO"),
            ],
            mem: "2G".into(),
            cpus: 2,
            vsock: PathBuf::from("/h/run/gw.sock"),
            ctl_port: 1025,
            vsock_listen: vec![
                (1024, PathBuf::from("/h/run/gw.sock_1024")),
                (1026, PathBuf::from("/h/run/gw.sock_1026")),
            ],
            nic_mac: Some("02:5e:c0:00:00:01".into()),
            nat_dir: PathBuf::from("/h/net"),
            api: PathBuf::from("/h/run/gw-vfkit.sock"),
            console: PathBuf::from("/h/log/gw-com1.log"),
            console_sock: PathBuf::from("/h/run/gw-com1.sock"),
            machine_id: None,
            restore: None,
        }
    }

    // spike/vz-wiring's kit.py vfkit_argv with CABLE=vsock and gvproxy, ported
    #[test]
    fn the_command_line_is_the_one_the_spike_ran() {
        let got = args(&spec(), Some(Path::new("/h/net/gw-wan.sock")), true, None)
            .unwrap()
            .join(" ");
        for want in [
            "--cpus 2 --memory 2048 --bootloader efi,variable-store=/h/vm/gw/efi-vars,create",
            "--device virtio-blk,path=/h/vm/gw/disk.raw --device virtio-blk,path=/h/vm/gw/seed.ISO,readonly",
            "--device virtio-net,unixSocketPath=/h/net/gw-wan.sock,mac=02:5e:c0:00:00:01",
            "--device virtio-serial,logFilePath=@console-pipe@",
            "--device virtio-vsock,port=1025,socketURL=/h/run/gw.sock,connect",
            "--device virtio-vsock,port=1024,socketURL=/h/run/gw.sock_1024,listen",
            "--device virtio-vsock,port=1026,socketURL=/h/run/gw.sock_1026,listen",
            "--restful-uri unix:///h/run/gw-vfkit.sock",
        ] {
            assert!(got.contains(want), "args lack {want:?}:\n{got}");
        }
        // the REST endpoint is never on TCP
        assert!(!got.contains("tcp://"), "{got}");
    }

    #[test]
    fn direct_boot_replaces_only_the_boot_loader() {
        let d = std::env::temp_dir().join(format!("svm-vfkit-boot-{}", std::process::id()));
        crate::boot::pinned_for_tests(&d);
        let b = crate::boot::resolve(&d, None).unwrap().unwrap();
        let nat = Some(Path::new("/h/net/gw-wan.sock"));
        let got = args(&spec(), nat, false, Some(&b)).unwrap();
        let mut want = args(&spec(), nat, false, None).unwrap();
        want[5] = format!(
            "linux,kernel={},initrd={},cmdline=console=hvc0 {}",
            b.kernel().display(),
            b.initrd().display(),
            b.cmdline()
        );
        assert_eq!(got, want);
        // vfkit splits the option at commas
        assert_eq!(got[5].matches(',').count(), 3, "{}", got[5]);
    }

    #[test]
    fn an_existing_variable_store_is_kept_and_no_nic_unless_asked() {
        let mut s = spec();
        s.nic_mac = None;
        let got = args(&s, None, false, None).unwrap().join(" ");
        assert!(
            got.contains("variable-store=/h/vm/gw/efi-vars --device"),
            "{got}"
        );
        assert!(
            !got.contains(",create") && !got.contains("virtio-net"),
            "{got}"
        );
    }

    #[test]
    fn bad_specs_are_refused() {
        let mut s = spec();
        s.disks[0] = PathBuf::from("/a,b/disk.raw");
        assert!(matches!(
            args(&s, Some(Path::new("/n")), true, None),
            Err(VmmError::Spec(_))
        ));
        for bad in [
            "/r,un/gw-vfkit.sock",
            "/r#un/gw.sock",
            "/r?un/gw.sock",
            "/r%2fun/gw.sock",
        ] {
            let mut s = spec();
            s.api = PathBuf::from(bad);
            assert!(
                matches!(
                    args(&s, Some(Path::new("/n")), true, None),
                    Err(VmmError::Spec(_))
                ),
                "{bad}"
            );
        }
        let mut s = spec();
        s.nic_mac = Some("02:5e:c0:00:00".into());
        assert!(matches!(
            args(&s, Some(Path::new("/n")), true, None),
            Err(VmmError::Spec(_))
        ));
        // a NIC without the NAT's socket
        assert!(matches!(
            args(&spec(), None, true, None),
            Err(VmmError::Spec(_))
        ));
        let mut s = spec();
        s.disks.clear();
        assert!(matches!(
            args(&s, Some(Path::new("/n")), true, None),
            Err(VmmError::Spec(_))
        ));
        let mut s = spec();
        s.mem = "lots".into();
        assert!(matches!(
            args(&s, Some(Path::new("/n")), true, None),
            Err(VmmError::Spec(_))
        ));
        let mut s = spec();
        s.vsock_listen
            .push((1025, PathBuf::from("/h/run/gw.sock_1025")));
        assert!(matches!(
            args(&s, Some(Path::new("/n")), true, None),
            Err(VmmError::Spec(_))
        ));
    }

    /// The zone VM, whose state may be saved: its machine identifier on every start, no entropy
    /// device (vz would not save it), and a restore only with the identifier.
    #[test]
    fn a_vm_that_may_be_saved_keeps_its_machine_identifier() {
        let plain = args(&spec(), Some(Path::new("/n")), false, None)
            .unwrap()
            .join(" ");
        assert!(plain.contains("virtio-rng"), "{plain}");
        assert!(
            !plain.contains("--machine-id") && !plain.contains("--restore-from"),
            "{plain}"
        );
        let mut s = spec();
        s.machine_id = Some(PathBuf::from("/h/vm/zone/saved/machine-id"));
        let boot = args(&s, Some(Path::new("/n")), false, None).unwrap();
        let j = boot.join(" ");
        assert!(
            j.ends_with("--machine-id /h/vm/zone/saved/machine-id"),
            "{j}"
        );
        assert!(
            !j.contains("virtio-rng") && !j.contains("--restore-from"),
            "{j}"
        );
        s.restore = Some(PathBuf::from("/h/vm/zone/saved/restoring.vzvmsave"));
        let restore = args(&s, Some(Path::new("/n")), false, None).unwrap();
        // the same VM as at the save, only told where its state is
        assert_eq!(&restore[..boot.len()], &boot[..]);
        assert_eq!(
            &restore[boot.len()..],
            ["--restore-from", "/h/vm/zone/saved/restoring.vzvmsave"]
        );
        s.machine_id = None;
        assert!(matches!(
            args(&s, Some(Path::new("/n")), false, None),
            Err(VmmError::Spec(_))
        ));
        let mut s = spec();
        s.machine_id = Some(PathBuf::from("/h/a,b/machine-id"));
        assert!(matches!(
            args(&s, Some(Path::new("/n")), false, None),
            Err(VmmError::Spec(_))
        ));
    }

    #[test]
    fn memory_sizes() {
        assert_eq!(mem_mib("2G"), Some(2048));
        assert_eq!(mem_mib("512M"), Some(512));
        assert_eq!(mem_mib("1536"), Some(1536));
        assert_eq!(mem_mib("0G"), None);
        assert_eq!(mem_mib("G"), None);
        assert_eq!(mem_mib(""), None);
    }

    fn temp_file(name: &str, content: &[u8]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sekimore-vm-vfkit-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(name);
        std::fs::write(&p, content).unwrap();
        p
    }

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn vfkit_with(exe: &Path, gvproxy: &Path, dev: Option<&str>) -> Vfkit {
        let exec = exec_dir(exe);
        std::fs::create_dir_all(&exec).unwrap();
        Vfkit::new(
            exe.to_path_buf(),
            gvproxy.to_path_buf(),
            PathBuf::from("guard"),
            exec,
            dev.map(String::from),
        )
        .with_vfkit_pin_for_tests(None)
        .with_gvproxy_pin_for_tests(ABC)
    }

    #[test]
    fn without_a_pinned_build_vfkit_needs_an_explicit_sha256() {
        let vf = temp_file("vfkit", b"abc");
        let gv = temp_file("gvproxy-v0.9.1", b"abc");
        // no pinned build and nothing given: refused, and the message says what to do
        let e = vfkit_with(&vf, &gv, None).check().unwrap_err().to_string();
        assert!(
            e.contains("no pinned vfkit build") && e.contains("SEKIMORE_VM_VFKIT_SHA256"),
            "{e}"
        );
        // the right sha256: checked and held, gvproxy with it
        let v = vfkit_with(&vf, &gv, Some(&ABC.to_uppercase()))
            .check()
            .unwrap();
        assert_eq!(v.sha256, ABC);
        // what runs are the checked copies in the private folder, not the files named
        let exec = exec_dir(&vf);
        assert_eq!(v.path, exec.join("vfkit"));
        assert_eq!(v.helper("gvproxy").unwrap().path, exec.join("gvproxy"));
        assert!(
            v.pinned_by.contains("SEKIMORE_VM_VFKIT_SHA256"),
            "{}",
            v.pinned_by
        );
        assert!(v
            .helper("gvproxy")
            .unwrap()
            .pinned_by
            .contains("gvproxy/pin.json"));
        drop(v);
        // a modified vfkit is refused
        let bad = temp_file("vfkit-modified", b"abcd");
        let e = vfkit_with(&bad, &gv, Some(ABC))
            .check()
            .unwrap_err()
            .to_string();
        assert!(e.contains("not the pinned vfkit build"), "{e}");
        // not a sha256 at all
        assert!(vfkit_with(&vf, &gv, Some("abc")).check().is_err());
    }

    /// One per test: tests run at once, and one copy would replace another.
    fn exec_dir(exe: &Path) -> PathBuf {
        let n = exe.file_name().unwrap().to_str().unwrap();
        exe.parent().unwrap().join(format!("exec-{n}"))
    }

    #[test]
    fn a_pinned_build_wins_over_the_given_sha256() {
        let vf = temp_file("vfkit-pinned", b"abc");
        let gv = temp_file("gvproxy-ok", b"abc");
        let v = vfkit_with(&vf, &gv, Some(&"0".repeat(64)))
            .with_vfkit_pin_for_tests(Some(ABC))
            .check()
            .unwrap();
        assert!(v.pinned_by.contains("vfkit/pin.json"), "{}", v.pinned_by);
        assert!(v.pinned_by.contains("is ignored"), "{}", v.pinned_by);
        drop(v);
        // the given sha256 does not let in a vfkit that is not the pinned one
        let other = temp_file("vfkit-not-pinned", b"abd");
        let sha = pin::sha256_hex(&mut &b"abd"[..]).unwrap();
        let e = vfkit_with(&other, &gv, Some(&sha))
            .with_vfkit_pin_for_tests(Some(ABC))
            .check()
            .unwrap_err()
            .to_string();
        assert!(
            e.contains(&format!("sha256 {sha}, want {ABC}")) && e.contains("is ignored"),
            "{e}"
        );
    }

    /// An x86_64 build under Rosetta, say: a pin without its target is not "no pin".
    #[test]
    fn a_pin_for_another_target_does_not_bring_the_given_sha256_back() {
        let vf = temp_file("vfkit-other-target", b"abc");
        let gv = temp_file("gvproxy-other-target", b"abc");
        let mut v = vfkit_with(&vf, &gv, Some(ABC)).with_vfkit_pin_for_tests(Some(ABC));
        v.pin.artifacts[0].target = "other".into();
        let e = v.check().unwrap_err().to_string();
        assert!(e.contains("no pinned vfkit build for"), "{e}");
        assert!(e.contains("SEKIMORE_VM_VFKIT_SHA256 is ignored"), "{e}");
        // it must not advise setting it
        assert!(!e.contains("until one is"), "{e}");
        v.dev_sha256 = None;
        let e = v.check().unwrap_err().to_string();
        assert!(!e.contains("SEKIMORE_VM_VFKIT_SHA256"), "{e}");
    }

    #[test]
    fn a_missing_vfkit_is_refused_and_says_what_belongs_there() {
        let gv = temp_file("gvproxy-missing", b"abc");
        let gone = gv.with_file_name("vfkit-missing");
        let e = vfkit_with(&gone, &gv, None)
            .with_vfkit_pin_for_tests(Some(ABC))
            .check()
            .unwrap_err()
            .to_string();
        assert!(e.contains("no such file") && e.contains(ABC), "{e}");
    }

    /// A packager signed vfkit and gvproxy again and listed their sha256s beside the executable
    /// (the guard is the daemon's own binary): both accepted, the log names the list. One not in
    /// the list is still refused; a list others can write refuses the start.
    #[cfg(unix)]
    #[test]
    fn helpers_signed_again_by_a_packager_are_accepted_from_the_list_beside_the_binary() {
        use std::os::unix::fs::PermissionsExt;
        if crate::packaged::safe(&std::env::temp_dir()).is_err() {
            return;
        }
        let d = std::env::temp_dir()
            .join(format!("sekimore-vm-vfkit-{}", std::process::id()))
            .join("packaged");
        let contents = d.join("App.app/Contents");
        let res = contents.join("Resources/sekimore-vm");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::create_dir_all(&res).unwrap();
        for a in res.ancestors().take(5) {
            std::fs::set_permissions(a, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let guard = contents.join("MacOS/sekimore-vm");
        std::fs::write(&guard, b"").unwrap();
        let vf = res.join("vfkit");
        let gv = res.join("gvproxy");
        std::fs::write(&vf, b"vfkit signed again").unwrap();
        std::fs::write(&gv, b"gvproxy signed again").unwrap();
        let sha = |b: &[u8]| pin::sha256_hex(&mut &b[..]).unwrap();
        let list = res.join("helpers.sha256");
        std::fs::write(
            &list,
            format!(
                "{}  vfkit\n{}  gvproxy\n",
                sha(b"vfkit signed again"),
                sha(b"gvproxy signed again")
            ),
        )
        .unwrap();
        let exec = d.join("exec");
        std::fs::create_dir_all(&exec).unwrap();
        let make = || {
            Vfkit::new(vf.clone(), gv.clone(), guard.clone(), exec.clone(), None)
                .with_vfkit_pin_for_tests(Some(ABC))
                .with_gvproxy_pin_for_tests(ABC)
        };
        let v = make().check().unwrap();
        assert_eq!(v.sha256, sha(b"vfkit signed again"));
        assert!(
            v.pinned_by.contains("helpers.sha256 (signed again"),
            "{}",
            v.pinned_by
        );
        let g = v.helper("gvproxy").unwrap();
        assert!(g.pinned_by.contains("helpers.sha256"), "{}", g.pinned_by);
        drop(v);
        // the pinned bytes still pass, named by the pin
        let pinned = res.join("vfkit-pinned");
        std::fs::write(&pinned, b"abc").unwrap();
        let v = Vfkit::new(
            pinned.clone(),
            gv.clone(),
            guard.clone(),
            exec.clone(),
            None,
        )
        .with_vfkit_pin_for_tests(Some(ABC))
        .with_gvproxy_pin_for_tests(ABC)
        .check()
        .unwrap();
        assert!(v.pinned_by.contains("vfkit/pin.json"), "{}", v.pinned_by);
        drop(v);
        // bytes in neither: refused, the message names both
        std::fs::write(&pinned, b"something else").unwrap();
        let e = Vfkit::new(pinned, gv.clone(), guard.clone(), exec.clone(), None)
            .with_vfkit_pin_for_tests(Some(ABC))
            .with_gvproxy_pin_for_tests(ABC)
            .check()
            .unwrap_err()
            .to_string();
        assert!(
            e.contains(&format!("want {ABC} or {}", sha(b"vfkit signed again"))),
            "{e}"
        );
        // a listed helper in a folder others can write
        let open_dir = d.join("open");
        std::fs::create_dir_all(&open_dir).unwrap();
        std::fs::set_permissions(&open_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let loose = open_dir.join("vfkit");
        std::fs::copy(&vf, &loose).unwrap();
        let e = Vfkit::new(loose, gv.clone(), guard.clone(), exec.clone(), None)
            .with_vfkit_pin_for_tests(Some(ABC))
            .with_gvproxy_pin_for_tests(ABC)
            .check()
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("writable by others") && e.contains("must be where"),
            "{e}"
        );
        // the list itself writable by others: no VM starts, and the reason is said
        std::fs::set_permissions(&list, std::fs::Permissions::from_mode(0o666)).unwrap();
        let e = make().check().unwrap_err().to_string();
        assert!(
            e.contains("writable by others") && e.contains("is not used"),
            "{e}"
        );
    }

    #[test]
    fn a_gvproxy_that_is_not_the_pinned_one_is_refused() {
        let vf = temp_file("vfkit-2", b"abc");
        let gv = temp_file("gvproxy-bad", b"abd");
        let e = vfkit_with(&vf, &gv, Some(ABC))
            .check()
            .unwrap_err()
            .to_string();
        assert!(e.contains("not the pinned gvproxy build"), "{e}");
    }

    /// Without the disks' folder there is no lock to wait for: the start's own message says
    /// what is missing, not the lock file's.
    #[cfg(unix)]
    #[test]
    fn without_a_disk_folder_wait_free_waits_for_nothing_and_start_names_the_disk() {
        use crate::Vmm;
        let vf = Vfkit::new(
            PathBuf::from("/nonexistent/vfkit"),
            PathBuf::from("/nonexistent/gvproxy"),
            PathBuf::from("guard"),
            PathBuf::from("/nonexistent/exe"),
            None,
        );
        let s = spec();
        assert!(vf.wait_free(&s).is_ok());
        let v = crate::Verified::unchecked_for_tests(
            PathBuf::from("/nonexistent/vfkit"),
            std::fs::File::open("/dev/null").unwrap(),
        );
        let e = vf
            .start(&v, &s, None, Path::new("/nonexistent/log"))
            .err()
            .unwrap();
        assert!(e.to_string().contains("no disk at"), "{e}");
    }
}
