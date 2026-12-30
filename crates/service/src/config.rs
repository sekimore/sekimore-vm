//! Where the daemon keeps things, and the two VMs and two wires of this slice.
//!
//! ```text
//! <home>                 SEKIMORE_VM_HOME, default %LOCALAPPDATA%\sekimore-vm (Windows),
//!                        $XDG_STATE_HOME/sekimore-vm or ~/.local/state/sekimore-vm (Unix)
//!   api\api.sock         the REST API; api\daemon.lock, one daemon per user
//!   run\                 only the VMs' vsock sockets: a guest can connect to any <base>_<port>
//!                        that has a listener, so nothing else may listen here
//!   log\                 openvmm's stdout and stderr, the serial consoles, the daemon's log
//!                        (with the relays' lines; the relays run in the daemon)
//!   vm\<vm>\disk.raw     the disks (SEKIMORE_VM_DISKS for another folder)
//!   bin\                 openvmm.exe and MSVM.fd unless named by SEKIMORE_VM_OPENVMM and
//!                        SEKIMORE_VM_FIRMWARE
//! ```
//!
//! The directories `api`, `run` and `log` are open to the user only.

use std::path::{Path, PathBuf};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub home: PathBuf,
    pub openvmm: PathBuf,
    pub firmware: PathBuf,
    pub disks: PathBuf,
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

impl Paths {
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
        Some(Paths {
            openvmm: get("SEKIMORE_VM_OPENVMM").unwrap_or_else(|| bin.join(exe("openvmm"))),
            firmware: get("SEKIMORE_VM_FIRMWARE").unwrap_or_else(|| bin.join("MSVM.fd")),
            disks: get("SEKIMORE_VM_DISKS").unwrap_or_else(|| home.join("vm")),
            home,
        })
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
    /// OpenVMM's vsock base socket of a VM (OpenVMM binds it).
    pub fn vsock(&self, vm: &str) -> PathBuf {
        self.run_dir().join(format!("{vm}.sock"))
    }
    /// Where a guest's connect to host port `port` arrives (a relay binds it).
    pub fn vsock_port(&self, vm: &str, port: u32) -> PathBuf {
        sekimore_vm_cable::hybrid_port_path(&self.vsock(vm), port)
    }
    pub fn disk(&self, vm: &str) -> PathBuf {
        self.disks.join(vm).join("disk.raw")
    }
    pub fn console(&self, vm: &str) -> PathBuf {
        self.log_dir().join(format!("{vm}-com1.log"))
    }
    /// openvmm's stdout and stderr: this with `.out` and `.err`.
    pub fn vmm_log(&self, vm: &str) -> PathBuf {
        self.log_dir().join(format!("{vm}-openvmm.log"))
    }

    /// Every socket path the daemon and OpenVMM use, to check their length up front.
    pub fn socket_paths(&self) -> Vec<PathBuf> {
        let mut v = vec![self.api_socket()];
        for vm in VMS {
            v.push(self.vsock(vm.name));
            for w in WIRES {
                v.push(self.vsock_port(vm.name, w.port));
            }
        }
        v
    }

    /// Whether `name` (a file in the run directory) is one of ours: a VM's base socket or a
    /// port socket of it.
    pub fn is_run_socket(name: &str) -> bool {
        VMS.iter().any(|vm| {
            let base = format!("{}.sock", vm.name);
            name == base
                || name
                    .strip_prefix(&base)
                    .and_then(|r| r.strip_prefix('_'))
                    .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        })
    }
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
        assert_eq!(p.api_socket(), PathBuf::from("/h/api/api.sock"));
        assert_eq!(
            p.vsock_port("zone", 1026),
            PathBuf::from("/h/run/zone.sock_1026")
        );
        assert!(p.openvmm.starts_with("/h/bin"));
    }

    #[test]
    fn the_environment_names_each_file() {
        let p = paths(&[
            ("SEKIMORE_VM_HOME", "/h"),
            ("SEKIMORE_VM_OPENVMM", "/o/openvmm.exe"),
            ("SEKIMORE_VM_FIRMWARE", "/f/MSVM.fd"),
            ("SEKIMORE_VM_DISKS", "/d"),
        ])
        .unwrap();
        assert_eq!(p.openvmm, PathBuf::from("/o/openvmm.exe"));
        assert_eq!(p.firmware, PathBuf::from("/f/MSVM.fd"));
        assert_eq!(p.disk("zone"), PathBuf::from("/d/zone/disk.raw"));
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
        for ok in ["gw.sock", "zone.sock", "gw.sock_1024", "zone.sock_1026"] {
            assert!(Paths::is_run_socket(ok), "{ok}");
        }
        for no in [
            "api.sock",
            "gw.sock_",
            "gw.sock_x",
            "other.sock",
            "gw.sock.bak",
            "disk.raw",
        ] {
            assert!(!Paths::is_run_socket(no), "{no}");
        }
    }
}
