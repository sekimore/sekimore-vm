//! The service's side effects behind one trait, so its logic runs against a fake in tests.
//! [`RealHost`] starts the VMM (OpenVMM, vfkit) and the relays (in-process) and talks to the
//! guests over vsock.

use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sekimore_vm_api::ZoneSizes;
use sekimore_vm_cable::{Config as CableConfig, Stats, Wire};
use sekimore_vm_proto::ctl;
use sekimore_vm_vmm::boot::{self, Boot, Direct};
use sekimore_vm_vmm::{console, Verified, VmProcess, VmSpec, Vmm};

use crate::config::{slot_wires, Paths, SlotWire, WireDef, CTL_PORT, VMS, WIRES};
use crate::sizes;
use crate::sock;

pub type Proc = Box<dyn VmProcess>;

/// A running relay of one wire.
pub trait Relay: Send {
    /// Its listeners still accept.
    fn running(&self) -> bool;
    fn stats(&self) -> Stats;
    /// Closes both ends and removes its sockets.
    fn stop(&mut self);
}

impl Relay for Wire {
    fn running(&self) -> bool {
        self.listening()
    }
    fn stats(&self) -> Stats {
        Wire::stats(self)
    }
    fn stop(&mut self) {
        Wire::stop(self)
    }
}

pub trait Host: Send + Sync {
    /// The pinned VMM commit, for the status.
    fn vmm_commit(&self) -> String;
    /// The VMM's name and pinned version, for the status.
    fn vmm_describe(&self) -> String {
        format!("openvmm {}", self.vmm_commit())
    }
    /// The VMM's name, for messages.
    fn vmm_name(&self) -> &'static str {
        "openvmm"
    }
    fn verify(&self) -> Result<Verified, String>;
    fn spec(&self, vm: &str) -> VmSpec;
    /// The VM's checked boot files, for `start_vm` (see [`Vmm::prepare_boot`]).
    fn prepare_boot(&self, _spec: &VmSpec) -> Result<Option<Direct>, String> {
        Ok(None)
    }
    fn start_vm(
        &self,
        verified: &Verified,
        spec: &VmSpec,
        direct: Option<Direct>,
    ) -> Result<Proc, String>;
    /// Listens on both VMs' sockets of the wire; an error when either cannot be bound.
    fn start_relay(&self, wire: &WireDef) -> Result<Box<dyn Relay>, String>;
    /// Whether named zone VMs can start on this host (their wires are added to a running gw VM).
    fn named_zones(&self) -> bool {
        false
    }
    /// This computer's memory in MiB, which a named zone VM's start is weighed against.
    fn memory(&self) -> Result<u64, String> {
        let p = self.paths().ok_or("no home folder")?;
        crate::sys::computer(&p.disks)
            .map(|c| c.memory)
            .map_err(|e| e.to_string())
    }
    /// How many named zone VMs the gw VM is to take at its next start (vm.zones.max).
    fn zone_slots(&self) -> Result<u32, String> {
        self.paths()
            .map_or(Ok(crate::config::SLOTS_DEFAULT), sizes::slots)
    }
    /// The gw VM's ports of `slots` slots, for its spec: a VMM that declares each port when the VM
    /// starts (vfkit) gets them all then. OpenVMM needs none: a guest reaches any port that has a
    /// listener.
    fn slot_listen(&self, _slots: u32) -> Vec<(u32, std::path::PathBuf)> {
        Vec::new()
    }
    /// The relay of a named zone VM's wire: the gw VM's slot port and the zone VM's `zone` own.
    fn start_slot_relay(&self, w: &SlotWire, zone: &str) -> Result<Box<dyn Relay>, String> {
        Err(format!("wire {} of {zone}: not supported", w.name))
    }
    /// Runs `cmd` in the guest over its control channel: its output and exit code.
    fn exec(&self, vm: &str, cmd: &str, timeout: Duration) -> Result<(String, i32), String>;
    /// [`Host::exec`] for a command whose output may have `max` bytes and not [`EXEC_OUTPUT_MAX`].
    fn exec_long(
        &self,
        vm: &str,
        cmd: &str,
        timeout: Duration,
        _max: usize,
    ) -> Result<(String, i32), String> {
        self.exec(vm, cmd, timeout)
    }
    /// A new connection to the guest's control port.
    fn open(&self, vm: &str) -> Result<sock::Stream, String> {
        Err(format!("{vm}: no connection"))
    }
    /// The same for the zone VM, for a thread of its own.
    fn zone_opener(&self) -> crate::folders::Opener {
        Arc::new(|| Err("zone: no connection".into()))
    }
    /// Removes the sockets and the boot files' copies a previous run left (also after a crash).
    fn clean(&self) -> io::Result<()>;
    /// Removes one VM's own vsock socket, which its VMM left when it exited; the relays'
    /// sockets of that VM stay (they keep listening).
    fn clean_vm(&self, vm: &str) -> io::Result<()>;
    /// Waits until no VMM process from an earlier run uses the VM (see [`Vmm::wait_free`]).
    fn wait_free(&self, _spec: &VmSpec) -> Result<(), String> {
        Ok(())
    }
    /// Where to look when a VM failed.
    fn vm_logs(&self, vm: &str) -> String;
    /// The zone VM's sizes for its next start; `None` leaves it as [`Host::spec`] has it.
    fn sizes(&self) -> Result<Option<ZoneSizes>, String> {
        Ok(None)
    }
    /// Makes the disk of the zone VM, which does not run, as long as it is to be.
    fn fit_disk(&self, _s: &ZoneSizes) -> Result<(), String> {
        Ok(())
    }
    /// Keeps what the zone VM's disk has now.
    fn disk_note(&self) -> Option<String> {
        None
    }

    fn remember(&self, _asked: &ZoneSizes, _is: &ZoneSizes) -> Result<(), String> {
        Ok(())
    }
    /// Whether the host runs out of space for a disk of this size.
    fn space_note(&self, _disk_mib: u64) -> Option<String> {
        None
    }
    /// Where things are kept, for the zone VMs' names ([`crate::vms`]); `None` in tests that have
    /// no folder.
    fn paths(&self) -> Option<&crate::config::Paths> {
        None
    }
}

