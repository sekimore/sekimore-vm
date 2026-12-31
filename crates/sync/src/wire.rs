//! The messages, and how they travel: over any pair of byte streams, with the same code on both
//! ends.
//!
//! ```text
//! frame:  u32 length (big-endian) | u8 kind | payload
//!         'j'  one message, JSON         (at most 1 MiB)
//!         'd'  a piece of a file's bytes (at most 256 KiB)
//! ```
//!
//! The host asks, the agent answers, one request at a time. A file's bytes are `d` frames ended
//! by [`Msg::End`]. Nothing the other side sends is believed: a frame too long, a message out of
//! place or a wait too long ends the link.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::model::{Key, Rec};
use crate::tree::CHUNK;

/// The first message names it; another one is refused.
pub const PROTOCOL: u32 = 2;
/// How an agent refuses another version of it, before its own number.
pub const SPEAKS: &str = "this side speaks sync, protocol ";
const JSON_MAX: usize = 1 << 20;
/// Bytes that wait in each direction.
const QUEUE_MAX: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Msg {
    // the host's
    /// `kind` is always `sync`: the same port may serve other things later.
    Hello {
        protocol: u32,
        kind: String,
        /// Which one below the agent's own folder; empty: that one itself. An older host sends
        /// none: the agent can still read it and say which protocol it speaks.
        #[serde(default)]
        folder: String,
    },
    Scan {
        exclude: Vec<String>,
        entries: usize,
        file: u64,
        /// Look at everything, whatever was noticed.
        full: bool,
    },
    /// Answered when something changes, after `ms`, or when the next message arrives.
    Wait {
        ms: u64,
    },
    /// Ends a wait. Has no answer.
    Cancel,
    /// Each path with the size the scan saw: no more than that is sent.
    Get {
        files: Vec<(String, u64)>,
    },
    /// Followed by the files' bytes, one after the other. Answered once, after the last.
    Put {
        files: Vec<PutFile>,
    },
    Do {
        ops: Vec<Op>,
    },

    // the agent's
    /// `tree` changes when the folder is a new one, whose emptiness does not mean "deleted".
    Welcome {
        protocol: u32,
        tree: String,
    },
    /// Still at it, and it got on: said by what does the work.
    Busy,
    /// The other side is there: said by itself, whatever the work does. See [`Conn::keep_alive`].
    Alive,
    /// What differs from the scan before on this link; `more`: another part follows.
    Listing {
        now: i64,
        set: Vec<(String, Rec)>,
        gone: Vec<String>,
        odd: Vec<(String, String)>,
        /// Some of it had given no notice.
        #[serde(default)]
        missed: bool,
        more: bool,
    },
    Waited {
        watching: bool,
    },
    Results {
        r: Vec<Outcome>,
    },
    /// The request could not be answered at all.
    Failed {
        why: String,
    },

    // both
    /// After a file's bytes. Not `ok`: it could not be read to the end.
    End {
        ok: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PutFile {
    pub path: String,
    pub size: u64,
    pub key: Key,
    pub expect: Option<Key>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Delete { path: String, expect: Key },
    Mkdir { path: String },
    Rmdir { path: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Ok,
    Changed,
    NotEmpty,
    NoSpace,
    Denied,
    Error,
}

/// The two halves of a stream, and what ends both (a socket's shutdown).
pub struct Link {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub close: Box<dyn FnMut() + Send>,
}

#[cfg(unix)]
impl From<std::os::unix::net::UnixStream> for Link {
    fn from(s: std::os::unix::net::UnixStream) -> Link {
        let dup = |s: &std::os::unix::net::UnixStream| s.try_clone();
        match (dup(&s), dup(&s)) {
            (Ok(r), Ok(w)) => Link {
                reader: Box::new(r),
                writer: Box::new(w),
                close: Box::new(move || drop(s.shutdown(std::net::Shutdown::Both))),
            },
            // out of descriptors: a link that ends at once
            _ => Link {
                reader: Box::new(io::empty()),
                writer: Box::new(io::sink()),
                close: Box::new(|| ()),
            },
        }
    }
}

impl From<std::net::TcpStream> for Link {
    fn from(s: std::net::TcpStream) -> Link {
        match (s.try_clone(), s.try_clone()) {
            (Ok(r), Ok(w)) => Link {
                reader: Box::new(r),
                writer: Box::new(w),
                close: Box::new(move || drop(s.shutdown(std::net::Shutdown::Both))),
            },
            _ => Link {
                reader: Box::new(io::empty()),
                writer: Box::new(io::sink()),
                close: Box::new(|| ()),
            },
        }
    }
}

const KEEPALIVE: Duration = Duration::from_secs(1);
/// [`Msg::Alive`] as a frame.
const ALIVE: &[u8] = b"\0\0\0\x08j\"alive\"";

#[derive(Default)]
struct State {
    input: VecDeque<Vec<u8>>,
    input_len: usize,
    output: VecDeque<Vec<u8>>,
    output_len: usize,
    /// Bytes the writer took and has not written yet.
    writing: bool,
    /// Why the link is over.
    dead: Option<String>,
    woken: bool,
    /// See [`Conn::keep_alive`].
    alive: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(
        &self,
        g: MutexGuard<'a, State>,
        until: Option<Instant>,
    ) -> Option<MutexGuard<'a, State>> {
        match until {
            None => Some(self.changed.wait(g).unwrap_or_else(|e| e.into_inner())),
            Some(t) => {
                let left = t
                    .checked_duration_since(Instant::now())
                    .filter(|d| !d.is_zero())?;
                Some(
                    self.changed
                        .wait_timeout(g, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0,
                )
            }
        }
    }

    fn die(&self, why: &str) {
        self.lock().dead.get_or_insert_with(|| why.to_owned());
        self.changed.notify_all();
    }
}

/// Reaches into a connection from another thread.
#[derive(Clone)]
pub struct Remote(Arc<Shared>);

impl Remote {
    /// Ends [`Conn::recv_or_wake`], now or the next time.
    pub fn wake(&self) {
        self.0.lock().woken = true;
        self.0.changed.notify_all();
    }

    pub fn cut(&self, why: &str) {
        self.0.die(why);
    }
}

pub(crate) enum Frame {
    Msg(Msg),
    Data(Vec<u8>),
}

/// One end of a link. Two threads move the bytes, so every wait here has an end, whatever stream
/// it is.
pub struct Conn {
    shared: Arc<Shared>,
    close: Box<dyn FnMut() + Send>,
    timeout: Duration,
    input: Vec<u8>,
    at: usize,
    output: Vec<u8>,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.shared.die("closed");
        (self.close)();
    }
}

fn gone(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, why.into())
}

impl Conn {
    pub fn new(link: Link, timeout: Duration) -> io::Result<Conn> {
        let shared = Arc::new(Shared::default());
        let Link {
            mut reader,
            mut writer,
            close,
        } = link;
        let s = shared.clone();
        std::thread::Builder::new()
            .name("sync-read".into())
            .spawn(move || loop {
                let mut buf = vec![0; 64 * 1024];
                let r = reader.read(&mut buf);
                let mut g = s.lock();
                while g.input_len >= QUEUE_MAX && g.dead.is_none() {
                    match s.wait(g, None) {
                        Some(n) => g = n,
                        None => return,
                    }
                }
                match r {
                    Ok(n) if n > 0 => {
                        buf.truncate(n);
                        g.input_len += n;
                        g.input.push_back(buf);
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Ok(_) => drop(
                        g.dead
                            .get_or_insert("the other side closed the link".into()),
                    ),
                    Err(e) => drop(g.dead.get_or_insert(e.to_string())),
                }
                let over = g.dead.is_some();
                drop(g);
                s.changed.notify_all();
                if over {
                    return;
                }
            })?;
        let s = shared.clone();
        std::thread::Builder::new()
            .name("sync-write".into())
            .spawn(move || loop {
                let mut g = s.lock();
                let b = loop {
                    if let Some(b) = g.output.pop_front() {
                        break b;
                    }
                    if g.dead.is_some() {
                        return;
                    }
                    let next = g.alive.then(|| Instant::now() + KEEPALIVE);
                    match s.wait(g, next) {
                        Some(n) => g = n,
                        None => g = s.lock(),
                    }
                    if next.is_some_and(|t| Instant::now() >= t) && g.output.is_empty() {
                        g.output_len += ALIVE.len();
                        break ALIVE.to_vec();
                    }
                };
                g.writing = true;
                drop(g);
                let r = writer.write_all(&b).and_then(|()| writer.flush());
                let mut g = s.lock();
                g.writing = false;
                g.output_len -= b.len();
                if let Err(e) = r {
                    g.dead.get_or_insert(e.to_string());
                }
                drop(g);
                s.changed.notify_all();
            })?;
        Ok(Conn {
            shared,
            close,
            timeout,
            input: Vec::new(),
            at: 0,
            output: Vec::new(),
        })
    }

    /// From now on [`Msg::Alive`] is sent whenever nothing else was for a second: the guest's side
    /// does. Some VMMs (vfkit) close the guest's end of a connection that the host has closed only
    /// when a write from the guest fails; without one, an agent that waits for the next request
    /// would stay for ever and keep the folder's lock. It is no answer, and moves no limit of
    /// whoever waits for one.
    pub fn keep_alive(&self) {
        self.shared.lock().alive = true;
        self.shared.changed.notify_all();
    }

    pub fn remote(&self) -> Remote {
        Remote(self.shared.clone())
    }

    /// The link's end, if it has come. Errors of files never do that.
    pub fn check(&self) -> io::Result<()> {
        self.shared
            .lock()
            .dead
            .as_ref()
            .map_or(Ok(()), |w| Err(gone(w)))
    }

    /// Ends the link for what the other side did.
    pub fn refuse(&self, why: &str) -> io::Error {
        self.shared.die(why);
        gone(why)
    }

    // ---- sending

    fn frame(&mut self, kind: u8, b: &[u8]) -> io::Result<()> {
        self.output
            .extend_from_slice(&(b.len() as u32 + 1).to_be_bytes());
        self.output.push(kind);
        self.output.extend_from_slice(b);
        if self.output.len() >= CHUNK {
            self.flush()?;
        }
        Ok(())
    }

    /// Queued until [`flush`](Self::flush), or until there is enough of it.
    pub fn queue(&mut self, m: &Msg) -> io::Result<()> {
        let b = serde_json::to_vec(m)?;
        if b.len() >= JSON_MAX {
            return Err(self.refuse("a message of ours is too long"));
        }
        self.frame(b'j', &b)
    }

    pub fn data(&mut self, b: &[u8]) -> io::Result<()> {
        b.chunks(CHUNK).try_for_each(|c| self.frame(b'd', c))
    }

    pub fn flush(&mut self) -> io::Result<()> {
        if self.output.is_empty() {
            return Ok(()); // what has arrived can still be read when the link is over
        }
        let b = std::mem::take(&mut self.output);
        let until = Instant::now() + self.timeout;
        let mut g = self.shared.lock();
        while g.dead.is_none() && g.output_len >= QUEUE_MAX {
            match self.shared.wait(g, Some(until)) {
                Some(n) => g = n,
                None => return Err(self.refuse("the other side does not read")),
            }
        }
        if let Some(w) = &g.dead {
            return Err(gone(w));
        }
        g.output_len += b.len();
        g.output.push_back(b);
        drop(g);
        self.shared.changed.notify_all();
        Ok(())
    }

    pub fn send(&mut self, m: &Msg) -> io::Result<()> {
        self.queue(m)?;
        self.flush()
    }

    /// Waits until everything sent has left.
    pub fn drain(&mut self) -> io::Result<()> {
        self.flush()?;
        let until = Instant::now() + self.timeout;
        let mut g = self.shared.lock();
        while g.dead.is_none() && (g.output_len > 0 || g.writing) {
            match self.shared.wait(g, Some(until)) {
                Some(n) => g = n,
                None => return Err(gone("the other side does not read")),
            }
        }
        Ok(())
    }

    // ---- receiving

    /// More input. False: woken instead.
    fn fill(&mut self, until: Option<Instant>, wake: bool) -> io::Result<bool> {
        let mut g = self.shared.lock();
        loop {
            if wake && std::mem::take(&mut g.woken) {
                return Ok(false);
            }
            if let Some(b) = g.input.pop_front() {
                g.input_len -= b.len();
                drop(g);
                self.shared.changed.notify_all();
                self.input.drain(..self.at);
                self.at = 0;
                self.input.extend_from_slice(&b);
                return Ok(true);
            }
            if let Some(w) = &g.dead {
                return Err(gone(w));
            }
            match self.shared.wait(g, until) {
                Some(n) => g = n,
                None => return Err(self.refuse("the other side does not answer")),
            }
        }
    }

    fn have(&self) -> usize {
        self.input.len() - self.at
    }

    fn next(&mut self, mut until: Option<Instant>, wake: bool) -> io::Result<Option<Frame>> {
        while self.have() < 5 {
            if !self.fill(until, wake && self.have() == 0)? {
                return Ok(None);
            }
            // once a frame has begun, the rest is due
            until = until.or(Some(Instant::now() + self.timeout));
        }
        let h: [u8; 5] = self.input[self.at..self.at + 5]
            .try_into()
            .map_err(io::Error::other)?;
        let n = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
        let max = match h[4] {
            b'j' => JSON_MAX,
            b'd' => CHUNK + 1,
            _ => return Err(self.refuse("a frame of an unknown kind")),
        };
        // no empty piece of a file: they could go on for ever
        if n == 0 || n > max || h[4] == b'd' && n == 1 {
            return Err(self.refuse("a frame of a wrong length"));
        }
        let until = Instant::now() + self.timeout;
        while self.have() < n + 4 {
            self.fill(Some(until), false)?;
        }
        let b = &self.input[self.at + 5..self.at + 4 + n];
        let f = if h[4] == b'd' {
            Ok(Frame::Data(b.to_vec()))
        } else {
            serde_json::from_slice(b)
                .map(Frame::Msg)
                .map_err(|e| format!("a bad message: {e}"))
        };
        self.at += n + 4;
        f.map(Some).map_err(|e| self.refuse(&e))
    }

    /// The next message of a reply.
    pub fn recv(&mut self) -> io::Result<Msg> {
        self.flush()?;
        let mut until = Instant::now() + self.timeout;
        loop {
            match self.next(Some(until), false)? {
                Some(Frame::Msg(Msg::Busy)) => until = Instant::now() + self.timeout,
                Some(Frame::Msg(Msg::Alive)) | None => {}
                Some(Frame::Msg(m)) => return Ok(m),
                Some(Frame::Data(_)) => return Err(self.refuse("file data out of place")),
            }
        }
    }

    /// The next message, however long that takes up to `until`. None: [`Remote::wake`] was called.
    pub fn recv_or_wake(&mut self, until: Option<Instant>) -> io::Result<Option<Msg>> {
        self.flush()?;
        loop {
            match self.next(until, true)? {
                Some(Frame::Msg(Msg::Alive)) => {}
                Some(Frame::Msg(m)) => return Ok(Some(m)),
                Some(Frame::Data(_)) => return Err(self.refuse("file data out of place")),
                None => return Ok(None),
            }
        }
    }

    /// The next message until `until`, then or when woken None. For the wait of the guest's side.
    pub fn recv_until(&mut self, until: Instant) -> io::Result<Option<Msg>> {
        Ok(self.recv_by(until)?.flatten())
    }

    /// As [`Conn::recv_until`], and None only when the time is over: a notice that came before it
    /// is `Some(None)`, however late this is looked at.
    pub fn recv_by(&mut self, until: Instant) -> io::Result<Option<Option<Msg>>> {
        self.flush()?;
        {
            let mut g = self.shared.lock();
            while self.input.len() == self.at && g.input.is_empty() && g.dead.is_none() && !g.woken
            {
                match self.shared.wait(g, Some(until)) {
                    Some(n) => g = n,
                    None => return Ok(None),
                }
            }
        }
        self.recv_or_wake(None).map(Some)
    }

    /// A file's bytes, at most `size` of them.
    pub fn body(&mut self, size: u64) -> Body<'_> {
        Body {
            conn: self,
            left: size,
            over: None,
        }
    }
}

pub struct Body<'a> {
    conn: &'a mut Conn,
    left: u64,
    over: Option<bool>,
}

