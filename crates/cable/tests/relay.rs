//! The relay with two socketpair "guests", one per end, pushing frames through it (Unix: std has
//! socketpairs there). The listening sockets are tested in `wire.rs` on every system.
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sekimore_vm_cable::{Config, Relay, Stats, A, B};
use sekimore_vm_proto::frame::{append_frame, Decoder, KEEPALIVE, MAX_FRAME, MIN_FRAME};

/// A small deterministic generator (xorshift), so the tests need no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// The edge sizes, then random ones; each frame starts with its index.
fn frames(rng: &mut Rng, n: usize) -> Vec<Vec<u8>> {
    let edges = [
        MIN_FRAME,
        MIN_FRAME + 1,
        60,
        1514,
        1518,
        9014,
        MAX_FRAME - 1,
        MAX_FRAME,
    ];
    (0..n)
        .map(|i| {
            let size = if i < edges.len() {
                edges[i]
            } else if rng.below(20) == 0 {
                MIN_FRAME + rng.below(MAX_FRAME - MIN_FRAME + 1)
            } else {
                MIN_FRAME + rng.below(3000)
            };
            let mut f: Vec<u8> = (0..size).map(|_| rng.next() as u8).collect();
            f[..4].copy_from_slice(&(i as u32).to_be_bytes());
            f
        })
        .collect()
}

fn encode(fs: &[Vec<u8>]) -> Vec<u8> {
    let mut all = Vec::new();
    for f in fs {
        append_frame(&mut all, f);
    }
    all
}

/// Writes `bytes` in random pieces, tiny ones among them, so headers and frames straddle writes.
fn write_chopped(mut w: &UnixStream, rng: &mut Rng, bytes: &[u8]) {
    let mut rest = bytes;
    while !rest.is_empty() {
        let k = if rng.below(4) == 0 {
            1 + rng.below(rest.len().min(7))
        } else {
            1 + rng.below(rest.len().min(70000))
        };
        w.write_all(&rest[..k]).unwrap();
        rest = &rest[k..];
    }
}

/// Reads `n` frames (20 s at most).
fn read_n(mut r: &UnixStream, n: usize) -> Vec<Vec<u8>> {
    r.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut d = Decoder::new(0);
    let mut got = Vec::new();
    while got.len() < n {
        while let Some(f) = d.next_frame().unwrap() {
            if !f.is_empty() {
                // not a keepalive
                got.push(f.to_vec());
            }
        }
        if got.len() >= n {
            break;
        }
        let k = d
            .fill(&mut r)
            .unwrap_or_else(|e| panic!("after {} frames: {e}", got.len()));
        assert!(k > 0, "closed after {} of {n} frames", got.len());
    }
    got
}

/// Reads frames until nothing comes for `quiet`.
fn read_all(mut r: &UnixStream, quiet: Duration) -> Vec<Vec<u8>> {
    // the relay's keepalives keep coming: quiet means no frame, not no byte
    r.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let mut d = Decoder::new(0);
    let mut got = Vec::new();
    let mut last = Instant::now();
    loop {
        while let Some(f) = d.next_frame().unwrap() {
            if !f.is_empty() {
                // not a keepalive
                got.push(f.to_vec());
                last = Instant::now();
            }
        }
        match d.fill(&mut r) {
            Ok(0) => return got,
            Ok(_) => {}
            Err(_) if last.elapsed() >= quiet => return got,
            Err(_) => {}
        }
    }
}

fn same(dir: &str, want: &[Vec<u8>], got: &[Vec<u8>]) {
    assert_eq!(got.len(), want.len(), "{dir}: frame count");
    for (i, (w, g)) in want.iter().zip(got).enumerate() {
        assert!(
            w == g,
            "{dir}: frame {i} differs ({} vs {})",
            g.len(),
            w.len()
        );
    }
}

