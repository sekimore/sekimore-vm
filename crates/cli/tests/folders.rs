//! A folder of the host synced with the zones' `/work`, as a person sees it: the real CLI, the
//! daemon's routes and its part of the sync, and the guest's half. Only the VM is a folder here,
//! and its control port a socket pair.
#![cfg(target_os = "linux")]

use std::io::Read;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sekimore_vm_api::{FolderAnswer, Status};
use sekimore_vm_proto::enter::{Ask, ToHost};
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::folders::Folders;
use sekimore_vm_service::handlers::route;
use sekimore_vm_service::http::{read_request, write_response};
use sekimore_vm_service::runtime::{Api, ApiError};
use sekimore_vm_sync::host::Options;
use sekimore_vm_sync::testdir::TestDir;

// for the rows below: a program of its own, too, for the acceptance on Windows and macOS
#[path = "live_sync.rs"]
mod live_sync;

struct Daemon(Folders);

impl Api for Daemon {
    fn status(&self) -> Status {
        Status {
            daemon: None,
            vms: vec![],
            wires: vec![],
            folders: self.0.status(),
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        }
    }
    fn up(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn ready(&self, _: sekimore_vm_api::Wait) -> Status {
        unimplemented!()
    }
    fn down(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn folders(&self) -> Result<Status, ApiError> {
        self.0.start();
        Ok(self.status())
    }
    fn answer_folder(&self, a: &FolderAnswer) -> Result<serde_json::Value, ApiError> {
        self.0.answer(a).map_err(ApiError::Failed)?;
        Ok(serde_json::json!({}))
    }
}

/// A person's home folder, with a zone VM behind it.
struct Home {
    d: TestDir,
    paths: Paths,
    daemon: Option<Arc<Daemon>>,
    /// The image has no sync.
    old: Arc<AtomicBool>,
}

impl Home {
    fn new() -> Home {
        let d = TestDir::new();
        for f in ["u/work", "zone", "u/state/api"] {
            std::fs::create_dir_all(d.join(f)).unwrap();
        }
        let env = Home::env(&d);
        let paths =
            Paths::from_lookup(|k| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone()));
        Home {
            paths: paths.unwrap(),
            d,
            daemon: None,
            old: Arc::default(),
        }
    }

    fn env(d: &TestDir) -> [(&'static str, PathBuf); 2] {
        [
            ("HOME", d.join("u")),
            ("SEKIMORE_VM_HOME", d.join("u/state")),
        ]
    }

    fn up(&mut self) {
        let (vm, private) = (self.d.join("zone"), self.d.join("private"));
        let old = self.old.clone();
        let open = move || {
            let (host, mut guest) = UnixStream::pair().map_err(|e| e.to_string())?;
            let (vm, private) = (vm.clone(), private.clone());
            let old = old.load(Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut magic = [0; 4];
                guest.read_exact(&mut magic).unwrap();
                assert_eq!(Ask::read_after_magic(&mut guest).unwrap(), Ask::Sync);
                if old {
                    let why = "no folder sync\u{1b}[2J: build it again".to_owned();
                    return ToHost::Failed(why).write(&mut guest).unwrap();
                }
                ToHost::Started.write(&mut guest).unwrap();
                let _ = sekimore_vm_sync::agent::serve(guest.into(), &vm, &private);
            });
            Ok(host)
        };
        let options = Options {
            reserve: 0,
            quiet: Duration::from_millis(100),
            retry: Duration::from_millis(100),
            ..Options::default()
        };
        let f = Folders::new(self.paths.clone(), Arc::new(open)).with_options(options);
        let daemon = Arc::new(Daemon(f));
        daemon.0.start();
        self.daemon = Some(daemon.clone());
        let l = UnixListener::bind(self.paths.api_socket()).unwrap();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                let r = read_request(&mut c).unwrap();
                let (code, b) = route(&*daemon, &r.method, &r.path, &r.body);
                let _ = write_response(&mut c, code, &b);
            }
        });
    }

    /// Exit code, stdout, stderr.
    fn cli(&self, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
            .args(args)
            .envs(Home::env(&self.d))
            .env_remove("XDG_CONFIG_HOME")
            .current_dir(self.d.join("u"))
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (o.status.code().unwrap(), text(o.stdout), text(o.stderr))
    }

    /// The number of the open question.
    fn asked(&self) -> String {
        let v: serde_json::Value =
            serde_json::from_str(&self.cli(&["status", "--json"]).1).unwrap();
        v["folders"][0]["question"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// The folder's part of `status`, once it has this in it.
    #[track_caller]
    fn until(&self, want: &str) -> String {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let (code, out, err) = self.cli(&["status", "-v"]);
            let at = out.find("folder").unwrap_or(out.len());
            if out.contains(want) {
                assert_eq!((code, err.as_str()), (0, ""));
                return out[at..].to_owned();
            }
            assert!(
                Instant::now() < end,
                "never {want:?}:\n{out}{err}zone: {:?}",
                std::fs::read_dir(self.d.join("zone")).map(|d| d.count())
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn write(&self, f: &str, c: &str) {
        let f = self.d.join(f);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, c).unwrap();
    }

    fn read(&self, f: &str) -> String {
        std::fs::read_to_string(self.d.join(f)).unwrap_or_default()
    }
}

const ON: [&str; 3] = ["config", "shop.folders.work", "work"];

#[test]
fn a_folder_from_the_settings_to_the_zone_and_back() {
    let mut h = Home::new();
    h.write("u/work/a", "from the host");
    // before anything runs
    let (code, out, _) = h.cli(&ON);
    assert_eq!((code, out.as_str()), (0, "folder shop.work  stopped\n"));
    let (_, out, _) = h.cli(&["config", "shop.folders.work"]);
    assert_eq!(out.trim_end(), h.d.join("u/work").to_str().unwrap());
    assert!(h.cli(&["status"]).1.contains("folder shop.work  stopped\n"));

    h.up();
    let s = h.until("folder shop.work  synced\n");
    assert!(s.contains(&format!("  host {}\n", h.d.join("u/work").display())));
    assert_eq!(h.read("zone/a"), "from the host");
    h.write("zone/b", "from the zone");
    let end = Instant::now() + Duration::from_secs(20);
    while h.read("u/work/b") != "from the zone" {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(20));
    }
    h.until("folder shop.work  synced\n");
    assert!(h.d.join("u/state/sync/shop/work/base").exists());
    let v: serde_json::Value = serde_json::from_str(&h.cli(&["status", "--json"]).1).unwrap();
    assert_eq!(v["folders"][0]["project"], "shop");
    assert_eq!(v["folders"][0]["state"], "synced");

    // taken out: the files stay, and nothing goes over any more
    assert_eq!(h.cli(&["config", "shop.folders.work", "--unset"]).0, 0);
    assert!(!h.cli(&["status"]).1.contains("folder"));
    h.write("zone/b", "later");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(h.read("u/work/b"), "from the zone");
}

/// The zone's folder is named with the host's, and only that one is synced.
#[test]
fn a_folder_in_the_zones_work() {
    let mut h = Home::new();
    h.write("u/work/a", "from the host");
    h.write("zone/.cache/big", "x");
    h.write("zone/workspace/shop/b", "from the zone");
    h.write("zone/workspace/shop/logs/1", "x");
    let set = |vm: &str| h.cli(&[&ON[..], &["--vm", vm]].concat());
    for bad in ["/work/../etc", "/etc", "workspace", "/work/shop/.git"] {
        let (code, out, err) = set(bad);
        assert!(code == 1 && out.is_empty(), "{bad}: {out}");
        assert!(err.contains(&format!("is not synced: {bad}: ")), "{err}");
    }
    let (code, out, _) = set("/work/workspace/shop");
    assert_eq!((code, out.as_str()), (0, "folder shop.work  stopped\n"));
    let exclude = "projects.shop.folders.work.options.exclude";
    assert_eq!(h.cli(&["config", exclude, "[\"logs\"]"]).0, 0);
    h.up();
    let s = h.until("folder shop.work  synced\n");
    assert!(s.contains("\n  zone /work/workspace/shop\n"), "{s}");
    assert_eq!(h.read("zone/workspace/shop/a"), "from the host");
    let mut here: Vec<_> = std::fs::read_dir(h.d.join("u/work"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    here.sort();
    assert_eq!(here, ["a", "b"]);
    // moved away in the zone: said, and nothing is deleted
    std::fs::rename(h.d.join("zone/workspace"), h.d.join("zone/w")).unwrap();
    h.until("workspace/shop: moved or replaced in the zone");
    assert_eq!(h.read("u/work/b"), "from the zone");
}

/// The person's mistake or wish: the first folder's files stay in the zone, and its own work too.
#[test]
fn another_folder_for_the_same_project() {
    let mut h = Home::new();
    for f in ["a", "b"] {
        h.write(&format!("u/work/{f}"), "first");
    }
    assert_eq!(h.cli(&ON).0, 0);
    h.up();
    h.until("shop.work  synced\n");
    h.write("zone/own", "the zone's");
    let end = Instant::now() + Duration::from_secs(20);
    while h.read("u/work/own") != "the zone's" {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(20));
    }

    let (code, out, err) = h.cli(&["config", "shop.folders.work", "slip"]);
    assert!(code == 1 && out.is_empty(), "{out}");
    assert!(err.contains("slip: there is no such folder"), "{err}");
    h.write("u/file", "");
    let (code, _, err) = h.cli(&["config", "shop.folders.work", "file"]);
    assert!(code == 1 && err.contains("Not a directory"), "{err}");
    h.write("u/other/a", "second");
    h.write("u/other/x", "second");
    assert_eq!(h.cli(&["config", "shop.folders.work", "other"]).0, 0);
    let s = h.until("the folder here is another one than before");
    assert!(s.contains("1 file in conflict (1 here)"), "{s}");
    assert_eq!(h.cli(&["restore", "shop", "--id", &h.asked()]).0, 0);
    h.until("shop.work  synced");
    for (f, c) in [
        ("a", "second"),
        ("b", "first"),
        ("own", "the zone's"),
        ("x", "second"),
    ] {
        assert_eq!(h.read(&format!("zone/{f}")), c, "{f}");
        assert_eq!(h.read(&format!("u/other/{f}")), c, "{f}");
    }
    assert_eq!(h.read("u/work/a"), "first");
}

#[test]
fn many_deletes_wait_for_the_person() {
    let mut h = Home::new();
    for i in 0..30 {
        h.write(&format!("u/work/src/{i:02}"), "mine");
    }
    assert_eq!(h.cli(&ON).0, 0);
    h.up();
    h.until("synced\n");
    assert_eq!(h.cli(&["restore"]).0, 1); // nothing is asked
    std::fs::remove_dir_all(h.d.join("zone/src")).unwrap();
    let s = h.until("30 files deleted (30 here)");
    assert!(
        s.contains("sync paused") && s.contains("sekimore-vm restore shop"),
        "{s}"
    );
    assert!(
        s.contains("  asked  src/00\n") && s.contains("and 10 more"),
        "{s}"
    );

    // without a terminal it only says what would do it, and that is bound to these changes
    let (code, out, err) = h.cli(&["restore", "shop"]);
    assert!(code == 1 && out.contains("30 files deleted"), "{out}");
    let id = err.trim_end().rsplit(' ').next().unwrap().to_owned();
    assert!(err.contains("nothing changed"), "{err}");
    let (code, _, err) = h.cli(&["sync", "shop", "--id", "0123"]);
    assert!(code == 1 && err.contains("look again"), "{err}");
    assert_eq!(h.read("u/work/src/07"), "mine");
    let (code, out, err) = h.cli(&["restore", "shop", "--id", &id]);
    assert_eq!(
        (code, out.as_str(), err.as_str()),
        (0, "shop.work  puts them back\n", "")
    );
    h.until("shop.work  synced\n");
    assert_eq!(h.read("zone/src/07"), "mine");

    std::fs::remove_dir_all(h.d.join("zone/src")).unwrap();
    h.until("30 files deleted (30 here)");
    let err = h.cli(&["sync"]).2;
    let id = err.trim_end().rsplit(' ').next().unwrap();
    assert_eq!(h.cli(&["sync", "--id", id]).0, 0);
    h.until("shop.work  synced\n");
    assert!(!h.d.join("u/work/src/07").exists());
}

#[test]
fn what_must_not_be_shared_is_refused() {
    let mut h = Home::new();
    for (f, why) in [
        (".", "home folder"),
        ("..", "home folder"),
        ("state/approvals", "sekimore-vm"),
        (".ssh", "keys"),
        (".config/sekimore-vm", "settings"),
    ] {
        let (code, out, err) = h.cli(&["config", "shop.folders.work", f]);
        assert!(
            code == 1 && out.is_empty() && err.contains(why),
            "{f}: {out}{err}"
        );
    }
    let (code, _, err) = h.cli(&["config", "projects.shop.folders.work.host"]);
    assert_eq!(
        (code, err.as_str()),
        (
            1,
            "sekimore-vm: config: projects.shop.folders.work.host: not set\n"
        )
    );
    // written by hand, or a link that leads there only later: refused at the start
    std::os::unix::fs::symlink(h.d.join("u/work"), h.d.join("u/link")).unwrap();
    assert_eq!(h.cli(&["config", "shop.folders.work", "link"]).0, 0);
    std::fs::remove_file(h.d.join("u/link")).unwrap();
    std::fs::create_dir(h.d.join("u/.ssh")).unwrap();
    h.write("u/.ssh/id", "secret");
    std::os::unix::fs::symlink(h.d.join("u/.ssh"), h.d.join("u/link")).unwrap();
    h.up();
    let s = h.until("refused");
    assert!(s.contains("programs keep keys and settings there"), "{s}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(h.read("zone/id"), "");

    // the folder before ".." is made by nobody, and so leads nowhere
    std::fs::remove_file(h.d.join("u/link")).unwrap();
    for f in [".ssh", "state/approvals"] {
        let host = format!("~/nothing/../{f}");
        let key = "projects.shop.folders.work.host";
        let (code, _, err) = h.cli(&["config", key, &host]);
        assert!(
            code == 1 && err.contains("a folder that is not there"),
            "{err}"
        );
        // in the state file past the checks: up refuses it all the same
        rusqlite::Connection::open(h.d.join("u/state/state.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE config SET value = ?1 WHERE key = ?2",
                [
                    serde_json::Value::from(host.as_str()).to_string(),
                    key.into(),
                ],
            )
            .unwrap();
        h.daemon.as_ref().unwrap().0.start();
        let s = h.until("a folder that is not there");
        assert!(s.contains("refused"), "{s}");
        std::thread::sleep(Duration::from_millis(300));
        assert!(!h.d.join("u/nothing").exists());
        assert_eq!(h.read("zone/id"), "");
    }

    // a slip is refused when it is written, and what runs goes on
    assert_eq!(h.cli(&["config", "shop.folders.work", "work"]).0, 0);
    h.until("shop.work  synced\n");
    let (code, _, err) = h.cli(&["config", "projects.shop.folders.work.hots", "1"]);
    assert!(code == 1 && err.contains("hots: no such key"), "{err}");
    h.daemon.as_ref().unwrap().0.start();
    let (_, out, _) = h.cli(&["status"]);
    assert!(out.contains("shop.work  synced"), "{out}");
}

#[test]
fn an_image_without_the_sync_says_so() {
    let mut h = Home::new();
    h.old.store(true, Ordering::SeqCst);
    assert_eq!(h.cli(&ON).0, 0);
    h.up();
    let s = h.until("build it again");
    assert!(
        s.starts_with("folder shop.work  waiting for the zone  "),
        "{s}"
    );
    assert!(!s.contains('\u{1b}'));
}

/// The acceptance rows themselves (live_sync.rs), so that a mistake in them shows before a real VM
/// is up: `exec` is a shell in the folder that stands for /work.
#[test]
fn the_acceptance_rows_pass_here() {
    use std::os::unix::fs::PermissionsExt;
    let mut h = Home::new();
    // the settings file of before would lie next to the state, as in the acceptance
    let env = [
        ("HOME", h.d.join("u")),
        ("SEKIMORE_VM_HOME", h.d.join("accept/state")),
        ("SEKIMORE_VM_CONFIG", h.d.join("accept/settings.toml")),
    ];
    std::fs::create_dir_all(h.d.join("accept/state/api")).unwrap();
    h.paths =
        Paths::from_lookup(|k| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())).unwrap();
    h.up();
    let exe = h.d.join("sekimore-vm");
    let text = format!(
        "#!/bin/sh\n[ \"$1\" = exec ] || exec {} \"$@\"\nshift 3; cd {} && exec \"$@\"\n",
        env!("CARGO_BIN_EXE_sekimore-vm"),
        h.d.join("zone").display()
    );
    std::fs::write(&exe, text).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let o = Command::new(std::env::current_exe().unwrap())
        .args(["live_sync::rows", "--exact", "--ignored", "--nocapture"])
        .envs(env)
        .env("SEKIMORE_VM_EXE", &exe)
        .env("SVM_SYNC_FILES", "500")
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    println!("{out}");
    let rows: Vec<_> = out.lines().filter(|l| l.starts_with("ROW ")).collect();
    assert_eq!(rows.len(), 9);
    let bad = rows.iter().filter(|l| !l.contains(" PASS "));
    assert_eq!(bad.count(), 0);
    // nothing is left behind
    assert_eq!(std::fs::read_dir(h.d.join("u")).unwrap().count(), 2);
}
