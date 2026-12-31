//! What a person sees who works on both sides.

mod common;

use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::{opts, Pair, LONG};
use sekimore_vm_sync::host::{Answer, Folder, Options, State, Status};

#[test]
fn both_sides_at_first() {
    let mut p = Pair::new(opts());
    p.write("host", "a/b/one.txt", "1");
    p.write("host", "same", "s");
    p.write("host", "empty", "");
    p.write("vm", "same", "s");
    p.write("vm", "c/two.txt", "2");
    fs::create_dir(p.path("vm", "nothing")).unwrap();
    p.write("vm", "big", &"x".repeat(3 << 20));
    p.start();
    let s = p.settle();
    p.same();
    assert_eq!(p.tree("host").len(), 9, "{:?}", p.tree("host").keys());
    assert_eq!(
        (s.state, s.synced, s.pending, s.error),
        (State::Synced, 9, 0, None)
    );
    assert!(s.last_sync.is_some() && s.conflicts.is_empty() && s.skipped.is_empty());
}

#[test]
fn changes_go_both_ways_and_old_versions_are_kept() {
    let p = Pair::synced(
        opts(),
        &[("a", "1"), ("b", "1"), ("d/x", "1"), ("d/y", "1")],
    );
    p.write("vm", "a", "from the vm");
    p.write("host", "b", "from the host");
    fs::remove_file(p.path("vm", "d/x")).unwrap();
    fs::remove_file(p.path("host", "d/y")).unwrap();
    p.settle();
    p.same();
    assert_eq!(p.read("host", "a"), "from the vm");
    assert_eq!(p.read("vm", "b"), "from the host");
    assert_eq!(p.history("host"), ["1", "1"]);
    assert_eq!(p.history("vm"), ["1", "1"]);
    fs::remove_dir(p.path("host", "d")).unwrap();
    p.settle();
    assert!(!p.path("vm", "d").exists());
}

/// As another program: macOS gives no notice of what this process writes, which is right for the
/// sync and not for a test.
fn write_elsewhere(p: &std::path::Path, c: &str) {
    if cfg!(unix) {
        let mut sh = std::process::Command::new("sh");
        let s = sh
            .args(["-c", "printf %s \"$1\" > \"$2\"", "sh", c])
            .arg(p)
            .status();
        assert!(s.unwrap().success());
    } else {
        fs::write(p, c).unwrap();
    }
}

#[test]
fn a_notice_is_faster_than_the_poll() {
    let p = Pair::synced(
        Options {
            poll: Duration::from_secs(600),
            interval: Duration::from_secs(600),
            ..opts()
        },
        &[("d/a", "1")],
    );
    for (from, to, c) in [
        ("vm", "host", "2"),
        ("host", "vm", "3"),
        ("vm", "host", "4"),
    ] {
        write_elsewhere(&p.path(from, "d/a"), c);
        p.until_noticed(to, |_| {
            fs::read_to_string(p.path(to, "d/a")).is_ok_and(|s| s == c)
        });
    }
}

#[test]
fn two_edits_are_both_kept() {
    let mut p = Pair::synced(opts(), &[("n/notes.txt", "0")]);
    p.stop();
    p.write("vm", "n/notes.txt", "vm");
    p.write("host", "n/notes.txt", "host");
    p.start();
    let s = p.settle();
    p.same();
    assert_eq!(p.read("host", "n/notes.txt"), "vm");
    assert_eq!((s.conflict_count, s.conflicts.len()), (1, 1));
    let c = &s.conflicts[0];
    assert!(
        c.starts_with("n/notes.sync-conflict-20") && c.ends_with("-host.txt"),
        "{c}"
    );
    assert_eq!(p.read("vm", c), "host");
    // gone from the list once the person has dealt with it
    fs::remove_file(p.path("host", c)).unwrap();
    assert_eq!(p.settle().conflict_count, 0);
    p.same();
}

#[test]
fn an_edit_wins_over_a_delete() {
    let mut p = Pair::synced(opts(), &[("a", "0"), ("b", "0"), ("c", "0")]);
    p.stop();
    fs::remove_file(p.path("vm", "a")).unwrap();
    p.write("host", "a", "edited");
    fs::remove_file(p.path("host", "b")).unwrap();
    p.write("vm", "b", "edited");
    p.write("vm", "c", "same");
    p.write("host", "c", "same");
    p.start();
    let s = p.settle();
    p.same();
    assert_eq!(
        (p.read("vm", "a"), p.read("host", "b")),
        ("edited".into(), "edited".into())
    );
    assert_eq!(s.conflict_count, 0);
}

#[test]
fn a_file_becomes_a_directory_and_back() {
    let p = Pair::synced(
        opts(),
        &[("a", "0"), ("b/x", "0"), ("c", "0"), ("d/x", "0")],
    );
    for (side, f, d) in [("vm", "a", "b"), ("host", "c", "d")] {
        fs::remove_file(p.path(side, f)).unwrap();
        p.write(side, &format!("{f}/in/side"), "1");
        fs::remove_dir_all(p.path(side, d)).unwrap();
        p.write(side, d, "2");
    }
    p.settle();
    p.same();
    assert_eq!(
        p.read("host", "a/in/side") + &p.read("vm", "d") + &p.read("host", "b"),
        "122"
    );
}

#[test]
fn a_file_here_and_a_directory_there_stay() {
    let mut p = Pair::new(opts());
    p.write("host", "x", "file");
    p.write("vm", "x/y", "dir");
    p.start();
    let s = p.settle();
    assert_eq!(
        (p.read("host", "x"), p.read("vm", "x/y")),
        ("file".into(), "dir".into())
    );
    assert_eq!(s.skipped[0].0, "x");
}

/// One side makes a file of a directory in which the other goes on working.
#[test]
fn work_in_a_directory_that_became_a_file_stays() {
    for (side, far) in [("vm", "host"), ("host", "vm")] {
        let mut p = Pair::synced(opts(), &[("d/a", "0"), ("d/e/b", "0"), ("other", "0")]);
        p.stop();
        fs::remove_dir_all(p.path(side, "d")).unwrap();
        p.write(side, "d", "a file");
        p.write(far, "d/a", "edited");
        p.write(far, "d/e/new", "new");
        p.start();
        let s = p.settle();
        assert_eq!(
            s.skipped,
            [(
                "d".into(),
                "a file on one side and a directory on the other".into()
            )]
        );
        assert_eq!(p.read(side, "d"), "a file");
        assert_eq!(p.read(far, "d/a"), "edited");
        assert_eq!(p.read(far, "d/e/new"), "new");
        assert_eq!(p.read(far, "d/e/b"), "0");
        // the rest goes on, and so does this once the names differ
        p.write(side, "other", "1");
        p.settle();
        assert_eq!(p.read(far, "other"), "1");
        fs::rename(p.path(side, "d"), p.path(side, "d.txt")).unwrap();
        let s = p.settle();
        p.same();
        assert_eq!((s.skipped_count, s.conflict_count), (0, 0), "{side}");
        assert_eq!(p.read(side, "d/a"), "edited");
        assert_eq!(p.read(far, "d.txt"), "a file");
    }
}

