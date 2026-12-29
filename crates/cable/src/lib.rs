//! The host cable relay. A wire joins two VMs: each VM's forwarder connects to the host (over
//! vsock, which the VMM turns into a connect to a host AF_UNIX socket), and the relay copies
//! frames between the two connections, 1:1. It never reads into a frame and never adds one: a
//! frame from one end goes to the other end, or nowhere when that end is not connected.
//!
//! - The daemon decides which two sockets form a wire ([`Wire::start`]); nothing a guest sends
//!   changes that.
//! - Frames are 4-byte big-endian length-prefixed Ethernet frames (`sekimore_vm_proto::frame`). A
//!   length outside 14..=65535 is counted and closes that end's connection; the other end stays.
//! - A new connection on an end replaces the old one (a forwarder restart, a reboot).
//! - A length of 0 is a keepalive: consumed, never forwarded, not counted. Each end is sent one
//!   after a second without a write, so its forwarder can tell a dead stream from a quiet wire.
//!   An end that sends nothing is not dropped (as spike/win-cable's Go relay).
//! - Frames waiting for an end are bounded in bytes ([`Config::queue_max`]): when an end stops
//!   reading, frames for it are dropped and counted, and the relay's memory stays bounded.
//!
//! Ported from spike/win-cable's Go relay (`sekivm-cable relay`), whose tests it keeps.

mod ready;
mod relay;
pub mod sock;

pub use relay::{Config, DirStats, EndStats, Log, Relay, Stats, Wire};

use std::path::{Path, PathBuf};

/// The ends of a wire: [`A`] is the gw VM's, [`B`] the zone VM's.
pub const A: usize = 0;
pub const B: usize = 1;

/// Where a guest's vsock connect to host port `port` arrives, for OpenVMM's hybrid vsock with base
/// socket `base`: `<base>_<port>` (e.g. `zone.sock_1024`).
pub fn hybrid_port_path(base: &Path, port: u32) -> PathBuf {
    let mut s = base.as_os_str().to_owned();
    s.push(format!("_{port}"));
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hybrid_name_appends_the_port() {
        assert_eq!(
            hybrid_port_path(Path::new("/h/run/zone.sock"), 1024),
            PathBuf::from("/h/run/zone.sock_1024")
        );
    }
}
