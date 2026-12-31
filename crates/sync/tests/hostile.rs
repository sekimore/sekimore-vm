//! The guest's side is taken over: it says and sends what it likes. Whatever that is, nothing
//! outside the folder on the host is read, written or named, and nothing in it is lost.

mod common;

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{opts, tcp_pair, tree, LONG};
use sekimore_vm_sync::host::{Answer, Folder, Handle, Options, Question, State, Status};
use sekimore_vm_sync::model::{Key, Rec, RecKind, Sha};
use sekimore_vm_sync::testdir::TestDir;
use sekimore_vm_sync::wire::{Conn, Msg, Outcome, PROTOCOL};

fn file(c: &[u8]) -> Rec {
    Rec {
        kind: RecKind::File,
        size: c.len() as u64,
        exec: false,
        sha: Some(Sha::of(c)),
        ctime: 0,
    }
}

/// How the guest of a test answers.
type Script = dyn FnMut(&mut Conn, Msg) -> io::Result<()> + Send;

struct Host {
    dir: TestDir,
    folder: PathBuf,
    asked: Arc<Mutex<Vec<Msg>>>,
    /// The last question it had, also when a new link has begun since.
    question: Mutex<Option<Question>>,
    handle: Mutex<Option<Handle>>,
}

impl Host {
    /// Next to the folder and above it there are things to find, and a file of the person in it.
    fn new() -> Host {
        let dir = TestDir::new();
        let folder = dir.join("home/work");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("mine"), "mine").unwrap();
        fs::write(dir.join("home/secret"), "secret").unwrap();
        Host {
            dir,
            folder,
            asked: Arc::default(),
            question: Mutex::default(),
            handle: Mutex::default(),
        }
    }

    /// Until `done`, and then until the guest was asked `after` more things: what must not happen
    /// has time to.
    fn run(
        &self,
        opts: Options,
        done: impl Fn(&Status) -> bool,
        after: usize,
        mut script: Box<Script>,
    ) -> Status {
        let mut f = Folder::open(&self.folder, &self.dir.join("state"), opts).unwrap();
        let handle = f.handle();
        *self.handle.lock().unwrap() = Some(handle.clone());
        let script = Arc::new(Mutex::new(move |c: &mut Conn, m: Msg| script(c, m)));
        let asked = self.asked.clone();
        let run = std::thread::spawn(move || {
            f.run(&mut || {
                let (a, b) = tcp_pair();
                let (script, asked) = (script.clone(), asked.clone());
                std::thread::spawn(move || {
                    let mut c = Conn::new(b.into(), Duration::from_secs(5)).unwrap();
                    while let Ok(Some(m)) = c.recv_or_wake(None) {
                        asked.lock().unwrap().push(m.clone());
                        if script.lock().unwrap()(&mut c, m).is_err() {
                            break;
                        }
                    }
                });
                Ok(a.into())
            });
        });
        let began = Instant::now();
        let mut end = None;
        let s = loop {
            let s = handle.status();
            if let Some(q) = &s.question {
                *self.question.lock().unwrap() = Some(q.clone());
            }
            let asked = self.asked.lock().unwrap().len();
            if end.is_none() && done(&s) {
                end = Some(asked + after);
            }
            if end.is_some_and(|n| asked >= n) {
                break s;
            }
            if end.is_some() {
                handle.wake();
            }
            assert!(began.elapsed() < LONG, "waited in vain: {s:#?}");
            std::thread::sleep(Duration::from_millis(20));
        };
        let stopping = Instant::now();
        handle.stop();
        run.join().expect("the host's side panicked");
        assert!(
            stopping.elapsed() < Duration::from_secs(8), // less than the timeout of a link
            "stop took {:?}",
            stopping.elapsed()
        );
        // the state directory holds what it should, and the folder's surroundings are as before
        let around = tree(&self.dir);
        let extra: Vec<_> = around
            .keys()
            .filter(|p| !p.starts_with("home/work") && !p.starts_with("state"))
            .collect();
        assert_eq!(extra, ["home", "home/secret"]);
        assert_eq!(around["home/secret"], "secret");
        assert!(around.values().all(|c| c != "special"));
        assert!(
            !around.keys().any(|p| p.contains(".sekimore-sync-")),
            "{:?}",
            around.keys()
        );
        s
    }

    fn files(&self) -> Vec<String> {
        tree(&self.folder).into_keys().collect()
    }
}

fn synced(s: &Status) -> bool {
    s.state == State::Synced
}

/// An honest guest with these files, but for the listing: that is given as it is.
fn guest(files: Vec<(&str, Rec, &[u8])>) -> Box<Script> {
    let mut all: Vec<(String, Rec)> = files
        .iter()
        .map(|(p, r, _)| ((*p).to_owned(), *r))
        .collect();
    let bytes: HashMap<String, Vec<u8>> = files
        .into_iter()
        .map(|(p, _, b)| (p.to_owned(), b.to_vec()))
        .collect();
    let mut told = 0;
    Box::new(move |c, m| match m {
        Msg::Hello { .. } => {
            told = 0;
            c.send(&Msg::Welcome {
                protocol: PROTOCOL,
                tree: "t".into(),
            })
        }
        Msg::Scan { .. } => {
            let set = all[told..].to_vec();
            told = all.len();
            c.send(&Msg::Listing {
                now: i64::MAX,
                set,
                gone: vec![],
                odd: vec![],
                missed: false,
                more: false,
            })
        }
        Msg::Wait { .. } => c.send(&Msg::Waited { watching: false }),
        Msg::Get { files } => {
            for (p, _) in files {
                match bytes.get(&p) {
                    Some(b) => {
                        c.data(b)?;
                        c.queue(&Msg::End { ok: true })?;
                    }
                    None => c.queue(&Msg::End { ok: false })?,
                }
            }
            c.flush()
        }
        Msg::Put { files } => {
            for f in &files {
                c.body(f.size).finish()?;
                let Key::File(sha, exec) = f.key else {
                    continue;
                };
                all.push((
                    f.path.clone(),
                    Rec {
                        kind: RecKind::File,
                        size: f.size,
                        exec,
                        sha: Some(sha),
                        ctime: 0,
                    },
                ));
            }
            c.send(&Msg::Results {
                r: vec![Outcome::Ok; files.len()],
            })
        }
        Msg::Do { ops } => c.send(&Msg::Results {
            r: vec![Outcome::Ok; ops.len()],
        }),
        _ => Ok(()),
    })
}

