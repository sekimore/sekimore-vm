//! A zone's files from the gateway, put in place by the agent over a connection of the host.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use sekimore_vm_guest_agent::{serve, Config};
use sekimore_vm_proto::enter::{Start, ToHost, Work, Zone, GIT_VAR};
use sekimore_vm_proto::files::{File, Set};

struct Vm {
    dir: PathBuf,
}

impl Vm {
    /// With a hook that keeps a line for each call and then does `more`.
    fn new(name: &str, more: &str) -> Vm {
        let dir = std::env::temp_dir().join(format!("svm-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("gateway")).unwrap();
        let hook = dir.join("hook");
        let log = dir.join("calls");
        fs::write(
            &hook,
            format!("#!/bin/sh\necho \"$1\" >> {}\n{more}\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        Vm { dir }
    }

    /// What the agent answers, until its last word. `whole`: nothing more comes from the host.
    fn all(&self, bytes: &[u8], whole: bool) -> Vec<ToHost> {
        let (mut host, guest) = UnixStream::pair().unwrap();
        let cfg = Config {
            sync: Vec::new(),
            incus: self.dir.join("incus"),
            control: "/nonexistent".into(),
            build: "/nonexistent".into(),
            files: self.dir.join("gateway"),
            hook: self.dir.join("hook"),
            signing: None,
            api: None,
        };
        std::thread::scope(|s| {
            s.spawn(|| serve(guest, &cfg));
            // refused before the end is read: then the write fails
            let _ = host.write_all(bytes);
            if whole {
                let _ = host.shutdown(std::net::Shutdown::Write);
            }
            let mut all = Vec::new();
            while let Some(r) = ToHost::read(&mut host).unwrap() {
                let last = matches!(r, ToHost::Exit(_) | ToHost::Failed(_));
                all.push(r);
                if last {
                    break;
                }
            }
            drop(host);
            all
        })
    }

    fn hand(&self, bytes: &[u8]) -> Option<ToHost> {
        self.all(bytes, true).pop()
    }

    fn put(&self, s: &Set) -> ToHost {
        self.hand(&s.encode().unwrap()).unwrap()
    }

    /// Names, rights and content, as somebody in the container finds them.
    fn seen(&self, zone: &str) -> Vec<(String, u32, String)> {
        let dir = self.dir.join("gateway").join(zone);
        let mut all: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| !n.starts_with('.'))
            .map(|n| {
                let at = dir.join(&n);
                let mode = fs::metadata(&at).unwrap().permissions().mode() & 0o7777;
                (n, mode, fs::read_to_string(at).unwrap())
            })
            .collect();
        all.sort();
        all
    }

    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.dir.join(name)).ok()
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn set(zone: Zone, files: &[(&str, bool, &str)], env: &[(&str, &str)]) -> Set {
    Set {
        zone,
        arch: std::env::consts::ARCH.into(),
        files: files
            .iter()
            .map(|(n, program, b)| File {
                name: n.to_string(),
                program: *program,
                bytes: b.as_bytes().into(),
            })
            .collect(),
        env: env
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect(),
    }
}

fn row(n: &str, mode: u32, b: &str) -> (String, u32, String) {
    (n.into(), mode, b.into())
}

#[test]
fn each_zone_has_its_own_and_a_new_set_replaces_all() {
    let vm = Vm::new("replace", "");
    let first = set(
        Zone::Sandbox,
        &[
            ("ca.crt", false, "one"),
            ("sekimore", true, "p1"),
            ("old", false, "x"),
        ],
        &[(GIT_VAR, "'a.b=1 = 2'")],
    );
    assert_eq!(vm.put(&first), ToHost::Exit(0));
    assert_eq!(
        vm.seen("sandbox"),
        [
            row("ca.crt", 0o444, "one"),
            row("env", 0o444, "GIT_CONFIG_PARAMETERS='a.b=1 = 2'\n"),
            row("old", 0o444, "x"),
            row("sekimore", 0o555, "p1")
        ]
    );
    assert_eq!(
        vm.read("gateway/sandbox.env").unwrap(),
        "GIT_CONFIG_PARAMETERS='a.b=1 = 2'\n"
    );
    assert!(!vm.dir.join("gateway/trusted").exists());

    assert_eq!(
        vm.put(&set(Zone::Trusted, &[("ca.crt", false, "theirs")], &[])),
        ToHost::Exit(0)
    );
    assert_eq!(vm.seen("trusted"), [row("ca.crt", 0o444, "theirs")]);
    assert_eq!(vm.read("gateway/trusted.env"), None);

    // who has a file open reads that one to its end
    let mut open = fs::File::open(vm.dir.join("gateway/sandbox/ca.crt")).unwrap();
    for i in 0..5 {
        let next = set(
            Zone::Sandbox,
            &[("ca.crt", false, &format!("two{i}")), ("new", false, "n")],
            &[(GIT_VAR, "3")],
        );
        assert_eq!(vm.put(&next), ToHost::Exit(0));
    }
    assert_eq!(
        vm.seen("sandbox"),
        [
            row("ca.crt", 0o444, "two4"),
            row("env", 0o444, "GIT_CONFIG_PARAMETERS=3\n"),
            row("new", 0o444, "n")
        ]
    );
    assert_eq!(
        vm.read("gateway/sandbox.env").unwrap(),
        "GIT_CONFIG_PARAMETERS=3\n"
    );
    let mut was = String::new();
    std::io::Read::read_to_string(&mut open, &mut was).unwrap();
    assert_eq!(was, "one");
    // only the set in use and the one before are kept
    let kept = fs::read_dir(vm.dir.join("gateway/sandbox")).unwrap();
    let kept = kept.filter(|e| {
        e.as_ref()
            .unwrap()
            .file_name()
            .to_str()
            .unwrap()
            .starts_with(".set-")
    });
    assert_eq!(kept.count(), 2);
    assert_eq!(vm.seen("trusted"), [row("ca.crt", 0o444, "theirs")]);

    // nothing any more
    assert_eq!(vm.put(&set(Zone::Sandbox, &[], &[])), ToHost::Exit(0));
    assert_eq!(vm.seen("sandbox"), []);
    assert_eq!(vm.read("gateway/sandbox.env"), None);
    let calls = vm.read("calls").unwrap();
    assert_eq!(
        calls,
        format!("sandbox\ntrusted\n{}", "sandbox\n".repeat(6))
    );
}

/// While sets change without a pause, a reader never finds half of a file, and misses one only when
/// the sets changed under it: the set before is kept, not the one before that.
#[test]
fn a_reader_never_sees_half_a_change() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let vm = Vm::new("reader", "");
    let of = |c: &str| {
        let all = c.repeat(300_000);
        set(
            Zone::Sandbox,
            &[("a", false, all.as_str()), ("b", false, c)],
            &[],
        )
    };
    vm.put(&of("0"));
    let at = vm.dir.join("gateway/sandbox/a");
    let (changes, reads) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            // on a busy machine the reader hardly gets a turn
            while changes.load(SeqCst) < 40
                || (reads.load(SeqCst) < 10 && changes.load(SeqCst) < 4000)
            {
                let i = changes.load(SeqCst) % 10;
                assert_eq!(vm.put(&of(&i.to_string())), ToHost::Exit(0));
                changes.fetch_add(1, SeqCst);
            }
            done.store(true, SeqCst);
        });
        while !done.load(SeqCst) {
            let before = changes.load(SeqCst);
            let t = match fs::read(&at) {
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && changes.load(SeqCst) > before =>
                {
                    continue
                }
                t => t.unwrap(),
            };
            assert!(t.len() == 300_000 && t.iter().all(|b| *b == t[0]));
            reads.fetch_add(1, SeqCst);
        }
    });
    assert!(reads.load(SeqCst) >= 10);
}