#[test]
fn left_out_names_stay() {
    let p = Pair::synced(opts(), &[("a", "0")]);
    p.write("vm", ".git/hooks/pre-commit", "vm");
    p.write("vm", "sub/.GIT", "vm");
    p.write("vm", "Node_Modules/x", "vm");
    for d in [".hg", ".jj", "target", "dist", ".venv"] {
        p.write("vm", &format!("sub/{d}/x"), "vm");
    }
    p.write("host", "p/.git/config", "host");
    p.write("host", "p/file", "host");
    p.write("host", "q/.GIT/config", "host");
    p.write("host", "dist/x", "host");
    p.write("host", "dist/y", "host");
    p.write("host", ".DS_Store", "host");
    // the person is told of theirs, but for what no person made
    let theirs = [(".GIT", 1), (".git", 1), ("dist", 1)];
    assert_eq!(p.settle().left_out, theirs.map(|(n, c)| (n.to_owned(), c)));
    fs::remove_dir_all(p.path("host", "dist")).unwrap();
    assert_eq!(p.settle().left_out.len(), 2);
    assert_eq!(
        p.tree("host")
            .keys()
            .filter(|k| k.to_lowercase().contains("node") || *k == ".git")
            .count(),
        0
    );
    assert_eq!(fs::read_dir(p.path("host", "sub")).unwrap().count(), 0);
    assert!(p.path("vm", "p/file").exists() && !p.path("vm", "p/.git").exists());
    // the directory goes in the VM as far as it was synced, and is not brought back
    fs::remove_dir_all(p.path("host", "sub")).unwrap();
    p.until("the kept one is listed", |s| {
        s.skipped.iter().any(|(f, _)| f == "sub")
    });
    p.settle();
    assert!(p.path("vm", "sub/.GIT").exists() && !p.path("host", "sub").exists());
}

#[test]
fn a_change_of_case_is_a_rename() {
    let p = Pair::synced(
        opts(),
        &[("Readme.txt", "0"), ("Dir/x", "0"), ("other.txt", "0")],
    );
    let list = |side: &str| p.tree(side).into_keys().collect::<Vec<_>>();
    fs::rename(p.path("vm", "Readme.txt"), p.path("vm", "README.txt")).unwrap();
    fs::rename(p.path("vm", "Dir"), p.path("vm", "dir")).unwrap();
    fs::rename(p.path("host", "other.txt"), p.path("host", "Other.txt")).unwrap();
    p.settle();
    assert_eq!(list("host"), ["Other.txt", "README.txt", "dir", "dir/x"]);
    assert_eq!(list("vm"), list("host"));
}

#[test]
fn many_deletes_ask_first() {
    let files: Vec<(String, String)> = (0..12)
        .map(|i| (format!("d/{i:02}"), i.to_string()))
        .collect();
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let mut p = Pair::synced(Options { mass: 5, ..opts() }, &files);
    p.write("host", "other", "x");
    p.settle();
    for side in ["vm", "host"] {
        let far = if side == "vm" { "host" } else { "vm" };
        p.at_once(|p| fs::remove_dir_all(p.path(side, "d")).unwrap());
        let q = p
            .until("a question about all", |s| {
                s.question
                    .as_ref()
                    .is_some_and(|q| q.on_host + q.in_vm == 12)
            })
            .question
            .unwrap();
        assert_eq!(
            (q.on_host.max(q.in_vm), q.on_host.min(q.in_vm), q.all_gone),
            (12, 0, false)
        );
        assert_eq!(
            (q.on_host > 0, q.paths.len(), q.paths[0].as_str()),
            (side == "vm", 12, "d/00")
        );
        p.rounds(5);
        assert!(files.iter().all(|(f, c)| p.read(far, f) == *c));
        assert!(p
            .handle
            .answer("another", Answer::Apply)
            .unwrap_err()
            .contains(&q.id));
        // it still asks after a restart
        p.stop();
        p.start();
        assert_eq!(
            p.until("the question again", |s| s.state == State::Paused)
                .question
                .unwrap()
                .id,
            q.id
        );
        p.handle.answer(&q.id, Answer::Restore).unwrap();
        p.settle();
        p.same();
        assert_eq!(p.tree(side).len(), 14);
    }
    p.at_once(|p| fs::remove_dir_all(p.path("vm", "d")).unwrap());
    let q = p
        .until("a question about all", |s| {
            s.question.as_ref().is_some_and(|q| q.on_host == 12)
        })
        .question
        .unwrap();
    p.handle.answer(&q.id, Answer::Apply).unwrap();
    p.settle();
    p.same();
    assert_eq!(p.tree("host").len(), 1);
    assert_eq!(p.history("host").len(), 12);
    assert!(p.handle.answer(&q.id, Answer::Apply).is_err());
}

/// Far below the number that always asks, and nearly all there is.
#[test]
fn most_of_a_small_project_asks() {
    for (side, conflicts) in [("vm", false), ("host", false), ("vm", true)] {
        let mut p = Pair::new(opts());
        for i in 0..40 {
            p.write("host", &format!("src/{i}"), "mine");
        }
        p.write("host", "README", "mine");
        if conflicts {
            (0..40).for_each(|i| p.write("vm", &format!("src/{i}"), "other"));
        }
        p.start();
        if !conflicts {
            p.settle();
            // what the zone adds does not make it less
            (0..200).for_each(|i| p.write("vm", &format!("junk/{i}"), "j"));
            p.settle();
            p.at_once(|p| fs::remove_dir_all(p.path(side, "src")).unwrap());
        }
        let q = p
            .until("a question about all", |s| {
                s.question
                    .as_ref()
                    .is_some_and(|q| q.on_host + q.in_vm == 40)
            })
            .question
            .unwrap();
        assert!(!q.all_gone && !q.new_in_vm);
        assert_eq!(
            p.read(if side == "vm" { "host" } else { "vm" }, "src/7"),
            "mine"
        );
        p.handle.answer(&q.id, Answer::Restore).unwrap();
        assert_eq!(p.settle().question, None);
        p.same();
        assert_eq!(p.read("vm", "src/7"), "mine");
    }
}