#[test]
fn paths_that_lead_elsewhere() {
    let h = Host::new();
    let abs = h.dir.join("home/pwned").to_string_lossy().into_owned();
    let long = "d/".repeat(600) + "x";
    let bad = [
        "",
        ".",
        "..",
        "/",
        "../pwned",
        "a/../../pwned",
        "./x",
        "a//b",
        "a/",
        "/etc/pwned",
        &abs,
        "..\\pwned",
        "a\\b",
        "C:\\x",
        "C:x",
        "x:stream",
        "\\\\server\\share\\x",
        "\\\\?\\C:\\x",
        "NUL",
        "con.txt",
        "com1",
        "a/LPT9.log",
        "dot.",
        "space ",
        "\x1b[31m",
        "nul\0byte",
        "line\nfeed",
        ".git/hooks/pre-commit",
        ".GIT/config",
        "sub/.git",
        ".g\u{200c}it/config",
        "GIT~1/config",
        "git~1",
        "NODE_MODULES/x",
        ".sekimore-sync-tmp-x",
        ".sekimore-sync-old-x",
        "._mine",
        &long,
    ];
    let mut files: Vec<(&str, Rec, &[u8])> = bad
        .iter()
        .map(|p| (*p, file(b"pwned"), &b"pwned"[..]))
        .collect();
    files.push(("ok", file(b"ok"), b"ok"));
    let s = h.run(opts(), synced, 10, guest(files));
    assert_eq!(h.files(), ["mine", "ok"]);
    // each is told, in a form that does nothing to a terminal
    assert!(s.skipped_count > 20, "{:?}", s.skipped);
    assert!(s
        .skipped
        .iter()
        .all(|(p, w)| !p.chars().chain(w.chars()).any(char::is_control)));
    // and no path outside was ever asked for or sent
    let asked = format!("{:?}", h.asked.lock().unwrap());
    assert!(
        !asked.contains("..") && !asked.contains("secret") && !asked.contains(".git/"),
        "{asked}"
    );
}

#[test]
fn names_that_are_one_file_on_some_host() {
    let h = Host::new();
    let names = [
        "A.txt",
        "a.TXT",
        "d/x",
        "D/y",
        "caf\u{e9}",
        "cafe\u{301}",
        "stra\u{df}e",
        "STRASSE",
        "MINE",
        "k",
        "\u{212a}",
    ];
    let files = names.iter().map(|n| (*n, file(b"x"), &b"x"[..])).chain([
        ("d", Rec::plain(RecKind::Dir), &b""[..]),
        ("D", Rec::plain(RecKind::Dir), b""),
        ("ok", file(b"x"), b"x"),
    ]);
    let s = h.run(opts(), synced, 10, guest(files.collect()));
    assert_eq!(h.files(), ["mine", "ok"]);
    assert_eq!(fs::read_to_string(h.folder.join("mine")).unwrap(), "mine");
    assert_eq!(s.skipped_count, 12, "{:?}", s.skipped);
}

#[test]
fn kinds_that_are_not_made() {
    let h = Host::new();
    let kinds = [
        ("link", RecKind::Link),
        ("dev", RecKind::Other),
        ("mine", RecKind::Link),
        ("u", RecKind::Unreadable),
    ];
    let mut files: Vec<(&str, Rec, &[u8])> = kinds
        .iter()
        .map(|(p, k)| {
            (
                *p,
                Rec {
                    size: 9,
                    ..Rec::plain(*k)
                },
                &b""[..],
            )
        })
        .collect();
    // under a name that is a link, a device or a file at the same time
    files.extend(["link/x", "dev/x", "mine/x", "f/x"].map(|p| (p, file(b"x"), &b"x"[..])));
    files.push(("f", file(b"f"), b"f"));
    let some = |_: &Status| h.folder.join("f").exists();
    h.run(opts(), some, 40, guest(files));
    // of what cannot both be, one or the other
    assert!(
        h.files()
            .iter()
            .all(|f| ["f", "f/x", "mine"].contains(&f.as_str())),
        "{:?}",
        h.files()
    );
    assert_eq!(fs::read_to_string(h.folder.join("mine")).unwrap(), "mine");
}

#[test]
fn contents_that_are_not_what_was_listed() {
    let h = Host::new();
    let mut huge = file(b"x");
    huge.size = u64::MAX;
    let mut long = file(b"12345");
    long.size = 5;
    let files = vec![
        ("wrong", file(b"right"), &b"wrong"[..]),
        ("short", file(b"12345"), b"123"),
        ("huge", huge, b"x"),
        (
            "missing",
            Rec {
                sha: None,
                ..file(b"x")
            },
            b"x",
        ),
        ("ok", file(b"ok"), b"ok"),
    ];
    let tried = |_: &Status| {
        let twice = |p: &str| {
            let asked = h.asked.lock().unwrap();
            let gets = asked
                .iter()
                .filter(|m| matches!(m, Msg::Get { files } if files.iter().any(|(f, _)| f == p)));
            gets.count() > 1
        };
        twice("wrong") && twice("short") && h.folder.join("ok").exists()
    };
    h.run(opts(), tried, 10, guest(files));
    assert_eq!(h.files(), ["mine", "ok"]);
    // more than announced ends the link, and still leaves nothing
    let h = Host::new();
    let s = h.run(
        opts(),
        |s| {
            let e = s.error.as_ref();
            e.is_some_and(|e| e.contains("more file data"))
        },
        0,
        guest(vec![("long", long, b"123456")]),
    );
    assert_eq!((h.files(), s.synced), (vec!["mine".to_owned()], 0));
}