pub struct RealHost {
    pub paths: Paths,
    pub vmm: Box<dyn Vmm>,
    pub commit: String,
}

impl RealHost {}

impl Host for RealHost {
    fn paths(&self) -> Option<&crate::config::Paths> {
        Some(&self.paths)
    }
    fn vmm_commit(&self) -> String {
        self.commit.clone()
    }

    fn vmm_describe(&self) -> String {
        self.vmm.describe()
    }

    fn vmm_name(&self) -> &'static str {
        self.vmm.name()
    }

    fn verify(&self) -> Result<Verified, String> {
        let v = self.vmm.verify().map_err(|e| e.to_string())?;
        // not eprintln!, which panics when stderr is gone
        let mut e = io::stderr();
        for (role, x) in std::iter::once(("vmm", &v)).chain(v.helpers.iter().map(|(r, x)| (*r, x)))
        {
            let by = if x.pinned_by.is_empty() {
                String::new()
            } else {
                format!(" (want from {})", x.pinned_by)
            };
            let _ = writeln!(
                e,
                "verified {role} {} sha256 {}{by}",
                x.path.display(),
                x.sha256
            );
        }
        Ok(v)
    }

    fn spec(&self, vm: &str) -> VmSpec {
        let def = VMS.iter().find(|d| d.name == vm).copied().unwrap_or(VMS[1]);
        let p = &self.paths;
        VmSpec {
            name: vm.into(),
            // vfkit boots the disk's own EFI loader and keeps a variable store per VM
            firmware: if self.vmm.hybrid_vsock() {
                p.firmware.clone()
            } else {
                p.efi_vars(vm)
            },
            boot: p.boot(vm),
            disks: vec![p.disk(vm)],
            mem: def.mem.into(),
            cpus: def.cpus,
            vsock: p.vsock(vm),
            ctl_port: CTL_PORT,
            vsock_listen: WIRES
                .iter()
                .map(|w| (w.port, p.vsock_port(vm, w.port)))
                .collect(),
            nic_mac: def.nic_mac.map(String::from),
            nat_dir: p.nat_dir(),
            api: p.vmm_api(vm),
            console: p.console(vm),
            console_sock: p.console_sock(vm),
            // only a zone VM is saved, and only vfkit saves yet (Issue #204)
            machine_id: (vm != "gw" && !self.vmm.hybrid_vsock())
                .then(|| crate::saves::machine_id(p, vm)),
            restore: None,
        }
    }

    fn prepare_boot(&self, spec: &VmSpec) -> Result<Option<Direct>, String> {
        self.vmm.prepare_boot(spec).map_err(|e| e.to_string())
    }

    fn start_vm(
        &self,
        verified: &Verified,
        spec: &VmSpec,
        direct: Option<Direct>,
    ) -> Result<Proc, String> {
        let p = self
            .vmm
            .start(verified, spec, direct, &self.paths.vmm_log(&spec.name))
            .map_err(|e| e.to_string())?;
        let how = match p.boot() {
            Boot::Direct { release } => {
                format!("direct, kernel {release} from {}", spec.boot.display())
            }
            Boot::Uefi => "UEFI, from its disk".into(),
        };
        // not eprintln!, which panics when stderr is gone
        let _ = writeln!(io::stderr(), "{}: boot {how}", spec.name);
        Ok(p)
    }

    fn named_zones(&self) -> bool {
        cfg!(target_os = "macos")
    }

    fn slot_listen(&self, slots: u32) -> Vec<(u32, std::path::PathBuf)> {
        if self.vmm.hybrid_vsock() {
            return Vec::new();
        }
        (1..=slots)
            .flat_map(slot_wires)
            .map(|w| (w.gw_port, self.paths.vsock_port("gw", w.gw_port)))
            .collect()
    }

    fn start_slot_relay(&self, w: &SlotWire, zone: &str) -> Result<Box<dyn Relay>, String> {
        let p = &self.paths;
        let label = format!("{zone} {}", w.name);
        let log = Arc::new(move |m: &str| {
            let _ = writeln!(io::stderr(), "relay {label}: {m}");
        });
        let relay = Wire::start(
            [
                p.vsock_port("gw", w.gw_port),
                p.vsock_port(zone, w.zone_port),
            ],
            ["gw", zone],
            CableConfig::default(),
            log,
        )
        .map_err(|e| format!("relay for wire {} of {zone}: {e}", w.name))?;
        Ok(Box::new(relay))
    }

    fn start_relay(&self, w: &WireDef) -> Result<Box<dyn Relay>, String> {
        let p = &self.paths;
        let wire = w.name;
        // the relay's lines go to the daemon's log
        // not eprintln!, which panics when stderr is gone
        let log = Arc::new(move |m: &str| {
            let _ = writeln!(io::stderr(), "relay {wire}: {m}");
        });
        let relay = Wire::start(
            [p.vsock_port("gw", w.port), p.vsock_port("zone", w.port)],
            ["gw", "zone"],
            CableConfig::default(),
            log,
        )
        .map_err(|e| format!("relay for wire {}: {e}", w.name))?;
        Ok(Box::new(relay))
    }

    fn exec(&self, vm: &str, cmd: &str, timeout: Duration) -> Result<(String, i32), String> {
        self.exec_long(vm, cmd, timeout, EXEC_OUTPUT_MAX)
    }

    fn exec_long(
        &self,
        vm: &str,
        cmd: &str,
        timeout: Duration,
        max: usize,
    ) -> Result<(String, i32), String> {
        let hybrid = self.vmm.hybrid_vsock();
        exec_up_to(&self.paths.vsock(vm), hybrid, cmd, timeout, max)
    }

    fn open(&self, vm: &str) -> Result<sock::Stream, String> {
        open(&self.paths.vsock(vm), self.vmm.hybrid_vsock())
    }

    fn zone_opener(&self) -> crate::folders::Opener {
        let (base, hybrid) = (self.paths.vsock("zone"), self.vmm.hybrid_vsock());
        Arc::new(move || open(&base, hybrid))
    }

    fn clean_vm(&self, vm: &str) -> io::Result<()> {
        remove(&self.paths.vsock(vm))
    }

    fn clean(&self) -> io::Result<()> {
        let run = self.paths.run_dir();
        if let Ok(rd) = std::fs::read_dir(&run) {
            for e in rd.flatten() {
                if e.file_name().to_str().is_some_and(Paths::is_run_socket) {
                    remove(&e.path())?;
                }
            }
        }
        // the NAT's sockets: gvproxy's and vfkit's end of it (macOS)
        let nat = self.paths.nat_dir();
        if let Ok(rd) = std::fs::read_dir(&nat) {
            for e in rd.flatten() {
                let ours = e.file_name().to_str().is_some_and(|n| {
                    sekimore_vm_vmm::gvproxy::is_vfkit_end(n)
                        || VMS.iter().any(|vm| {
                            n == sekimore_vm_vmm::gvproxy::files(&nat, vm.name)
                                .socket
                                .file_name()
                                .and_then(|f| f.to_str())
                                .unwrap_or_default()
                        })
                });
                if ours {
                    remove(&e.path())?;
                }
            }
        }
        if let Ok(rd) = std::fs::read_dir(self.paths.exec_dir()) {
            for e in rd.flatten() {
                // a folder is none of ours, whatever its name
                let file = e.file_type().is_ok_and(|t| !t.is_dir());
                if file && e.file_name().to_str().is_some_and(boot::is_copy) {
                    remove(&e.path())?;
                }
            }
        }
        Ok(())
    }

    fn wait_free(&self, spec: &VmSpec) -> Result<(), String> {
        self.vmm.wait_free(spec).map_err(|e| e.to_string())
    }

    fn sizes(&self) -> Result<Option<ZoneSizes>, String> {
        sizes::wanted(&self.paths).map(Some)
    }

    fn fit_disk(&self, s: &ZoneSizes) -> Result<(), String> {
        sizes::fit_disk(&self.paths, s)
    }

    fn disk_note(&self) -> Option<String> {
        sizes::disk_note(&self.paths)
    }

    fn remember(&self, asked: &ZoneSizes, is: &ZoneSizes) -> Result<(), String> {
        sizes::remember(&self.paths, asked, is)
    }

    fn space_note(&self, disk_mib: u64) -> Option<String> {
        sizes::host_note(&self.paths, disk_mib)
    }

    fn vm_logs(&self, vm: &str) -> String {
        // the file with the VM's last lines
        let [first, _, new] = console::files(&self.paths.console(vm));
        format!(
            "{} and {}",
            self.paths.vmm_log(vm).with_extension("err").display(),
            if new.exists() { new } else { first }.display()
        )
    }
}

