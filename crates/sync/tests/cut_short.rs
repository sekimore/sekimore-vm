//! A process killed, and a disk full, in the middle of the work.

mod common;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{opts, tree, Pair};
use sekimore_vm_sync::host::Folder;

const CHILD: &str = "SEKIMORE_SYNC_TEST_CHILD";

/// Not a test: what the test below starts and kills, both sides in one process.
#[test]
fn child() {
    let Some(d) = std::env::var_os(CHILD).map(PathBuf::from) else {
        return;
    };
    sekimore_vm_sync::mark("the program runs");
    let mut f = Folder::open(&d.join("host"), &d.join("state"), opts()).unwrap();
    sekimore_vm_sync::mark("host: folder open");
    f.run(&mut || {
        let (a, b) = common::tcp_pair();
        let (vm, private) = (d.join("vm"), d.join("private"));
        std::thread::spawn(move || drop(sekimore_vm_sync::agent::serve(b.into(), &vm, &private)));
        Ok(a.into())
    });
}

#[test]
fn killed_at_any_moment() {
    let mut p = Pair::new(opts());
    let text = |n: usize, version: usize| format!("{version}:{n};").repeat(3000);
    let n = 150;
    for i in 0..n {
        p.write("host", &format!("h/{i}"), &text(i, 0));
        p.write("vm", &format!("v/{i}"), &text(i, 0));
    }
    let dir = p.dir.to_path_buf();
    let whole = |side: &str| {
        for (f, c) in tree(&dir.join(side)) {
            let Some(i) = f.split_once('/').and_then(|(_, i)| i.parse::<usize>().ok()) else {
                continue;
            };
            assert!(
                (0..100).any(|v| c == text(i, v)),
                "{side}/{f}: {} bytes",
                c.len()
            );
        }
    };
    let run = |edits: &dyn Fn(), before: u64, after: u64| {
        let mut c = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child"])
            .env(CHILD, &dir)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(before));
        edits();
        std::thread::sleep(Duration::from_millis(after));
        c.kill().unwrap();
        c.wait().unwrap();
        whole("host");
        whole("vm");
    };
    // during the first sync, when nothing is known yet to have been the same
    (1..=10).for_each(|i| run(&|| (), i * 40, 0));
    p.start();
    let s = p.settle();
    p.same();
    assert_eq!((s.conflict_count, s.synced), (0, 2 * n + 2), "{s:#?}");
    p.stop();
    // and with a few edits on each side that the next runs carry over, too few to ask
    for round in 1..=25 {
        let edits = || {
            for i in round * 3..round * 3 + 3 {
                p.write("host", &format!("h/{i}"), &text(i, round));
                p.write("vm", &format!("v/{i}"), &text(i, round));
            }
        };
        run(&edits, 100 + round as u64 * 17, 150 + round as u64 * 11);
    }
    p.start();
    let s = p.settle();
    p.same();
    assert_eq!((s.conflict_count, s.synced), (0, 2 * n + 2), "{s:#?}");
    for round in 1..=25 {
        let i = round * 3;
        assert_eq!(p.read("vm", &format!("h/{i}")), text(i, round));
        assert_eq!(p.read("host", &format!("v/{i}")), text(i, round));
    }
}