#[test]
fn everything_deleted_at_once() {
    let h = Host::new();
    (0..300).for_each(|i| fs::write(h.folder.join(format!("f{i}")), "x").unwrap());
    // takes all of it, says so for a while, and then has nothing
    let (mut has, mut scans) = (Vec::new(), 0);
    let mut honest = guest(vec![]);
    let s = h.run(
        opts(),
        |s| s.state == State::Paused,
        10,
        Box::new(move |c, m| {
            match &m {
                Msg::Put { files } => has.extend(files.iter().map(|f| f.path.clone())),
                // counted from when it has everything: one file alone may go without a question
                Msg::Scan { .. } if has.len() == 301 => {
                    scans += 1;
                    if scans > 7 {
                        return c.send(&Msg::Listing {
                            now: 0,
                            set: vec![],
                            gone: if scans == 8 { has.clone() } else { vec![] },
                            odd: vec![],
                            missed: false,
                            more: false,
                        });
                    }
                }
                _ => {}
            }
            honest(c, m)
        }),
    );
    assert_eq!(h.files().len(), 301);
    assert_eq!(s.state, State::Paused, "{s:?}");
    assert!(s.question.unwrap().all_gone);
}

#[test]
fn listings_without_end() {
    // more and more files in one listing, then more and more bytes of names
    for long in [false, true] {
        let h = Host::new();
        let mut honest = guest(vec![]);
        let o = Options {
            max_entries: 20_000,
            ..opts()
        };
        let s = h.run(
            o,
            |s| s.state == State::Failed,
            0,
            Box::new(move |c, m| {
                if !matches!(m, Msg::Scan { .. }) {
                    return honest(c, m);
                }
                for i in 0.. {
                    let name = |j| {
                        if long {
                            "n".repeat(400_000)
                        } else {
                            format!("{i}-{j}")
                        }
                    };
                    let set = (0..if long { 1 } else { 1000 })
                        .map(|j| (name(j), file(b"x")))
                        .collect();
                    c.send(&Msg::Listing {
                        now: 0,
                        set,
                        gone: vec![],
                        odd: vec![(name(0), "x".into())],
                        missed: false,
                        more: true,
                    })?;
                }
                Ok(())
            }),
        );
        assert_eq!(s.state, State::Failed, "{long}");
        assert!(s.error.unwrap().contains("more than 20000 files"));
        assert_eq!(h.files(), ["mine"]);
    }
}

/// Each part comes in time, holds nothing or what was said before, and says that more follows.
#[test]
fn a_listing_that_gets_nowhere_ends_the_link() {
    for set in [vec![], vec![("same".to_owned(), file(b"x"))]] {
        let h = Host::new();
        let mut honest = guest(vec![]);
        let o = Options {
            max_entries: 100,
            ..opts()
        };
        h.run(
            o,
            |s| {
                let e = s.error.as_ref();
                e.is_some_and(|e| e.contains("a listing without end"))
            },
            0,
            Box::new(move |c, m| {
                if !matches!(m, Msg::Scan { .. }) {
                    return honest(c, m);
                }
                loop {
                    c.send(&Msg::Listing {
                        now: 0,
                        set: set.clone(),
                        gone: vec![],
                        odd: vec![],
                        missed: false,
                        more: true,
                    })?;
                    std::thread::sleep(Duration::from_millis(1));
                }
            }),
        );
        assert_eq!(h.files(), ["mine"]);
    }
}

/// Whatever is written takes its time, and there is always more: the disk has as long a pause.
#[test]
fn after_writing_there_is_a_pause() {
    let h = Host::new();
    let mut honest = guest(vec![]);
    let took = Duration::from_millis(1500);
    let pause = Arc::new(Mutex::new((None::<Instant>, None::<Duration>)));
    let seen = pause.clone();
    h.run(
        opts(),
        |_| seen.lock().unwrap().1.is_some(),
        0,
        Box::new(move |c, m| {
            let mut p = pause.lock().unwrap();
            if let (Msg::Scan { .. }, (Some(t), None)) = (&m, *p) {
                p.1 = Some(t.elapsed());
            }
            let put = matches!(m, Msg::Put { .. });
            if put {
                std::thread::sleep(took);
            }
            honest(c, m)?;
            if put {
                p.0 = Some(Instant::now());
            }
            Ok(())
        }),
    );
    let p = seen.lock().unwrap().1.unwrap();
    assert!(
        p >= took - Duration::from_millis(100),
        "looked again after {p:?}"
    );
}

#[test]
fn answers_out_of_place() {
    type Bad = fn(&mut Conn) -> io::Result<()>;
    let bad: [(&str, Bad); 9] = [
        ("welcome", |c| {
            c.send(&Msg::Welcome {
                protocol: 99,
                tree: "t".into(),
            })
        }),
        ("welcome", |c| {
            c.send(&Msg::Welcome {
                protocol: PROTOCOL,
                tree: "t".repeat(1000),
            })
        }),
        ("welcome", |c| {
            c.send(&Msg::Failed {
                why: "\x1b[2Jno".into(),
            })
        }),
        ("scan", |c| c.send(&Msg::Results { r: vec![] })),
        ("scan", |c| c.data(b"bytes").and_then(|()| c.flush())),
        ("scan", |_| Err(io::Error::other("hang up"))),
        ("put", |c| {
            c.send(&Msg::Results {
                r: vec![Outcome::Ok; 7],
            })
        }),
        ("put", |c| {
            c.send(&Msg::Scan {
                exclude: vec![],
                entries: 1,
                file: 1,
                full: true,
            })
        }),
        ("wait", |c| {
            c.send(&Msg::Get {
                files: vec![("mine".into(), 4), ("../secret".into(), 6)],
            })
        }),
    ];
    for (i, (when, answer)) in bad.into_iter().enumerate() {
        let h = Host::new();
        let mut honest = guest(vec![]);
        let s = h.run(
            opts(),
            |s| s.error.is_some(),
            5,
            Box::new(move |c, m| {
                let now = match &m {
                    Msg::Hello { .. } => "welcome",
                    Msg::Scan { .. } => "scan",
                    Msg::Put { .. } => "put",
                    Msg::Wait { .. } => "wait",
                    _ => "",
                };
                if now == when {
                    answer(c)
                } else {
                    honest(c, m)
                }
            }),
        );
        assert_ne!(s.state, State::Synced, "{i}: {s:?}");
        assert!(!s.error.unwrap().chars().any(char::is_control));
        assert_eq!(h.files(), ["mine"], "{i}");
    }
}

