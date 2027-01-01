//! The VMM behind sekimore-vm. A [`Vmm`] starts one VM process from a [`VmSpec`]; the service
//! owns the processes. The trait is provisional: it settles once both the Windows (OpenVMM) and
//! the macOS (vfkit) adapters exist.
//!
//! - [`openvmm`]: OpenVMM, the Windows adapter. It also builds on other systems (tests).
//! - [`vfkit`]: vfkit, the macOS adapter, with [`gvproxy`] for a VM's NIC. Its command line
//!   builds everywhere (tests); it starts VMs on Unix.
//! - [`boot`]: the kernel and initrd of a VM that boots without UEFI, checked at every start.
//! - [`guard`]: the process between the daemon and each VMM process on Unix, which ends the VMM
//!   when the daemon dies (Unix has no kill-on-close job object).
//! - [`console`]: what a VM writes on its serial console, on the disk and bounded.
//! - [`stub`]: refuses to start (tests).

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub mod boot;
pub mod console;
pub mod guard;
pub mod gvproxy;
pub mod openvmm;
pub mod packaged;
pub mod pin;
pub mod stub;
pub mod vfkit;

#[derive(Debug)]
pub enum VmmError {
    /// The VMM binary does not match its pin, or has none for this target.
    Pin(pin::PinError),
    /// A spec the VMM cannot take (a path it would misread, a missing file).
    Spec(String),
    Unsupported(String),
    Io(PathBuf, io::Error),
}

impl fmt::Display for VmmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VmmError::Pin(e) => e.fmt(f),
            VmmError::Spec(s) | VmmError::Unsupported(s) => f.write_str(s),
            VmmError::Io(p, e) => write!(f, "{}: {e}", p.display()),
        }
    }
}

impl std::error::Error for VmmError {}

impl From<pin::PinError> for VmmError {
    fn from(e: pin::PinError) -> Self {
        VmmError::Pin(e)
    }
}

/// What one VM is made of. Paths are absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSpec {
    pub name: String,
    /// OpenVMM: the UEFI firmware. vfkit: the VM's EFI variable store (created when missing).
    pub firmware: PathBuf,
    /// Where the image's kernel and initrd are ([`boot`]). With a `boot.json` there the VMM boots
    /// them directly; without one, UEFI boots the first disk.
    pub boot: PathBuf,
    /// virtio-blk disks; the first one boots. A `.iso` is attached read-only.
    pub disks: Vec<PathBuf>,
    /// Memory, `<n>G` or `<n>M` (e.g. `2G`).
    pub mem: String,
    pub cpus: u32,
    /// The socket through which the host reaches the guest's control port ([`VmSpec::ctl_port`]).
    /// OpenVMM: its hybrid vsock base socket (a `CONNECT <port>` line first), and a guest's
    /// connect to host port P arrives at `<vsock>_<P>`. vfkit: a socket for that one port, which
    /// vfkit binds; the stream is the guest port's from the first byte.
    pub vsock: PathBuf,
    /// The guest's control port.
    pub ctl_port: u32,
    /// The host ports a guest may connect to, and the socket each arrives at (the host listens
    /// there). vfkit: one vsock device entry each, no other port is reachable. OpenVMM: the
    /// sockets must be `<vsock>_<P>`; it reaches any such socket that has a listener.
    pub vsock_listen: Vec<(u32, PathBuf)>,
    /// A user-mode NAT NIC with this MAC; `None`: no NIC.
    pub nic_mac: Option<String>,
    /// A folder open to the user only, for the NIC's NAT (vfkit: gvproxy's socket, config and
    /// token, and vfkit's own end of that socket). Unused by OpenVMM (its NAT is built in).
    pub nat_dir: PathBuf,
    /// The VMM's management socket. vfkit: its REST endpoint, in a folder open to the user only.
    /// Unused by OpenVMM (its REPL is on stdin).
    pub api: PathBuf,
    /// The serial console's first file; what comes later goes to its neighbours ([`console`]).
    pub console: PathBuf,
    /// OpenVMM: the socket at which it gives the serial console, in a folder open to the user
    /// only. Unused by vfkit (its console is a pipe of the guard's).
    pub console_sock: PathBuf,
    /// vfkit: the file that keeps the VM's machine identifier (made at its first start), which a
    /// restore needs. Only a VM whose state may be saved has one ([`VmProcess::save`]); the gw VM
    /// never has. Unused by OpenVMM.
    pub machine_id: Option<PathBuf>,
    /// vfkit: this start restores the VM from this saved state instead of booting it. It needs
    /// [`VmSpec::machine_id`], the same one as at the save.
    pub restore: Option<PathBuf>,
}