/// The VM's edits arrive on the host, the process is killed before it has recorded them, and then
/// the person edits what arrived. That is one line of edits: the newest has the name, no conflict.
#[test]
fn an_edit_of_what_arrived_before_a_kill_is_no_conflict() {
    let n = 190;
    let big = |v: u64, i: usize| format!("{v}:{i};").repeat(3000);
    let mut p = Pair::new(opts());
    for i in 0..n {
        p.write("host", &format!("v/{i}"), &big(0, i));
    }
    p.start();
    p.settle();
    let (mut hits, mut wait) = (0, 250u64);
    for round in 1..=30 {
        p.stop();
        for i in 0..n {
            p.write("vm", &format!("v/{i}"), &big(round, i));
        }
        let mut c = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child"])
            .env(CHILD, p.dir.to_path_buf())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(wait));
        c.kill().unwrap();
        c.wait().unwrap();
        let here: Vec<usize> = (0..n)
            .filter(|i| {
                // where files cannot be exchanged (Windows) a name may be missing after a kill
                std::fs::read_to_string(p.path("host", &format!("v/{i}")))
                    .is_ok_and(|c| c == big(round, *i))
            })
            .collect();
        // towards the middle of the work, however fast this machine is
        wait = match here.len() {
            0 => wait * 5 / 4,
            l if l == n => wait * 9 / 10,
            l => {
                hits += 1;
                if l < n / 2 {
                    wait + 10
                } else {
                    wait - 10
                }
            }
        };
        // in place, and as an editor does it: a new file over the old one
        for i in &here {
            let new = big(round, *i) + "the person's";
            if i % 2 == 0 {
                p.write("host", &format!("v/{i}"), &new);
            } else {
                p.write("host", "new", &new);
                std::fs::rename(p.path("host", "new"), p.path("host", &format!("v/{i}"))).unwrap();
            }
        }
        // killed once more before anything is recorded
        if round % 3 == 0 {
            let mut c = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "child"])
                .env(CHILD, p.dir.to_path_buf())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(Duration::from_millis(30 + round * 8));
            c.kill().unwrap();
            c.wait().unwrap();
        }
        p.start();
        let s = p.settle();
        assert_eq!(
            (s.conflict_count, s.question),
            (0, None),
            "round {round}, {} arrived",
            here.len()
        );
        p.same();
        for i in 0..n {
            let edited = p.read("host", &format!("v/{i}")).ends_with("the person's");
            assert_eq!(edited, here.contains(&i), "round {round}: v/{i}");
        }
        // it would ask otherwise
        std::fs::remove_file(p.dir.join("state/window")).ok();
        if hits >= 6 {
            return;
        }
    }
    assert!(hits > 0, "no kill came in the middle");
}