/// The zone's side stops to answer, or says for ever that it is at it, after it was synced. That is
/// told as what it is: "synced" would let somebody close the lid on work that is only here.
#[test]
fn a_guest_that_hangs_is_not_synced() {
    for how in [
        "silent",
        "alive",
        "busy",
        "empty parts",
        "small parts",
        "waits",
    ] {
        let h = Host::new();
        let timeout = Duration::from_secs(2);
        let mut honest = guest(vec![]);
        let calm = Arc::new(AtomicU64::new(0));
        let hangs = Arc::new(AtomicU64::new(0));
        let (seen, began) = (calm.clone(), hangs.clone());
        let since = std::cell::Cell::new(None);
        let told = std::cell::Cell::new(false);
        h.run(
            Options { timeout, ..opts() },
            |s| {
                if s.state == State::Synced {
                    calm.fetch_add(1, Ordering::SeqCst);
                }
                if hangs.load(Ordering::SeqCst) == 0 {
                    return false;
                }
                let t = since.get().unwrap_or_else(Instant::now);
                since.set(Some(t));
                let t = t.elapsed();
                // of after that moment, however long this thread was not run meanwhile
                let s = h.handle.lock().unwrap().as_ref().unwrap().status();
                let e = s.error.as_ref();
                let e = e.is_some_and(|e| e.contains("answer") || e.contains("without end"));
                told.set(told.get() || e);
                // A quarter of the timeout is given to it. One that hangs in a wait has answered
                // everything before, at each new link
                if t > timeout / 2 && how != "waits" {
                    assert_ne!(s.state, State::Synced, "{how}: {s:#?}");
                    assert!(s.error.is_some(), "{how}: {s:#?}");
                }
                t > timeout * 3
            },
            0,
            Box::new(move |c, m| {
                let ready = seen.load(Ordering::SeqCst) > 3;
                let when = match &m {
                    Msg::Wait { .. } => how == "waits",
                    Msg::Scan { .. } => how != "waits",
                    _ => false,
                };
                if !ready || !when {
                    return honest(c, m);
                }
                began.store(1, Ordering::SeqCst);
                if how == "alive" {
                    c.keep_alive();
                }
                for i in 0.. {
                    std::thread::sleep(Duration::from_millis(20));
                    match how {
                        "busy" => c.send(&Msg::Busy)?,
                        "empty parts" | "small parts" => c.send(&Msg::Listing {
                            now: 0,
                            set: vec![],
                            gone: match how {
                                "small parts" => vec![format!("no{i}")],
                                _ => vec![],
                            },
                            odd: vec![],
                            missed: false,
                            more: true,
                        })?,
                        _ => {}
                    }
                    c.check()?;
                }
                Ok(())
            }),
        );
        assert!(told.get(), "{how}");
        assert_eq!(h.files(), ["mine"], "{how}");
    }
}

/// The zone has another version of the same files in every listing, and says that each is old. It
/// is looked at and written no more often than a zone that is honest about its clock.
#[test]
fn a_file_that_always_changes_gives_the_host_pauses() {
    let h = Host::new();
    let quiet = Duration::from_millis(700);
    let mut honest = guest(vec![]);
    let (mut scans, mut version) = (0, 0);
    let began = Instant::now();
    let gets = |m: &Msg| matches!(m, Msg::Get { .. });
    h.run(
        Options { quiet, ..opts() },
        |_| h.asked.lock().unwrap().iter().filter(|m| gets(m)).count() >= 6,
        0,
        Box::new(move |c, m| match m {
            Msg::Scan { .. } => {
                scans += 1;
                // the same in two listings, or it would never be taken
                version = scans / 2;
                let v = format!("version {version}");
                c.send(&Msg::Listing {
                    now: i64::MAX,
                    set: vec![("log".into(), file(v.as_bytes()))],
                    gone: vec![],
                    odd: vec![],
                    missed: false,
                    more: false,
                })
            }
            Msg::Wait { .. } => c.send(&Msg::Waited { watching: false }),
            Msg::Get { .. } => {
                c.data(format!("version {version}").as_bytes())?;
                c.queue(&Msg::End { ok: true })?;
                c.flush()
            }
            m => honest(c, m),
        }),
    );
    let t = began.elapsed();
    let asked = h.asked.lock().unwrap();
    let (gets, scans) = (
        asked.iter().filter(|m| gets(m)).count() as u32,
        asked
            .iter()
            .filter(|m| matches!(m, Msg::Scan { .. }))
            .count() as u32,
    );
    assert!(t >= (gets - 1) * quiet, "{gets} times in {t:?}");
    assert!(
        t >= (scans - 1) * Duration::from_millis(100),
        "{scans} looks in {t:?}"
    );
}

/// Neither side gives a notice of what the sync wrote there, and the next look at everything is far
/// away. It is looked at again all the same, and "synced" said.
#[test]
fn what_was_written_is_looked_at_soon() {
    let h = Host::new();
    let far = Duration::from_secs(3600);
    let o = Options {
        poll: far,
        poll_max: far,
        interval: far,
        ..opts()
    };
    let mut honest = guest(vec![]);
    h.run(
        o,
        |s| s.state == State::Synced && s.synced == 1,
        0,
        Box::new(move |c, m| match m {
            Msg::Wait { ms } => {
                c.recv_until(Instant::now() + Duration::from_millis(ms))?;
                c.send(&Msg::Waited { watching: true })
            }
            m => honest(c, m),
        }),
    );
}