#[test]
fn a_few_of_many_do_not_ask() {
    let mut p = Pair::new(opts());
    for i in 0..41 {
        p.write("host", &format!("{i}"), "mine");
    }
    p.start();
    p.settle();
    // half, but not more; then nine of the rest are too few for the rule, and add up to it
    p.at_once(|p| {
        (0..20).for_each(|i| fs::remove_file(p.path("vm", &format!("{i}"))).unwrap());
    });
    let s = p.until("done, or asked", |s| {
        s.question.is_some() || p.tree("host").len() == 21
    });
    assert_eq!(s.question, None);
    p.settle();
    p.at_once(|p| {
        (20..29).for_each(|i| fs::remove_file(p.path("vm", &format!("{i}"))).unwrap());
    });
    let s = p.until("a question", |s| {
        s.question.as_ref().is_some_and(|q| q.on_host == 9)
    });
    assert_eq!(s.question.unwrap().lately, 20);
    assert_eq!(p.tree("host").len(), 21);
}

#[test]
fn an_answer_is_for_what_was_shown() {
    let names: Vec<String> = (0..8).map(|i| format!("f{i}")).collect();
    let files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "0")).collect();
    let mut p = Pair::synced(Options { mass: 3, ..opts() }, &files);
    p.at_once(|p| (0..6).for_each(|i| p.write("vm", &names[i], "rewritten")));
    let q = p
        .until("a question", |s| {
            s.question.as_ref().is_some_and(|q| q.on_host == 6)
        })
        .question
        .unwrap();
    // the same paths, other contents
    (0..6).for_each(|i| p.write("vm", &names[i], "something else"));
    p.until("another question", |s| {
        s.question
            .as_ref()
            .is_some_and(|r| r.id != q.id && r.on_host == 6)
    });
    // it is answered all the same, by somebody who had read it, and is about nothing any more
    p.handle.answer(&q.id, Answer::Apply).unwrap();
    p.rounds(5);
    assert_eq!(p.read("host", "f0"), "0");
    // a part of what is shown: that goes, and the rest is asked anew
    let q = p.handle.status().question.unwrap();
    (0..2).for_each(|i| p.write("vm", &names[i], "and once more"));
    p.until("the changed one", |s| {
        s.question.as_ref().is_some_and(|r| r.id != q.id)
    });
    p.handle.answer(&q.id, Answer::Apply).unwrap();
    let two = |s: &Status| s.question.as_ref().is_some_and(|q| q.on_host == 2);
    p.until("the rest, though few would go without", two);
    p.rounds(5);
    assert_eq!(p.read("host", "f2"), "something else");
    assert_eq!(p.read("host", "f5"), "something else");
    assert!((0..2).all(|i| p.read("host", &names[i]) == "0"));
    let q = p.handle.status().question.unwrap();
    p.handle.answer(&q.id, Answer::Restore).unwrap();
    assert_eq!(p.settle().question, None);
    p.same();
    assert_eq!(p.read("vm", "f0"), "0");
}

#[test]
fn few_deletes_at_a_time_add_up() {
    let names: Vec<String> = (0..12).map(|i| format!("f{i:02}")).collect();
    let files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "0")).collect();
    let mut p = Pair::synced(Options { mass: 5, ..opts() }, &files);
    (0..4).for_each(|i| fs::remove_file(p.path("vm", &names[i])).unwrap());
    p.settle();
    assert_eq!(p.tree("host").len(), 8);
    p.at_once(|p| {
        (4..7).for_each(|i| fs::remove_file(p.path("vm", &names[i])).unwrap());
    });
    let q = p
        .until("a question about three", |s| {
            s.question.as_ref().is_some_and(|q| q.on_host == 3)
        })
        .question
        .unwrap();
    assert_eq!((q.on_host, q.lately), (3, 4));
    assert_eq!(p.tree("host").len(), 8);
}

#[test]
fn an_undone_delete_ends_the_question() {
    let p = Pair::synced(
        Options { mass: 1, ..opts() },
        &[("a", "0"), ("b", "0"), ("c", "0"), ("d", "0")],
    );
    ["a", "b"]
        .iter()
        .for_each(|f| fs::rename(p.path("vm", f), p.dir.join(f)).unwrap());
    p.until("a question", |s| s.state == State::Paused);
    ["a", "b"]
        .iter()
        .for_each(|f| fs::rename(p.dir.join(f), p.path("vm", f)).unwrap());
    p.settle();
    p.same();
    assert_eq!(p.tree("host").len(), 4);
}

#[test]
fn a_side_that_lost_everything_asks() {
    for side in ["vm", "host"] {
        let mut p = Pair::synced(opts(), &[("a", "0"), ("d/b", "0")]);
        // one after the other they would be single deletes, which nobody is asked about
        p.at_once(|p| {
            fs::remove_dir_all(p.path(side, "d")).unwrap();
            fs::remove_file(p.path(side, "a")).unwrap();
        });
        let far = if side == "vm" { "host" } else { "vm" };
        p.rounds(5);
        let s = p.handle.status();
        assert!(s.question.is_some_and(|q| q.all_gone), "{side}");
        assert_eq!(p.tree(far).len(), 3);
    }
}

#[test]
fn a_new_disk_in_the_vm_deletes_nothing() {
    let mut p = Pair::synced(opts(), &[("a", "0"), ("d/b", "0")]);
    p.stop();
    fs::remove_dir_all(p.dir.join("vm")).unwrap();
    fs::remove_dir_all(p.dir.join("private")).unwrap();
    fs::create_dir(p.dir.join("vm")).unwrap();
    p.start();
    p.settle();
    p.same();
    assert_eq!(p.tree("vm").len(), 3);
}

/// A program that starts just then has a copy of every open file until it runs, the lock's too.
#[cfg(unix)]
#[test]
fn stopped_and_started_while_programs_start() {
    let d = sekimore_vm_sync::testdir::TestDir::new();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    let _ = std::process::Command::new("true").status();
                }
            });
        }
        let refused = (0..3000)
            .filter(|_| Folder::open(&d.join("host"), &d.join("state"), opts()).is_err())
            .count();
        done.store(true, Ordering::SeqCst);
        assert_eq!(refused, 0, "of 3000");
    });
}

/// The person made the zone's disk anew and put another version of the project on it.
#[test]
fn a_new_disk_with_other_contents_asks() {
    for answer in [Answer::Apply, Answer::Restore] {
        let mut p = Pair::synced(opts(), &[("a", "mine"), ("b", "mine"), ("same", "0")]);
        p.stop();
        fs::rename(p.dir.join("private"), p.dir.join("private-old")).unwrap();
        p.write("vm", "a", "other");
        p.write("vm", "b", "other");
        p.write("vm", "new", "other");
        p.start();
        let asked = |s: &Status| s.question.is_some();
        p.until("a question", asked);
        p.rounds(5);
        assert_eq!(
            (p.read("host", "a"), p.tree("host").len()),
            ("mine".into(), 3)
        );
        // the new disk is no less new after a restart
        p.stop();
        p.start();
        let q = p.until("the question again", asked).question.unwrap();
        assert_eq!((q.on_host, q.conflicts, q.in_vm), (2, 2, 0));
        assert!(q.new_in_vm && !q.all_gone);
        p.handle.answer(&q.id, answer).unwrap();
        let s = p.settle();
        p.same();
        let (first, copies) = match answer {
            Answer::Apply => ("other", 2),
            Answer::Restore => ("mine", 0),
        };
        assert_eq!(
            (p.read("host", "a").as_str(), s.conflict_count),
            (first, copies)
        );
        assert_eq!(p.read("host", "new"), "other");
        if answer == Answer::Apply {
            assert_eq!(p.read("vm", &s.conflicts[0]), "mine");
        } else {
            assert_eq!(p.history("vm"), ["other", "other"]);
        }
        // from here on it is a folder like any other
        p.write("host", "b", "1");
        p.write("vm", "b", "2");
        let s = p.settle();
        assert_eq!((s.question, s.conflict_count), (None, copies + 1));
    }
}

