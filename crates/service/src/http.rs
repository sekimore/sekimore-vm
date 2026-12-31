//! Just enough HTTP/1.1 for a JSON API on a local socket: one request per connection,
//! `Content-Length` bodies only, `Connection: close`. Parsing is httparse's.

use std::fmt;
use std::io::{self, Read, Write};

/// The longest request or response head.
pub const HEAD_MAX: usize = 8 * 1024;
/// The longest request body: two documents of 256 KiB for the gateway, as base64, and their frame; or
/// a command as long as a session takes (`enter::START_MAX`), each byte escaped in JSON.
pub const BODY_MAX: usize = 1 << 20;
/// The longest response body the client takes: a page of the gateway's records, which has up to
/// 1 MiB of lines and more for what it says of them, and its frame.
pub const RESPONSE_MAX: usize = (2 << 20) + (64 << 10);

#[derive(Debug)]
pub enum HttpError {
    Io(io::Error),
    Malformed(String),
    TooLarge,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HttpError::Io(e) => e.fmt(f),
            HttpError::Malformed(s) => write!(f, "malformed HTTP: {s}"),
            HttpError::TooLarge => f.write_str("HTTP message too large"),
        }
    }
}

impl From<io::Error> for HttpError {
    fn from(e: io::Error) -> Self {
        HttpError::Io(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: Vec<u8>,
}

fn content_length(headers: &[httparse::Header<'_>]) -> Result<usize, HttpError> {
    let mut n = None;
    for h in headers {
        if h.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(HttpError::Malformed(
                "transfer-encoding is not supported".into(),
            ));
        }
        if h.name.eq_ignore_ascii_case("content-length") {
            let v = std::str::from_utf8(h.value)
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .ok_or_else(|| HttpError::Malformed("bad content-length".into()))?;
            if n.is_some_and(|x| x != v) {
                return Err(HttpError::Malformed("conflicting content-length".into()));
            }
            n = Some(v);
        }
    }
    Ok(n.unwrap_or(0))
}

/// Reads until the head is complete; returns the buffer and the head's length.
fn read_head<R: Read>(
    r: &mut R,
    mut parse: impl FnMut(&[u8]) -> Result<Option<usize>, HttpError>,
) -> Result<(Vec<u8>, usize), HttpError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = r.read(&mut chunk)?;
        if n == 0 {
            return Err(HttpError::Malformed(
                "closed before the end of the head".into(),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(len) = parse(&buf)? {
            return Ok((buf, len));
        }
        if buf.len() > HEAD_MAX {
            return Err(HttpError::TooLarge);
        }
    }
}

fn read_body<R: Read>(r: &mut R, mut have: Vec<u8>, len: usize) -> Result<Vec<u8>, HttpError> {
    if have.len() > len {
        have.truncate(len);
    }
    let mut rest = vec![0u8; len - have.len()];
    r.read_exact(&mut rest)?;
    have.extend_from_slice(&rest);
    Ok(have)
}

pub fn read_request<R: Read>(r: &mut R) -> Result<Request, HttpError> {
    let mut method = String::new();
    let mut path = String::new();
    let mut len = 0;
    let (buf, head) = read_head(r, |b| {
        let mut h = [httparse::EMPTY_HEADER; 32];
        let mut req = httparse::Request::new(&mut h);
        match req.parse(b) {
            Ok(httparse::Status::Complete(n)) => {
                method = req.method.unwrap_or_default().to_string();
                path = req.path.unwrap_or_default().to_string();
                len = content_length(req.headers)?;
                Ok(Some(n))
            }
            Ok(httparse::Status::Partial) => Ok(None),
            Err(e) => Err(HttpError::Malformed(e.to_string())),
        }
    })?;
    if len > BODY_MAX {
        return Err(HttpError::TooLarge);
    }
    let body = read_body(r, buf[head..].to_vec(), len)?;
    Ok(Request { method, path, body })
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    }
}

pub fn write_response<W: Write>(w: &mut W, code: u16, json: &[u8]) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {code} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reason(code),
        json.len()
    );
    let mut out = head.into_bytes();
    out.extend_from_slice(json);
    w.write_all(&out)?;
    w.flush()
}