/// The VMM binary checked against its pin, so that what starts is what was checked. Windows:
/// the file itself, held open without write or delete sharing until dropped. Unix (vfkit): a
/// copy made while hashing, in a folder open to the user only; `path` names the copy. Hold it
/// while VMs run.
#[derive(Debug)]
pub struct Verified {
    pub path: PathBuf,
    pub sha256: String,
    /// Where the expected sha256 came from (the pin file, or an override), for the log.
    pub pinned_by: String,
    _file: File,
    /// Other pinned binaries the VMM starts with it, by role (vfkit: `gvproxy`), checked and
    /// held alike.
    pub helpers: Vec<(&'static str, Verified)>,
}

impl Verified {
    /// The helper checked for `role`.
    pub fn helper(&self, role: &str) -> Option<&Verified> {
        self.helpers
            .iter()
            .find(|(r, _)| *r == role)
            .map(|(_, v)| v)
    }
}

/// What a failed [`VmProcess::save`] says when the VM did not run on: it stays paused.
pub const STAYS_PAUSED: &str = "the VM stays paused";

/// One running VM process.
pub trait VmProcess: Send {
    fn pid(&self) -> u32;
    /// How it was booted.
    fn boot(&self) -> boot::Boot {
        boot::Boot::Uefi
    }
    /// `Some(code)` once the VM has ended: the VMM and every process it started, so that its
    /// memory and disk are free (-1 when it has no code). macOS's own process for a VM is not
    /// vfkit's child, and not waited for.
    fn try_wait(&mut self) -> io::Result<Option<i32>>;
    /// As [`VmProcess::try_wait`] last saw it: the VMM has ended, a process it started has not.
    fn ending(&self) -> bool {
        false
    }
    /// Asks the VMM itself to quit (not the guest).
    fn quit(&mut self) -> io::Result<()>;
    /// Ends it, and returns when it has ended (as in [`VmProcess::try_wait`]). An error says what
    /// is still there: the VM must not be started again then.
    fn kill(&mut self) -> io::Result<()>;
    /// After its end: what a person should know of how it ended, if anything.
    fn note(&self) -> Option<String> {
        None
    }
    /// Pauses the VM, saves its whole state to `path` and stops it; the VMM then exits by itself.
    /// An error: nothing usable was saved, and the VM runs on unless the error says
    /// [`STAYS_PAUSED`].
    /// Only a VM started with [`VmSpec::machine_id`] can be saved.
    fn save(&mut self, _path: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this VMM cannot save a VM yet",
        ))
    }
}

pub trait Vmm: Send + Sync {
    /// The VMM's name, for messages and log names (`openvmm`, `vfkit`).
    fn name(&self) -> &'static str;
    /// What the status shows about the build it starts (name and pinned version).
    fn describe(&self) -> String;
    /// Whether the control socket needs OpenVMM's hybrid-vsock handshake (`CONNECT <port>`).
    fn hybrid_vsock(&self) -> bool;
    /// Checks the VMM binary against its pin.
    fn verify(&self) -> Result<Verified, VmmError>;
    /// Waits until no VMM process from an earlier run (one a killed daemon left, still ending)
    /// uses the VM's disk or NAT, so the sockets can be cleared and the VM started again.
    fn wait_free(&self, _spec: &VmSpec) -> Result<(), VmmError> {
        Ok(())
    }
    /// The checked boot files for a start of `spec` ([`boot::resolve`]; `None`: UEFI). Before a
    /// running VM is stopped to boot again, so that an error leaves it running.
    fn prepare_boot(&self, spec: &VmSpec) -> Result<Option<boot::Direct>, VmmError> {
        boot::resolve(&spec.boot, None)
    }
    /// Starts a VM from `spec` with the binary `verified` returned and the boot files
    /// [`Vmm::prepare_boot`] did. The VMM's stdout and stderr go to `log` (`.out` and `.err` are
    /// appended to it).
    fn start(
        &self,
        verified: &Verified,
        spec: &VmSpec,
        direct: Option<boot::Direct>,
        log: &Path,
    ) -> Result<Box<dyn VmProcess>, VmmError>;
}

impl Verified {
    /// A stand-in for a fake [`Vmm`] in tests elsewhere: nothing is checked.
    #[doc(hidden)]
    pub fn unchecked_for_tests(path: PathBuf, file: File) -> Verified {
        Verified {
            path,
            sha256: String::new(),
            pinned_by: String::new(),
            _file: file,
            helpers: Vec::new(),
        }
    }
}
