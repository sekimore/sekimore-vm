//! The relay of one wire: [`Relay`] copies frames between the connections attached to its two
//! ends, [`Wire`] adds the two listening sockets.
//!
//! Each connection has a reader thread and a writer thread. The reader cuts the stream into
//! frames and queues each one for the other end's current connection; the writer sends what is
//! queued, several frames per write. The queue is per connection, so a replaced connection takes
//! its unsent frames with it (counted as dropped) and the new one starts on a frame boundary.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::Shutdown;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sekimore_vm_proto::frame::{append_frame, Decoder, FrameError, HDR_LEN, KEEPALIVE, MAX_FRAME};

use crate::ready;
use crate::sock::{Listener, Stream};

/// Where the relay reports connects, disconnects and bad frames, one line each.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// How long [`Relay::stop`] waits for its threads. Each one notices within a tick; this is a
/// bound for a machine under load, after which a thread is left to end on its own.
const JOIN_MAX: Duration = Duration::from_secs(2);
/// How often an idle listener looks for a connection and for [`Wire::stop`].
const ACCEPT_POLL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone)]
pub struct Config {
    /// The most frame bytes waiting for one end. Past it, frames for that end are dropped.
    pub queue_max: usize,
    /// How long a frame waits for room when its end's queue is full, before it is dropped and
    /// that end counts as stalled: then frames for it are dropped at once until its writer
    /// makes progress. A short wait absorbs a receiver that is only briefly slower.
    pub stall: Duration,
    /// The most bytes in one write (a frame larger than what is left starts the next write).
    pub batch_max: usize,
    /// How soon a reader or writer that waits on its socket notices that its connection was
    /// replaced or the relay stopped (a read timeout on Unix, a `WSAPoll` timeout on Windows).
    pub tick: Duration,
    /// A connection that was written nothing for this long is sent a keepalive. The guest's
    /// forwarder drops a stream that carried nothing for 3 s.
    pub keepalive: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            queue_max: 1 << 20,
            stall: Duration::from_millis(100),
            batch_max: 256 << 10,
            tick: Duration::from_millis(100),
            keepalive: Duration::from_secs(1),
        }
    }
}

/// One end of the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndStats {
    pub name: String,
    pub connected: bool,
    /// Connections accepted on this end, the current one included.
    pub connects: u64,
    /// Frames of a bad length from this end (each closed its connection).
    pub bad: u64,
}

/// Frames from one end to the other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirStats {
    /// Frames written to the other end.
    pub frames: u64,
    /// Their bytes, without the length headers.
    pub bytes: u64,
    /// Writes they took (several frames per write when they queue up).
    pub writes: u64,
    /// Frames lost: the other end was not connected, its queue was full, or its connection failed
    /// or was replaced before they were written.
    pub dropped: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    /// [`crate::A`] and [`crate::B`].
    pub ends: [EndStats; 2],
    /// `dirs[A]` is A to B, `dirs[B]` is B to A.
    pub dirs: [DirStats; 2],
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

/// The frames waiting for one connection, bounded in bytes.
#[derive(Default)]
struct Queue {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
    closed: bool,
    /// A frame waited for room in vain; cleared when the writer takes frames.
    stalled: bool,
}

impl Queue {
    fn fits(&self, len: usize, max: usize) -> bool {
        self.bytes + len <= max
    }

    /// Queues `f` unless that would pass `max` bytes or the connection is closed.
    fn push(&mut self, f: &[u8], max: usize) -> bool {
        if self.closed || !self.fits(f.len(), max) {
            return false;
        }
        self.bytes += f.len();
        self.frames.push_back(f.to_vec());
        true
    }

    /// Moves frames into `batch` (with their headers) up to `max` bytes, at least one. Returns the
    /// frames and their bytes.
    fn take(&mut self, batch: &mut Vec<u8>, max: usize) -> (u64, u64) {
        let (mut n, mut bytes) = (0u64, 0u64);
        self.stalled = false;
        while let Some(f) = self.frames.front() {
            if n > 0 && batch.len() + HDR_LEN + f.len() > max {
                break;
            }
            let f = self.frames.pop_front().expect("front exists");
            self.bytes -= f.len();
            append_frame(batch, &f);
            n += 1;
            bytes += f.len() as u64;
        }
        (n, bytes)
    }

    /// Closes the queue; returns the frames it still held.
    fn close(&mut self) -> u64 {
        self.closed = true;
        let n = self.frames.len() as u64;
        self.frames.clear();
        self.bytes = 0;
        n
    }
}

