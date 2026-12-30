//! A VMM that refuses to start, for tests of what surrounds one.

use std::path::Path;

use crate::{Verified, VmProcess, VmSpec, Vmm, VmmError};

pub struct Stub;

fn unsupported() -> VmmError {
    VmmError::Unsupported(format!("no VMM adapter on {} yet", std::env::consts::OS))
}

impl Vmm for Stub {
    fn name(&self) -> &'static str {
        "stub"
    }

    fn describe(&self) -> String {
        "stub".into()
    }

    fn hybrid_vsock(&self) -> bool {
        true
    }

    fn verify(&self) -> Result<Verified, VmmError> {
        Err(unsupported())
    }

    fn start(
        &self,
        _: &Verified,
        _: &VmSpec,
        _: Option<crate::boot::Direct>,
        _: &Path,
    ) -> Result<Box<dyn VmProcess>, VmmError> {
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
