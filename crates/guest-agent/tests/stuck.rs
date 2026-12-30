//! A session ends, with all it has open, when the host goes, also when the program never read what
//! was sent to it.
#![cfg(target_os = "linux")]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use sekimore_vm_guest_agent::{serve, Config};
use sekimore_vm_proto::enter::{Size, Start, ToGuest, Tty, Zone};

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

fn open_files() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

#[test]
fn unread_input_does_not_keep_a_session() {
    let d = std::env::temp_dir().join(format!("svm-stuck-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let incus: PathBuf = d.join("incus");
    let sh = "#!/bin/bash\nwhile [ \"$1\" != -- ]; do shift; done; shift\nexec \"$@\"\n";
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
            control: "/nonexistent".into(),
            files: "/nonexistent".into(),
            hook: "/nonexistent".into(),
        };
        let t = std::thread::spawn(move || serve(guest, &cfg));
        let start = Start {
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