fn failed(r: ToHost, why: &str) {
    assert!(
        matches!(&r, ToHost::Failed(e) if e.contains(why)),
        "{why}: {r:?}"
    );
}

#[test]
fn what_is_refused_changes_nothing() {
    let vm = Vm::new("refused", "");
    let good = set(
        Zone::Sandbox,
        &[("ca.crt", false, "good")],
        &[(GIT_VAR, "1")],
    );
    vm.put(&good);
    let other = Set {
        arch: "sparc".into(),
        ..good.clone()
    };
    failed(vm.put(&other), "is for sparc");
    // names of the same length, written over in what a careful sender made
    let bytes = good.encode().unwrap();
    let at = bytes.windows(6).position(|w| w == b"ca.crt").unwrap();
    for name in [b"../../", b"/a/b/c", b".now/a", b"a\0b.cr", b"..////"] {
        let mut b = bytes.clone();
        b[at..at + 6].copy_from_slice(name);
        failed(vm.hand(&b).unwrap(), "not allowed");
    }
    failed(vm.hand(&bytes[..bytes.len() - 1]).unwrap(), "cut short");
    assert_eq!(
        vm.seen("sandbox"),
        [
            row("ca.crt", 0o444, "good"),
            row("env", 0o444, "GIT_CONFIG_PARAMETERS=1\n")
        ]
    );
    assert_eq!(vm.read("calls").unwrap(), "sandbox\n");
    let left: Vec<PathBuf> = fs::read_dir(&vm.dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(left.len(), 3, "{left:?}");
}

#[test]
fn a_container_that_does_not_take_it_is_said_and_cannot_flood() {
    let good = set(Zone::Sandbox, &[("ca.crt", false, "x")], &[]);
    let vm = Vm::new(
        "hook",
        "printf 'no \\033[2Jcurl\\nhere'; yes | head -c 9000000; exit 3",
    );
    let ToHost::Failed(e) = vm.put(&good) else {
        panic!()
    };
    assert!(e.contains("did not take them in: no  [2Jcurl here"), "{e}");
    assert!(e.len() < 3000 && !e.contains(char::is_control));
    assert_eq!(vm.seen("sandbox").len(), 1);
    let vm = Vm::new("silent", "exit 4");
    failed(vm.put(&good), "exit status: 4");
    fs::remove_file(Path::new(&vm.dir).join("hook")).unwrap();
    failed(vm.put(&good), "did not take them in");
}

/// What this agent wrote is what its sessions read, for that zone alone and until the next set.
#[test]
fn a_session_gets_the_variables_of_the_set_in_use() {
    let vm = Vm::new("session", "");
    let incus = vm.dir.join("incus");
    let stub = "#!/bin/sh\n[ \"$1\" = exec ] || exit 0\nfor a; do echo \"[$a]\"; done\n";
    fs::write(&incus, stub).unwrap();
    fs::set_permissions(&incus, fs::Permissions::from_mode(0o755)).unwrap();
    let told = |zone| {
        let start = Start {
            work: Work::Exec,
            zone,
            root: false,
            tty: None,
            argv: vec!["true".into()],
        };
        let mut all = String::new();
        for r in vm.all(&start.encode().unwrap(), false) {
            match r {
                ToHost::Stdout(b) | ToHost::Stderr(b) => all += &String::from_utf8_lossy(&b),
                _ => {}
            }
        }
        assert!(
            all.contains("[true]") && !all.contains("without the gateway"),
            "{all}"
        );
        let ours = |l: &&str| l.contains(GIT_VAR);
        all.lines().filter(ours).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(told(Zone::Sandbox), "");
    for v in ["'a.b=c d' 'e.f=$(id) \\'\\''x'", ""] {
        assert_eq!(
            vm.put(&set(Zone::Sandbox, &[], &[(GIT_VAR, v)])),
            ToHost::Exit(0)
        );
        assert_eq!(told(Zone::Sandbox), format!("[{GIT_VAR}={v}]"));
        assert_eq!(told(Zone::Trusted), "");
    }
    vm.put(&set(Zone::Sandbox, &[], &[]));
    assert_eq!(told(Zone::Sandbox), "");
}

#[test]
fn a_container_that_does_not_answer_does_not_keep_the_other_waiting() {
    let vm = Vm::new(
        "both",
        "[ $1 = trusted ] || while [ ! -e \"${0%/*}/go\" ]; do sleep 0.1; done",
    );
    std::thread::scope(|s| {
        let slow = s.spawn(|| vm.put(&set(Zone::Sandbox, &[], &[])));
        while !vm.dir.join("gateway/sandbox/.now").is_symlink() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(vm.put(&set(Zone::Trusted, &[], &[])), ToHost::Exit(0));
        assert!(!slow.is_finished());
        fs::write(vm.dir.join("go"), "").unwrap();
        assert_eq!(slow.join().unwrap(), ToHost::Exit(0));
    });
}
