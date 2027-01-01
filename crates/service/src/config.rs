//! Where the daemon keeps things, and the two VMs and two wires of this slice.
//!
//! ```text
//! <home>                 SEKIMORE_VM_HOME, default %LOCALAPPDATA%\sekimore-vm (Windows),
//!                        $XDG_STATE_HOME/sekimore-vm or ~/.local/state/sekimore-vm (Unix)
//!   api/api.sock         the REST API; api/daemon.lock, one daemon per user
//!   run/                 only the VMs' sockets. Windows: OpenVMM's vsock sockets; a guest can
//!                        connect to any <base>_<port> that has a listener, so nothing else may
//!                        listen here. macOS: <vm>.sock (vfkit's socket for the control port),
//!                        <vm>.sock_<port> (a wire's relay, which vfkit dials) and
//!                        <vm>-vfkit.sock (vfkit's REST endpoint)
//!   net/                 macOS: the gw VM's NAT (gvproxy's socket, config, token and lock)
//!   exe/                 macOS: the copies of vfkit and gvproxy made while checking them; these run.
//!                        And of the kernel and initrd of each VM booted directly
//!                        (<vm>-<n>-vmlinuz, <vm>-<n>-initrd.img), until that VM ends
//!   log/                 the VMM's stdout and stderr, the serial consoles, the daemon's log
//!                        (with the relays' lines; the relays run in the daemon)
//!   state.sqlite3        the runtime's state and the host config ([`crate::vms`],
//!                        [`crate::hostconfig`])
//!   secrets.json         which tokens are kept and whose they are, not the tokens
//!                        ([`crate::secrets`]); macOS and Windows
//!   vm/<vm>/disk.raw     the disks (SEKIMORE_VM_DISKS for another folder); on macOS also
//!                        vm/<vm>/efi-vars, the VM's EFI variable store, and
//!                        vm/<vm>/disk.raw.lock, held by the vfkit using the disk
//!   vm/image/zone/       the zone image (disk.raw, boot/): a named zone VM's disk (vm/z<id>/) is a
//!                        copy of it, made at its first start
//!   vm/<vm>/boot/        the image's kernel, initrd and boot.json (sekimore_vm_vmm::boot): with a
//!                        boot.json the VM boots them directly, without one the disk with UEFI
//!   bin/                 Windows: openvmm.exe and MSVM.fd unless named by SEKIMORE_VM_OPENVMM
//!                        and SEKIMORE_VM_FIRMWARE. macOS: vfkit and gvproxy unless named by
//!                        SEKIMORE_VM_VFKIT and SEKIMORE_VM_GVPROXY
//!   approvals/           what the person approved, with the approval key (sekimore_vm_approve;
//!                        SEKIMORE_VM_APPROVALS for another folder). The daemon does not use it
//! ```
//!
//! The settings file of earlier versions, which the host config takes in once:
//! ~/.config/sekimore-vm/config.toml (SEKIMORE_VM_CONFIG for another file). A home named by
//! SEKIMORE_VM_HOME takes it only when SEKIMORE_VM_CONFIG names it: the person's own file belongs
//! to the default home.
//!
//! The directories `api`, `run`, `net`, `log` and `exe` are open to the user only; on Unix also
//! the home and the disks' folder.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use sekimore_vm_sync::names::fold;
use sekimore_vm_sync::place::{under, within};

/// The guest's control channel (vsock port).
pub const CTL_PORT: u32 = sekimore_vm_proto::ctl::CTL_PORT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmDef {
    pub name: &'static str,
    pub mem: &'static str,
    pub cpus: u32,
    /// The gw VM's WAN: a user-mode NAT NIC. Its MAC is the one the disk was provisioned with.
    pub nic_mac: Option<&'static str>,
}

