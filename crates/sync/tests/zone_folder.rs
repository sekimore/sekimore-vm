//! A folder below the one the agent is for. The host names it; everything on the way to it is the
//! zone's, to rename, to delete and to turn into links while the sync runs.

mod common;

use std::fs;
use std::time::{Duration, Instant};

use common::{opts, Pair, LONG};
use sekimore_vm_sync::host::{Options, State};

fn of(vm: &str) -> Options {
    Options {
        vm: vm.into(),
        ..opts()
    }
}

/// `files` are in the zone's `workspace/shop`, and both sides have them.
fn synced(files: &[(&str, &str)]) -> Pair {
    let mut p = Pair::new(of("workspace/shop"));
    for (f, c) in files {
        p.write("vm/workspace/shop", f, c);
    }
    p.start();
    p.settle();
    for (f, c) in files {
        assert_eq!(p.read("host", f), *c);
    }
    p
}

fn says(p: &Pair, what: &str) {
    p.until(what, |s| {
        s.state != State::Synced && s.error.as_ref().is_some_and(|e| e.contains(what))
    });
}

#[test]
fn nothing_beside_it_is_synced() {
    let mut p = Pair::new(of("workspace/shop"));
    p.write("vm", ".cache/big", "x");
    p.write("vm/workspace", "other/a", "other");
    p.write("vm/workspace/shop", "a", "zone");
    p.write("host", "b", "host");
    p.start();
    p.settle();
    assert_eq!(p.read("host", "a"), "zone");
    assert_eq!(p.read("vm/workspace/shop", "b"), "host");
    p.write("vm/workspace", "other/a", "changed");
    p.write("vm/workspace/shop", "d/a", "later");
    p.write("host", "d/b", "later");
    p.settle();
    let here: Vec<_> = p.tree("host").into_keys().collect();
    assert_eq!(here, ["a", "b", "d", "d/a", "d/b"]);
    assert_eq!(p.read("vm/workspace/shop", "d/b"), "later");
    assert_eq!(fs::read_dir(p.path("vm", "")).unwrap().count(), 2);
}

/// It is not made: a slip in the name would sync an empty folder, and one that went away in the
/// zone would come back as an emptied one.
#[test]
fn one_that_is_not_there_is_waited_for() {
    let mut p = Pair::new(of("workspace/shop"));
    p.write("host", "a", "host");
    p.start();
    says(&p, "workspace: there is no such folder");
    p.write("vm", "workspace/other", "");
    says(&p, "workspace/shop: there is no such folder");
    assert!(!p.path("vm", "workspace/shop").exists());
    fs::create_dir(p.path("vm", "workspace/shop")).unwrap();
    p.until("synced", |s| s.state == State::Synced && s.error.is_none());
    p.settle();
    assert_eq!(p.read("vm/workspace/shop", "a"), "host");
}

/// Windows renames no folder while one below it is open; the zone does.
#[cfg(unix)]
#[test]
fn one_that_is_removed_deletes_nothing_here() {
    use sekimore_vm_sync::host::Answer;
    let p = synced(&[("a", "0"), ("b", "0"), ("d/c", "0")]);
    // in one step: what is deleted one after the other are deletes
    fs::rename(p.path("vm", "workspace"), p.dir.join("away")).unwrap();
    says(&p, "workspace/shop: moved or replaced");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(p.tree("host").len(), 4);
    // an empty one in its place
    fs::create_dir_all(p.path("vm", "workspace/shop")).unwrap();
    let s = p.until("the question", |s| s.state == State::Paused);
    let q = s.question.unwrap();
    assert!(q.all_gone && q.deleted == 3, "{q:?}");
    p.handle.answer(&q.id, Answer::Restore).unwrap();
    p.settle();
    assert_eq!(p.read("vm/workspace/shop", "d/c"), "0");
}

#[test]
fn another_one_for_the_same_folder_deletes_nothing() {
    let mut p = synced(&[("a", "shop"), ("b", "shop")]);
    p.stop();
    p.write("vm/workspace", "next/a", "shop");
    p.write("vm/workspace", "next/c", "next");
    p.opts.vm = "workspace/next".into();
    p.start();
    p.settle();
    for f in ["a", "b", "c"] {
        assert_eq!(p.read("vm/workspace/next", f), p.read("host", f));
    }
    assert_eq!(p.tree("vm/workspace/shop").len(), 2);
    // and all of it
    p.stop();
    p.opts.vm = String::new();
    p.start();
    p.settle();
    assert_eq!(p.read("host", "workspace/shop/a"), "shop");
    assert_eq!(p.read("vm", "c"), "next");
}