#[test]
fn many_conflicts_ask() {
    let mut p = Pair::new(Options { mass: 5, ..opts() });
    for i in 0..6 {
        p.write("host", &format!("{i}"), "mine");
        p.write("vm", &format!("{i}"), "other");
    }
    p.start();
    let q = p.until("a question", |s| s.question.is_some()).question;
    let q = q.unwrap();
    assert_eq!((q.on_host, q.conflicts, q.new_in_vm), (6, 6, false));
    assert_eq!(p.tree("host").len(), 6);
    p.handle.answer(&q.id, Answer::Apply).unwrap();
    assert_eq!(p.settle().conflict_count, 6);
    p.same();
}

#[test]
fn a_host_folder_that_is_gone_is_not_an_empty_one() {
    let mut p = Pair::synced(opts(), &[("a", "0"), ("d/b", "0")]);
    let away = p.dir.join("away");
    // Windows does not let go of a folder that is held open
    if fs::rename(p.dir.join("host"), &away).is_ok() {
        p.until("failed", |s| {
            s.state == State::Failed && s.error.as_ref().unwrap().contains("gone")
        });
        // an empty one in its place is another folder
        fs::create_dir(p.dir.join("host")).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(p.tree("vm").len(), 3);
        assert_eq!(p.handle.status().state, State::Failed);
        fs::remove_dir(p.dir.join("host")).unwrap();
        p.stop();
    } else {
        p.stop();
        fs::rename(p.dir.join("host"), &away).unwrap();
    }
    let e = Folder::open(&p.dir.join("host"), &p.dir.join("state"), opts())
        .err()
        .unwrap();
    assert!(e.to_string().contains("is gone"), "{e}");
    assert!(!p.dir.join("host").exists());
    // the place where a disk was mounted; the Finder has been there
    fs::create_dir(p.dir.join("host")).unwrap();
    p.write("host", ".DS_Store", "x");
    let e = Folder::open(&p.dir.join("host"), &p.dir.join("state"), opts())
        .err()
        .unwrap();
    assert!(e.to_string().contains("is empty and another one"), "{e}");
    fs::remove_dir_all(p.dir.join("host")).unwrap();
    fs::rename(&away, p.dir.join("host")).unwrap();
    p.start();
    p.settle();
    p.same();
}

/// The person points the project at another folder of theirs, or puts one in the same place.
#[test]
fn another_folder_on_the_host_deletes_nothing() {
    // the last: where a file system gives the number of the deleted folder again
    for (place, first_stays) in [("second", true), ("host", true), ("host", false)] {
        let was = [("a", "0"), ("b", "0"), ("same", "0")];
        let mut p = Pair::synced(opts(), &was);
        p.write("vm", "zones", "vm");
        p.settle();
        p.stop();
        if first_stays {
            fs::rename(p.dir.join("host"), p.dir.join("first")).unwrap();
        } else {
            fs::remove_dir_all(p.dir.join("host")).unwrap();
        }
        fs::create_dir(p.dir.join(place)).unwrap();
        p.host = place;
        for (f, c) in [("a", "other"), ("same", "0"), ("x", "x")] {
            fs::write(p.dir.join(place).join(f), c).unwrap();
        }
        p.start();
        // both have an `a`, and nobody knows whose is newer
        let q = p.until("a question", |s| s.question.is_some()).question;
        let q = q.unwrap();
        assert!(q.new_on_host && !q.new_in_vm && !q.record_lost, "{q:#?}");
        // the reason outlives the process
        p.at_once(|_| ());
        let q = p.until("a question", |s| s.question.is_some()).question;
        let q = q.unwrap();
        assert!(q.new_on_host && !q.new_in_vm && !q.record_lost, "{q:#?}");
        assert_eq!((q.deleted, q.conflicts, q.paths.len()), (0, 1, 1), "{q:#?}");
        p.handle.answer(&q.id, Answer::Apply).unwrap();
        let s = p.settle();
        assert_eq!(s.conflicts.len(), 1);
        assert_eq!(p.tree(place).get("b"), Some(&"0".into()));
        assert_eq!(p.tree(place), p.tree("vm"));
        for (f, c) in [("a", "0"), ("same", "0"), ("x", "x"), ("zones", "vm")] {
            assert_eq!(p.read("vm", f), c);
        }
        assert_eq!(p.read(place, &s.conflicts[0]), "other");
        // and the first one is as it was
        if first_stays {
            assert_eq!(p.tree("first").len(), 4);
        }

        // from here on a delete is one again
        fs::remove_file(p.path(place, "b")).unwrap();
        p.settle();
        assert!(!p.path("vm", "b").exists());
    }
}

/// An empty one at another place is what the person wants.
#[test]
fn an_empty_folder_elsewhere_is_filled() {
    let mut p = Pair::synced(opts(), &[("a", "0"), ("b", "0")]);
    p.stop();
    fs::create_dir(p.dir.join("second")).unwrap();
    p.host = "second";
    p.start();
    assert_eq!(p.settle().question, None);
    assert_eq!(p.tree("second"), p.tree("vm"));
    assert_eq!(p.tree("vm").len(), 2);
}

/// It is the same one: what was deleted meanwhile stays deleted.
#[test]
fn a_folder_that_was_moved_goes_on() {
    let mut p = Pair::synced(opts(), &[("a", "0"), ("b", "0"), ("c", "0")]);
    p.stop();
    // where the time of birth is not known it is another one
    if fs::metadata(p.dir.join("host")).unwrap().created().is_err() {
        return;
    }
    fs::rename(p.dir.join("host"), p.dir.join("moved")).unwrap();
    p.host = "moved";
    fs::remove_file(p.path("moved", "b")).unwrap();
    p.start();
    let s = p.settle();
    assert_eq!((s.question, s.conflicts.len()), (None, 0));
    assert_eq!(p.tree("moved").len(), 2);
    assert_eq!(p.tree("moved"), p.tree("vm"));
}

