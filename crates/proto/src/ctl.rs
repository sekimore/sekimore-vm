//! The control channel: the host runs a command in a guest over vsock, with no NIC and no sshd.
//!
//! The guest listens on a vsock port (1025). On Windows the host connects to OpenVMM's socket
//! `<base>` and asks for that port with OpenVMM's hybrid-vsock handshake: `CONNECT <port>\n`,
//! answered by `OK <port>\n` ([`exec`]). On macOS vfkit binds a socket for that one port, and a
//! connection to it is the guest port's stream from the first byte ([`exec_stream`]). Only the
//! host reaches a guest's vsock listener; the other VM cannot.
//!
//! ```text
//! request:  u32 timeout (s) | u32 len | command (run with sh -c)
//! response: records 'o' | u32 len | bytes   (stdout and stderr, merged)
//!           then    'x' | u32 4   | i32 exit code
//! ```
//!
//! All integers are big-endian.

use std::fmt;
use std::io::{self, Read, Write};

/// The guest's control port.
pub const CTL_PORT: u32 = 1025;
/// The longest command the guest takes.
pub const CMD_MAX: usize = 64 * 1024;
/// The longest output record the host takes.
pub const RECORD_MAX: u32 = 16 << 20;
/// The longest handshake answer line the host reads, newline included.
pub const HANDSHAKE_MAX: usize = 64;

#[derive(Debug)]
pub enum CtlError {
    Io(io::Error),
    /// The handshake was refused or garbled (OpenVMM's answer, or none).
    Handshake(String),
    CommandTooLong(usize),
    RecordTooLong(u32),
    /// An exit record whose length is not 4.
    BadExitRecord(u32),
    /// A record type other than `o` and `x`.
    RecordType(u8),
}

impl fmt::Display for CtlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CtlError::Io(e) => write!(f, "control stream: {e}"),
            CtlError::Handshake(s) => write!(f, "vsock handshake: {s}"),
            CtlError::CommandTooLong(n) => {
                write!(f, "command of {n} bytes, over {CMD_MAX}")
            }
            CtlError::RecordTooLong(n) => write!(f, "control stream: record of {n} bytes"),
            CtlError::BadExitRecord(n) => {
                write!(f, "control stream: exit record of {n} bytes")
            }
            CtlError::RecordType(t) => write!(f, "control stream: record type {t:#04x}"),
        }
    }
}

impl std::error::Error for CtlError {}

impl From<io::Error> for CtlError {
    fn from(e: io::Error) -> Self {
        CtlError::Io(e)
    }
}

/// What the host sends first: the hybrid-vsock request for `port`.
pub fn connect_line(port: u32) -> String {
    format!("CONNECT {port}\n")
}

/// Reads OpenVMM's answer to [`connect_line`], one byte at a time so nothing after it is consumed.
pub fn read_handshake<R: Read>(r: &mut R) -> Result<(), CtlError> {
    let mut line = Vec::with_capacity(16);
    let mut b = [0u8; 1];
    loop {
        match r.read(&mut b) {
            Ok(0) => {
                return Err(CtlError::Handshake(format!(
                    "closed after {:?}",
                    String::from_utf8_lossy(&line)
                )))
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(CtlError::Handshake(format!("no answer ({e})"))),
        }
        if b[0] == b'\n' {
            break;
        }
        line.push(b[0]);
        if line.len() >= HANDSHAKE_MAX {
            return Err(CtlError::Handshake("answer line too long".into()));
        }
    }
    if line.starts_with(b"OK ") {
        Ok(())
    } else {
        Err(CtlError::Handshake(format!(
            "{:?}",
            String::from_utf8_lossy(&line).trim()
        )))
    }
}

/// The request for `cmd` with a timeout in seconds.
pub fn encode_request(timeout_s: u32, cmd: &str) -> Result<Vec<u8>, CtlError> {
    if cmd.len() > CMD_MAX {
        return Err(CtlError::CommandTooLong(cmd.len()));
    }
    let mut v = Vec::with_capacity(8 + cmd.len());
    v.extend_from_slice(&timeout_s.to_be_bytes());
    v.extend_from_slice(&(cmd.len() as u32).to_be_bytes());
    v.extend_from_slice(cmd.as_bytes());
    Ok(v)
}

/// The guest's side: reads a request, returns the timeout and the command.
pub fn read_request<R: Read>(r: &mut R) -> Result<(u32, Vec<u8>), CtlError> {
    let mut h = [0u8; 8];
    r.read_exact(&mut h)?;
    let tmo = u32::from_be_bytes([h[0], h[1], h[2], h[3]]);
    let n = u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as usize;
    if n > CMD_MAX {
        return Err(CtlError::CommandTooLong(n));
    }
    let mut cmd = vec![0u8; n];
    r.read_exact(&mut cmd)?;
    Ok((tmo, cmd))
}

/// An output record (the guest's side).
pub fn output_record(bytes: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + bytes.len());
    v.push(b'o');
    v.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    v.extend_from_slice(bytes);
    v
}