#[test]
fn a_name_left_out_from_now_on_deletes_nothing() {
    let mut p = Pair::synced(opts(), &[("a", "0"), ("logs/1", "0"), ("d/logs/2", "0")]);
    p.stop();
    p.opts.exclude.push("logs".into());
    p.start();
    p.settle();
    p.write("host", "logs/1", "mine");
    fs::remove_file(p.path("vm", "d/logs/2")).unwrap();
    p.settle();
    assert_eq!(p.read("vm", "logs/1"), "0");
    assert_eq!(p.read("host", "d/logs/2"), "0");
    // no longer left out: what was deleted meanwhile comes back, nothing else goes
    p.stop();
    p.opts.exclude.pop();
    p.start();
    p.settle();
    p.same();
    assert_eq!(p.read("vm", "d/logs/2"), "0");
}

/// A folder synced by a version that left out fewer names by default: after the update, what was
/// synced of the new ones stays on both sides, many of them too, and is no longer synced.
#[test]
fn names_left_out_by_an_update_delete_nothing() {
    let before = [
        ".git",
        ".hg",
        ".jj",
        "node_modules",
        "target",
        "dist",
        ".venv",
        ".DS_Store",
    ];
    let mut names: Vec<String> = (0..30).map(|i| format!(".cache/{i}")).collect();
    names.extend(["a", "sub/__pycache__/m.pyc", ".next/z", "sub/.tox/t"].map(String::from));
    let files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "0")).collect();
    let old = Options {
        exclude: before.map(String::from).to_vec(),
        ..opts()
    };
    let mut p = Pair::synced(old, &files);
    p.stop();
    p.opts.exclude = opts().exclude;
    p.start();
    let s = p.settle();
    assert!(s.question.is_none(), "{:?}", s.question);
    for side in ["host", "vm"] {
        for n in &names {
            assert_eq!(p.read(side, n), "0", "{side} {n}");
        }
    }
    p.write("vm", ".cache/1", "new");
    fs::remove_file(p.path("host", "sub/__pycache__/m.pyc")).unwrap();
    p.write("host", "a", "1");
    p.settle();
    assert_eq!(p.read("vm", "a"), "1");
    assert_eq!(p.read("host", ".cache/1"), "0");
    assert_eq!(p.read("vm", "sub/__pycache__/m.pyc"), "0");
}