impl Body<'_> {
    pub fn piece(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.over.is_some() {
            return Ok(None);
        }
        self.conn.flush()?;
        let mut until = Instant::now() + self.conn.timeout;
        loop {
            match self.conn.next(Some(until), false)? {
                Some(Frame::Data(b)) if b.len() as u64 <= self.left => {
                    self.left -= b.len() as u64;
                    return Ok(Some(b));
                }
                Some(Frame::Data(_)) => {
                    return Err(self.conn.refuse("more file data than announced"))
                }
                Some(Frame::Msg(Msg::End { ok })) => {
                    self.over = Some(ok);
                    return Ok(None);
                }
                Some(Frame::Msg(Msg::Busy)) => until = Instant::now() + self.conn.timeout,
                Some(Frame::Msg(Msg::Alive)) | None => {}
                Some(Frame::Msg(_)) => {
                    return Err(self.conn.refuse("a message in the middle of a file"))
                }
            }
        }
    }

    /// Reads what is left of it, so that the link stays in step. An error here is the link's.
    pub fn finish(mut self) -> io::Result<bool> {
        while self.piece()?.is_some() {}
        Ok(self.over == Some(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_of_life_is_a_message() {
        let mut c = over(&[ALIVE, &frame(b'j', br#""busy""#)].concat());
        assert_eq!(c.recv_or_wake(None).unwrap(), Some(Msg::Busy));
    }

    /// The other side sends one of the two all the time, and never what is waited for: a sign of
    /// life moves no limit, whoever waits, and work does.
    #[test]
    fn only_work_moves_the_limit() {
        use std::net::{TcpListener, TcpStream};
        for file in [false, true] {
            for (sent, timeout, end) in [
                (Msg::Alive, 300, "does not answer"),
                (Msg::Busy, 2000, "closed"),
            ] {
                let l = TcpListener::bind("127.0.0.1:0").unwrap();
                let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
                let mut b = l.accept().unwrap().0;
                let what = format!("{file} {sent:?}");
                let sent = frame(b'j', &serde_json::to_vec(&sent).unwrap());
                let t = std::thread::spawn(move || {
                    // until the link is over, or long after it had to be
                    let began = Instant::now();
                    while began.elapsed() < Duration::from_secs(5) && b.write_all(&sent).is_ok() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                });
                let mut c = Conn::new(a.into(), Duration::from_millis(timeout)).unwrap();
                let e = match file {
                    true => c.body(5).finish().map(drop),
                    false => c.recv().map(drop),
                };
                let e = e.unwrap_err().to_string();
                assert!(e.contains(end), "{what}: {e}");
                drop(c);
                t.join().unwrap();
            }
        }
    }

    /// The guest's wait looks at its folder between notices: one that came just before such a look
    /// is told from the end of the time, however late it is read.
    #[test]
    fn a_notice_is_told_from_the_end_of_the_time() {
        use std::net::{TcpListener, TcpStream};
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let _b = l.accept().unwrap().0;
        let mut c = Conn::new(a.into(), Duration::from_secs(5)).unwrap();
        let past = Instant::now();
        assert_eq!(c.recv_by(past).unwrap(), None);
        c.remote().wake();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(c.recv_by(past).unwrap(), Some(None));
        assert_eq!(c.recv_by(Instant::now()).unwrap(), None);
    }

    /// An older host names no folder: it is told the protocol, not cut off.
    #[test]
    fn a_hello_without_a_folder_is_read() {
        let mut c = over(&frame(b'j', br#"{"hello":{"protocol":1,"kind":"sync"}}"#));
        let want = Msg::Hello {
            protocol: 1,
            kind: "sync".into(),
            folder: String::new(),
        };
        assert_eq!(c.recv().unwrap(), want);
    }

    fn over(bytes: &[u8]) -> Conn {
        let link = Link {
            reader: Box::new(io::Cursor::new(bytes.to_vec())),
            writer: Box::new(io::sink()),
            close: Box::new(|| ()),
        };
        Conn::new(link, Duration::from_millis(300)).unwrap()
    }

    fn frame(kind: u8, b: &[u8]) -> Vec<u8> {
        let mut v = (b.len() as u32 + 1).to_be_bytes().to_vec();
        v.push(kind);
        v.extend(b);
        v
    }

    #[test]
    fn bad_frames_end_the_link() {
        let deep = [b"[".repeat(100_000), b"]".repeat(100_000)].concat();
        for (what, bytes) in [
            (
                "length",
                u32::MAX
                    .to_be_bytes()
                    .to_vec()
                    .into_iter()
                    .chain(*b"j")
                    .collect(),
            ),
            ("length", vec![0, 0, 0, 0, b'j']),
            (
                "length",
                [&(CHUNK as u32 + 2).to_be_bytes()[..], b"d"].concat(),
            ),
            ("kind", frame(b'x', b"{}")),
            ("message", frame(b'j', b"not json")),
            ("message", frame(b'j', &deep)),
            (
                "message",
                frame(b'j', br#"{"hello":{"protocol":-1,"kind":"sync"}}"#),
            ),
            ("message", frame(b'j', br#"{"shell":{}}"#)),
            ("message", frame(b'j', b"\xff")),
            ("place", frame(b'd', b"x")),
            ("length", frame(b'd', b"")),
            ("closed", frame(b'j', br#"{"end""#)[..8].to_vec()),
        ] {
            let mut c = over(&bytes);
            let e = c.recv().unwrap_err().to_string();
            assert!(e.contains(what), "{what}: {e}");
            assert!(c.check().is_err());
        }
    }

    #[test]
    fn a_body_is_no_longer_than_announced() {
        let end = frame(b'j', br#"{"end":{"ok":true}}"#);
        let mut c = over(&[frame(b'd', b"abc"), frame(b'd', b"de"), end.clone()].concat());
        let mut b = c.body(5);
        assert_eq!(b.piece().unwrap().unwrap(), b"abc");
        assert!(b.finish().unwrap());
        let mut c = over(&[frame(b'd', b"abc"), frame(b'd', b"def"), end].concat());
        assert!(c
            .body(5)
            .finish()
            .unwrap_err()
            .to_string()
            .contains("more file data"));
    }

    #[test]
    fn a_silent_peer_is_given_up() {
        struct Never;
        impl Read for Never {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_secs(600));
                Ok(0)
            }
        }
        impl Write for Never {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_secs(600));
                Err(io::Error::other("no"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let link = Link {
            reader: Box::new(Never),
            writer: Box::new(Never),
            close: Box::new(|| ()),
        };
        let mut c = Conn::new(link, Duration::from_millis(200)).unwrap();
        let t = Instant::now();
        assert!(c
            .recv()
            .unwrap_err()
            .to_string()
            .contains("does not answer"));
        let link = Link {
            reader: Box::new(Never),
            writer: Box::new(Never),
            close: Box::new(|| ()),
        };
        let mut c = Conn::new(link, Duration::from_millis(200)).unwrap();
        let r = (0..64).try_for_each(|_| c.data(&[0; CHUNK]));
        assert!(r.unwrap_err().to_string().contains("does not read"));
        assert!(t.elapsed() < Duration::from_secs(60));
    }

    #[test]
    fn a_wake_is_not_lost() {
        let (a, _b) = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| {
                Ok((
                    std::net::TcpStream::connect(l.local_addr()?)?,
                    l.accept()?.0,
                ))
            })
            .unwrap();
        let mut c = Conn::new(a.into(), Duration::from_secs(5)).unwrap();
        c.remote().wake();
        assert!(c.recv_or_wake(None).unwrap().is_none());
        let r = c.remote();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            r.wake();
        });
        assert!(c.recv_or_wake(None).unwrap().is_none());
    }
}