/// A question about very much that has become one about little is none any more.
#[test]
fn a_question_that_shrinks_goes_away() {
    let files: Vec<String> = (0..60).map(|i| format!("f{i}")).collect();
    let files: Vec<_> = files.iter().map(|f| (f.as_str(), "0")).collect();
    let o = Options { mass: 20, ..opts() };
    let mut p = Pair::synced(o, &files);
    p.at_once(|p| (0..25).for_each(|i| fs::remove_file(p.path("vm", &format!("f{i}"))).unwrap()));
    p.until("a question", |s| s.question.is_some());
    (3..25).for_each(|i| p.write("vm", &format!("f{i}"), "0"));
    assert_eq!(p.settle().question, None);
    p.same();
    assert_eq!(p.tree("host").len(), 57);
}

#[test]
fn a_lost_record_loses_no_file() {
    let mut p = Pair::synced(opts(), &[("a", "0"), ("b", "0"), ("c", "0")]);
    p.stop();
    fs::write(p.dir.join("state/base"), "nonsense\n").unwrap();
    p.write("host", "a", "host");
    p.write("vm", "a", "vm");
    fs::remove_file(p.path("vm", "b")).unwrap();
    p.start();
    let s = p.until("a question", |s| s.question.is_some());
    assert!(s.error.unwrap().contains("compared anew"));
    let q = s.question.unwrap();
    assert!(q.record_lost && !q.new_in_vm && q.conflicts == 1, "{q:#?}");
    assert_eq!(p.read("host", "a"), "host");
    p.handle.answer(&q.id, Answer::Apply).unwrap();
    let s = p.settle();
    p.same();
    assert_eq!(
        (p.read("host", "a"), p.read("vm", "b"), s.conflict_count),
        ("vm".into(), "0".into(), 1)
    );
}

/// One wrong byte anywhere in the record makes no conflicts of what only the person edited.
#[test]
fn a_damaged_record_asks_before_it_touches_an_edit() {
    let names: Vec<String> = (0..30).map(|i| format!("h/{i}")).collect();
    let files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "0")).collect();
    let mut p = Pair::synced(opts(), &files);
    p.stop();
    for n in &names[..10] {
        p.write("host", n, "newer");
    }
    let base = p.dir.join("state/base");
    let mut text = fs::read(&base).unwrap();
    let middle = text.len() / 2;
    text[middle] = 0;
    fs::write(&base, text).unwrap();
    p.start();
    let asked = |s: &Status| s.question.is_some();
    p.until("a question", asked);
    // it is remembered over a restart
    p.stop();
    p.start();
    let q = p.until("the question again", asked).question.unwrap();
    assert!(q.record_lost && q.conflicts == 10, "{q:#?}");
    assert!(names[..10].iter().all(|n| p.read("host", n) == "newer"));
    p.handle.answer(&q.id, Answer::Restore).unwrap();
    let s = p.settle();
    p.same();
    assert_eq!(
        (p.read("vm", "h/3").as_str(), s.conflict_count),
        ("newer", 0)
    );
}

/// What the history says it takes is what the disk gives for it, deep directories included.
#[cfg(target_os = "linux")]
#[test]
fn a_deep_history_is_weighed_whole() {
    use std::os::unix::fs::MetadataExt;
    fn blocks(d: &std::path::Path) -> u64 {
        let of = |e: fs::DirEntry| match e.file_type().unwrap().is_dir() {
            true => blocks(&e.path()),
            false => e.metadata().unwrap().blocks() * 512,
        };
        let all: u64 = fs::read_dir(d).unwrap().map(|e| of(e.unwrap())).sum();
        all + fs::metadata(d).unwrap().blocks() * 512
    }
    let max = 4 << 20;
    let mut p = Pair::new(Options {
        history_max: max,
        ..opts()
    });
    p.write("host", "keep", "k");
    p.start();
    p.settle();
    let deep = |i: usize, j: usize| format!("{i}x{j}/{}f", "d/".repeat(100));
    for i in 0..3 {
        for version in ["1", "2"] {
            (0..9).for_each(|j| p.write("vm", &deep(i, j), version));
            p.settle();
        }
        let all = p.dir.join("state/history");
        let (says, takes) = (p.handle.status().history, blocks(&all));
        assert!(takes <= says + says / 5, "{takes} on the disk, {says} said");
        assert!(says <= max + (1 << 20), "{says}");
    }
    let s = p.handle.status().history;
    p.stop();
    p.start();
    p.settle();
    assert_eq!(p.handle.status().history, s, "counted anew");
}

/// As after a kill between "the file is there" and "it is noted": there is no version both had, so
/// an edit made then cannot be told from two edits.
#[test]
fn an_edit_before_the_first_note_keeps_both() {
    let mut p = Pair::new(opts());
    p.write("host", "a", "edited");
    p.write("vm", "a", "0");
    p.start();
    let s = p.settle();
    p.same();
    assert_eq!((p.read("host", "a"), s.conflict_count), ("0".into(), 1));
    assert_eq!(p.read("vm", &s.conflicts[0]), "edited");
}

#[test]
fn a_flood_in_the_vm_pushes_out_no_version_of_the_persons() {
    let mut p = Pair::new(Options {
        history_max: 1 << 20,
        ..opts()
    });
    let mine = |i: usize| format!("mine {i} ").repeat(3000);
    (0..10).for_each(|i| p.write("host", &format!("m/{i}"), &mine(i)));
    p.start();
    p.settle();
    // the zone writes over all of them, and then more and more
    (0..10).for_each(|i| p.write("vm", &format!("m/{i}"), "zone"));
    p.settle();
    for round in 0..15 {
        (0..4).for_each(|i| p.write("vm", &format!("f/{i}"), &format!("{round}").repeat(50_000)));
        assert_eq!(p.settle().question, None);
    }
    let kept = p.history("host");
    assert!((0..10).all(|i| kept.contains(&mine(i))));
    let zones = kept
        .iter()
        .filter(|c| c.starts_with('1') && c.len() > 50_000)
        .count();
    assert!((1..30).contains(&zones), "{zones}");
    assert!(kept.iter().map(String::len).sum::<usize>() < 1 << 20);
    assert!((500_000..=1 << 20).contains(&p.handle.status().history));
}