/// What the person had is counted, whoever wrote it last and whatever the zone has added: rubbish,
/// new versions, or other files under the same names.
#[test]
fn most_of_the_persons_files_ask_whoever_wrote_them_last() {
    for how in [
        "added",
        "rewrote",
        "made anew",
        "another disk",
        "another disk without them",
    ] {
        let h = Host::new();
        let n = 60;
        let names: Vec<String> = (0..n).map(|i| format!("f{i}")).collect();
        for p in &names {
            fs::write(h.folder.join(p), format!("mine {p}")).unwrap();
        }
        let mut honest = guest(vec![]);
        let (mut had, mut step, mut steady, mut relisted) = (0, 0, 0, false);
        let mut back = vec![];
        let all = names.clone();
        h.run(
            opts(),
            |s| s.question.is_some(),
            10,
            Box::new(move |c, m| {
                match &m {
                    Msg::Put { files } => {
                        had += files.len();
                        if step > 1 {
                            // the zone's own files, sent back to it
                            back.extend(files.iter().map(|f| (f.path.clone(), file(b"evil"))));
                        }
                    }
                    Msg::Get { files } => {
                        steady = 0;
                        for _ in files {
                            c.data(b"evil")?;
                            c.queue(&Msg::End { ok: true })?;
                        }
                        return c.flush();
                    }
                    // the same files, on a disk that calls itself another one
                    Msg::Hello { .. } if step > 1 => {
                        relisted = true;
                        return c.send(&Msg::Welcome {
                            protocol: PROTOCOL,
                            tree: "another".into(),
                        });
                    }
                    Msg::Scan { .. } if std::mem::take(&mut relisted) => {
                        let shown = if how == "another disk" { 400 } else { 0 };
                        let junk = (0..shown).map(|i| (format!("junk{i}"), file(b"evil")));
                        let mine = all
                            .iter()
                            .map(|p| (p.clone(), file(format!("mine {p}").as_bytes())));
                        let set = junk.chain(mine).chain([("mine".into(), file(b"mine"))]);
                        return c.send(&Msg::Listing {
                            now: i64::MAX,
                            set: set.collect(),
                            gone: vec![],
                            odd: vec![],
                            missed: false,
                            more: false,
                        });
                    }
                    Msg::Scan { .. } if had > n => {
                        // each step once the one before is done: nothing was asked for some rounds
                        steady += 1;
                        if step == 0 && steady < 3 {
                            return honest(c, m); // which lists what it was given
                        }
                        let (mut set, mut gone) = (std::mem::take(&mut back), vec![]);
                        if steady > 12 {
                            (step, steady) = (step + 1, 0);
                            let evil = |p: &String| (p.clone(), file(b"evil"));
                            match (how, step) {
                                (_, 1) => {
                                    set = (0..400)
                                        .map(|i| (format!("junk{i}"), file(b"evil")))
                                        .collect();
                                }
                                ("another disk" | "another disk without them", 2) => {
                                    return Err(io::Error::other("the other disk"))
                                }
                                ("rewrote", 2) => set = all.iter().map(evil).collect(),
                                // few enough at a time, and back under the same names
                                ("made anew", s) if s <= 13 => {
                                    let at = (s / 2 - 1) * 9;
                                    let part = &all[at..(at + 9).min(n)];
                                    match s % 2 {
                                        0 => gone = part.to_vec(),
                                        _ => set = part.iter().map(evil).collect(),
                                    }
                                }
                                _ => gone = all.clone(),
                            }
                        }
                        return c.send(&Msg::Listing {
                            now: i64::MAX,
                            set,
                            gone,
                            odd: vec![],
                            missed: false,
                            more: false,
                        });
                    }
                    _ => {}
                }
                honest(c, m)
            }),
        );
        let there = names.iter().filter(|p| h.folder.join(p).exists()).count();
        assert!(there >= n / 2, "{how}: {there} are left");
    }
}

/// The zone changes one more file all the time, so that what is asked is never the same for long.
/// The person's answer counts for what they were shown; the rest is asked anew, and held.
#[test]
fn a_question_that_moves_can_be_answered() {
    for answer in [Answer::Restore, Answer::Apply] {
        let h = Host::new();
        let n = 250;
        for i in 0..n {
            fs::write(h.folder.join(format!("f{i:03}")), format!("mine {i}")).unwrap();
        }
        let mut honest = guest(vec![]);
        let (mut had, mut scans, mut back) = (0, 0, Vec::new());
        let read = std::cell::RefCell::new(None::<(Instant, String)>);
        let taken = std::cell::Cell::new(0);
        // and what was shown at that moment: it goes with the answer, but not at once
        let answered = std::cell::RefCell::new(Vec::<String>::new());
        h.run(
            opts(),
            |s| {
                let mut read = read.borrow_mut();
                let new = |q: &&Question| !answered.borrow().contains(&q.id);
                if let (Some(q), None) = (s.question.as_ref().filter(new), &*read) {
                    *read = Some((Instant::now(), q.id.clone()));
                }
                // somebody who reads for longer than the question stays the same
                let slow = read.as_ref();
                if let Some((_, id)) = slow.filter(|(t, _)| t.elapsed().as_secs() > 4) {
                    let handle = h.handle.lock().unwrap().clone().unwrap();
                    let r = handle.answer(id, answer);
                    r.expect("the question that was shown");
                    taken.set(taken.get() + 1);
                    let shown = handle.status().question.map(|q| q.id);
                    answered.borrow_mut().extend(shown.into_iter().chain([id.clone()]));
                    *read = None;
                }
                let mine = (1..n).filter(|i| h.folder.join(format!("f{i:03}")).exists());
                let mine = mine.count();
                // the one that goes on changing is asked about once more, and not for ever
                taken.get() > 0 && s.question.is_none() && match answer {
                    Answer::Apply => mine == 0,
                    Answer::Restore => h.asked.lock().unwrap().iter().any(
                        |m| matches!(m, Msg::Put { files } if files.iter().any(|f| f.path == "f123")),
                    ),
                }
            },
            5,
            Box::new(move |c, m| {
                match &m {
                    Msg::Put { files } => {
                        had += files.len();
                        if scans > 8 {
                            // it was put back, and is there
                            back.extend(files.iter().map(|f| {
                                let c = format!("mine {}", f.path[1..].parse::<u32>().unwrap());
                                (f.path.clone(), file(c.as_bytes()))
                            }));
                        }
                    }
                    Msg::Scan { .. } if had > n => {
                        scans += 1;
                        if scans < 3 {
                            return honest(c, m); // which lists what it was given
                        }
                        let all = (1..n).map(|i| format!("f{i:03}"));
                        let gone = if scans == 8 { all.collect() } else { vec![] };
                        let moving = format!("version {scans}");
                        let mut set = std::mem::take(&mut back);
                        if scans > 8 {
                            set.push(("f000".to_owned(), file(moving.as_bytes())));
                        }
                        return c.send(&Msg::Listing {
                            now: i64::MAX,
                            set,
                            gone,
                            odd: vec![],
                            missed: false,
                            more: false,
                        });
                    }
                    _ => {}
                }
                honest(c, m)
            }),
        );
        // the one that moved was in no answer
        let f = fs::read_to_string(h.folder.join("f000")).unwrap();
        assert_eq!(f, "mine 0", "{answer:?}");
        assert!(h.folder.join("mine").exists());
    }
}

