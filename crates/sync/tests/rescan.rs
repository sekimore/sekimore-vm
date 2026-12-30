//! A look at only the places that notices name finds what a look at everything finds.
//!
//! The changes are made by another process: macOS gives no notice of one's own.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sekimore_vm_sync::names::Exclude;
use sekimore_vm_sync::testdir::TestDir;
use sekimore_vm_sync::tree::{Limits, Tree};
use sekimore_vm_sync::watch::Watch;

const CHILD: &str = "SEKIMORE_SYNC_TEST_CHANGES";
const LIMITS: Limits = Limits {
    entries: 100_000,
    file: 1 << 20,
};

struct Dice(u64);

impl Dice {
    fn roll(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }

    /// Some path that is there, or the top.
    fn pick(&mut self, top: &Path, dirs: bool) -> PathBuf {
        let mut at = top.to_owned();
        for _ in 0..self.roll(5) {
            let mut all: Vec<_> = fs::read_dir(&at)
                .into_iter()
                .flatten()
                .flatten()
                // stays: next to it a look at a few places is seen to be small
                .filter(|e| e.file_name() != "big")
                .filter(|e| !dirs || e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .collect();
            all.sort();
            if all.is_empty() {
                break;
            }
            at = all.swap_remove(self.roll(all.len()));
            if !fs::symlink_metadata(&at).is_ok_and(|m| m.is_dir()) {
                break;
            }
        }
        at
    }
}

/// Not a test: the other process, `<seed>:<away>:<folder>`.
#[test]
fn child() {
    let Ok(arg) = std::env::var(CHILD) else {
        return;
    };
    let mut arg = arg.splitn(3, '|');
    let mut dice = Dice(arg.next().unwrap().parse().unwrap());
    let away = PathBuf::from(arg.next().unwrap());
    let top = PathBuf::from(arg.next().unwrap());
    for i in 0..dice.roll(12) + 1 {
        let dir = dice.pick(&top, true);
        let any = dice.pick(&top, false);
        let name = ["a", "b", "c", "d-e", "node_modules", "f.txt"][dice.roll(6)];
        // any of these may fail: a name is taken, or a directory is not empty
        let _ = match dice.roll(10) {
            0 | 1 => fs::create_dir_all(dir.join(name).join("x").join("y")),
            2 | 3 => fs::write(dir.join(name), format!("{i}")),
            4 if any != top => fs::rename(&any, dir.join(name)),
            5 if any != top => fs::rename(&any, away.join(format!("{i}-{}", dice.0))),
            6 => match fs::read_dir(&away).unwrap().next() {
                Some(e) => fs::rename(e.unwrap().path(), dir.join(name)),
                None => Ok(()),
            },
            7 if any != top => fs::remove_dir_all(&any).or_else(|_| fs::remove_file(&any)),
            #[cfg(unix)]
            8 => std::os::unix::fs::symlink("a", dir.join(name)),
            #[cfg(unix)]
            9 => {
                use std::os::unix::fs::PermissionsExt;
                let m = [0o755, 0o700, 0o644][dice.roll(3)];
                match fs::symlink_metadata(&any) {
                    Ok(t) if t.is_file() => {
                        fs::set_permissions(&any, fs::Permissions::from_mode(m))
                    }
                    _ => Ok(()),
                }
            }
            _ => fs::write(dir.join("f.txt"), "x".repeat(i)),
        };
    }
}

#[test]
fn a_look_at_the_noticed_places_finds_the_same() {
    let d = TestDir::new();
    let (top, away) = (d.join("w"), d.join("away"));
    fs::create_dir(&top).unwrap();
    fs::create_dir(&away).unwrap();
    for i in 0..40 {
        fs::create_dir_all(top.join(format!("big/{i}"))).unwrap();
        (0..10).for_each(|j| fs::write(top.join(format!("big/{i}/{j}")), "x").unwrap());
    }
    let exclude = Exclude::new(&["node_modules".to_owned()]);
    let woken = Arc::new(AtomicU64::new(0));
    let w = woken.clone();
    let mut watch = Watch::new(
        &top,
        exclude.clone(),
        Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let mut tree = Tree::open(&top, &d.join("h1")).unwrap();
    let mut other = Tree::open(&top, &d.join("h2")).unwrap();
    let mut told = std::collections::BTreeMap::new();
    // another one tries other changes
    let seed = std::env::var("SEKIMORE_SYNC_TEST_SEED").map_or(0, |s| s.parse().unwrap());
    let (mut some, mut all, mut late) = (0, 0, 0);
    let rounds = if cfg!(target_os = "linux") { 400 } else { 60 };
    for round in 0..rounds {
        other
            .scan(&exclude, LIMITS, &mut Watch::default(), true, &mut || {
                all += u64::from(round > 0);
                Ok(())
            })
            .unwrap();
        // A busy machine gives a notice late: then another look by the notices alone finds the
        // change. One that is missing is not made up for by any number of them.
        let began = Instant::now();
        loop {
            let delta = tree.scan(&exclude, LIMITS, &mut watch, false, &mut || {
                some += u64::from(round > 0);
                Ok(())
            });
            let delta = delta.unwrap();
            delta
                .gone
                .iter()
                .for_each(|p| assert!(told.remove(p).is_some(), "{round}: {p}"));
            told.extend(delta.set);
            assert_eq!(&told, tree.entries(), "round {round}");
            if tree.entries() == other.entries() {
                break;
            }
            late += 1;
            if began.elapsed() > Duration::from_secs(20) {
                assert_eq!(tree.entries(), other.entries(), "round {round}: no notice");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if round % 20 == 19 {
            let d = tree.scan(&exclude, LIMITS, &mut watch, true, &mut || Ok(()));
            let d = d.unwrap();
            assert!(
                d.set.is_empty() && d.gone.is_empty() && !tree.missed,
                "{d:?}"
            );
        }
        if !watch.ok() {
            eprintln!("not run: this file system gives no notices");
            return;
        }
        let before = woken.load(Ordering::SeqCst);
        let s = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child"])
            .env(
                CHILD,
                format!(
                    "{}|{}|{}",
                    (round + seed) * 7919 + 1,
                    away.display(),
                    top.display()
                ),
            )
            .stdout(Stdio::null())
            .status();
        assert!(s.unwrap().success());
        // until the notices are here; there are none when every change failed
        let (rest, longest) = if cfg!(target_os = "linux") {
            (10, 30)
        } else {
            (300, 1500)
        };
        let (t, mut last, mut n) = (Instant::now(), Instant::now(), before);
        while last.elapsed() < Duration::from_millis(if n == before { longest } else { rest }) {
            std::thread::sleep(Duration::from_millis(2));
            let now = woken.load(Ordering::SeqCst);
            if now != n {
                (n, last) = (now, Instant::now());
            }
            assert!(t.elapsed() < Duration::from_secs(20));
        }
    }
    println!("looks that came before their notice: {late}");
    assert!(some * 2 < all, "{some} names looked at, {all} are there");
}

#[test]
fn a_change_without_a_notice_is_told_apart() {
    let d = TestDir::new();
    fs::create_dir_all(d.join("w/a/b")).unwrap();
    let mut tree = Tree::open(&d.join("w"), &d.join("h")).unwrap();
    let mut scan = |what: &str| {
        // no notices at all
        let (mut w, e) = (Watch::default(), Exclude::default());
        if !what.is_empty() {
            fs::write(d.join("w/a/b").join(what), "x").unwrap();
        }
        tree.scan(&e, LIMITS, &mut w, true, &mut || Ok(())).unwrap();
        tree.missed
    };
    assert_eq!(
        [scan(""), scan(""), scan("new"), scan("")],
        [false, false, true, false]
    );
}

/// A program with the file mapped into its memory: its writes after the first change no time.
#[cfg(target_os = "linux")]
#[test]
fn a_write_through_memory_is_found() {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn mmap(a: *mut u8, n: usize, prot: i32, flags: i32, fd: i32, at: i64) -> *mut u8;
    }
    let d = TestDir::new();
    let f = d.join("w/db");
    fs::create_dir(d.join("w")).unwrap();
    fs::write(&f, [b'a'; 4096]).unwrap();
    let mut tree = Tree::open(&d.join("w"), &d.join("h")).unwrap();
    tree.mapped = Duration::from_millis(500);
    let mut scan = |full| {
        let mut w = Watch::default();
        let e = Exclude::default();
        tree.scan(&e, LIMITS, &mut w, full, &mut || Ok(())).unwrap();
        tree.entries()["db"].sha.unwrap()
    };
    let file = fs::OpenOptions::new().read(true).write(true).open(&f);
    let file = file.unwrap();
    // SAFETY: a shared mapping of one page of a file that stays that long, used through `m` alone.
    let m = unsafe { mmap(std::ptr::null_mut(), 4096, 3, 1, file.as_raw_fd(), 0) };
    assert_ne!(m as isize, -1);
    unsafe { m.write_volatile(b'b') };
    scan(true);
    unsafe { m.write_volatile(b'c') };
    let real = || sekimore_vm_sync::model::Sha::of(&fs::read(&f).unwrap());
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(scan(true), real());
}