/// Connections after this many on an end are logged only at powers of two: a guest that
/// reconnects or sends bad frames in a loop cannot fill the daemon's log. The counters count all.
const LOG_FIRST: u64 = 10;

/// One accepted connection on an end.
struct Link {
    /// Its number on the end (1 for the first), for [`Link::logged`].
    seq: u64,
    stream: Stream,
    queue: Mutex<Queue>,
    /// Frames were queued (the writer waits on it).
    ready: Condvar,
    /// The writer took frames (a reader with a full queue waits on it).
    room: Condvar,
}

impl Link {
    fn logged(&self) -> bool {
        self.seq <= LOG_FIRST || self.seq.is_power_of_two()
    }

    /// Queues `f`: waits up to `stall` for room unless this end is already stalled. Returns
    /// whether it was queued.
    fn push(&self, f: &[u8], max: usize, stall: Duration) -> bool {
        let mut q = lock(&self.queue);
        if !q.closed && !q.stalled && !q.fits(f.len(), max) {
            let end = Instant::now() + stall;
            while !q.closed && !q.fits(f.len(), max) {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    q.stalled = true;
                    break;
                }
                q = self
                    .room
                    .wait_timeout(q, left)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
        let ok = q.push(f, max);
        drop(q);
        if ok {
            self.ready.notify_one();
        }
        ok
    }

    fn closed(&self) -> bool {
        lock(&self.queue).closed
    }

    /// Closes the link and shuts its socket down, which wakes its reader and writer. Returns the
    /// frames that were still queued.
    fn close(&self) -> u64 {
        let n = lock(&self.queue).close();
        self.ready.notify_all();
        self.room.notify_all();
        let _ = self.stream.shutdown(Shutdown::Both);
        n
    }
}

#[derive(Default)]
struct Counters {
    frames: AtomicU64,
    bytes: AtomicU64,
    writes: AtomicU64,
    dropped: AtomicU64,
}

struct End {
    name: String,
    current: Mutex<Option<Arc<Link>>>,
    connects: AtomicU64,
    bad: AtomicU64,
}

struct Shared {
    ends: [End; 2],
    /// `dirs[i]`: frames from end `i` to the other end.
    dirs: [Counters; 2],
    cfg: Config,
    log: Log,
    /// Under the lock, so that no connection is attached once [`Relay::stop`] has begun.
    threads: Mutex<(bool, Vec<JoinHandle<()>>)>,
}

impl Shared {
    fn log(&self, msg: &str) {
        (self.log)(msg)
    }

    fn current(&self, end: usize) -> Option<Arc<Link>> {
        lock(&self.ends[end].current).clone()
    }

