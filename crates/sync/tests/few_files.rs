//! A process has 256 open files on macOS, and 1024 as a service of systemd. The limit holds for a
//! whole process, so this is one of its own.
#![cfg(unix)]

mod common;

use std::fs;

use common::*;
use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
use sekimore_vm_sync::host::{Answer, State};
use sekimore_vm_sync::model::{Key, Sha};
use sekimore_vm_sync::tree::Tree;

/// More than the limit.
const MANY: usize = 300;

#[test]
fn any_number_of_directories_at_once() {
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(256),
            maximum: getrlimit(Resource::Nofile).maximum,
        },
    )
    .unwrap();
    both_ways();
    refused();
}

/// They appear on both sides, and go on both.
fn both_ways() {
    let mut p = Pair::new(opts());
    for i in 0..MANY {
        p.write("host", &format!("h/{i}/f"), "host");
        p.write("vm", &format!("v/{i}/f"), "vm");
    }
    p.start();
    p.settle();
    assert_eq!(p.tree("host").len(), 4 * MANY + 2);
    p.same();
    for (side, other, d) in [("vm", "host", "h"), ("host", "vm", "v")] {
        fs::remove_dir_all(p.path(side, d)).unwrap();
        // one that comes while they are still being deleted is about a part: then there is another
        let asked = std::cell::Cell::new(false);
        p.until("the deletes", |s| {
            if let Some(q) = &s.question {
                // it may have changed since
                asked.set(asked.get() | p.handle.answer(&q.id, Answer::Apply).is_ok());
            }
            s.state == State::Synced && s.question.is_none() && !p.path(other, d).exists()
        });
        assert!(asked.get());
    }
    p.settle();
    assert_eq!(p.tree("host").len(), 0);
    p.same();
}

/// In each directory one file does not get its name, as somebody else has it.
fn refused() {
    let d = sekimore_vm_sync::testdir::TestDir::new();
    fs::create_dir(d.join("w")).unwrap();
    let mut t = Tree::open(&d.join("w"), &d.join("h")).unwrap();
    let key = Key::File(Sha::of(b"new"), false);
    for i in 0..MANY {
        fs::create_dir(d.join("w").join(i.to_string())).unwrap();
        fs::write(d.join("w").join(format!("{i}/f")), "mine").unwrap();
        let mut body = Some(b"new".to_vec());
        let s = t.stage(&format!("{i}/f"), key, None, &mut || Ok(body.take()));
        let s = s.unwrap_or_else(|e| panic!("{i}: {e}"));
        assert!(t.commit(vec![s], &[], &mut |_| Ok(()))[0].is_err());
    }
    t.flush_dirs().unwrap();
    t.clear_failed();
    let all = tree(&d.join("w"));
    assert_eq!(all.len(), 2 * MANY);
    assert!(all.values().all(|c| c == "mine" || c == "/"));
}