/// The exit record (the guest's side).
pub fn exit_record(code: i32) -> [u8; 9] {
    let mut x = [0u8; 9];
    x[0] = b'x';
    x[1..5].copy_from_slice(&4u32.to_be_bytes());
    x[5..].copy_from_slice(&code.to_be_bytes());
    x
}

/// Reads the response records, copies the output to `out`, returns the exit code.
pub fn read_response<R: Read, W: Write>(r: &mut R, out: &mut W) -> Result<i32, CtlError> {
    loop {
        let mut h = [0u8; 5];
        r.read_exact(&mut h)?;
        let n = u32::from_be_bytes([h[1], h[2], h[3], h[4]]);
        match h[0] {
            b'o' => {
                if n > RECORD_MAX {
                    return Err(CtlError::RecordTooLong(n));
                }
                let mut b = vec![0u8; n as usize];
                r.read_exact(&mut b)?;
                out.write_all(&b)?;
            }
            b'x' => {
                if n != 4 {
                    return Err(CtlError::BadExitRecord(n));
                }
                let mut b = [0u8; 4];
                r.read_exact(&mut b)?;
                return Ok(i32::from_be_bytes(b));
            }
            t => return Err(CtlError::RecordType(t)),
        }
    }
}

/// The whole exchange on a fresh connection to OpenVMM's `<base>` socket: handshake for `port`,
/// request, response. Timeouts on the stream are the caller's.
pub fn exec<S: Read + Write, W: Write>(
    s: &mut S,
    port: u32,
    cmd: &str,
    timeout_s: u32,
    out: &mut W,
) -> Result<i32, CtlError> {
    let req = encode_request(timeout_s, cmd)?;
    s.write_all(connect_line(port).as_bytes())?;
    read_handshake(s)?;
    s.write_all(&req)?;
    read_response(s, out)
}

