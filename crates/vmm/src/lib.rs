//! The VMM behind sekimore-vm. A [`Vmm`] starts one VM process from a [`VmSpec`]; the service
//! owns the processes. The trait is provisional: it settles once both the Windows (OpenVMM) and
//! the macOS (vfkit) adapters exist.
//!
//! - [`openvmm`]: OpenVMM, the Windows adapter. It also builds on other systems (tests).
//! - [`stub`]: refuses to start; macOS until its adapter lands.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub mod openvmm;
pub mod pin;
pub mod stub;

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
    /// UEFI firmware.
    pub firmware: PathBuf,
    /// virtio-blk disks; the first one boots. A `.iso` is attached read-only.
    pub disks: Vec<PathBuf>,
    /// Memory, as the VMM reads it (e.g. `2G`).
    pub mem: String,
    pub cpus: u32,
    /// The vsock base socket: the host reaches guest port P through it, and a guest's connect to
    /// host port P arrives at `<vsock>_<P>`.
    pub vsock: PathBuf,
    /// A user-mode NAT NIC with this MAC; `None`: no NIC.
    pub nic_mac: Option<String>,
    /// The serial console's file.
    pub console: PathBuf,
}

/// The VMM binary checked against its pin, held open until dropped so it cannot be replaced
/// between the check and a start. Hold it while VMs run.
#[derive(Debug)]
pub struct Verified {
    pub path: PathBuf,
    pub sha256: String,
    _file: File,
}

/// One running VM process.
pub trait VmProcess: Send {
    fn pid(&self) -> u32;
    /// `Some(code)` once the process has exited (-1 when it has no code).
    fn try_wait(&mut self) -> io::Result<Option<i32>>;
    /// Asks the VMM itself to quit (not the guest).
    fn quit(&mut self) -> io::Result<()>;
    fn kill(&mut self) -> io::Result<()>;
}

pub trait Vmm: Send + Sync {
    /// Checks the VMM binary against its pin.
    fn verify(&self) -> Result<Verified, VmmError>;
    /// Starts a VM from `spec` with the binary `verified` returned. The VMM's stdout and stderr
    /// go to `log` (`.out` and `.err` are appended to it).
    fn start(
        &self,
        verified: &Verified,
        spec: &VmSpec,
        log: &Path,
    ) -> Result<Box<dyn VmProcess>, VmmError>;
}

/// The VMM of this system: OpenVMM except on macOS.
pub fn host_vmm(exe: PathBuf) -> Box<dyn Vmm> {
    if cfg!(target_os = "macos") {
        Box::new(stub::Stub)
    } else {
        Box::new(openvmm::OpenVmm::new(exe))
    }
}

impl Verified {
    /// A stand-in for a fake [`Vmm`] in tests elsewhere: nothing is checked.
    #[doc(hidden)]
    pub fn unchecked_for_tests(path: PathBuf, file: File) -> Verified {
        Verified {
            path,
            sha256: String::new(),
            _file: file,
        }
    }
}