    /// Queues a frame from `end` for the other end, or drops it.
    fn forward(&self, end: usize, f: &[u8]) {
        if f.is_empty() {
            // a keepalive: it kept this end's stream alive, and goes no further
            return;
        }
        let queued = match self.current(1 - end) {
            Some(dst) => dst.push(f, self.cfg.queue_max, self.cfg.stall),
            None => false,
        };
        if !queued {
            self.dirs[end].dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Ends `link` on `end`: no longer current (unless already replaced), closed, its unsent
    /// frames counted as dropped.
    fn detach(&self, end: usize, link: &Arc<Link>) {
        let was_current = {
            let mut cur = lock(&self.ends[end].current);
            let is = cur.as_ref().is_some_and(|c| Arc::ptr_eq(c, link));
            if is {
                *cur = None;
            }
            is
        };
        let lost = link.close();
        self.dirs[1 - end]
            .dropped
            .fetch_add(lost, Ordering::Relaxed);
        if was_current && link.logged() {
            self.log(&format!("{} disconnected", self.ends[end].name));
        }
    }

    fn read_loop(&self, end: usize, link: &Arc<Link>, mut r: Stream) {
        let name = &self.ends[end].name;
        let mut dec = Decoder::new(self.cfg.batch_max);
        'conn: loop {
            match dec.fill(&mut r) {
                Ok(0) => {
                    if dec.buffered() > 0 && !link.closed() && link.logged() {
                        self.log(&format!(
                            "{name}: the stream ended inside a frame ({} bytes)",
                            dec.buffered()
                        ));
                    }
                    break;
                }
                Ok(_) => {}
                Err(e) if is_timeout(&e) => {
                    if link.closed() {
                        break;
                    }
                    if let Err(e) = ready::wait(&r, false, self.cfg.tick) {
                        if link.logged() {
                            self.log(&format!("{name}: wait: {e}"));
                        }
                        break;
                    }
                    continue;
                }
                Err(e) => {
                    if !link.closed() && link.logged() {
                        self.log(&format!("{name}: read: {e}"));
                    }
                    break;
                }
            }
            loop {
                match dec.next_frame() {
                    Ok(Some(f)) => self.forward(end, f),
                    Ok(None) => break,
                    Err(e @ FrameError::Length(_)) => {
                        self.ends[end].bad.fetch_add(1, Ordering::Relaxed);
                        if link.logged() {
                            self.log(&format!("{name}: {e}; closing"));
                        }
                        break 'conn;
                    }
                    Err(FrameError::Io(e)) => {
                        if link.logged() {
                            self.log(&format!("{name}: {e}"));
                        }
                        break 'conn;
                    }
                }
            }
            if link.closed() {
                break;
            }
        }
        self.detach(end, link);
    }

    fn write_loop(&self, end: usize, link: &Arc<Link>, mut w: Stream) {
        let dir = &self.dirs[1 - end];
        let mut batch = Vec::with_capacity(self.cfg.batch_max + HDR_LEN + MAX_FRAME);
        // each connection has its own writer, so an end that does not read delays only its own
        // keepalives, never the other end's
        let mut last = Instant::now();
        loop {
            batch.clear();
            let (n, bytes) = {
                let mut q = lock(&link.queue);
                while q.frames.is_empty() && !q.closed {
                    let left =
                        (last + self.cfg.keepalive).saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    q = link
                        .ready
                        .wait_timeout(q, left)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                if q.closed {
                    break;
                }
                if q.frames.is_empty() {
                    batch.extend_from_slice(&KEEPALIVE);
                    (0, 0)
                } else {
                    q.take(&mut batch, self.cfg.batch_max)
                }
            };
            link.room.notify_all();
            match self.send_all(&mut w, &batch, link) {
                Ok(()) => {
                    last = Instant::now();
                    if n > 0 {
                        dir.frames.fetch_add(n, Ordering::Relaxed);
                        dir.bytes.fetch_add(bytes, Ordering::Relaxed);
                        dir.writes.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(e) => {
                    dir.dropped.fetch_add(n, Ordering::Relaxed);
                    if !link.closed() && link.logged() {
                        self.log(&format!("{}: write: {e}", self.ends[end].name));
                    }
                    break;
                }
            }
        }
        self.detach(end, link);
    }

    /// Writes all of `buf`, waiting a tick at a time while the peer does not read; gives up
    /// once `link` is closed (replaced or stopped).
    fn send_all(&self, w: &mut Stream, buf: &[u8], link: &Link) -> io::Result<()> {
        let mut off = 0;
        while off < buf.len() {
            match w.write(&buf[off..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => off += n,
                Err(e) if is_timeout(&e) => {
                    if link.closed() {
                        return Err(io::Error::other("connection closed"));
                    }
                    ready::wait(w, true, self.cfg.tick)?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// The relay of one wire, without sockets of its own: connections are handed to it with
/// [`Relay::attach`]. Cloning shares the relay.
#[derive(Clone)]
pub struct Relay {
    sh: Arc<Shared>,
}

impl Relay {
    /// `names`: the ends in logs and [`Stats`], [`crate::A`] first.
    pub fn new(names: [&str; 2], cfg: Config, log: Log) -> Relay {
        let end = |n: &str| End {
            name: n.into(),
            current: Mutex::new(None),
            connects: AtomicU64::new(0),
            bad: AtomicU64::new(0),
        };
        Relay {
            sh: Arc::new(Shared {
                ends: [end(names[0]), end(names[1])],
                dirs: Default::default(),
                cfg,
                log,
                threads: Mutex::new((false, Vec::new())),
            }),
        }
    }

    /// Makes `s` the connection of `end` ([`crate::A`] or [`crate::B`]); an earlier connection
    /// on that end is closed. Refused once the relay is stopped.
    pub fn attach(&self, end: usize, s: Stream) -> io::Result<()> {
        assert!(end < 2, "a wire has two ends");
        let sh = &self.sh;
        let r = s.try_clone()?;
        let w = s.try_clone()?;
        for h in [&s, &r, &w] {
            ready::prepare(h, sh.cfg.tick)?;
        }
        let mut t = lock(&sh.threads);
        if t.0 {
            return Err(io::Error::other("the relay is stopped"));
        }
        let n = sh.ends[end].connects.fetch_add(1, Ordering::Relaxed) + 1;
        let link = Arc::new(Link {
            seq: n,
            stream: s,
            queue: Mutex::new(Queue::default()),
            ready: Condvar::new(),
            room: Condvar::new(),
        });
        let old = lock(&sh.ends[end].current).replace(link.clone());
        if let Some(old) = old {
            let lost = old.close();
            sh.dirs[1 - end].dropped.fetch_add(lost, Ordering::Relaxed);
        }
        if link.logged() {
            let more = if n == LOG_FIRST {
                "; later connections are logged at powers of two"
            } else {
                ""
            };
            sh.log(&format!("{} connected (#{n}){more}", sh.ends[end].name));
        }
        t.1.retain(|h| !h.is_finished());
        let (s1, l1) = (sh.clone(), link.clone());
        let reader = std::thread::Builder::new().spawn(move || s1.read_loop(end, &l1, r));
        let (s2, l2) = (sh.clone(), link.clone());
        let writer = reader.and_then(|h| {
            t.1.push(h);
            std::thread::Builder::new().spawn(move || s2.write_loop(end, &l2, w))
        });
        match writer {
            Ok(h) => {
                t.1.push(h);
                Ok(())
            }
            Err(e) => {
                // a reader that did start ends once its link is closed
                sh.detach(end, &link);
                Err(io::Error::new(
                    e.kind(),
                    format!("starting its threads: {e}"),
                ))
            }
        }
    }

    /// Threads of this relay that have not ended yet (two per live connection), for tests.
    #[doc(hidden)]
    pub fn live_threads(&self) -> usize {
        lock(&self.sh.threads)
            .1
            .iter()
            .filter(|h| !h.is_finished())
            .count()
    }

    pub fn stats(&self) -> Stats {
        let sh = &self.sh;
        let end = |i: usize| EndStats {
            name: sh.ends[i].name.clone(),
            connected: lock(&sh.ends[i].current).is_some(),
            connects: sh.ends[i].connects.load(Ordering::Relaxed),
            bad: sh.ends[i].bad.load(Ordering::Relaxed),
        };
        let dir = |i: usize| DirStats {
            frames: sh.dirs[i].frames.load(Ordering::Relaxed),
            bytes: sh.dirs[i].bytes.load(Ordering::Relaxed),
            writes: sh.dirs[i].writes.load(Ordering::Relaxed),
            dropped: sh.dirs[i].dropped.load(Ordering::Relaxed),
        };
        Stats {
            ends: [end(0), end(1)],
            dirs: [dir(0), dir(1)],
        }
    }

    /// Closes both ends and waits (up to 2 s) for their threads. Nothing attaches afterwards.
    pub fn stop(&self) {
        let sh = &self.sh;
        let handles = {
            let mut t = lock(&sh.threads);
            t.0 = true;
            std::mem::take(&mut t.1)
        };
        for end in 0..2 {
            let cur = sh.current(end);
            if let Some(l) = cur {
                sh.detach(end, &l);
            }
        }
        join_within(handles, JOIN_MAX);
    }
}

/// Joins the threads that finish within `d`; the others are left to end on their own.
fn join_within(handles: Vec<JoinHandle<()>>, d: Duration) {
    let end = Instant::now() + d;
    let mut left = handles;
    loop {
        let (done, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(|h| h.is_finished());
        for h in done {
            let _ = h.join();
        }
        left = rest;
        if left.is_empty() || Instant::now() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A relay with its two listening sockets: the daemon names them, each guest's connection arrives
/// on its own. Stopped (and its socket files removed) by [`Wire::stop`] or when dropped.
pub struct Wire {
    relay: Relay,
    paths: [PathBuf; 2],
    stop: Arc<AtomicBool>,
    listeners: Vec<JoinHandle<()>>,
}

impl Wire {
    /// Listens on `paths` (a stale socket file there is replaced) and starts the relay. `names`
    /// and `paths`: [`crate::A`] first.
    pub fn start(paths: [PathBuf; 2], names: [&str; 2], cfg: Config, log: Log) -> io::Result<Wire> {
        let mut bound = Vec::new();
        for p in &paths {
            let r = remove_socket(p)
                .and_then(|()| Listener::bind(p))
                .and_then(|l| l.set_nonblocking(true).map(|()| l));
            match r {
                Ok(l) => bound.push(l),
                Err(e) => {
                    for q in &paths[..bound.len()] {
                        let _ = remove_socket(q);
                    }
                    return Err(io::Error::new(e.kind(), format!("{}: {e}", p.display())));
                }
            }
        }
        let relay = Relay::new(names, cfg, log);
        let stop = Arc::new(AtomicBool::new(false));
        let listeners = bound
            .into_iter()
            .enumerate()
            .map(|(end, l)| {
                let (relay, stop) = (relay.clone(), stop.clone());
                std::thread::spawn(move || accept_loop(end, &l, &relay, &stop))
            })
            .collect();
        Ok(Wire {
            relay,
            paths,
            stop,
            listeners,
        })
    }

    pub fn stats(&self) -> Stats {
        self.relay.stats()
    }

    /// See [`Relay::live_threads`].
    #[doc(hidden)]
    pub fn live_threads(&self) -> usize {
        self.relay.live_threads()
    }

    /// Both listeners still accept.
    pub fn listening(&self) -> bool {
        !self.stop.load(Ordering::SeqCst) && self.listeners.iter().all(|h| !h.is_finished())
    }

    /// Stops listening, closes both ends and removes the socket files.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for h in self.listeners.drain(..) {
            let _ = h.join();
        }
        self.relay.stop();
        for p in &self.paths {
            let _ = remove_socket(p);
        }
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(end: usize, l: &Listener, relay: &Relay, stop: &AtomicBool) {
    let name = &relay.sh.ends[end].name;
    let (mut accept_errs, mut attach_errs) = (Repeats::default(), Repeats::default());
    while !stop.load(Ordering::SeqCst) {
        match l.accept() {
            Ok((s, _)) => {
                accept_errs.reset();
                match relay.attach(end, s) {
                    Ok(()) => attach_errs.reset(),
                    Err(e) => {
                        if let Some(n) = attach_errs.hit() {
                            relay.sh.log(&format!("{name}: attach: {e}{n}"));
                        }
                    }
                }
            }
            Err(e) if is_timeout(&e) => std::thread::sleep(ACCEPT_POLL),
            Err(e) => {
                // EMFILE and the like repeat on every try: log the 1st, 2nd, 4th, ...
                if let Some(n) = accept_errs.hit() {
                    relay.sh.log(&format!("{name}: accept: {e}{n}"));
                }
                std::thread::sleep(ACCEPT_POLL * 5);
            }
        }
    }
}

/// Counts an error that repeats; says when to log it: the 1st, 2nd, 4th, 8th, ... time.
#[derive(Default)]
struct Repeats(u64);

impl Repeats {
    /// One more; `Some(suffix)` when this one is to be logged.
    fn hit(&mut self) -> Option<String> {
        self.0 += 1;
        match self.0 {
            1 => Some(String::new()),
            n if n.is_power_of_two() => Some(format!(" ({n} times in a row)")),
            _ => None,
        }
    }
    fn reset(&mut self) {
        self.0 = 0;
    }
}

/// Removes a socket file left by an earlier run (after a crash too). Not Lstat first: how Windows
/// reports a socket file varies.
fn remove_socket(p: &std::path::Path) -> io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_is_bounded_in_bytes_and_refuses_once_closed() {
        let mut q = Queue::default();
        assert!(q.push(&[1u8; 600], 1000));
        assert!(!q.push(&[2u8; 600], 1000), "over the bound");
        assert!(q.push(&[3u8; 400], 1000), "exactly the bound");
        assert_eq!(q.bytes, 1000);
        assert_eq!(q.close(), 2);
        assert_eq!(q.bytes, 0);
        assert!(!q.push(&[4u8; 14], 1000));
    }

    #[test]
    fn a_batch_takes_whole_frames_up_to_its_bound_and_at_least_one() {
        let mut q = Queue::default();
        for i in 0..5u8 {
            assert!(q.push(&[i; 100], usize::MAX));
        }
        let mut b = Vec::new();
        // two frames with headers are 208 bytes; a third would pass 300
        assert_eq!(q.take(&mut b, 300), (2, 200));
        assert_eq!(b.len(), 208);
        assert_eq!(&b[..4], &100u32.to_be_bytes());
        assert_eq!(b[4], 0);
        assert_eq!(b[108], 1);
        // a bound smaller than one frame still moves one
        b.clear();
        assert_eq!(q.take(&mut b, 10), (1, 100));
        assert_eq!(q.bytes, 200);
    }

    #[test]
    fn a_repeating_error_is_logged_at_powers_of_two_and_again_after_a_success() {
        let mut r = Repeats::default();
        let logged: Vec<u64> = (1..=40).filter(|_| r.hit().is_some()).collect();
        assert_eq!(logged, [1, 2, 4, 8, 16, 32]);
        r.reset();
        assert_eq!(r.hit().as_deref(), Some(""));
        assert_eq!(r.hit().as_deref(), Some(" (2 times in a row)"));
    }

    #[test]
    fn join_within_gives_up_on_a_thread_that_does_not_end() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let stuck = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let quick = std::thread::spawn(|| {});
        let t0 = Instant::now();
        join_within(vec![stuck, quick], Duration::from_millis(100));
        assert!(t0.elapsed() < Duration::from_secs(2));
        drop(tx);
    }
}