fn remove(p: &Path) -> io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display()))),
    }
}

/// The most output one control-channel command may return to the daemon, if nothing else is said.
pub const EXEC_OUTPUT_MAX: usize = 1 << 20;

/// A stream whose reads and writes fail once `end` has passed: a guest that trickles output
/// cannot hold the daemon past the command's timeout.
pub(crate) struct Deadline<'a> {
    pub(crate) s: &'a mut sock::Stream,
    pub(crate) end: Instant,
}

impl Deadline<'_> {
    fn left(&self) -> io::Result<Duration> {
        let left = self.end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "no whole answer in time",
            ));
        }
        Ok(left)
    }
}

/// macOS refuses setsockopt (EINVAL) on a Unix socket whose peer has closed. The read or write
/// that follows then returns EOF or an error at once, so the missing timeout does not matter.
pub(crate) fn tolerate_closed(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => Ok(()),
        r => r,
    }
}

impl io::Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.left()?;
        tolerate_closed(self.s.set_read_timeout(Some(left)))?;
        self.s.read(buf)
    }
}

impl io::Write for Deadline<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let left = self.left()?;
        tolerate_closed(self.s.set_write_timeout(Some(left)))?;
        self.s.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.s.flush()
    }
}

/// Collects output up to a bound, then fails.
struct Capped(Vec<u8>, usize);