#[test]
fn a_history_full_of_the_persons_versions_asks() {
    let mut p = Pair::new(Options {
        history_max: 100_000,
        ..opts()
    });
    for i in 0..6 {
        p.write("host", &format!("{i}"), &format!("{i}").repeat(30_000));
    }
    p.write("host", "small", "s");
    p.start();
    p.settle();
    (0..2).for_each(|i| p.write("vm", &format!("{i}"), "zone"));
    assert_eq!(p.settle().question, None);
    p.at_once(|p| {
        (2..4).for_each(|i| fs::remove_file(p.path("vm", &format!("{i}"))).unwrap());
    });
    let full = |s: &Status| {
        s.question
            .as_ref()
            .is_some_and(|q| q.on_host == 2 || q.history_full)
    };
    let q = p.until("a question", full).question.unwrap();
    assert!(q.history_full && !q.all_gone);
    assert_eq!(p.read("host", "3").len(), 30_000);
    p.stop();
    p.start();
    let q = p
        .until("the question again", |s| s.question.is_some())
        .question
        .unwrap();
    p.handle.answer(&q.id, Answer::Restore).unwrap();
    p.settle();
    p.same();
    assert_eq!(p.read("vm", "3").len(), 30_000);
    assert!(p.history("host").contains(&"0".repeat(30_000)));
    // the person lets the oldest go
    p.at_once(|p| {
        (2..4).for_each(|i| fs::remove_file(p.path("vm", &format!("{i}"))).unwrap());
    });
    let q = p
        .until("a question", |s| {
            s.question.as_ref().is_some_and(|q| q.on_host == 2)
        })
        .question
        .unwrap();
    p.handle.answer(&q.id, Answer::Apply).unwrap();
    assert_eq!(p.settle().question, None);
    p.same();
    let kept = p.history("host");
    assert!(kept.contains(&"3".repeat(30_000)));
    assert!(kept.iter().map(String::len).sum::<usize>() <= 100_000);
}

/// While only contents change, only the changed files are compared.
#[test]
fn edits_between_other_changes() {
    let p = Pair::synced(
        opts(),
        &[("a", "0"), ("b", "0"), ("d/c", "0"), ("d/e", "0")],
    );
    p.write("vm", ".git/x", "stays");
    // elsewhere the two spellings are one file
    let spellings = cfg!(target_os = "linux");
    for i in 1..12 {
        let twice = spellings && i % 4 == 2;
        let v = i.to_string();
        p.write("vm", "a", &v);
        p.write("host", "d/c", &v);
        match i % 4 {
            0 => p.write("host", &format!("new{i}"), &v),
            1 => p.write("vm", &format!("n/new{i}"), &v),
            _ if !spellings => {}
            2 => p.write("vm", "d/C", "another spelling"),
            _ => fs::remove_file(p.path("vm", "d/C")).unwrap(),
        }
        if i % 3 == 0 {
            p.write("host", "b", &format!("host {v}"));
            p.write("vm", "b", &format!("vm {v}"));
        }
        let s = p.settle();
        assert_eq!(
            (p.read("host", "a"), p.read("vm", "d/c")),
            (v.clone(), if twice { (i - 1).to_string() } else { v }),
            "{i}"
        );
        assert_eq!(p.read("host", "b"), p.read("vm", "b"));
        assert_eq!(s.conflict_count, i / 3, "{:?}", s.conflicts);
        assert_eq!(
            s.skipped_count,
            if twice { 2 } else { 0 },
            "{:?}",
            s.skipped
        );
    }
}

#[test]
fn two_processes_and_overlapping_folders_are_refused() {
    let p = Pair::synced(opts(), &[("a", "0")]);
    let open = |h: &str, s: &str| {
        Folder::open(&p.dir.join(h), &p.dir.join(s), opts())
            .err()
            .map(|e| e.to_string())
    };
    assert!(open("host", "state").unwrap().contains("another process"));
    assert!(open("other", "other/state").unwrap().contains("overlap"));
    assert!(open("s2/files", "s2").unwrap().contains("overlap"));
}

#[test]
fn a_cut_link_leaves_no_half_file() {
    let mut p = Pair::new(Options {
        retry: Duration::from_millis(5),
        ..opts()
    });
    let text = |i: usize| format!("{i}").repeat(20_000 + i * 1000);
    for i in 0..20 {
        p.write("host", &format!("h/{i}"), &text(i));
        p.write("vm", &format!("v/{i}"), &text(i));
    }
    p.write("host", "both", "host");
    p.write("vm", "both", "vm");
    // each link lives a little longer than the one before
    p.life.store(100, Ordering::SeqCst);
    p.start();
    for i in 1..60 {
        p.life.store(100 + i * i * 400, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(15));
        for side in ["host", "vm"] {
            for (f, c) in p.tree(side) {
                if let Some((d, n)) = f
                    .split_once('/')
                    .filter(|(d, n)| d.len() == 1 && n.parse::<usize>().is_ok())
                {
                    // read while it may be on its way away: whole, or not there
                    assert!(
                        c.is_empty() || c == text(n.parse().unwrap()),
                        "{side}/{d}/{n} has {} bytes",
                        c.len()
                    );
                }
            }
        }
    }
    p.life.store(u64::MAX, Ordering::SeqCst);
    let s = p.settle();
    p.same();
    assert_eq!(p.tree("host").len(), 44, "{:?}", p.tree("host").keys());
    assert_eq!(s.conflict_count, 1);
}

#[test]
fn what_a_killed_run_left_is_cleared_up() {
    let mut p = Pair::synced(opts(), &[("a", "0")]);
    p.stop();
    for side in ["host", "vm"] {
        p.write(side, "d/.sekimore-sync-tmp-1", "half a fi");
        p.write(side, "d/.sekimore-sync-old-1", "an old version");
        p.write(side, "d/x", "0");
    }
    p.start();
    p.settle();
    p.same();
    assert_eq!(
        p.tree("host").into_keys().collect::<Vec<_>>(),
        ["a", "d", "d/x"]
    );
    assert_eq!(
        (p.history("host"), p.history("vm")),
        (
            vec!["an old version".to_owned()],
            vec!["an old version".to_owned()]
        )
    );
}

#[test]
fn a_file_being_written_waits() {
    let p = Pair::synced(
        Options {
            quiet: Duration::from_millis(500),
            ..opts()
        },
        &[("a", "0")],
    );
    let (mut text, mut writes) = (String::new(), 0);
    let began = Instant::now();
    while writes < 20 {
        assert!(
            began.elapsed() < LONG,
            "this machine never writes often enough"
        );
        let last = Instant::now();
        text += &writes.to_string();
        p.write("vm", "log", &text);
        p.handle.wake();
        std::thread::sleep(Duration::from_millis(60));
        writes += 1;
        let there = p.path("host", "log").exists();
        // a machine that stood still for longer has made it a file that is written no more
        if last.elapsed() < Duration::from_millis(400) {
            assert!(!there, "after {writes}");
        } else {
            fs::remove_file(p.path("vm", "log")).unwrap();
            p.settle();
            (text, writes) = (String::new(), 0);
        }
    }
    p.settle();
    assert_eq!(p.read("host", "log"), text);
}

#[test]
fn a_file_that_is_too_large_stays() {
    let mut p = Pair::new(Options {
        max_file: 1000,
        ..opts()
    });
    p.write("vm", "big", &"x".repeat(1001));
    p.write("host", "big2", &"x".repeat(1001));
    p.write("vm", "fits", &"x".repeat(1000));
    p.start();
    let s = p.settle();
    assert_eq!(
        p.tree("host").into_keys().collect::<Vec<_>>(),
        ["big2", "fits"]
    );
    assert_eq!(
        s.skipped,
        [
            ("big".into(), "too-large".into()),
            ("big2".into(), "too-large".into())
        ]
    );
}

