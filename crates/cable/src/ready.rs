//! How a connection's reader and writer wait without blocking forever, so that each notices
//! within one tick that its connection was replaced or the relay stopped.
//!
//! - Unix: blocking sockets with a read timeout. `shutdown` wakes a blocked read or write, and a
//!   read that times out loses nothing, so there is nothing else to wait for.
//! - Windows: non-blocking sockets and `WSAPoll` with a timeout before the next recv or send.
//!   Not SO_RCVTIMEO / SO_SNDTIMEO: Winsock leaves a socket's state undefined after a timed-out
//!   recv or send, and `shutdown` does not wake a blocked send, so a writer whose peer never
//!   reads would stay blocked for ever.

use std::io;
use std::time::Duration;

use crate::sock::Stream;

/// Sets `s` up for [`wait`]. Call it on every handle of the socket (the clones too).
#[cfg(unix)]
pub fn prepare(s: &Stream, tick: Duration) -> io::Result<()> {
    s.set_nonblocking(false)?;
    // macOS refuses setsockopt on a socket whose peer has already closed: the read that follows
    // sees the end of the stream at once, so the missing timeout does not matter
    let _ = s.set_read_timeout(Some(tick));
    Ok(())
}

#[cfg(windows)]
pub fn prepare(s: &Stream, _tick: Duration) -> io::Result<()> {
    s.set_nonblocking(true)
}

/// After a recv or send returned `WouldBlock`: waits up to `tick` until `s` can be read (or
/// written, `write`), or has failed. The caller then checks whether its connection is closed.
#[cfg(unix)]
pub fn wait(_s: &Stream, _write: bool, _tick: Duration) -> io::Result<()> {
    // the read itself waited for its timeout; writes block (shutdown wakes them)
    Ok(())
}

#[cfg(windows)]
pub fn wait(s: &Stream, write: bool, tick: Duration) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{WSAPoll, POLLRDNORM, POLLWRNORM, WSAPOLLFD};
    let mut fd = WSAPOLLFD {
        fd: s.as_raw_socket() as usize,
        events: if write { POLLWRNORM } else { POLLRDNORM },
        revents: 0,
    };
    let ms = tick.as_millis().clamp(1, i32::MAX as u128) as i32;
    // SAFETY: one valid WSAPOLLFD for the call's duration; the socket outlives the call
    let r = unsafe { WSAPoll(&mut fd, 1, ms) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    // ready, failed (POLLERR/POLLHUP: the recv or send that follows reports it) or timed out
    Ok(())
}