impl io::Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.0.len() + buf.len() > self.1 {
            return Err(io::Error::other(format!(
                "control channel: output over {} bytes",
                self.1
            )));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs `cmd` in the guest behind the control socket `base`: OpenVMM's vsock socket with its
/// handshake (`hybrid`), or vfkit's socket for the control port. The whole exchange ends within
/// `timeout` plus 5 s, whatever the guest sends.
pub fn exec(
    base: &Path,
    hybrid: bool,
    cmd: &str,
    timeout: Duration,
) -> Result<(String, i32), String> {
    exec_up_to(base, hybrid, cmd, timeout, EXEC_OUTPUT_MAX)
}

fn exec_up_to(
    base: &Path,
    hybrid: bool,
    cmd: &str,
    timeout: Duration,
    max: usize,
) -> Result<(String, i32), String> {
    let mut s = sock::Stream::connect(base).map_err(|e| format!("{}: {e}", base.display()))?;
    let mut d = Deadline {
        s: &mut s,
        end: Instant::now() + timeout + Duration::from_secs(5),
    };
    let mut out = Capped(Vec::new(), max);
    let secs = timeout.as_secs().clamp(1, u32::MAX as u64) as u32;
    let code = if hybrid {
        sekimore_vm_proto::ctl::exec(&mut d, CTL_PORT, cmd, secs, &mut out)
    } else {
        sekimore_vm_proto::ctl::exec_stream(&mut d, cmd, secs, &mut out)
    }
    .map_err(|e| e.to_string())?;
    Ok((String::from_utf8_lossy(&out.0).into_owned(), code))
}

/// Connects to the guest's control port behind `base` (see [`exec`]).
fn open(base: &Path, hybrid: bool) -> Result<sock::Stream, String> {
    let ctx = |e: String| format!("{}: {e}", base.display());
    let mut s = sock::Stream::connect(base).map_err(|e| ctx(e.to_string()))?;
    if hybrid {
        tolerate_closed(s.set_read_timeout(Some(Duration::from_secs(10))))
            .and_then(|_| s.write_all(ctl::connect_line(CTL_PORT).as_bytes()))
            .map_err(|e| ctx(e.to_string()))?;
        ctl::read_handshake(&mut s).map_err(|e| ctx(e.to_string()))?;
    }
    Ok(s)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use sekimore_vm_proto::ctl;
    use std::io::{Read, Write};

    /// The relay runs in the daemon: up binds both VMs' sockets of a wire, `down` removes them.
    #[test]
    fn start_relay_listens_on_both_vms_hybrid_sockets() {
        let d = std::env::temp_dir().join(format!("svm-relay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let paths = Paths::from_lookup(|k| (k == "SEKIMORE_VM_HOME").then(|| d.clone())).unwrap();
        std::fs::create_dir_all(paths.run_dir()).unwrap();
        let host = RealHost {
            paths: paths.clone(),
            vmm: Box::new(sekimore_vm_vmm::stub::Stub),
            commit: String::new(),
        };
        let w = crate::config::WIRES[0];
        let mut r = host.start_relay(&w).unwrap();
        assert!(r.running());
        let _gw = sock::Stream::connect(paths.vsock_port("gw", w.port)).unwrap();
        let _zone = sock::Stream::connect(paths.vsock_port("zone", w.port)).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while !(r.stats().ends[0].connected && r.stats().ends[1].connected) {
            assert!(Instant::now() < end, "{:?}", r.stats());
            std::thread::sleep(Duration::from_millis(10));
        }
        r.stop();
        assert!(!r.running());
        assert!(!paths.vsock_port("gw", w.port).exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A guest's control listener behind OpenVMM's hybrid vsock, on a Unix socket.
    #[test]
    fn exec_talks_to_a_guest_over_the_vsock_socket() {
        let d = std::env::temp_dir().join(format!("sekimore-vm-exec-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let base = d.join("zone.sock");
        let _ = std::fs::remove_file(&base);
        let l = sock::Listener::bind(&base).unwrap();
        let t = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            while c.read(&mut b).unwrap() == 1 && b[0] != b'\n' {
                line.push(b[0]);
            }
            assert_eq!(line, b"CONNECT 1025");
            c.write_all(b"OK 1025\n").unwrap();
            let (_, cmd) = ctl::read_request(&mut c).unwrap();
            c.write_all(&ctl::output_record(&cmd)).unwrap();
            c.write_all(&ctl::exit_record(0)).unwrap();
        });
        let (out, code) = exec(&base, true, "uname -r", Duration::from_secs(2)).unwrap();
        assert_eq!((out.as_str(), code), ("uname -r", 0));
        t.join().unwrap();
        // a guest that answers the handshake, then trickles output for ever: cut at the deadline
        let _ = std::fs::remove_file(&base);
        let l = sock::Listener::bind(&base).unwrap();
        let t = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut b = [0u8; 64];
            let _ = c.read(&mut b);
            c.write_all(b"OK 1025\n").unwrap();
            for _ in 0..100 {
                if c.write_all(&ctl::output_record(b"x")).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let t0 = Instant::now();
        assert!(exec(&base, true, "true", Duration::from_millis(100)).is_err());
        assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed());
        t.join().unwrap();
        // nothing listening: an error, not a hang
        std::fs::remove_file(&base).unwrap();
        assert!(exec(&base, true, "true", Duration::from_secs(1)).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// vfkit's socket for the control port: the guest's stream from the first byte.
    #[test]
    fn exec_without_the_handshake_on_vfkits_socket() {
        let d = std::env::temp_dir().join(format!("svm-exec-vf-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let base = d.join("gw.sock");
        let _ = std::fs::remove_file(&base);
        let l = sock::Listener::bind(&base).unwrap();
        let t = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let (_, cmd) = ctl::read_request(&mut c).unwrap();
            c.write_all(&ctl::output_record(&cmd)).unwrap();
            c.write_all(&ctl::exit_record(7)).unwrap();
        });
        let (out, code) = exec(&base, false, "hostname", Duration::from_secs(2)).unwrap();
        assert_eq!((out.as_str(), code), ("hostname", 7));
        t.join().unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// clean() removes the VMs' sockets, the NAT's and the boot files' copies, nothing else.
    #[test]
    fn clean_removes_only_what_a_run_left() {
        let d = std::env::temp_dir().join(format!("svm-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let paths = Paths::from_lookup(|k| (k == "SEKIMORE_VM_HOME").then(|| d.clone())).unwrap();
        for dir in paths.private_dirs().into_iter().chain([paths.exec_dir()]) {
            std::fs::create_dir_all(dir).unwrap();
        }
        let ours = [
            paths.vsock("gw"),
            paths.vsock_port("zone", 1026),
            paths.vmm_api("zone"),
            paths.nat_dir().join("gw-wan.sock"),
            paths.nat_dir().join("vfkit-1a2b-3c4d.sock"),
            paths.exec_dir().join("gw-0-vmlinuz"),
            paths.exec_dir().join("gw-0-initrd.img"),
        ];
        let theirs = [
            paths.run_dir().join("other.sock"),
            paths.nat_dir().join("gw-gvproxy.json"),
            paths.exec_dir().join("vfkit"),
        ];
        std::fs::create_dir(paths.exec_dir().join("x-vmlinuz")).unwrap();
        for p in ours.iter().chain(theirs.iter()) {
            std::fs::write(p, b"").unwrap();
        }
        let host = RealHost {
            paths: paths.clone(),
            vmm: Box::new(sekimore_vm_vmm::stub::Stub),
            commit: String::new(),
        };
        host.clean().unwrap();
        for p in &ours {
            assert!(!p.exists(), "{} left", p.display());
        }
        for p in &theirs {
            assert!(p.exists(), "{} removed", p.display());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