/// The end of the stream (or a reset) within 5 s: the relay closed this connection. Nothing may
/// arrive before it.
fn closed_by_relay(mut c: &UnixStream) -> bool {
    // macOS refuses setsockopt (EINVAL) once the peer has closed: closed, then
    if c.set_read_timeout(Some(Duration::from_secs(5))).is_err() {
        return true;
    }
    let mut b = [0u8; 1];
    match c.read(&mut b) {
        Ok(0) => true,
        Ok(_) => false,
        Err(e) => !matches!(
            e.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
    }
}

fn wait_for(what: &str, r: &Relay, f: impl Fn(&Stats) -> bool) -> Stats {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let s = r.stats();
        if f(&s) {
            return s;
        }
        assert!(Instant::now() < end, "timeout waiting for {what}: {s:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct Lines(Arc<Mutex<Vec<String>>>);

fn relay(cfg: Config) -> (Relay, Lines) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let l2 = lines.clone();
    let r = Relay::new(
        ["gw", "zone"],
        cfg,
        Arc::new(move |m: &str| l2.lock().unwrap().push(m.to_string())),
    );
    (r, Lines(lines))
}

/// A guest: its end of a socketpair, the other attached to the relay.
fn guest(r: &Relay, end: usize) -> UnixStream {
    let (g, h) = UnixStream::pair().unwrap();
    r.attach(end, h).unwrap();
    g
}

#[test]
fn frames_cross_both_ways_whole_and_in_order_with_counters() {
    let (r, _) = relay(Config::default());
    let (a, b) = (guest(&r, A), guest(&r, B));
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (fa, fb) = (frames(&mut rng, 3000), frames(&mut rng, 3000));
    let (ea, eb) = (encode(&fa), encode(&fb));
    std::thread::scope(|s| {
        s.spawn(|| write_chopped(&a, &mut Rng(3), &ea));
        s.spawn(|| write_chopped(&b, &mut Rng(5), &eb));
        let got_a = s.spawn(|| read_n(&a, fb.len()));
        same("gw->zone", &fa, &read_n(&b, fa.len()));
        same("zone->gw", &fb, &got_a.join().unwrap());
    });
    let s = wait_for("counters", &r, |s| {
        s.dirs[A].frames == fa.len() as u64 && s.dirs[B].frames == fb.len() as u64
    });
    let bytes = |fs: &[Vec<u8>]| fs.iter().map(|f| f.len() as u64).sum::<u64>();
    assert_eq!(s.dirs[A].bytes, bytes(&fa));
    assert_eq!(s.dirs[B].bytes, bytes(&fb));
    assert!(s.dirs[A].writes >= 1 && s.dirs[A].writes <= fa.len() as u64);
    assert_eq!(s.dirs[A].dropped + s.dirs[B].dropped, 0);
    assert!(s
        .ends
        .iter()
        .all(|e| e.connected && e.connects == 1 && e.bad == 0));
    assert_eq!(
        (s.ends[A].name.as_str(), s.ends[B].name.as_str()),
        ("gw", "zone")
    );
    r.stop();
    let s = r.stats();
    assert!(!s.ends[A].connected && !s.ends[B].connected);
}

#[test]
fn a_bad_length_or_garbage_closes_only_that_end() {
    let mut garbage = vec![0xffu8; 64];
    garbage[..4].copy_from_slice(b"GET ");
    let cases: Vec<Vec<u8>> = [1u32, 13, 65536, u32::MAX]
        .iter()
        .map(|n| {
            let mut v = n.to_be_bytes().to_vec();
            v.extend([0u8; 64]);
            v
        })
        .chain([garbage])
        .collect();
    for (i, bad) in cases.iter().enumerate() {
        let (r, lines) = relay(Config::default());
        let (a, b) = (guest(&r, A), guest(&r, B));
        // a good frame first: it still arrives
        let good = frames(&mut Rng(9), 3);
        let mut s = encode(&good);
        s.extend(bad);
        (&a).write_all(&s).unwrap();
        same("before the bad frame", &good, &read_n(&b, 3));
        assert!(closed_by_relay(&a), "case {i}: gw still open");
        let st = wait_for("bad counted", &r, |s| {
            s.ends[A].bad == 1 && !s.ends[A].connected && s.ends[B].connected
        });
        assert_eq!(st.ends[B].bad, 0);
        assert!(lines
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("closing")));
        // the zone keeps its connection; a new gw connection works
        let a2 = guest(&r, A);
        let f = frames(&mut Rng(11), 10);
        write_chopped(&b, &mut Rng(1), &encode(&f));
        same("zone->new gw", &f, &read_n(&a2, f.len()));
        r.stop();
    }
}

#[test]
fn a_stream_that_ends_inside_a_frame_forwards_nothing_of_it() {
    let (r, _) = relay(Config::default());
    let (a, b) = (guest(&r, A), guest(&r, B));
    let mut s = encode(&frames(&mut Rng(2), 1));
    s.extend(&encode(&frames(&mut Rng(4), 1))[..10]);
    (&a).write_all(&s).unwrap();
    drop(a);
    wait_for("gw gone", &r, |s| !s.ends[A].connected);
    assert_eq!(read_all(&b, Duration::from_millis(300)).len(), 1);
    let s = r.stats();
    assert_eq!((s.dirs[A].frames, s.ends[A].bad), (1, 0));
    r.stop();
}

#[test]
fn a_reconnecting_end_replaces_the_old_one_mid_stream_on_a_frame_boundary() {
    let (r, _) = relay(Config::default());
    let (a1, b) = (guest(&r, A), guest(&r, B));
    // half a frame on the old connection, then the forwarder reconnects
    let f = frames(&mut Rng(7), 50);
    let e = encode(&f);
    (&a1).write_all(&e[..e.len() / 2 + 3]).unwrap();
    let a2 = guest(&r, A);
    assert!(closed_by_relay(&a1), "old gw connection still open");
    wait_for("two gw connects", &r, |s| {
        s.ends[A].connects == 2 && s.ends[A].connected
    });
    // whatever whole frames the old connection delivered come first; then the new stream, whole
    let before = read_all(&b, Duration::from_millis(300));
    same("old gw, whole frames", &f[..before.len()], &before);
    let g = frames(&mut Rng(8), 50);
    write_chopped(&a2, &mut Rng(3), &encode(&g));
    same("new gw->zone", &g, &read_n(&b, g.len()));
    write_chopped(&b, &mut Rng(4), &encode(&g));
    same("zone->new gw", &g, &read_n(&a2, g.len()));
    let s = r.stats();
    assert_eq!(s.ends[A].bad + s.ends[B].bad, 0);
    r.stop();
}

#[test]
fn a_reconnecting_receiver_gets_no_partial_batch_from_the_old_connection() {
    // the zone stops reading, frames pile up for it; it reconnects; the new connection must get
    // whole frames only, starting with the first frame sent after the reconnect
    let (r, _) = relay(Config {
        queue_max: 64 << 10,
        ..Config::default()
    });
    let (a, _b1) = (guest(&r, A), guest(&r, B));
    let big: Vec<Vec<u8>> = (0..200).map(|i| vec![i as u8; 9000]).collect();
    (&a).write_all(&encode(&big)).unwrap();
    wait_for("the zone's queue full", &r, |s| s.dirs[A].dropped > 0);
    let b2 = guest(&r, B);
    wait_for("zone back", &r, |s| s.ends[B].connects == 2);
    let g = frames(&mut Rng(12), 20);
    // the rest of the big frames may still come first, but only whole ones. Read while the gw
    // writes: a zone that does not read would have them dropped (macOS socket buffers are small)
    let got = std::thread::scope(|sc| {
        let rd = sc.spawn(|| read_all(&b2, Duration::from_secs(1)));
        (&a).write_all(&encode(&g)).unwrap();
        rd.join().unwrap()
    });
    assert!(got.len() >= g.len(), "{} frames", got.len());
    let (old, new) = got.split_at(got.len() - g.len());
    same("after reconnect", &g, new);
    for f in old {
        assert!(
            f.len() == 9000 && f.iter().all(|&x| x == f[0]),
            "a cut frame"
        );
    }
    let s = r.stats();
    assert_eq!(
        s.dirs[A].frames + s.dirs[A].dropped,
        (big.len() + g.len()) as u64,
        "{s:?}"
    );
    r.stop();
}

#[test]
fn frames_with_the_other_end_absent_are_dropped_and_counted() {
    let (r, _) = relay(Config::default());
    // no end at all
    let s = r.stats();
    assert!(!s.ends[A].connected && !s.ends[B].connected && s.ends[A].connects == 0);
    let a = guest(&r, A);
    write_chopped(&a, &mut Rng(2), &encode(&frames(&mut Rng(7), 50)));
    wait_for("dropped", &r, |s| s.dirs[A].dropped == 50);
    assert_eq!(r.stats().dirs[A].frames, 0);
    // the zone comes: traffic flows again
    let b = guest(&r, B);
    let f = frames(&mut Rng(5), 10);
    write_chopped(&a, &mut Rng(2), &encode(&f));
    same("gw->zone", &f, &read_n(&b, f.len()));
    // both go away: the relay waits, counters stay
    drop((a, b));
    let s = wait_for("both gone", &r, |s| {
        !s.ends[A].connected && !s.ends[B].connected
    });
    assert_eq!((s.dirs[A].frames, s.dirs[A].dropped), (10, 50));
    r.stop();
    assert!(r.attach(A, UnixStream::pair().unwrap().0).is_err());
}

#[test]
fn a_stalled_end_costs_bounded_memory_frames_beyond_are_dropped_and_counted() {
    let queue_max = 32 << 10;
    let (r, _) = relay(Config {
        queue_max,
        ..Config::default()
    });
    let (a, b) = (guest(&r, A), guest(&r, B));
    // the zone does not read: more than its socket buffer and the queue can hold
    let n = 4000;
    let f: Vec<Vec<u8>> = (0..n)
        .map(|i| {
            let mut v = vec![0u8; 1500];
            v[..4].copy_from_slice(&(i as u32).to_be_bytes());
            v
        })
        .collect();
    (&a).write_all(&encode(&f)).unwrap();
    let s = wait_for("drops", &r, |s| s.dirs[A].dropped > 0);
    assert!(s.ends[A].connected && s.ends[B].connected, "nobody closed");
    // the gw is not held up: traffic the other way still flows
    let back = frames(&mut Rng(3), 5);
    (&b).write_all(&encode(&back)).unwrap();
    same("zone->gw while stalled", &back, &read_n(&a, back.len()));
    // the zone reads again: it gets a subsequence of what was sent, in order, and every frame
    // is either delivered or counted as dropped
    let got = read_all(&b, Duration::from_millis(500));
    let s = wait_for("settled", &r, |s| {
        s.dirs[A].frames + s.dirs[A].dropped == n as u64
    });
    assert_eq!(got.len() as u64, s.dirs[A].frames);
    let idx: Vec<u32> = got
        .iter()
        .map(|g| u32::from_be_bytes(g[..4].try_into().unwrap()))
        .collect();
    assert!(idx.windows(2).all(|w| w[0] < w[1]), "out of order");
    for g in &got {
        let i = u32::from_be_bytes(g[..4].try_into().unwrap()) as usize;
        assert_eq!(g, &f[i]);
    }
    assert!(s.dirs[A].dropped > 0);
    r.stop();
}

#[test]
fn stop_returns_with_a_stalled_end() {
    let (r, _) = relay(Config {
        queue_max: 16 << 10,
        ..Config::default()
    });
    let (a, _b) = (guest(&r, A), guest(&r, B));
    let f: Vec<Vec<u8>> = (0..2000).map(|_| vec![0u8; 1500]).collect();
    (&a).write_all(&encode(&f)).unwrap();
    wait_for("drops", &r, |s| s.dirs[A].dropped > 0);
    let t0 = Instant::now();
    r.stop();
    assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
    assert!(closed_by_relay(&a));
}

#[test]
fn a_flood_of_connects_leaves_one_connection_per_end() {
    let (r, lines) = relay(Config::default());
    let mut old = Vec::new();
    for _ in 0..200 {
        old.push(guest(&r, A));
    }
    let b = guest(&r, B);
    let s = r.stats();
    assert_eq!(s.ends[A].connects, 200);
    for c in &old[..199] {
        assert!(closed_by_relay(c));
    }
    let f = frames(&mut Rng(1), 5);
    (&old[199]).write_all(&encode(&f)).unwrap();
    same("last gw->zone", &f, &read_n(&b, f.len()));
    r.stop();
    // the log stays small: the first ten connects, then powers of two (16, 32, 64, 128)
    let connected = lines
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.starts_with("gw connected"))
        .count();
    assert_eq!(connected, 14);
}

