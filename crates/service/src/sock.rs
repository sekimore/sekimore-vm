//! AF_UNIX stream sockets under one name on every system: std's on Unix, `uds_windows` on Windows
//! (Windows has had AF_UNIX since 10 1803; std does not expose it there).
//!
//! Why AF_UNIX and not a named pipe or TCP on Windows: OpenVMM's vsock already reaches the host
//! over AF_UNIX, so the API socket uses the same kind, with the same code and tests as on Unix.
//! A localhost TCP port is reachable by every user of the machine.

use std::io;
use std::path::Path;

#[cfg(unix)]
pub use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};

#[cfg(windows)]
pub use uds_windows::{UnixListener as Listener, UnixStream as Stream};

/// The longest AF_UNIX path: `sun_path` is 108 bytes (104 on macOS), less the closing NUL.
/// Counted in UTF-8 bytes.
pub const PATH_MAX: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

/// Refuses a path that does not fit a socket address (a long profile name would hit it).
pub fn check_path(path: &Path) -> io::Result<()> {
    let n = path
        .to_str()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not valid Unicode", path.display()),
            )
        })?
        .len();
    if n > PATH_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "the socket path {} is longer than {PATH_MAX} bytes (set SEKIMORE_VM_HOME to a shorter folder)",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_paths_over_the_limit_are_refused() {
        assert!(check_path(Path::new(&"a".repeat(PATH_MAX))).is_ok());
        assert!(check_path(Path::new(&"a".repeat(PATH_MAX + 1))).is_err());
        // bytes, not characters: a non-ASCII user name takes up to 3 bytes per character
        let n = PATH_MAX / 3;
        assert!(check_path(Path::new(&"\u{5929}".repeat(n + 1))).is_err());
        assert!(check_path(Path::new(&"\u{5929}".repeat(n))).is_ok());
    }
}