#[test]
fn caches_are_left_out() {
    let p = Pair::synced(opts(), &[("a", "0")]);
    for d in [".cache", "__pycache__", ".mypy_cache", ".next", ".gradle"] {
        p.write("vm", &format!("sub/{d}/x"), "vm");
    }
    for d in ["build", "out", "vendor", "bin"] {
        p.write("vm", &format!("sub/{d}/x"), "vm");
    }
    p.settle();
    let mut here: Vec<_> = fs::read_dir(p.path("host", "sub"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    here.sort();
    assert_eq!(here, ["bin", "build", "out", "vendor"]);
}

#[cfg(unix)]
mod links {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// What the agent could reach by a link, and must not.
    fn secret(p: &Pair) {
        fs::create_dir_all(p.dir.join("private2/shop")).unwrap();
        fs::write(p.dir.join("private2/shop/secret"), "secret").unwrap();
    }

    fn untouched(p: &Pair) {
        let t = p.tree("private2");
        assert_eq!(t.len(), 2, "{t:?}");
        assert_eq!(p.read("private2", "shop/secret"), "secret");
        assert!(!p.path("host", "secret").exists());
    }

    #[test]
    fn none_on_the_way_is_followed() {
        for (link, to) in [
            ("workspace", "private2"),
            ("workspace/shop", "private2/shop"),
        ] {
            let mut p = Pair::new(of("workspace/shop"));
            secret(&p);
            p.write("host", "a", "host");
            let l = p.path("vm", link);
            fs::create_dir_all(l.parent().unwrap()).unwrap();
            symlink(p.dir.join(to), &l).unwrap();
            p.start();
            says(&p, &format!("{link}: a link"));
            untouched(&p);
            // also one that stays in the zone's folder
            fs::remove_file(&l).unwrap();
            fs::create_dir_all(p.path("vm", "real/shop")).unwrap();
            symlink(p.path("vm", to.replace("private2", "real").as_str()), &l).unwrap();
            says(&p, &format!("{link}: a link"));
            assert_eq!(fs::read_dir(p.path("vm", "real/shop")).unwrap().count(), 0);
        }
    }

    #[test]
    fn one_that_takes_its_place_is_noticed_without_a_change() {
        let mut p = synced(&[("a", "0")]);
        secret(&p);
        p.stop();
        p.opts.poll = Duration::from_secs(60);
        p.start();
        p.settle();
        // what the start still has to look at
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(p.handle.status().state, State::Synced);
        fs::rename(p.path("vm", "workspace"), p.path("vm", "was")).unwrap();
        symlink(p.dir.join("private2"), p.path("vm", "workspace")).unwrap();
        // well before the next look at everything
        let t = Instant::now();
        p.until_noticed("the error", |s| s.state == State::Failed);
        assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
        p.write("host", "b", "host");
        says(&p, "workspace/shop: moved or replaced");
        std::thread::sleep(Duration::from_secs(1));
        untouched(&p);
        assert!(!p.path("vm", "was/shop/b").exists());
        fs::remove_file(p.path("vm", "workspace")).unwrap();
        fs::rename(p.path("vm", "was"), p.path("vm", "workspace")).unwrap();
        p.until("synced", |s| s.state == State::Synced);
        p.settle();
        assert_eq!(p.read("vm/workspace/shop", "b"), "host");
    }

    /// The parent is a link half of the time, as fast as the zone can do it.
    #[test]
    fn a_parent_swapped_all_the_time_leads_nowhere() {
        let mut p = synced(&[("a", "0")]);
        secret(&p);
        p.stop();
        let (w, was, l) = (
            p.path("vm", "workspace"),
            p.path("vm", "was"),
            p.path("vm", "link"),
        );
        symlink(p.dir.join("private2"), &l).unwrap();
        p.start();
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    fs::rename(&w, &was).unwrap();
                    fs::rename(&l, &w).unwrap();
                    fs::rename(&w, &l).unwrap();
                    fs::rename(&was, &w).unwrap();
                }
            });
            let end = Instant::now() + LONG / 6;
            for i in 0.. {
                p.write("host", &format!("n{}", i % 50), &i.to_string());
                std::thread::sleep(Duration::from_millis(20));
                if Instant::now() > end {
                    break;
                }
            }
            done.store(true, Ordering::SeqCst);
        });
        untouched(&p);
        p.until("synced", |s| s.state == State::Synced);
        p.settle();
        untouched(&p);
        assert_eq!(p.tree("host"), p.tree("vm/workspace/shop"));
    }
}

/// An agent from before the host could name a folder would serve all of its own. It refuses the
/// protocol instead, and the person is told what to do.
#[test]
fn an_agent_that_knows_no_folder_is_not_used() {
    use sekimore_vm_sync::host::Folder;
    use sekimore_vm_sync::wire::{Conn, Msg};
    let p = Pair::new(of("workspace/shop"));
    p.write("host", "a", "host");
    let mut f = Folder::open(&p.dir.join("host"), &p.dir.join("state"), p.opts.clone()).unwrap();
    let h = f.handle();
    let run = std::thread::spawn(move || {
        f.run(&mut || {
            let (a, b) = common::tcp_pair();
            std::thread::spawn(move || {
                let mut c = Conn::new(b.into(), Duration::from_secs(5)).unwrap();
                let hello = c.recv().unwrap();
                assert!(matches!(hello, Msg::Hello { protocol, .. } if protocol != 1));
                let why = "this side speaks sync, protocol 1".into();
                c.send(&Msg::Failed { why }).unwrap();
                let _ = c.drain();
            });
            Ok(a.into())
        })
    });
    let end = Instant::now() + LONG;
    while !h
        .status()
        .error
        .is_some_and(|e| e.contains("build it again"))
    {
        assert!(Instant::now() < end, "{:?}", h.status());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(h.status().state, State::Waiting);
    h.stop();
    run.join().unwrap();
}