#[test]
fn too_many_files_stop_it() {
    let mut p = Pair::new(Options {
        max_entries: 10,
        ..opts()
    });
    (0..11).for_each(|i| p.write("vm", &i.to_string(), "x"));
    p.write("host", "a", "x");
    p.start();
    p.until("failed", |s| {
        s.state == State::Failed && s.error.as_ref().unwrap().contains("more than 10 files")
    });
    assert_eq!(p.tree("host").len(), 1);
    fs::remove_file(p.path("vm", "3")).unwrap();
    fs::remove_file(p.path("vm", "4")).unwrap();
    p.settle();
    p.same();
}

#[test]
fn a_nearly_full_host_disk_takes_nothing() {
    let mut p = Pair::new(Options {
        reserve: u64::MAX / 2,
        ..opts()
    });
    p.write("vm", "a", "x");
    p.write("host", "b", "x");
    p.start();
    let s = p.until("told", |s| s.error.is_some() && s.skipped_count == 1);
    assert!(s.error.unwrap().contains("nearly full"));
    assert_eq!((s.state, s.skipped[0].0.as_str()), (State::Syncing, "a"));
    p.until("the other way", |_| p.path("vm", "b").exists());
    assert!(!p.path("host", "a").exists());
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn mode(p: &Pair, side: &str, f: &str) -> u32 {
        fs::metadata(p.path(side, f)).unwrap().permissions().mode() & 0o7777
    }

    fn chmod(p: &Pair, side: &str, f: &str, m: u32) {
        fs::set_permissions(p.path(side, f), fs::Permissions::from_mode(m)).unwrap();
    }

    #[test]
    fn of_the_mode_only_the_executable_bit_goes_over() {
        let p = Pair::synced(opts(), &[("a", "0"), ("secret", "0")]);
        chmod(&p, "vm", "a", 0o4755);
        chmod(&p, "host", "secret", 0o600);
        p.settle();
        assert_eq!(
            mode(&p, "host", "a") & 0o7111,
            0o111 & mode(&p, "host", "a") | 0o100
        );
        p.write("vm", "secret", "1");
        p.settle();
        assert_eq!(
            (
                p.read("host", "secret").as_str(),
                mode(&p, "host", "secret")
            ),
            ("1", 0o600)
        );
    }

    #[test]
    fn a_host_without_the_bit_keeps_the_vms() {
        let p = Pair::synced(
            Options {
                exec: false,
                ..opts()
            },
            &[("a", "0")],
        );
        chmod(&p, "vm", "a", 0o755);
        p.settle();
        assert_eq!(mode(&p, "vm", "a"), 0o755);
        p.write("vm", "a", "1");
        p.settle();
        assert_eq!(
            (p.read("host", "a").as_str(), mode(&p, "vm", "a")),
            ("1", 0o755)
        );
        p.write("host", "a", "1");
        p.settle();
        assert_eq!(mode(&p, "vm", "a"), 0o755);
    }

    #[test]
    fn links_and_special_files_stay_and_are_listed() {
        let mut p = Pair::new(opts());
        let canary = p.dir.join("canary");
        fs::create_dir(&canary).unwrap();
        fs::write(canary.join("secret"), "s").unwrap();
        for side in ["host", "vm"] {
            symlink(&canary, p.path(side, &format!("{side}-dir"))).unwrap();
            symlink(canary.join("secret"), p.path(side, &format!("{side}-file"))).unwrap();
            symlink(".", p.path(side, &format!("{side}-loop"))).unwrap();
            let fifo = p.path(side, &format!("{side}-fifo"));
            assert!(std::process::Command::new("mkfifo")
                .arg(fifo)
                .status()
                .unwrap()
                .success());
            std::os::unix::net::UnixListener::bind(p.path(side, &format!("{side}-sock"))).unwrap();
        }
        // where the host has a link, the VM has a directory
        p.write("vm", "host-dir/x", "through the link?");
        p.write("vm", "host-file", "through the link?");
        p.write("vm", "ok", "1");
        p.start();
        let s = p.settle();
        assert_eq!(p.read("host", "ok"), "1");
        assert_eq!(common::tree(&canary).len(), 1);
        assert_eq!(fs::read_to_string(canary.join("secret")).unwrap(), "s");
        assert!(fs::symlink_metadata(p.path("host", "host-file"))
            .unwrap()
            .is_symlink());
        assert_eq!(s.skipped_count, 10, "{:?}", s.skipped);
        assert_eq!(p.tree("host").len(), 6);
    }

    #[test]
    fn a_synced_file_that_becomes_a_link_deletes_nothing() {
        let p = Pair::synced(opts(), &[("a", "0"), ("d/x", "0"), ("b", "0")]);
        fs::remove_file(p.path("vm", "a")).unwrap();
        symlink("/etc/passwd", p.path("vm", "a")).unwrap();
        fs::remove_dir_all(p.path("vm", "d")).unwrap();
        symlink("/etc", p.path("vm", "d")).unwrap();
        let s = p.until("listed", |s| s.skipped_count == 2);
        assert_eq!(s.skipped[0], ("a".into(), "a link on the VM".into()));
        p.settle();
        assert_eq!(
            (p.read("host", "a"), p.read("host", "d/x")),
            ("0".into(), "0".into())
        );
    }

    #[test]
    fn what_cannot_be_read_is_not_deleted() {
        let p = Pair::synced(opts(), &[("d/x", "0"), ("a", "0"), ("b", "0")]);
        if fs::metadata("/proc/self").is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0) {
            return; // root reads everything
        }
        chmod(&p, "vm", "d", 0);
        chmod(&p, "vm", "a", 0);
        p.until("listed", |s| s.skipped_count == 2);
        p.settle();
        assert_eq!(p.tree("host").len(), 4);
        chmod(&p, "vm", "d", 0o755);
        chmod(&p, "vm", "a", 0o644);
        p.settle();
        p.same();
    }
}

/// Junctions are the links anybody may make on Windows.
#[cfg(windows)]
#[test]
fn a_junction_is_a_link() {
    let mut p = Pair::new(opts());
    let canary = p.dir.join("canary");
    fs::create_dir(&canary).unwrap();
    fs::write(canary.join("secret"), "s").unwrap();
    common::junction(&canary, &p.path("host", "j"));
    common::junction(&canary, &p.path("vm", "k"));
    p.write("vm", "j/x", "through the link?");
    p.write("host", "k/x", "through the link?");
    p.write("vm", "ok", "1");
    p.start();
    let s = p.settle();
    assert_eq!(p.read("host", "ok"), "1");
    assert_eq!(
        common::tree(&canary).into_iter().collect::<Vec<_>>(),
        [("secret".into(), "s".into())]
    );
    assert!(!p.path("vm", "j/secret").exists() && !p.path("host", "k/secret").exists());
    assert_eq!(s.skipped_count, 2, "{:?}", s.skipped);
}