fn fast_keepalive() -> Config {
    Config {
        keepalive: Duration::from_millis(50),
        ..Config::default()
    }
}

/// Arrival times of the relay's records on `c` for `d`; every byte must belong to a keepalive.
fn keepalives_for(mut c: &UnixStream, d: Duration) -> Vec<Instant> {
    c.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
    let end = Instant::now() + d;
    let mut times = Vec::new();
    let mut pending = 0usize;
    let mut b = [0u8; 4096];
    while Instant::now() < end {
        match c.read(&mut b) {
            Ok(0) => panic!("closed"),
            Ok(n) => {
                assert!(b[..n].iter().all(|&x| x == 0), "a frame, not a keepalive");
                pending += n;
                while pending >= 4 {
                    pending -= 4;
                    times.push(Instant::now());
                }
            }
            Err(_) => {}
        }
    }
    times
}

#[test]
fn an_idle_end_is_sent_keepalives_and_is_never_dropped() {
    let (r, _) = relay(fast_keepalive());
    let a = guest(&r, A);
    // alone and quiet: the relay keeps writing keepalives and keeps the connection
    // TEMPORARY: the machine's own timer next to the relay's
    let ctl = std::thread::spawn(|| {
        let (m, c) = (std::sync::Mutex::new(()), std::sync::Condvar::new());
        let end = Instant::now() + Duration::from_millis(600);
        let mut v = Vec::new();
        while Instant::now() < end {
            let t = Instant::now();
            let _ = c.wait_timeout(m.lock().unwrap(), Duration::from_millis(50)).unwrap();
            v.push(t.elapsed().as_millis());
        }
        v
    });
    let t = keepalives_for(&a, Duration::from_millis(600));
    let gaps: Vec<u128> = t.windows(2).map(|w| (w[1] - w[0]).as_millis()).collect();
    panic!("MEASURE relay gaps {gaps:?}; a bare 50 ms condvar wait took {:?}", ctl.join().unwrap());
    #[allow(unreachable_code)]
    let s = r.stats();
    assert!(s.ends[A].connected && s.ends[A].connects == 1);
    assert_eq!(
        (s.dirs[B].frames, s.dirs[B].writes, s.dirs[B].dropped),
        (0, 0, 0)
    );
    r.stop();
}

