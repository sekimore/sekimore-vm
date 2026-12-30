//! A wire with its two listening sockets, on every system (AF_UNIX on Windows too), named as
//! OpenVMM's hybrid vsock names them.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sekimore_vm_cable::sock::Stream;
use sekimore_vm_cable::{hybrid_port_path, Config, Stats, Wire, A, B};
use sekimore_vm_proto::frame::{read_frame, write_frame, MAX_FRAME};

/// The next frame that is not a keepalive.
fn read_data(s: &mut Stream, buf: &mut [u8; MAX_FRAME]) -> Vec<u8> {
    loop {
        let f = read_frame(s, buf).unwrap().unwrap();
        if !f.is_empty() {
            return f.to_vec();
        }
    }
}

fn dir(tag: &str) -> PathBuf {
    // short: macOS allows 104 bytes in a socket path and its temp folder is long
    let d = std::env::temp_dir().join(format!("svc-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn wait_for(what: &str, w: &Wire, f: impl Fn(&Stats) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !f(&w.stats()) {
        assert!(Instant::now() < end, "timeout: {what}: {:?}", w.stats());
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn start(d: &std::path::Path) -> (Wire, [PathBuf; 2]) {
    let p = [
        hybrid_port_path(&d.join("gw.sock"), 1024),
        hybrid_port_path(&d.join("zone.sock"), 1024),
    ];
    let w = Wire::start(
        p.clone(),
        ["gw", "zone"],
        Config::default(),
        Arc::new(|_: &str| {}),
    )
    .unwrap();
    (w, p)
}

#[test]
fn a_wire_listens_carries_frames_and_removes_its_sockets() {
    let d = dir("w");
    // a stale socket file from a crashed run is replaced
    std::fs::write(d.join("gw.sock_1024"), b"").unwrap();
    let (mut w, p) = start(&d);
    assert!(w.listening());
    assert!(p[0].ends_with("gw.sock_1024"));
    let mut a = Stream::connect(&p[0]).unwrap();
    let mut b = Stream::connect(&p[1]).unwrap();
    wait_for("both ends", &w, |s| {
        s.ends[A].connected && s.ends[B].connected
    });
    b.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    a.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut buf = Box::new([0u8; MAX_FRAME]);
    for i in 0..100u32 {
        let mut f = vec![0x5a; 60 + i as usize];
        f[..4].copy_from_slice(&i.to_be_bytes());
        write_frame(&mut a, &f).unwrap();
        assert_eq!(read_data(&mut b, &mut buf), &f[..]);
        write_frame(&mut b, &f).unwrap();
        assert_eq!(read_data(&mut a, &mut buf), &f[..]);
    }
    // a garbage length closes that end only
    a.write_all(&[0, 0, 0, 1]).unwrap();
    let mut one = [0u8; 1];
    assert!(matches!(a.read(&mut one), Ok(0) | Err(_)));
    wait_for("gw closed", &w, |s| {
        s.ends[A].bad == 1 && !s.ends[A].connected
    });
    // a frame counts once its write has returned, which may be after the peer has read it
    wait_for("all counted", &w, |s| {
        (s.dirs[A].frames, s.dirs[B].frames) == (100, 100)
    });
    assert!(w.stats().ends[B].connected);
    w.stop();
    assert!(!w.listening());
    assert!(!p[0].exists() && !p[1].exists());
    assert!(Stream::connect(&p[0]).is_err());
    drop(w);
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_wire_that_cannot_bind_leaves_nothing_behind() {
    let d = dir("x");
    let p = [
        d.join("gw.sock_1026"),
        d.join("missing").join("zone.sock_1026"),
    ];
    let e = Wire::start(
        p.clone(),
        ["gw", "zone"],
        Config::default(),
        Arc::new(|_: &str| {}),
    );
    let e = e.err().expect("the second path cannot be bound");
    assert!(e.to_string().contains("missing"), "{e}");
    assert!(!p[0].exists());
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn dropping_a_wire_stops_it() {
    let d = dir("d");
    let (w, p) = start(&d);
    let _a = Stream::connect(&p[0]).unwrap();
    wait_for("gw", &w, |s| s.ends[A].connected);
    drop(w);
    assert!(!p[0].exists() && !p[1].exists());
    std::fs::remove_dir_all(&d).unwrap();
}

/// Readers wake every `tick` (a read timeout) to notice a stop; on Windows that is how a reader
/// learns it, so a timeout between two halves of a frame, or while idle, must lose nothing.
#[test]
fn read_timeouts_mid_frame_and_while_idle_lose_nothing() {
    let d = dir("t");
    let p = [d.join("gw.sock_1024"), d.join("zone.sock_1024")];
    let tick = Duration::from_millis(10);
    let mut w = Wire::start(
        p.clone(),
        ["gw", "zone"],
        Config {
            tick,
            ..Config::default()
        },
        Arc::new(|_: &str| {}),
    )
    .unwrap();
    let mut a = Stream::connect(&p[0]).unwrap();
    let mut b = Stream::connect(&p[1]).unwrap();
    wait_for("both ends", &w, |s| {
        s.ends[A].connected && s.ends[B].connected
    });
    b.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut buf = Box::new([0u8; MAX_FRAME]);
    let f: Vec<u8> = (0..1500u32).map(|i| i as u8).collect();
    let mut enc = Vec::new();
    sekimore_vm_proto::frame::append_frame(&mut enc, &f);
    // split inside the header, then inside the frame, with several ticks between the pieces
    for cut in [2, 700] {
        a.write_all(&enc[..cut]).unwrap();
        std::thread::sleep(tick * 5);
        a.write_all(&enc[cut..]).unwrap();
        assert_eq!(read_data(&mut b, &mut buf), &f[..]);
        // idle, then another whole frame
        std::thread::sleep(tick * 5);
        write_frame(&mut a, &f).unwrap();
        assert_eq!(read_data(&mut b, &mut buf), &f[..]);
    }
    // the writer counts a frame after its send returns, which can be after the peer read it
    wait_for("four frames counted", &w, |s| s.dirs[A].frames == 4);
    let s = w.stats();
    assert_eq!((s.ends[A].bad, s.ends[B].bad), (0, 0));
    assert_eq!(s.dirs[A].frames, 4);
    assert!(s.ends[A].connected && s.ends[B].connected);
    w.stop();
    std::fs::remove_dir_all(&d).unwrap();
}

/// A guest that reconnects in a loop and keeps its old connections open without reading: each
/// old connection's writer, stuck on a peer that does not read, must still end (on Windows a
/// shutdown does not wake a blocked send), or every reconnect would leak two threads.
#[test]
fn old_connections_to_a_peer_that_never_reads_do_not_leak_threads() {
    let d = dir("l");
    let p = [d.join("gw.sock_1024"), d.join("zone.sock_1024")];
    let tick = Duration::from_millis(20);
    let mut w = Wire::start(
        p.clone(),
        ["gw", "zone"],
        Config {
            tick,
            queue_max: 64 << 10,
            stall: Duration::from_millis(10),
            ..Config::default()
        },
        Arc::new(|_: &str| {}),
    )
    .unwrap();
    let mut a = Stream::connect(&p[0]).unwrap();
    let frame = vec![0x33u8; 9000];
    let mut held = Vec::new();
    for round in 1..=10u64 {
        let z = Stream::connect(&p[1]).unwrap();
        wait_for("zone connected", &w, |s| s.ends[B].connects == round);
        // flood the zone, which never reads: its writer blocks once the socket buffer is full
        let before = w.stats().dirs[A].dropped;
        let end = Instant::now() + Duration::from_secs(20);
        while w.stats().dirs[A].dropped == before {
            assert!(Instant::now() < end, "no drops: {:?}", w.stats());
            for _ in 0..16 {
                write_frame(&mut a, &frame).unwrap();
            }
        }
        held.push(z); // kept open, never read
    }
    // the gw's two threads and the last zone connection's two remain
    let end = Instant::now() + Duration::from_secs(20);
    while w.live_threads() > 4 {
        assert!(
            Instant::now() < end,
            "{} threads still live",
            w.live_threads()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(w.stats().ends[B].connected);
    w.stop();
    drop(held);
    std::fs::remove_dir_all(&d).unwrap();
}