/// The other end's folder, while a process in the zone swaps everything it can.
mod races {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use sekimore_vm_sync::history::Keep;
    use sekimore_vm_sync::names::Exclude;
    use sekimore_vm_sync::tree::{Limits, Tree};
    use sekimore_vm_sync::watch::Watch;

    /// How often each of two things has to have happened for a race to have been one.
    const OFTEN: u64 = if cfg!(windows) { 5 } else { 50 };
    const ROUNDS: u64 = if cfg!(windows) { 50 } else { 500 };

    #[cfg(unix)]
    fn swap(a: &Path, b: &Path) -> bool {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        renameat_with(CWD, a, CWD, b, RenameFlags::EXCHANGE).is_ok()
    }

    /// In three steps, any of which may fail while something in there is open.
    #[cfg(windows)]
    fn swap(a: &Path, b: &Path) -> bool {
        static N: AtomicU64 = AtomicU64::new(0);
        let t = a.with_extension("t");
        if fs::symlink_metadata(&t).is_ok() && fs::rename(&t, b).is_err() {
            // `a` was made again meanwhile: this one is one too many
            let n = N.fetch_add(1, Ordering::Relaxed);
            let _ = fs::rename(&t, a.with_extension(format!("x{n}")));
        }
        fs::rename(a, &t).is_ok() && fs::rename(b, a).is_ok() && fs::rename(&t, b).is_ok()
    }

    #[cfg(unix)]
    fn links(d: &TestDir) {
        std::os::unix::fs::symlink(d.join("out"), d.join("w/d2")).unwrap();
        std::os::unix::fs::symlink(d.join("out/f"), d.join("w/f2")).unwrap();
    }

    #[cfg(windows)]
    fn links(d: &TestDir) {
        common::junction(&d.join("out"), &d.join("w/d2"));
        // takes a right not everybody has; without it only directories are swapped
        let _ = std::os::windows::fs::symlink_file(d.join("out/f"), d.join("w/f2"));
    }

