//! AF_UNIX stream sockets under one name on every system: std's on Unix, `uds_windows` on Windows
//! (Windows has had AF_UNIX since 10 1803; std does not expose it there). OpenVMM's hybrid vsock
//! and vfkit both reach the host over AF_UNIX.

#[cfg(unix)]
pub use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};

#[cfg(windows)]
pub use uds_windows::{UnixListener as Listener, UnixStream as Stream};
