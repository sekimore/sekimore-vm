//! A session ends, with all it has open, when the host goes, also when the program never read what
//! was sent to it.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use sekimore_vm_guest_agent::{serve, Config};
use sekimore_vm_proto::enter::{Size, Start, ToGuest, Tty, Work, Zone};
use sekimore_vm_proto::signing;

/// One test at a time: the open files are counted.
static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A connection to the host as vfkit carries it: the guest's end closes only when a write to a host
/// that is gone fails.
fn through_vfkit() -> (UnixStream, UnixStream) {
    let ((host, h), (g, guest)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
    let (h2, g2) = (h.try_clone().unwrap(), g.try_clone().unwrap());
    std::thread::spawn(move || std::io::copy(&mut &h2, &mut &g2));
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut &g, &mut &h);
        let _ = g.shutdown(std::net::Shutdown::Both);
    });
    (host, guest)
}

fn ends(t: std::thread::JoinHandle<()>, what: &str) {
    let end = Instant::now() + Duration::from_secs(8);
    while !t.is_finished() {
        assert!(Instant::now() < end, "{what}: still there");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.join().unwrap();
}

/// Nothing is written on the stream of signatures while nobody signs, so with vfkit the guest does
/// not learn that the host has gone. The host's next stream ends the old one, as sekimore-gw closes
/// that; or its next request does.
#[test]
fn a_stream_of_signatures_ends_when_the_host_went() {
    let _alone = ALONE.lock();
    let path = std::env::temp_dir().join(format!("svm-stuck-sign-{}", std::process::id()));
    let gateway = UnixListener::bind(&path).unwrap();
    let open = || {
        let (mut host, guest) = through_vfkit();
        let cfg = Config {
            incus: "/nonexistent".into(),
            build: "/nonexistent".into(),
            control: "/nonexistent".into(),
            files: "/nonexistent".into(),
            hook: "/nonexistent".into(),
            sync: Vec::new(),
            signing: Some(path.clone()),
            api: None,
        };
        let t = std::thread::spawn(move || serve(guest, &cfg));
        assert_eq!(
            signing::start(&mut host, signing::KIND_SIGNING).unwrap(),
            Ok(())
        );
        (host, t, gateway.accept().unwrap().0)
    };
    let (host, old, at_gateway) = open();
    drop(host);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!old.is_finished(), "the stand-in is not like vfkit");
    let (mut host, new, mut newer) = open();
    drop(at_gateway);
    ends(old, "replaced");
    // the new one works
    let mut b = [0; 3];
    newer.write_all(b"ask").unwrap();
    host.read_exact(&mut b).unwrap();
    host.write_all(b"yes").unwrap();
    newer.read_exact(&mut b).unwrap();
    assert_eq!(&b, b"yes");

    drop(host);
    newer
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let _ = newer.write_all(b"ask");
    assert_eq!(newer.read(&mut b).unwrap(), 0, "the gateway sees the end");
    drop(newer);
    ends(new, "asked");
    std::fs::remove_file(&path).unwrap();
}

fn open_files() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

#[test]
fn unread_input_does_not_keep_a_session() {
    let _alone = ALONE.lock();
    let d = std::env::temp_dir().join(format!("svm-stuck-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let incus: PathBuf = d.join("incus");
    let sh = "#!/bin/bash\n[ \"$1\" != config ] || exit 0\nwhile [ \"$1\" != -- ]; do shift; done; shift\nexec \"$@\"\n";
    std::fs::write(&incus, sh).unwrap();
    std::fs::set_permissions(&incus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let before = open_files();
    let cases = [
        (true, "stty raw -echo; exec sleep 100"),
        (true, "exec sleep 100"),
        (
            true,
            "stty raw -echo; trap '' HUP; sleep 100 & wait; exec sleep 100",
        ),
        (false, "exec sleep 100"),
        (false, "exec sleep 100 < /dev/null"),
        // ends by itself with the input unread
        (true, "stty raw -echo; sleep 1"),
    ];
    let all = [false, true].map(|v| cases.map(|(tty, cmd)| (v, tty, cmd)));
    for (vfkit, tty, cmd) in all.into_iter().flatten() {
        let (mut host, guest) = match vfkit {
            true => through_vfkit(),
            false => UnixStream::pair().unwrap(),
        };
        let cfg = Config {
            incus: incus.clone(),
            build: "/nonexistent".into(),
            control: "/nonexistent".into(),
            files: "/nonexistent".into(),
            hook: "/nonexistent".into(),
            sync: Vec::new(),
            signing: None,
            api: None,
        };
        let t = std::thread::spawn(move || serve(guest, &cfg));
        let start = Start {
            work: Work::Exec,
            zone: Zone::Sandbox,
            root: true,
            tty: tty.then(|| Tty {
                size: Size { rows: 24, cols: 80 },
                term: "xterm".into(),
            }),
            argv: ["bash", "-c", cmd].map(String::from).to_vec(),
        };
        host.write_all(&start.encode().unwrap()).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        for _ in 0..50 {
            ToGuest::Stdin(vec![b'a'; 4096]).write(&mut host).unwrap();
        }
        std::thread::sleep(Duration::from_millis(400));
        drop(host);
        let end = Instant::now() + Duration::from_secs(8);
        while !t.is_finished() {
            assert!(
                Instant::now() < end,
                "vfkit {vfkit}, tty {tty}, {cmd}: still there"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        t.join().unwrap();
    }
    // vfkit's own ends go right after the session
    let end = Instant::now() + Duration::from_secs(5);
    while open_files() != before {
        assert!(Instant::now() < end, "{} of {before}", open_files());
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::remove_dir_all(&d).unwrap();
}