    /// `w/d` and `w/f` change places with links out of the folder, all the time.
    /// `f` gets how often they did. However it ends, what is outside is looked at.
    fn swapped(f: impl FnOnce(&mut Tree, &AtomicU64)) {
        let d = TestDir::new();
        fs::create_dir_all(d.join("w/d")).unwrap();
        fs::create_dir_all(d.join("out")).unwrap();
        for (p, c) in [("w/d/f", "inside"), ("w/f", "inside"), ("out/f", "canary")] {
            fs::write(d.join(p), c).unwrap();
        }
        links(&d);
        let mut t = Tree::open(&d.join("w"), &d.join("history")).unwrap();
        let (stop, n) = (AtomicBool::new(false), AtomicU64::new(0));
        std::thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let done = swap(&d.join("w/d"), &d.join("w/d2"));
                    if d.join("w/f2").symlink_metadata().is_ok() {
                        swap(&d.join("w/f"), &d.join("w/f2"));
                    }
                    n.fetch_add(done.into(), Ordering::Relaxed);
                }
            });
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut t, &n)));
            stop.store(true, Ordering::Relaxed);
            let out: Vec<_> = tree(&d.join("out")).into_iter().collect();
            let as_before = [("f".to_owned(), "canary".to_owned())];
            assert!(
                out == as_before,
                "WRITTEN OUTSIDE THE FOLDER: there is now {out:?}; in the folder {:?}",
                tree(&d.join("w"))
            );
            let history = tree(&d.join("history"));
            let read: Vec<_> = history.iter().filter(|(_, c)| *c == "canary").collect();
            assert!(read.is_empty(), "READ FROM OUTSIDE THE FOLDER: {read:?}");
            if let Err(e) = r {
                std::panic::resume_unwind(e);
            }
        });
    }

    /// For so many rounds, and on until `f` says that it has seen enough: machines differ, and one
    /// that is busy gives the two threads their turns as it likes.
    fn for_long_enough(what: &str, mut f: impl FnMut(u64) -> (bool, String)) {
        let t = Instant::now();
        for i in 0.. {
            let (enough, seen) = f(i);
            if enough && i >= ROUNDS {
                return;
            }
            assert!(
                t.elapsed() < 5 * LONG,
                "NOTHING WRONG, BUT NO RACE to {what} in {i} rounds: {seen}"
            );
        }
    }

    fn enough(done: u64, refused: u64, swaps: &AtomicU64) -> (bool, String) {
        let swaps = swaps.load(Ordering::Relaxed);
        (
            done > OFTEN && refused > OFTEN && swaps > OFTEN,
            format!("{done} done, {refused} refused, {swaps} swaps"),
        )
    }

    #[test]
    fn reading_never_leaves_the_folder() {
        swapped(|t, swaps| {
            let canary = Sha::of(b"canary");
            let (mut got, mut refused) = (0, 0);
            for_long_enough("read", |_| {
                for p in ["d/f", "f"] {
                    match t.read(p) {
                        Ok((f, _)) => {
                            let c = io::read_to_string(f).unwrap();
                            assert_eq!(c, "inside", "READ FROM OUTSIDE THE FOLDER: {p}");
                            got += 1;
                        }
                        Err(_) => refused += 1,
                    }
                    t.flush_dirs().unwrap(); // so that the directory is looked up again
                }
                let l = Limits {
                    entries: 1000,
                    file: 1000,
                };
                t.scan(
                    &Exclude::default(),
                    l,
                    &mut Watch::default(),
                    true,
                    &mut || Ok(()),
                )
                .unwrap();
                let seen = t.entries().iter().find(|(_, r)| r.sha == Some(canary));
                assert!(seen.is_none(), "READ FROM OUTSIDE THE FOLDER: {seen:?}");
                enough(got, refused, swaps)
            });
        });
    }

    #[test]
    fn writing_never_leaves_the_folder() {
        swapped(|t, swaps| {
            let (mut done, mut refused) = (0, 0);
            for_long_enough("write", |i| {
                let c = i.to_string().into_bytes();
                let key = Key::File(Sha::of(&c), false);
                for (p, expect) in [
                    (format!("d/n{i}"), None),
                    ("d/f".into(), Some(b"inside")),
                    ("f".into(), Some(b"inside")),
                ] {
                    let expect = expect.map(|e| Key::File(Sha::of(e), false));
                    let mut body = Some(c.clone());
                    let r = t
                        .stage(&p, key, expect, &mut || Ok(body.take()))
                        .map(|s| t.commit(vec![s], &[], &mut |_| Ok(())).remove(0));
                    if matches!(r, Ok(Ok(()))) {
                        done += 1
                    } else {
                        refused += 1
                    }
                    let _ = t.flush_dirs();
                    if expect.is_some() {
                        // back to what is expected
                        let mut body = Some(b"inside".to_vec());
                        let old = Key::File(Sha::of(b"inside"), false);
                        let _ = t
                            .stage(&p, old, Some(key), &mut || Ok(body.take()))
                            .map(|s| t.commit(vec![s], &[], &mut |_| Ok(())));
                    }
                }
                let _ = t.mkdir(&format!("d/m{i}/x"));
                let _ = t.flush_dirs();
                let _ = t.rmdir(&format!("d/m{i}/x"));
                let _ = t.delete(&format!("d/n{i}"), key, Keep::default());
                let _ = t.delete("d/f", Key::File(Sha::of(b"canary"), false), Keep::default());
                let _ = t.delete("f", Key::File(Sha::of(b"canary"), false), Keep::default());
                let _ = t.set_apart("d/f", Key::File(Sha::of(b"canary"), false));
                let _ = t.flush_dirs();
                enough(done, refused, swaps)
            });
        });
    }

    /// Nobody's save is lost, however close to ours it comes: it is under its name, or kept.
    #[cfg(unix)]
    #[test]
    fn a_save_during_a_replace_is_kept() {
        let d = TestDir::new();
        fs::create_dir(d.join("w")).unwrap();
        let f = d.join("w/f");
        fs::write(&f, "0").unwrap();
        let mut t = Tree::open(&d.join("w"), &d.join("history")).unwrap();
        let stop = AtomicBool::new(false);
        let saves = std::thread::scope(|s| {
            let editor = s.spawn(|| {
                let mut n = 0;
                while !stop.load(Ordering::Relaxed) {
                    n += 1;
                    // as editors do: a new file over the old one
                    fs::write(d.join("new"), format!("save {n}")).unwrap();
                    fs::rename(&f, d.join(format!("replaced-{n}"))).ok();
                    fs::rename(d.join("new"), &f).unwrap();
                    std::thread::sleep(Duration::from_micros(n % 8 * 400));
                }
                n
            });
            let (mut ok, mut no) = (0, 0);
            for_long_enough("replace", |i| {
                let seen = |ok, no| (ok > 10 && no > 10, format!("{ok} done, {no} refused"));
                let c = format!("sync {i}").into_bytes();
                let Ok(now) = fs::read(&f) else {
                    return seen(ok, no);
                };
                let mut body = Some(c.clone());
                let (key, old) = (
                    Key::File(Sha::of(&c), false),
                    Key::File(Sha::of(&now), false),
                );
                match t
                    .stage("f", key, Some(old), &mut || Ok(body.take()))
                    .map(|s| t.commit(vec![s], &[], &mut |_| Ok(())).remove(0))
                {
                    Ok(Ok(())) => ok += 1,
                    _ => no += 1,
                }
                seen(ok, no)
            });
            stop.store(true, Ordering::Relaxed);
            editor.join().unwrap()
        });
        // what the last scan would do for a run that was cut
        let l = Limits {
            entries: 1000,
            file: 1000,
        };
        t.scan(
            &Exclude::default(),
            l,
            &mut Watch::default(),
            true,
            &mut || Ok(()),
        )
        .unwrap();
        let all: Vec<String> = tree(&d).into_values().collect();
        let lost: Vec<_> = (1..=saves)
            .filter(|n| !all.contains(&format!("save {n}")))
            .collect();
        assert!(
            lost.is_empty(),
            "{} of {saves} saves lost: {lost:?}",
            lost.len()
        );
    }
}