/// The exchange on a stream that is already the guest port's (vfkit's socket for it): request,
/// response.
pub fn exec_stream<S: Read + Write, W: Write>(
    s: &mut S,
    cmd: &str,
    timeout_s: u32,
    out: &mut W,
) -> Result<i32, CtlError> {
    let req = encode_request(timeout_s, cmd)?;
    s.write_all(&req)?;
    read_response(s, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A stream whose reads come from `input` and whose writes are kept.
    struct Duplex {
        input: Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn guest_answer(handshake: &str, records: &[Vec<u8>]) -> Duplex {
        let mut input = handshake.as_bytes().to_vec();
        for r in records {
            input.extend_from_slice(r);
        }
        Duplex {
            input: Cursor::new(input),
            written: Vec::new(),
        }
    }

    #[test]
    fn exec_sends_connect_and_the_request_and_reads_output_and_exit() {
        let mut s = guest_answer(
            "OK 1025\n",
            &[
                output_record(b"hello "),
                output_record(b"world\n"),
                exit_record(3).to_vec(),
            ],
        );
        let mut out = Vec::new();
        let code = exec(&mut s, CTL_PORT, "echo hello world; exit 3", 7, &mut out).unwrap();
        assert_eq!(code, 3);
        assert_eq!(out, b"hello world\n");
        let mut w = Cursor::new(s.written);
        let mut line = String::new();
        std::io::BufRead::read_line(&mut w, &mut line).unwrap();
        assert_eq!(line, "CONNECT 1025\n");
        let (tmo, cmd) = read_request(&mut w).unwrap();
        assert_eq!((tmo, cmd.as_slice()), (7, &b"echo hello world; exit 3"[..]));
    }

    #[test]
    fn exec_stream_sends_only_the_request() {
        let mut s = guest_answer("", &[output_record(b"hi"), exit_record(0).to_vec()]);
        let mut out = Vec::new();
        assert_eq!(exec_stream(&mut s, "echo hi", 5, &mut out).unwrap(), 0);
        assert_eq!(out, b"hi");
        assert_eq!(s.written, encode_request(5, "echo hi").unwrap());
    }

    #[test]
    fn negative_exit_codes_survive() {
        let mut s = guest_answer("OK 1025\n", &[exit_record(-1).to_vec()]);
        assert_eq!(exec(&mut s, 1025, "x", 1, &mut Vec::new()).unwrap(), -1);
    }

    #[test]
    fn a_refused_or_garbled_handshake_is_an_error() {
        for h in ["", "ERR no listener\n", "OK", "ok 1025\n", &"A".repeat(100)] {
            let mut s = guest_answer(h, &[exit_record(0).to_vec()]);
            let e = exec(&mut s, 1025, "true", 1, &mut Vec::new()).unwrap_err();
            assert!(matches!(e, CtlError::Handshake(_)), "{h:?}: {e}");
        }
    }

    #[test]
    fn the_handshake_does_not_consume_the_response() {
        let mut r = Cursor::new(b"OK 1025\nrest".to_vec());
        read_handshake(&mut r).unwrap();
        let mut rest = String::new();
        r.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "rest");
    }

    #[test]
    fn bad_records_are_refused() {
        let mut too_long = vec![b'o'];
        too_long.extend_from_slice(&(RECORD_MAX + 1).to_be_bytes());
        let mut bad_exit = vec![b'x'];
        bad_exit.extend_from_slice(&5u32.to_be_bytes());
        bad_exit.extend_from_slice(&[0; 5]);
        let mut bad_type = vec![b'e'];
        bad_type.extend_from_slice(&0u32.to_be_bytes());
        type Check = fn(&CtlError) -> bool;
        let cases: [(Vec<u8>, Check); 4] = [
            (too_long, |e| matches!(e, CtlError::RecordTooLong(_))),
            (bad_exit, |e| matches!(e, CtlError::BadExitRecord(5))),
            (bad_type, |e| matches!(e, CtlError::RecordType(b'e'))),
            // the stream ends before the exit record
            (output_record(b"partial"), |e| matches!(e, CtlError::Io(_))),
        ];
        for (input, ok) in cases {
            let e = read_response(&mut Cursor::new(input), &mut Vec::new()).unwrap_err();
            assert!(ok(&e), "{e}");
        }
    }

    #[test]
    fn commands_over_the_limit_are_refused_on_both_sides() {
        let long = "x".repeat(CMD_MAX + 1);
        assert!(matches!(
            encode_request(1, &long),
            Err(CtlError::CommandTooLong(_))
        ));
        assert!(encode_request(1, &long[..CMD_MAX]).is_ok());
        let mut req = 1u32.to_be_bytes().to_vec();
        req.extend_from_slice(&((CMD_MAX + 1) as u32).to_be_bytes());
        assert!(matches!(
            read_request(&mut Cursor::new(req)),
            Err(CtlError::CommandTooLong(_))
        ));
    }
}
