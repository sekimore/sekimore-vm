//! The few system calls std lacks, declared here so that rustc alone builds the agent: vsock
//! sockets and pseudo terminals. Linux on x86_64 and arm64, whose numbers are the same here.

use std::ffi::{c_int, c_ulong, c_void};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::time::Duration;

use sekimore_vm_proto::enter::Size;

const AF_VSOCK: c_int = 40;
const SOCK_STREAM: c_int = 1;
const CLOEXEC: c_int = 0o2000000;
const VMADDR_CID_ANY: u32 = u32::MAX;
const TIOCSCTTY: c_ulong = 0x540e;
const TIOCSWINSZ: c_ulong = 0x5414;
const F_SETFD: c_int = 2;
const FD_CLOEXEC: c_int = 1;
const F_GETFL: c_int = 3;
const F_SETFL: c_int = 4;
const O_NONBLOCK: c_int = 0o4000;
const POLLIN: i16 = 1;
const POLLOUT: i16 = 4;
pub const SIGHUP: c_int = 1;
pub const SIGKILL: c_int = 9;

#[repr(C)]
struct SockaddrVm {
    family: u16,
    reserved: u16,
    port: u32,
    cid: u32,
    zero: [u8; 4],
}

#[repr(C)]
struct Winsize {
    rows: u16,
    cols: u16,
    pixels: [u16; 2],
}

#[repr(C)]
struct Pollfd {
    fd: c_int,
    events: i16,
    revents: i16,
}

/// Larger than any libc's `struct termios`, which only libc's own functions read here.
#[repr(C, align(8))]
struct Termios([u8; 256]);

extern "C" {
    fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn bind(fd: c_int, addr: *const c_void, len: u32) -> c_int;
    #[link_name = "listen"]
    fn listen_(fd: c_int, backlog: c_int) -> c_int;
    fn accept4(fd: c_int, addr: *mut c_void, len: *mut u32, flags: c_int) -> c_int;
    fn openpty(
        master: *mut c_int,
        slave: *mut c_int,
        name: *mut c_void,
        termios: *const c_void,
        size: *const Winsize,
    ) -> c_int;
    fn tcgetattr(fd: c_int, t: *mut Termios) -> c_int;
    fn cfmakeraw(t: *mut Termios);
    fn tcsetattr(fd: c_int, when: c_int, t: *const Termios) -> c_int;
    fn ioctl(fd: c_int, what: c_ulong, ...) -> c_int;
    fn fcntl(fd: c_int, what: c_int, ...) -> c_int;
    fn setsid() -> c_int;
    fn poll(fds: *mut Pollfd, n: c_ulong, ms: c_int) -> c_int;
    #[link_name = "kill"]
    fn kill_(pid: c_int, signal: c_int) -> c_int;
}

fn check(r: c_int) -> io::Result<c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

pub fn vsock_listen(port: u32) -> io::Result<OwnedFd> {
    let a = SockaddrVm {
        family: AF_VSOCK as u16,
        reserved: 0,
        port,
        cid: VMADDR_CID_ANY,
        zero: [0; 4],
    };
    // SAFETY: the new descriptor is owned from here on; the address has the size given
    unsafe {
        let fd = OwnedFd::from_raw_fd(check(socket(AF_VSOCK, SOCK_STREAM | CLOEXEC, 0))?);
        check(bind(
            fd.as_raw_fd(),
            (&raw const a).cast(),
            size_of::<SockaddrVm>() as u32,
        ))?;
        check(listen_(fd.as_raw_fd(), 64))?;
        Ok(fd)
    }
}

/// The next connection. Reading, writing and shutdown are the same calls for any stream socket,
/// so std's type for Unix sockets carries it.
pub fn accept(l: &OwnedFd) -> io::Result<UnixStream> {
    // SAFETY: no address asked for; the new descriptor has no other owner
    unsafe {
        let fd = check(accept4(
            l.as_raw_fd(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CLOEXEC,
        ))?;
        Ok(UnixStream::from(OwnedFd::from_raw_fd(fd)))
    }
}

fn winsize(s: Size) -> Winsize {
    Winsize {
        rows: s.rows,
        cols: s.cols,
        pixels: [0; 2],
    }
}

/// A pseudo terminal in raw mode: its two ends, (ours, the program's).
pub fn pty(size: Size) -> io::Result<(OwnedFd, OwnedFd)> {
    let (mut m, mut s) = (-1, -1);
    let w = winsize(size);
    // SAFETY: openpty fills the two descriptors, owned from then on; the buffer for termios is
    // larger and at least as aligned
    unsafe {
        check(openpty(
            &mut m,
            &mut s,
            std::ptr::null_mut(),
            std::ptr::null(),
            &w,
        ))?;
        let (m, s) = (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s));
        for fd in [&m, &s] {
            check(fcntl(fd.as_raw_fd(), F_SETFD, FD_CLOEXEC))?;
        }
        let mut t = Termios([0; 256]);
        check(tcgetattr(s.as_raw_fd(), &mut t))?;
        cfmakeraw(&mut t);
        check(tcsetattr(s.as_raw_fd(), 0, &t))?;
        Ok((m, s))
    }
}

/// Reads and writes on `fd`, and on its duplicates, return at once from now on.
pub fn nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    // SAFETY: no memory involved
    unsafe {
        let f = check(fcntl(fd.as_raw_fd(), F_GETFL))?;
        check(fcntl(fd.as_raw_fd(), F_SETFL, f | O_NONBLOCK))?;
    }
    Ok(())
}

/// Waits until a read on `fd` does not block: bytes, the end or an error.
pub fn wait_readable(fd: &impl AsRawFd) {
    let mut p = Pollfd {
        fd: fd.as_raw_fd(),
        events: POLLIN,
        revents: 0,
    };
    // SAFETY: one entry. A failure (a signal) only means one more look at the descriptor
    unsafe {
        poll(&mut p, 1, -1);
    }
}

/// Waits until `fd` takes bytes, for `d` at most.
pub fn wait_writable(fd: &impl AsRawFd, d: Duration) {
    let mut p = Pollfd {
        fd: fd.as_raw_fd(),
        events: POLLOUT,
        revents: 0,
    };
    // SAFETY: one entry
    let n = unsafe { poll(&mut p, 1, d.as_millis() as i32) };
    // a terminal whose other end is closed is reported at once each time, full or not
    if n != 0 && p.revents & POLLOUT == 0 {
        std::thread::sleep(d);
    }
}

/// Sets the size; the kernel tells the program with SIGWINCH.
pub fn resize(master: &OwnedFd, size: Size) {
    // SAFETY: reads one Winsize
    unsafe {
        ioctl(master.as_raw_fd(), TIOCSWINSZ, &winsize(size));
    }
}

/// `cmd` in a session of its own; with `tty` its stdin is the session's terminal.
pub fn own_session(cmd: &mut Command, tty: bool) {
    // SAFETY: only async-signal-safe calls between fork and exec
    unsafe {
        cmd.pre_exec(move || {
            check(setsid())?;
            if tty {
                check(ioctl(0, TIOCSCTTY, 0 as c_int))?;
            }
            Ok(())
        });
    }
}

/// Signals a child that has not been waited for, started with [`own_session`], and what it started.
pub fn kill(pid: u32, signal: c_int) {
    // SAFETY: no memory involved
    unsafe {
        kill_(-(pid as c_int), signal);
    }
}
