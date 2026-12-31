//! EXPERIMENT, not to be merged: which changes FSEvents tells of, and when.
#![cfg(target_os = "macos")]
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sekimore_vm_sync::names::Exclude;
use sekimore_vm_sync::testdir::TestDir;
use sekimore_vm_sync::watch::{Watch, EXP};

fn say(s: &str) {
    let _ = writeln!(
        fs::File::options().write(true).open("/dev/stderr").unwrap(),
        "EXP {s}"
    );
}

#[test]
#[ignore]
fn one() {
    let d = TestDir::new();
    let top = d.canonicalize().unwrap();
    let mut sh = Command::new("/bin/sh")
        .arg("-c")
        .arg("while read -r a b c; do case $a in mv) mv \"$b\" \"$c\";; rm) rm \"$b\";; esac; echo ok; done")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut to = sh.stdin.take().unwrap();
    let mut from = BufReader::new(sh.stdout.take().unwrap());
    let mut w = Watch::new(&top, Exclude::default(), Arc::new(|| {}));
    std::thread::sleep(Duration::from_millis(300));
    let mut n = 0;
    for how in ["mv", "rm", "own"] {
        for delay in [0u64, 5, 30, 60, 200] {
            let (mut at_once, mut lost, mut late) = (0, 0, vec![]);
            let rounds = 40;
            for _ in 0..rounds {
                n += 1;
                let dir = top.join(format!("n{n}"));
                fs::create_dir(&dir).unwrap();
                // as the sync does: another name, then its own
                fs::write(dir.join(".sekimore-sync-x"), "1").unwrap();
                fs::rename(dir.join(".sekimore-sync-x"), dir.join("f")).unwrap();
                std::thread::sleep(Duration::from_millis(delay));
                let (f, g) = (dir.join("f"), dir.join("g"));
                if how == "own" {
                    fs::rename(&f, &g).unwrap();
                } else {
                    writeln!(to, "{how} {} {}", f.display(), g.display()).unwrap();
                    let mut l = String::new();
                    from.read_line(&mut l).unwrap();
                }
                let t0 = Instant::now();
                assert!(!f.exists());
                let told = || {
                    EXP.lock().unwrap().iter().any(|(p, fl)| match how {
                        "rm" => *p == format!("n{n}/f") && fl & 0x200 != 0,
                        _ => *p == format!("n{n}/g"),
                    })
                };
                let _ = w.take();
                if told() {
                    at_once += 1;
                    continue;
                }
                while !told() && t0.elapsed() < Duration::from_millis(1500) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                if told() {
                    late.push(t0.elapsed().as_millis())
                } else {
                    lost += 1
                }
            }
            late.sort();
            say(&format!("flags {:?} flush {} {how} after {delay} ms: of {rounds}: at once {at_once}, never {lost}, later {} (ms: median {:?} max {:?})",
                std::env::var("EXP_FLAGS"), std::env::var_os("EXP_FLUSH").is_some(), late.len(), late.get(late.len() / 2), late.last()));
        }
    }
    drop(to);
    let _ = sh.wait();
}

#[test]
#[ignore]
fn all() {
    for (flags, flush) in [("26", false), ("18", false), ("18", true), ("26", true)] {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["one", "--exact", "--ignored", "--nocapture"])
            .env("EXP_FLAGS", flags);
        if flush {
            c.env("EXP_FLUSH", "1");
        }
        let o = c.output().unwrap();
        say(&format!("exit {:?}", o.status.code()));
        for l in String::from_utf8_lossy(&o.stderr).lines() {
            if let Some(l) = l.strip_prefix("EXP ") {
                say(l)
            }
        }
    }
}