/// A connection as vfkit carries it: the guest's end closes only when a write to a host that is
/// gone fails. The agent has to end by itself, or its lock would keep the next one out.
#[cfg(unix)]
#[test]
fn the_agent_ends_after_a_host_that_left_without_a_word() {
    use sekimore_vm_sync::testdir::TestDir;
    use sekimore_vm_sync::wire::{Conn, Msg, PROTOCOL};
    use std::os::unix::net::UnixStream;
    use std::time::Instant;
    let through_vfkit = || {
        let ((host, h), (g, guest)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        let (h2, g2) = (h.try_clone().unwrap(), g.try_clone().unwrap());
        std::thread::spawn(move || std::io::copy(&mut &h2, &mut &g2));
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut &g, &mut &h);
            let _ = g.shutdown(std::net::Shutdown::Both);
        });
        (host, guest)
    };
    let d = TestDir::new();
    fs::create_dir(d.join("vm")).unwrap();
    for waits in [false, true, false] {
        let (host, guest) = through_vfkit();
        let (vm, private) = (d.join("vm"), d.join("private"));
        let agent =
            std::thread::spawn(move || sekimore_vm_sync::agent::serve(guest.into(), &vm, &private));
        let mut c = Conn::new(host.into(), Duration::from_secs(5)).unwrap();
        c.send(&Msg::Hello {
            protocol: PROTOCOL,
            kind: "sync".into(),
        })
        .unwrap();
        // not "still in use"
        assert!(matches!(c.recv().unwrap(), Msg::Welcome { .. }));
        if waits {
            c.send(&Msg::Wait { ms: 300_000 }).unwrap();
        }
        // silence for longer than that is no reason to leave
        std::thread::sleep(Duration::from_millis(1500));
        assert!(!agent.is_finished());
        drop(c);
        let end = Instant::now() + Duration::from_secs(8);
        while !agent.is_finished() {
            assert!(Instant::now() < end, "still there");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// What arrived and is deleted or renamed at once was in no listing of its side: that it is gone is
/// no change there. It is one all the same, and nobody is told "synced" meanwhile. macOS tells of a
/// change up to a tenth of a second later, and so long the status may still say "synced". Nor does
/// it tell a process of its own changes: another one makes them there. In all of this time nobody
/// looks at everything, so it is the notice that is seen here.
#[test]
fn what_goes_as_soon_as_it_arrived_is_gone() {
    let keep: Vec<String> = (0..60).map(|i| format!("keep/{i}")).collect(); // no question
    let keep: Vec<(&str, &str)> = keep.iter().map(|k| (k.as_str(), "0")).collect();
    let late = Duration::from_secs(60);
    let p = Pair::synced(
        Options {
            poll: late,
            ..opts()
        },
        &keep,
    );
    let mac = cfg!(target_os = "macos");
    let sh = |script: &str, a: &Path, b: &Path| {
        let mut c = std::process::Command::new("/bin/sh");
        let c = c.args(["-c", script, "sh"]).arg(a).arg(b);
        assert!(c.status().unwrap().success(), "{script}");
    };
    let mut round = 0;
    for (from, to) in [("host", "vm"), ("vm", "host")] {
        for said in [false, true] {
            for how in [
                "delete a file",
                "delete a folder",
                "rename a file",
                "rename a folder",
            ] {
                round += 1;
                let what = format!("{how} on the {to}, {said}");
                let (d, f) = (format!("new{round}"), format!("new{round}/f"));
                if mac {
                    let write = "mkdir \"$1\" && printf 1 > \"$2\"";
                    sh(write, &p.path(from, &d), &p.path(from, &f));
                } else {
                    p.write(from, &f, "1");
                }
                p.until(&what, |_| p.path(to, &f).exists());
                // at once, or as soon as the folder says that it is done
                if said {
                    p.until(&what, |s| s.state == State::Synced);
                }
                let (at, away) = match how.ends_with("file") {
                    true => (&f, format!("{d}/g")),
                    false => (&d, format!("{d}-g")),
                };
                let at = p.path(to, at);
                let change = || match how {
                    "delete a file" => fs::remove_file(&at),
                    "delete a folder" => fs::remove_dir_all(&at),
                    _ => fs::rename(&at, p.path(to, &away)),
                };
                let began = Instant::now();
                if mac {
                    let script = match how.starts_with("delete") {
                        true => "rm -r \"$1\"",
                        false => "mv \"$1\" \"$2\"",
                    };
                    sh(script, &at, &p.path(to, &away));
                    p.until(&what, |_| !p.path(from, &f).exists());
                }
                // Windows: it may be in use for a moment
                while !mac && change().is_err() && at.exists() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                // the first "synced" is already true
                p.until(&what, |s| {
                    s.state == State::Syncing || !p.path(from, &f).exists()
                });
                p.until(&what, |s| s.state == State::Synced);
                assert!(
                    !p.path(from, &f).exists(),
                    "{what}: synced, and it is there"
                );
                p.settle();
                assert!(
                    began.elapsed() < late / 2,
                    "{what}: found by a look at everything"
                );
                p.same();
                assert!(!at.exists(), "{what}: it came back");
                assert_eq!(p.path(from, &away).exists(), how.starts_with("rename"));
            }
        }
    }
}

// EXPERIMENT, not to be merged
#[cfg(target_os = "macos")]
#[test]
fn exp_many() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    for (flags, flush) in [("26", false), ("18", false), ("18", true)] {
        let (mut bad, mut seen, mut secs) =
            (0, std::collections::BTreeMap::<String, u32>::new(), vec![]);
        for _ in 0..10 {
            let t = Instant::now();
            let go = |_| {
                let mut c = Command::new(std::env::current_exe().unwrap());
                c.args(["what_goes_as_soon_as_it_arrived_is_gone", "--exact"])
                    .env("EXP_FLAGS", flags)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                if flush {
                    c.env("EXP_FLUSH", "1");
                }
                c.spawn().unwrap()
            };
            let run: Vec<_> = (0..6).map(go).collect();
            for r in run {
                let o = r.wait_with_output().unwrap();
                if !o.status.success() {
                    bad += 1;
                    let s = String::from_utf8_lossy(&o.stdout).into_owned();
                    let l = s
                        .lines()
                        .find(|l| l.contains("on the "))
                        .unwrap_or("?")
                        .to_owned();
                    *seen.entry(l).or_default() += 1;
                }
            }
            secs.push(t.elapsed().as_secs());
        }
        let _ = writeln!(
            fs::File::options().write(true).open("/dev/stderr").unwrap(),
            "EXP test loop flags {flags} flush {flush}: {bad} of 60 failed, {secs:?} s, {seen:?}"
        );
    }
}
