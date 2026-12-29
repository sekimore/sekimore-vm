//! The VMM on systems without an adapter yet (macOS until vfkit's lands): refuses to start.

use std::path::Path;

use crate::{Verified, VmProcess, VmSpec, Vmm, VmmError};

pub struct Stub;

fn unsupported() -> VmmError {
    VmmError::Unsupported(format!("no VMM adapter on {} yet", std::env::consts::OS))
}

impl Vmm for Stub {
    fn verify(&self) -> Result<Verified, VmmError> {
        Err(unsupported())
    }

    fn start(&self, _: &Verified, _: &VmSpec, _: &Path) -> Result<Box<dyn VmProcess>, VmmError> {
        Err(unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_refuses() {
        assert!(matches!(Stub.verify(), Err(VmmError::Unsupported(_))));
    }
}