/// The gw VM and the zone VM. The zone VM has no NIC: its only links are the wires.
pub const VMS: [VmDef; 2] = [
    VmDef {
        name: "gw",
        mem: "2G",
        cpus: 2,
        nic_mac: Some("02:5e:c0:00:00:01"),
    },
    VmDef {
        name: "zone",
        mem: "2G",
        cpus: 2,
        nic_mac: None,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireDef {
    pub name: &'static str,
    /// The vsock port both guests' forwarders connect to (the disks' provisioning sets it).
    pub port: u32,
    /// The zone's container on this wire, and the gateway's tenant for it.
    pub tenant: &'static str,
    /// The wire's TAP in the gw VM and in the zone VM (the provisioning sets them).
    pub gw_mac: &'static str,
    pub zone_mac: &'static str,
    /// Addresses on the wire's /24: the gateway's and the zone side's.
    pub gw_addr: &'static str,
    pub zone_addr: &'static str,
}

/// The prefix length of every wire's subnet.
pub const WIRE_PREFIX: u8 = 24;

/// Wire a (sandbox) and wire b (trusted), each with a relay of its own.
pub const WIRES: [WireDef; 2] = [
    WireDef {
        name: "a",
        port: 1024,
        tenant: "sandbox",
        gw_mac: "02:5e:c0:00:01:01",
        zone_mac: "02:5e:c0:00:01:02",
        gw_addr: "10.100.1.1",
        zone_addr: "10.100.1.2",
    },
    WireDef {
        name: "b",
        port: 1026,
        tenant: "trusted",
        gw_mac: "02:5e:c0:00:02:01",
        zone_mac: "02:5e:c0:00:02:02",
        gw_addr: "10.100.2.1",
        zone_addr: "10.100.2.2",
    },
];

/// The most slots for named zone VMs a gw VM can be started with: each takes two tenants of
/// sekimore-gw's 64, beside the default zone VM's two, and two wire numbers below 255.
pub const SLOTS_MOST: u32 = 31;
/// Slots when the host config does not say (`vm.zones.max`).
pub const SLOTS_DEFAULT: u32 = 4;

/// One wire of a named zone VM in slot `s` (from 1). The gw VM has its end on a vsock port of the
/// slot, declared when the gw VM starts (vfkit takes no port later); the zone VM's forwarder keeps
/// the image's port, on the zone VM's own vsock device. The wire's number `n` gives its MACs and
/// addresses as the default wires have theirs (wire a is 1, b is 2): sekimore-gw takes no MAC or
/// address twice, so each running zone VM has its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotWire {
    /// `a` or `b`, as the image's wire of the same place.
    pub name: &'static str,
    pub n: u8,
    /// The gw VM's end.
    pub gw_port: u32,
    /// The zone VM's end (the image's).
    pub zone_port: u32,
    pub gw_mac: String,
    pub zone_mac: String,
    pub gw_addr: String,
    pub zone_addr: String,
}

/// The two wires of slot `s` (1 to [`SLOTS_MOST`]): numbers `2s+1` and `2s+2`, gw ports `1024+4s`
/// and `1026+4s` (the control port 1025 and the default wires' 1024 and 1026 stay clear).
pub fn slot_wires(s: u32) -> [SlotWire; 2] {
    assert!((1..=SLOTS_MOST).contains(&s), "slot {s}");
    let wire = |i: u32, w: &WireDef| {
        let n = (2 * s + 1 + i) as u8;
        SlotWire {
            name: w.name,
            n,
            gw_port: w.port + 4 * s,
            zone_port: w.port,
            gw_mac: format!("02:5e:c0:00:{n:02x}:01"),
            zone_mac: format!("02:5e:c0:00:{n:02x}:02"),
            gw_addr: format!("10.100.{n}.1"),
            zone_addr: format!("10.100.{n}.2"),
        }
    };
    [wire(0, &WIRES[0]), wire(1, &WIRES[1])]
}

/// Whether `name` is a VM's name in the run directory: `gw`, `zone` or a named zone VM's id.
pub fn is_vm_id(name: &str) -> bool {
    matches!(name, "gw" | "zone")
        || name
            .strip_prefix('z')
            .is_some_and(|d| !d.is_empty() && d.len() <= 9 && d.bytes().all(|b| b.is_ascii_digit()))
}

/// The VMM of this system, as the log names use it.
pub const VMM: &str = if cfg!(target_os = "macos") {
    "vfkit"
} else {
    "openvmm"
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub home: PathBuf,
    pub openvmm: PathBuf,
    pub firmware: PathBuf,
    pub vfkit: PathBuf,
    pub gvproxy: PathBuf,
    pub disks: PathBuf,
    pub approvals: PathBuf,
    /// The settings file of earlier versions ([`crate::hostconfig`] moves it in).
    pub settings: PathBuf,
    /// Whether that file is this home's to move in: named by `SEKIMORE_VM_CONFIG`, or the home is
    /// the default one. Another home leaves the person's own file alone.
    pub take_settings: bool,
    /// The person's own folder.
    pub user: Option<PathBuf>,
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

impl Paths {
    /// The same paths, each absolute: from the folder the program runs in now. For a program
    /// that leaves that folder.
    pub fn absolute(self) -> Paths {
        let a = |p: PathBuf| std::path::absolute(&p).unwrap_or(p);
        Paths {
            home: a(self.home),
            openvmm: a(self.openvmm),
            firmware: a(self.firmware),
            vfkit: a(self.vfkit),
            gvproxy: a(self.gvproxy),
            disks: a(self.disks),
            approvals: a(self.approvals),
            settings: a(self.settings),
            take_settings: self.take_settings,
            user: self.user.map(a),
        }
    }

    /// From the environment (see the module's table). `None` when no home can be found.
    pub fn from_env() -> Option<Paths> {
        Self::from_lookup(|k| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<PathBuf>) -> Option<Paths> {
        let home = get("SEKIMORE_VM_HOME").or_else(|| {
            if cfg!(windows) {
                get("LOCALAPPDATA").map(|d| d.join("sekimore-vm"))
            } else {
                get("XDG_STATE_HOME")
                    .or_else(|| get("HOME").map(|h| h.join(".local").join("state")))
                    .map(|d| d.join("sekimore-vm"))
            }
        })?;
        let bin = home.join("bin");
        let user = get(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
        let take_settings =
            get("SEKIMORE_VM_CONFIG").is_some() || get("SEKIMORE_VM_HOME").is_none();
        let settings = get("SEKIMORE_VM_CONFIG").unwrap_or_else(|| {
            get("XDG_CONFIG_HOME")
                .or_else(|| user.as_ref().map(|h| h.join(".config")))
                .unwrap_or_else(|| home.clone())
                .join("sekimore-vm")
                .join("config.toml")
        });
        Some(Paths {
            openvmm: get("SEKIMORE_VM_OPENVMM").unwrap_or_else(|| bin.join(exe("openvmm"))),
            firmware: get("SEKIMORE_VM_FIRMWARE").unwrap_or_else(|| bin.join("MSVM.fd")),
            vfkit: get("SEKIMORE_VM_VFKIT").unwrap_or_else(|| bin.join("vfkit")),
            gvproxy: get("SEKIMORE_VM_GVPROXY").unwrap_or_else(|| bin.join("gvproxy")),
            disks: get("SEKIMORE_VM_DISKS").unwrap_or_else(|| home.join("vm")),
            approvals: get("SEKIMORE_VM_APPROVALS").unwrap_or_else(|| home.join("approvals")),
            settings,
            take_settings,
            user,
            home,
        })
    }

    /// Why `folder` cannot be shared with a zone, or None. What the zone writes would become what
    /// this program, or another one of the person's, believes or runs. Links are followed, also
    /// where a part of the path is not there yet; letter case does not count, nor does it matter by
    /// which path a folder is named.
    pub fn not_shareable(&self, folder: &Path) -> Option<String> {
        let f = real(folder);
        // where it leads is decided by a folder that somebody makes later
        if f.components().any(|c| c == Component::ParentDir) {
            return Some("\"..\" in it comes after a folder that is not there".into());
        }
        if self.user.as_ref().is_some_and(|u| within(&real(u), &f)) {
            return Some("it is or contains your home folder".into());
        }
        for (what, d) in [
            ("the folder of sekimore-vm", &self.home),
            ("the approvals", &self.approvals),
            ("the VMs' disks", &self.disks),
        ] {
            let d = real(d);
            if within(&d, &f) {
                return Some(format!("it is or contains {what}, {}", d.display()));
            }
            if within(&f, &d) || in_one_of(&f, &d, |_| true) {
                return Some(format!("it is inside {what}, {}", d.display()));
            }
        }
        for (what, p) in [
            ("the settings", &self.settings),
            ("the VMM", &self.openvmm),
            ("the VMM", &self.vfkit),
            ("the VMM", &self.firmware),
            ("the VMM", &self.gvproxy),
        ] {
            let p = real(p);
            if within(&p, &f) {
                return Some(format!("it contains {what}, {}", p.display()));
            }
        }
        if std::env::current_exe().is_ok_and(|p| within(&real(&p), &f)) {
            return Some("it contains the sekimore-vm program".into());
        }
        // keys, and the settings of shells and other programs
        let user = real(self.user.as_ref()?);
        let theirs = |name: &OsStr| {
            let name = fold(&name.to_string_lossy());
            name.starts_with('.') || ["library", "appdata"].contains(&name.as_str())
        };
        let top = under(&f, &user);
        if top.is_some_and(|t| t.first().is_some_and(|t| theirs(t))) || in_one_of(&f, &user, theirs)
        {
            return Some("programs keep keys and settings there".into());
        }
        None
    }

    /// The sync's own files for one folder.
    pub fn sync_dir(&self, project: &str, folder: &str) -> PathBuf {
        self.home.join("sync").join(project).join(folder)
    }

    pub fn api_dir(&self) -> PathBuf {
        self.home.join("api")
    }
    pub fn api_socket(&self) -> PathBuf {
        self.api_dir().join("api.sock")
    }
    pub fn lock_file(&self) -> PathBuf {
        self.api_dir().join("daemon.lock")
    }
    pub fn run_dir(&self) -> PathBuf {
        self.home.join("run")
    }
    pub fn log_dir(&self) -> PathBuf {
        self.home.join("log")
    }
    /// The gw VM's NAT (macOS).
    pub fn nat_dir(&self) -> PathBuf {
        self.home.join("net")
    }
    /// The checked copies of vfkit and gvproxy, which are what runs (macOS).
    pub fn exec_dir(&self) -> PathBuf {
        self.home.join("exe")
    }
    /// The folders open to the user only. On Unix also the home and the disks' folder, so no
    /// other user reads a disk or a VM's EFI variables (on Windows those keep the folder's ACL).
    pub fn private_dirs(&self) -> Vec<PathBuf> {
        let mut v = Vec::new();
        if cfg!(unix) {
            v.extend([self.home.clone(), self.disks.clone()]);
        }
        v.extend([
            self.api_dir(),
            self.run_dir(),
            self.nat_dir(),
            self.log_dir(),
        ]);
        if VMM == "vfkit" {
            v.push(self.exec_dir());
        }
        v
    }
    /// The socket through which the host reaches a VM's control port: OpenVMM's vsock base socket
    /// or vfkit's socket for that port (the VMM binds it).
    pub fn vsock(&self, vm: &str) -> PathBuf {
        self.run_dir().join(format!("{vm}.sock"))
    }
    /// vfkit's REST endpoint of a VM (macOS).
    pub fn vmm_api(&self, vm: &str) -> PathBuf {
        self.run_dir().join(format!("{vm}-vfkit.sock"))
    }
    /// A VM's EFI variable store (macOS; created at its first boot).
    pub fn efi_vars(&self, vm: &str) -> PathBuf {
        self.disks.join(vm).join("efi-vars")
    }
    /// Where a guest's connect to host port `port` arrives (a relay binds it).
    pub fn vsock_port(&self, vm: &str, port: u32) -> PathBuf {
        sekimore_vm_cable::hybrid_port_path(&self.vsock(vm), port)
    }
    /// The zone image a named zone VM's disk is copied from at its first start (`disk.raw`, and
    /// `boot/` as a VM's): the build, or the acceptance kit, puts it there.
    pub fn zone_image(&self) -> PathBuf {
        self.disks.join("image").join("zone")
    }
    pub fn disk(&self, vm: &str) -> PathBuf {
        self.disks.join(vm).join("disk.raw")
    }
    /// The kernel and initrd a VM boots directly, when its image has them.
    pub fn boot(&self, vm: &str) -> PathBuf {
        self.disks.join(vm).join("boot")
    }
    pub fn console(&self, vm: &str) -> PathBuf {
        self.log_dir().join(format!("{vm}-com1.log"))
    }
    /// Where OpenVMM gives a VM's serial console to the daemon.
    pub fn console_sock(&self, vm: &str) -> PathBuf {
        self.run_dir().join(format!("{vm}-com1.sock"))
    }
    /// The VMM's stdout and stderr: this with `.out` and `.err`.
    pub fn vmm_log(&self, vm: &str) -> PathBuf {
        self.log_dir().join(format!("{vm}-{VMM}.log"))
    }

    /// Every socket path the daemon and the VMM use, to check their length up front.
    pub fn socket_paths(&self) -> Vec<PathBuf> {
        let mut v = vec![self.api_socket()];
        for vm in VMS {
            v.push(self.vsock(vm.name));
            if VMM == "openvmm" {
                v.push(self.console_sock(vm.name));
            }
            for w in WIRES {
                v.push(self.vsock_port(vm.name, w.port));
            }
            if cfg!(target_os = "macos") {
                v.push(self.vmm_api(vm.name));
                if vm.nic_mac.is_some() {
                    let nat = self.nat_dir();
                    v.push(sekimore_vm_vmm::gvproxy::files(&nat, vm.name).socket);
                    v.push(nat.join(sekimore_vm_vmm::gvproxy::VFKIT_END_MAX));
                }
            }
        }
        v
    }

    /// Whether `name` (a file in the run directory) is one of ours: a VM's base socket, a port
    /// socket of it, its console's, or its vfkit's REST socket.
    pub fn is_run_socket(name: &str) -> bool {
        let vm = name.split(['.', '-']).next().unwrap_or_default();
        is_vm_id(vm) && {
            let base = format!("{vm}.sock");
            name == base
                || name == format!("{vm}-vfkit.sock")
                || name == format!("{vm}-com1.sock")
                || name
                    .strip_prefix(&base)
                    .and_then(|r| r.strip_prefix('_'))
                    .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        }
    }
}

/// The path with its links followed; what is not there yet stays as it is written.
/// Whether `p` is `folder` or in it, links followed and letter case not counted, as
/// [`Paths::not_shareable`] judges.
pub fn inside(p: &Path, folder: &Path) -> bool {
    within(&real(p), &real(folder))
}

fn real(p: &Path) -> PathBuf {
    let p = std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
    let mut rest = Vec::new();
    let mut at = p.as_path();
    loop {
        if let Ok(r) = at.canonicalize() {
            return rest.iter().rev().fold(r, |r, c| r.join(c));
        }
        let (Some(up), Some(name)) = (at.parent(), at.file_name()) else {
            return p;
        };
        rest.push(name);
        at = up;
    }
}

/// Whether `p` is in one of these folders of `dir`: by a path that does not lead through `dir`, as
/// where only that folder is mounted or shared.
fn in_one_of(p: &Path, dir: &Path, these: impl Fn(&OsStr) -> bool) -> bool {
    let all = std::fs::read_dir(dir).into_iter().flatten().flatten();
    all.filter(|e| these(&e.file_name()) && e.file_type().is_ok_and(|t| t.is_dir()))
        .any(|e| within(p, &e.path()))
}

/// `p` relative to `home` for display, when it is inside it.
pub fn short(home: &Path, p: &Path) -> String {
    p.strip_prefix(home)
        .map(|r| r.display().to_string())
        .unwrap_or_else(|_| p.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn paths(env: &[(&str, &str)]) -> Option<Paths> {
        let m: HashMap<String, PathBuf> = env
            .iter()
            .map(|(k, v)| (k.to_string(), PathBuf::from(v)))
            .collect();
        Paths::from_lookup(|k| m.get(k).cloned())
    }

    #[test]
    fn defaults_live_under_home() {
        let p = paths(&[("SEKIMORE_VM_HOME", "/h")]).unwrap();
        assert_eq!(p.disk("gw"), PathBuf::from("/h/vm/gw/disk.raw"));
        assert_eq!(p.boot("gw"), PathBuf::from("/h/vm/gw/boot"));
        assert_eq!(p.api_socket(), PathBuf::from("/h/api/api.sock"));
        assert_eq!(
            p.vsock_port("zone", 1026),
            PathBuf::from("/h/run/zone.sock_1026")
        );
        assert!(p.openvmm.starts_with("/h/bin"));
        assert_eq!(p.approvals, PathBuf::from("/h/approvals"));
        assert_eq!(p.vfkit, PathBuf::from("/h/bin/vfkit"));
        assert_eq!(p.nat_dir(), PathBuf::from("/h/net"));
    }

    #[test]
    fn on_unix_the_home_and_the_disks_are_private_too() {
        let p = paths(&[("SEKIMORE_VM_HOME", "/h"), ("SEKIMORE_VM_DISKS", "/d")]).unwrap();
        let v = p.private_dirs();
        for d in ["/h/api", "/h/run", "/h/net", "/h/log"] {
            assert!(v.contains(&PathBuf::from(d)), "{d}");
        }
        assert_eq!(
            v.contains(&PathBuf::from("/h")) && v.contains(&PathBuf::from("/d")),
            cfg!(unix)
        );
        assert_eq!(v.contains(&PathBuf::from("/h/exe")), VMM == "vfkit");
    }

    #[test]
    fn the_environment_names_each_file() {
        let p = paths(&[
            ("SEKIMORE_VM_HOME", "/h"),
            ("SEKIMORE_VM_OPENVMM", "/o/openvmm.exe"),
            ("SEKIMORE_VM_FIRMWARE", "/f/MSVM.fd"),
            ("SEKIMORE_VM_DISKS", "/d"),
            ("SEKIMORE_VM_VFKIT", "/v/vfkit"),
            ("SEKIMORE_VM_GVPROXY", "/g/gvproxy"),
        ])
        .unwrap();
        assert_eq!(p.openvmm, PathBuf::from("/o/openvmm.exe"));
        assert_eq!(p.vfkit, PathBuf::from("/v/vfkit"));
        assert_eq!(p.gvproxy, PathBuf::from("/g/gvproxy"));
        assert_eq!(p.efi_vars("gw"), PathBuf::from("/d/gw/efi-vars"));
        assert_eq!(p.firmware, PathBuf::from("/f/MSVM.fd"));
        assert_eq!(p.disk("zone"), PathBuf::from("/d/zone/disk.raw"));
    }

    #[test]
    fn the_settings_are_in_the_users_config_folder() {
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let p = paths(&[("SEKIMORE_VM_HOME", "/h"), (home, "/u")]).unwrap();
        assert_eq!(
            p.settings,
            PathBuf::from("/u/.config/sekimore-vm/config.toml")
        );
        // another home leaves the person's own file alone
        assert!(!p.take_settings);
        // the default home is %LOCALAPPDATA% on Windows, ~/.local/state elsewhere
        let p = paths(&[(home, "/u"), ("LOCALAPPDATA", "/l")]).unwrap();
        assert!(p.take_settings);
        let p = paths(&[
            ("SEKIMORE_VM_HOME", "/h"),
            ("SEKIMORE_VM_CONFIG", "/c.toml"),
        ])
        .unwrap();
        assert_eq!(p.settings, PathBuf::from("/c.toml"));
        assert!(p.take_settings);
    }

    /// A person's home with everything where it is by default.
    fn person() -> (sekimore_vm_sync::testdir::TestDir, Paths) {
        let d = sekimore_vm_sync::testdir::TestDir::new();
        let home = d.join("Home");
        std::fs::create_dir_all(home.join("work/shop")).unwrap();
        let state = home.join("state/sekimore-vm");
        let (h, s) = (home.to_str().unwrap(), state.to_str().unwrap());
        let user = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let p = paths(&[(user, h), ("SEKIMORE_VM_HOME", s)]).unwrap();
        (d, p)
    }

    #[test]
    fn folders_that_programs_believe_are_not_shared() {
        let (d, p) = person();
        let home = d.join("Home");
        // Windows takes ".." out by the text, before it looks for anything
        let dots = (!cfg!(windows)).then_some("is not there");
        for (f, why) in [
            ("", "home folder"),
            ("..", "home folder"),
            ("work/..", "home folder"),
            ("nothing/../.ssh", dots.unwrap_or("keys")),
            (
                "nothing/../state/sekimore-vm/approvals",
                dots.unwrap_or("sekimore-vm"),
            ),
            ("state", "sekimore-vm"),
            ("state/sekimore-vm", "sekimore-vm"),
            ("state/sekimore-vm/approvals", "sekimore-vm"),
            ("state/SEKIMORE-vm/new", "sekimore-vm"),
            (".ssh", "keys"),
            (".SSH/x", "keys"),
            (".config/sekimore-vm", "settings"),
            (".config/other", "keys"),
            ("Library/LaunchAgents", "keys"),
            ("AppData/Roaming/x", "keys"),
        ] {
            let r = p.not_shareable(&home.join(f));
            assert!(r.as_ref().is_some_and(|r| r.contains(why)), "{f}: {r:?}");
        }
        for f in [
            "work",
            "work/shop",
            "work/new/deep",
            "work/.hidden",
            "state2",
        ] {
            assert_eq!(p.not_shareable(&home.join(f)), None, "{f}");
        }
        assert_eq!(p.not_shareable(&d.join("elsewhere")), None);
    }

    #[test]
    fn what_is_moved_elsewhere_is_not_shared_either() {
        let (d, mut p) = person();
        let shop = d.join("Home/work/shop");
        for f in ["approvals", "disks", "settings", "openvmm"] {
            let was = p.clone();
            let there = shop.join("inner");
            match f {
                "approvals" => p.approvals = there,
                "disks" => p.disks = there,
                "settings" => p.settings = there.join("config.toml"),
                _ => p.openvmm = there.join("openvmm"),
            }
            assert!(p.not_shareable(&shop).is_some(), "{f}");
            p = was;
        }
        // settings next to the folder do no harm
        p.settings = d.join("Home/work/config.toml");
        assert_eq!(p.not_shareable(&shop), None);
    }

    /// The person names the folder by another path than the settings and the program do.
    #[test]
    fn by_another_path_it_is_the_same_folder() {
        let (d, p) = person();
        let top = d.canonicalize().unwrap();
        let Some(second) = sekimore_vm_sync::testdir::second_path(&top) else {
            return;
        };
        std::fs::create_dir_all(&p.approvals).unwrap();
        for (f, why) in [
            ("", "home folder"),
            ("Home", "home folder"),
            ("Home/state", "sekimore-vm"),
            ("Home/state/sekimore-vm/approvals", "sekimore-vm"),
            ("Home/state/sekimore-vm/new", "sekimore-vm"),
            ("Home/.ssh", "keys"),
        ] {
            let r = p.not_shareable(&second.join(f));
            assert!(r.as_ref().is_some_and(|r| r.contains(why)), "{f}: {r:?}");
        }
        for up in second.ancestors().filter(|p| p.is_dir()) {
            assert!(p.not_shareable(up).is_some(), "{}", up.display());
        }
        assert_eq!(p.not_shareable(&second.join("Home/work/shop")), None);
    }

    /// Only one folder of the home, or of sekimore-vm's, has a second path.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mount_of_an_inner_folder_is_that_folder() {
        let Ok(both) = std::env::var("SVM_TEST_SECOND_PATH") else {
            return;
        };
        let (a, b) = both.split_once(':').unwrap();
        let up = Path::new(a).parent().unwrap().to_str().unwrap();
        let no = "/nowhere/at-all";
        for (home, state, why) in [(up, no, "keys"), (no, up, "sekimore-vm")] {
            let p = paths(&[("HOME", home), ("SEKIMORE_VM_HOME", state)]).unwrap();
            for f in ["", "new"] {
                let r = p.not_shareable(&Path::new(b).join(f));
                assert!(r.as_ref().is_some_and(|r| r.contains(why)), "{why}: {r:?}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_such_a_folder_is_one() {
        use std::os::unix::fs::symlink;
        let (d, p) = person();
        let home = d.join("Home");
        std::fs::create_dir_all(&p.approvals).unwrap();
        symlink(&p.approvals, home.join("work/a")).unwrap();
        symlink(&home, home.join("work/h")).unwrap();
        for f in ["work/a", "work/a/not-yet", "work/h", "work/h/.ssh"] {
            assert!(p.not_shareable(&home.join(f)).is_some(), "{f}");
        }
    }

    #[test]
    fn no_home_no_paths() {
        assert!(paths(&[]).is_none());
    }

    #[test]
    fn the_api_socket_is_not_in_the_run_dir() {
        let p = paths(&[("SEKIMORE_VM_HOME", "/h")]).unwrap();
        assert_ne!(p.api_socket().parent(), Some(p.run_dir().as_path()));
    }

    #[test]
    fn only_vm_sockets_count_as_run_sockets() {
        for ok in [
            "gw.sock",
            "zone.sock",
            "gw.sock_1024",
            "zone.sock_1026",
            "gw-vfkit.sock",
            "gw-com1.sock",
        ] {
            assert!(Paths::is_run_socket(ok), "{ok}");
        }
        for no in [
            "api.sock",
            "gw.sock_",
            "gw.sock_x",
            "other.sock",
            "gw.sock.bak",
            "disk.raw",
            "gw-vfkit.sock.bak",
            "other-vfkit.sock",
            "other-com1.sock",
        ] {
            assert!(!Paths::is_run_socket(no), "{no}");
        }
    }
}