#[test]
fn keepalives_from_a_guest_are_consumed_not_forwarded_or_counted() {
    let (r, _) = relay(Config::default());
    // with the other end absent they are not dropped frames either
    let a = guest(&r, A);
    for _ in 0..50 {
        (&a).write_all(&KEEPALIVE).unwrap();
    }
    let b = guest(&r, B);
    let f = frames(&mut Rng(21), 3);
    let mut s = Vec::new();
    for x in &f {
        s.extend(KEEPALIVE);
        append_frame(&mut s, x);
        s.extend(KEEPALIVE);
    }
    write_chopped(&a, &mut Rng(6), &s);
    same("frames only", &f, &read_n(&b, f.len()));
    let st = wait_for("counted", &r, |s| s.dirs[A].frames == 3);
    assert_eq!((st.dirs[A].dropped, st.ends[A].bad), (0, 0));
    assert!(st.ends[A].connected);
    r.stop();
}

#[test]
fn an_end_that_does_not_read_does_not_delay_the_other_ends_keepalives() {
    let (r, _) = relay(Config {
        queue_max: 16 << 10,
        ..fast_keepalive()
    });
    let (a, _b) = (guest(&r, A), guest(&r, B));
    // the zone never reads: flood it until its writer is stuck and frames for it are dropped
    let big: Vec<Vec<u8>> = (0..400).map(|_| vec![1u8; 9000]).collect();
    (&a).write_all(&encode(&big)).unwrap();
    wait_for("the zone stuck", &r, |s| s.dirs[A].dropped > 0);
    let t = keepalives_for(&a, Duration::from_millis(800));
    assert!(t.len() >= 6, "{} keepalives in 800 ms", t.len());
    let gap = t.windows(2).map(|w| w[1] - w[0]).max().unwrap();
    assert!(gap < Duration::from_millis(400), "a gap of {gap:?}");
    r.stop();
}