/// Sends one request and reads the head of the answer: the status code, the length it gives for the
/// body (0 also when it gives none) and what came of the body already.
pub fn ask<S: Read + Write>(
    s: &mut S,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<(u16, usize, Vec<u8>), HttpError> {
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    // not joined: a body can have a secret, and this would be one more copy
    s.write_all(req.as_bytes())?;
    s.write_all(body)?;
    s.flush()?;
    let mut code = 0;
    let mut len = 0;
    let (buf, head) = read_head(s, |b| {
        let mut h = [httparse::EMPTY_HEADER; 32];
        let mut resp = httparse::Response::new(&mut h);
        match resp.parse(b) {
            Ok(httparse::Status::Complete(n)) => {
                code = resp.code.unwrap_or(0);
                len = content_length(resp.headers)?;
                Ok(Some(n))
            }
            Ok(httparse::Status::Partial) => Ok(None),
            Err(e) => Err(HttpError::Malformed(e.to_string())),
        }
    })?;
    let mut rest = buf;
    rest.drain(..head);
    Ok((code, len, rest))
}

/// The client's side: sends one request and reads the status code and body.
pub fn roundtrip<S: Read + Write>(
    s: &mut S,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<(u16, Vec<u8>), HttpError> {
    let (code, len, rest) = ask(s, method, path, body)?;
    if len > RESPONSE_MAX {
        return Err(HttpError::TooLarge);
    }
    Ok((code, read_body(s, rest, len)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn a_request_with_a_body_split_across_reads() {
        let raw = b"POST /v1/up HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\n{}";
        let r = read_request(&mut Cursor::new(raw.to_vec())).unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/v1/up"));
        assert_eq!(r.body, b"{}");
        // byte by byte
        struct OneByte(Cursor<Vec<u8>>);
        impl Read for OneByte {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                let n = 1.min(b.len());
                self.0.read(&mut b[..n])
            }
        }
        let r2 = read_request(&mut OneByte(Cursor::new(raw.to_vec()))).unwrap();
        assert_eq!(r, r2);
    }

    #[test]
    fn bad_requests_are_refused() {
        let cases: [&[u8]; 5] = [
            b"GARBAGE\r\n\r\n",
            b"GET / HTTP/1.1\r\nContent-Length: x\r\n\r\n",
            b"GET / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"GET / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
            b"GET / HTTP/1.1\r\n",
        ];
        for c in cases {
            assert!(
                read_request(&mut Cursor::new(c.to_vec())).is_err(),
                "{:?}",
                String::from_utf8_lossy(c)
            );
        }
        let big = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            BODY_MAX + 1
        );
        assert!(matches!(
            read_request(&mut Cursor::new(big.into_bytes())),
            Err(HttpError::TooLarge)
        ));
        let long_head = format!("GET /{} HTTP/1.1\r\n", "a".repeat(HEAD_MAX + 10));
        assert!(matches!(
            read_request(&mut Cursor::new(long_head.into_bytes())),
            Err(HttpError::TooLarge)
        ));
    }

    /// A stream that answers with `answer` and keeps what was written.
    struct Peer {
        answer: Cursor<Vec<u8>>,
        sent: Vec<u8>,
    }
    impl Read for Peer {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.answer.read(b)
        }
    }
    impl Write for Peer {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.sent.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_client_reads_what_the_server_writes() {
        let mut resp = Vec::new();
        write_response(&mut resp, 409, br#"{"error":"busy"}"#).unwrap();
        let mut p = Peer {
            answer: Cursor::new(resp),
            sent: Vec::new(),
        };
        let (code, body) = roundtrip(&mut p, "POST", "/v1/down", b"").unwrap();
        assert_eq!((code, body.as_slice()), (409, &br#"{"error":"busy"}"#[..]));
        let req = read_request(&mut Cursor::new(p.sent)).unwrap();
        assert_eq!(
            (req.method.as_str(), req.path.as_str()),
            ("POST", "/v1/down")
        );
    }
}