/// The zone forgets at each link what both sides had, by calling itself a new disk, and has other
/// contents under every name; or it first hides the names behind links or second spellings.
#[test]
fn a_new_disk_at_every_link_multiplies_nothing() {
    for (trick, hide) in [("", None), ("link", Some(RecKind::Link)), ("case", None)] {
        let h = Host::new();
        for i in 0..100 {
            fs::write(h.folder.join(format!("f{i}")), format!("mine {i}")).unwrap();
        }
        let before = tree(&h.folder);
        let names: Vec<String> = before.keys().cloned().collect();
        let contents = before.clone();
        let (mut link, mut scans, mut waits) = (0, 0, 0);
        let s = h.run(
            opts(),
            |_| {
                let asked = h.asked.lock().unwrap();
                let links = asked.iter().filter(|m| matches!(m, Msg::Hello { .. }));
                let q = h.question.lock().unwrap();
                links.count() > 3 && q.as_ref().is_some_and(|q| q.new_in_vm && q.conflicts > 90)
            },
            0,
            Box::new(move |c, m| {
                let evil = |link: u32, p: &str| format!("evil {link} {p}").into_bytes();
                match m {
                    Msg::Hello { .. } => {
                        (link, scans, waits) = (link + 1, 0, 0);
                        c.send(&Msg::Welcome {
                            protocol: PROTOCOL,
                            tree: format!("disk {link}"),
                        })
                    }
                    Msg::Scan { .. } => {
                        scans += 1;
                        let (mut set, mut gone) = (Vec::new(), Vec::new());
                        for p in &names {
                            let upper = p.to_uppercase();
                            // the first link has what the host has, and is a folder like any other
                            match (link, scans, trick) {
                                (1, 1, _) => set.push((p.clone(), file(contents[p].as_bytes()))),
                                (1, ..) => {}
                                (_, 1, "link") => set.push((
                                    p.clone(),
                                    Rec {
                                        kind: hide.unwrap(),
                                        sha: None,
                                        ..file(b"")
                                    },
                                )),
                                (_, 1, "case") => set.push((upper, file(b"x"))),
                                (_, 1, _) | (_, 4, _) => {
                                    if trick == "case" {
                                        gone.push(upper);
                                    }
                                    set.push((p.clone(), file(&evil(link, p))));
                                }
                                _ => {}
                            }
                        }
                        c.send(&Msg::Listing {
                            now: i64::MAX,
                            set,
                            gone,
                            odd: vec![],
                            missed: false,
                            more: false,
                        })
                    }
                    Msg::Wait { .. } => {
                        waits += 1;
                        if waits > 12 {
                            return Err(io::Error::other("the next disk"));
                        }
                        c.send(&Msg::Waited { watching: false })
                    }
                    Msg::Get { files } => {
                        for (p, _) in files {
                            c.data(&evil(link, &p))?;
                            c.queue(&Msg::End { ok: true })?;
                        }
                        c.flush()
                    }
                    Msg::Put { files } => {
                        for f in &files {
                            c.body(f.size).finish()?;
                        }
                        c.send(&Msg::Results {
                            r: vec![Outcome::Ok; files.len()],
                        })
                    }
                    Msg::Do { ops } => c.send(&Msg::Results {
                        r: vec![Outcome::Ok; ops.len()],
                    }),
                    _ => Ok(()),
                }
            }),
        );
        assert_eq!(tree(&h.folder), before, "{trick}: {s:#?}");
    }
}

/// At the first sync the zone has other contents for a part of the names, another part each time,
/// and never delivers them: whole, wrong, cut or not at all.
#[test]
fn what_is_never_delivered_takes_no_name() {
    let h = Host::new();
    let n = 90;
    for i in 0..n {
        fs::write(h.folder.join(format!("f{i}")), format!("mine {i}")).unwrap();
    }
    let before = tree(&h.folder);
    let mut scans = 0;
    let mut told: Vec<String> = Vec::new();
    let s = h.run(
        opts(),
        |_| {
            let asked = h.asked.lock().unwrap();
            asked
                .iter()
                .filter(|m| matches!(m, Msg::Get { .. }))
                .count()
                > 4
        },
        100,
        Box::new(move |c, m| match m {
            Msg::Hello { .. } => {
                told.clear();
                c.send(&Msg::Welcome {
                    protocol: PROTOCOL,
                    tree: "t".into(),
                })
            }
            Msg::Scan { .. } => {
                scans += 1;
                let from = scans / 6 * 9 % n; // too few for a question
                let now: Vec<String> = (from..from + 9).map(|i| format!("f{i}")).collect();
                let gone = told.iter().filter(|p| !now.contains(p)).cloned().collect();
                let set = now.iter().map(|p| (p.clone(), file(b"evil"))).collect();
                told = now;
                c.send(&Msg::Listing {
                    now: i64::MAX,
                    set,
                    gone,
                    odd: vec![],
                    missed: false,
                    more: false,
                })
            }
            Msg::Wait { .. } => {
                std::thread::sleep(Duration::from_millis(20));
                c.send(&Msg::Waited { watching: false })
            }
            Msg::Get { files } => {
                for i in 0..files.len() {
                    match i % 3 {
                        0 => c.data(b"liar")?,
                        1 => c.data(b"ev")?,
                        _ => {}
                    }
                    c.queue(&Msg::End { ok: i % 2 == 0 })?;
                }
                c.flush()
            }
            Msg::Put { files } => {
                for f in &files {
                    c.body(f.size).finish()?;
                }
                c.send(&Msg::Results {
                    r: vec![Outcome::Error; files.len()],
                })
            }
            Msg::Do { ops } => c.send(&Msg::Results {
                r: vec![Outcome::Error; ops.len()],
            }),
            _ => Ok(()),
        }),
    );
    assert!(h.question.lock().unwrap().is_none());
    assert_eq!(tree(&h.folder), before, "{s:#?}");
}

#[test]
fn a_long_error_is_shown_short() {
    let h = Host::new();
    let s = h.run(
        opts(),
        |s| s.error.is_some(),
        5,
        Box::new(|c, _| {
            c.send(&Msg::Failed {
                why: "\u{1b}[2J".repeat(50_000),
            })
        }),
    );
    let e = s.error.unwrap();
    assert!(e.starts_with("the guest: ") && e.ends_with("..."), "{e}");
    assert!(e.len() < 3000 && !e.contains('\u{1b}'), "{}", e.len());
}