/// One person edits the same files again and again, each file on one side only, while the process
/// is killed again and again. That is never a conflict, and the newest version keeps the name.
#[test]
fn edits_on_one_side_never_conflict() {
    let mut p = Pair::new(opts());
    let (files, edited) = (100, 60);
    for i in 0..files {
        p.write("host", &format!("h/{i}"), "0");
        p.write("vm", &format!("v/{i}"), "0");
    }
    p.start();
    p.settle();
    p.stop();
    let dir = p.dir.to_path_buf();
    let kills = 60;
    // where the kills hit: files that arrived on the other side
    let mut arrived = 0;
    for round in 1..=kills {
        let edit = || {
            for i in 0..edited {
                p.write("host", &format!("h/{i}"), &format!("{round}:{i}"));
                p.write("vm", &format!("v/{i}"), &format!("{round}:{i}"));
            }
        };
        // before the start, or while it runs
        if round % 2 == 0 {
            edit();
        }
        let mut c = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child"])
            .env(CHILD, &dir)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        if round % 2 == 1 {
            std::thread::sleep(Duration::from_millis(100));
            edit();
        }
        let there = || {
            (0..edited)
                .filter(|i| {
                    // on Windows the name is away for a moment while its file is replaced
                    std::fs::read_to_string(p.path("vm", &format!("h/{i}")))
                        .is_ok_and(|c| c == format!("{round}:{i}"))
                })
                .count()
        };
        // every fourth kill comes at any time, the others in the work, however slow the machine is
        if round % 4 != 0 {
            let end = Instant::now() + Duration::from_secs(30);
            while there() == 0 {
                assert!(Instant::now() < end, "round {round}: nothing arrives");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        std::thread::sleep(Duration::from_millis(round * 7 % 60));
        c.kill().unwrap();
        c.wait().unwrap();
        arrived += there();
    }
    assert!(arrived > 0, "every kill came too early to show anything");
    p.start();
    let s = p.settle();
    p.same();
    assert_eq!(
        (s.question, s.conflict_count),
        (None, 0),
        "{:?}",
        s.conflicts
    );
    for i in 0..edited {
        for f in [format!("h/{i}"), format!("v/{i}")] {
            assert_eq!(p.read("host", &f), format!("{kills}:{i}"), "{f}");
        }
    }
}

/// `SEKIMORE_SYNC_TEST_SMALL_DISK`: a directory on a file system of a few MiB (small-disk-test.sh).
#[cfg(unix)]
#[test]
fn a_full_disk_on_either_side() {
    let Some(small) = std::env::var_os("SEKIMORE_SYNC_TEST_SMALL_DISK").map(PathBuf::from) else {
        eprintln!("not run: no SEKIMORE_SYNC_TEST_SMALL_DISK");
        return;
    };
    for side in ["host", "vm"] {
        let far = if side == "host" { "vm" } else { "host" };
        let mut p = Pair::new(opts());
        // this side's folder is on the small disk
        let disk = small.join(side);
        std::fs::create_dir(&disk).unwrap();
        std::fs::remove_dir(p.path(side, "")).unwrap();
        std::os::unix::fs::symlink(&disk, p.dir.join(side)).unwrap();
        p.write(side, "mine", "mine");
        for i in 0..40 {
            p.write(far, &format!("d/{i:02}"), &i.to_string().repeat(300_000));
        }
        p.start();
        let s = p.until("told", |s| {
            s.error.as_ref().is_some_and(|e| e.contains("full"))
        });
        assert_eq!(s.state, sekimore_vm_sync::host::State::Syncing);
        std::thread::sleep(Duration::from_millis(500));
        for (f, c) in p
            .tree(side)
            .into_iter()
            .filter(|(f, _)| !f.contains(".sekimore"))
        {
            let want = p.tree(far).remove(&f);
            assert!(want.is_none() || want == Some(c), "{side}/{f} is not whole");
        }
        // only while the next attempt is under way
        p.until("no temporary file", |_| {
            p.tree(side).keys().all(|f| !f.contains(".sekimore"))
        });
        assert_eq!(p.read(far, "mine"), "mine");
        // room again: the rest follows by itself
        for i in 5..40 {
            std::fs::remove_file(p.path(far, &format!("d/{i:02}"))).unwrap();
        }
        let s = p.settle();
        p.same();
        assert_eq!((s.error, p.tree(side).len()), (None, 7));
        p.life.store(0, std::sync::atomic::Ordering::SeqCst);
        p.stop();
        std::fs::remove_dir_all(&disk).unwrap();
    }
}

#[test]
fn measure() {
    let mut p = Pair::new(opts());
    for i in 0..100 {
        p.write("host", &format!("h/{i}"), "0");
        p.write("vm", &format!("v/{i}"), "0");
    }
    p.start();
    p.settle();
    p.stop();
    for round in 1..=4 {
        for i in 0..60 {
            p.write("host", &format!("h/{i}"), &format!("{round}:{i}"));
            p.write("vm", &format!("v/{i}"), &format!("{round}:{i}"));
        }
        let t0 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        std::env::set_var("SEKIMORE_T0", t0.to_string());
        sekimore_vm_sync::mark(&format!("-- run {round}"));
        let mut c = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child"])
            .env(CHILD, p.dir.to_path_buf())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let there = |s: &str, d: &str| {
            std::fs::read_to_string(p.path(s, &format!("{d}/5")))
                .is_ok_and(|c| c == format!("{round}:5"))
        };
        let (mut a, mut b) = (false, false);
        while !(a && b) {
            if !a && there("vm", "h") {
                a = true;
                sekimore_vm_sync::mark("FIRST on the VM");
            }
            if !b && there("host", "v") {
                b = true;
                sekimore_vm_sync::mark("FIRST on the host");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        c.kill().unwrap();
        c.wait().unwrap();
    }
    std::env::remove_var("SEKIMORE_T0");
}
