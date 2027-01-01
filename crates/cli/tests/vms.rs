//! Named zone VMs as a person sees them: `ls`, `create`, `rename` and `destroy` of the real CLI, without a
//! daemon and through the daemon's routes. None of them starts a VM.
#![cfg(target_os = "linux")]

use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Command;

use sekimore_vm_api::{CreateVm, Destroyed, Status, VmState, Wait, ZoneVm, ZoneVms};
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::handlers::route;
use sekimore_vm_service::http::{read_request, write_response};
use sekimore_vm_service::runtime::{Api, ApiError};
use sekimore_vm_service::vms::{self, VmsError};
use sekimore_vm_sync::testdir::TestDir;

struct Home {
    d: TestDir,
    paths: Paths,
}

impl Home {
    fn new() -> Home {
        let d = TestDir::new();
        std::fs::create_dir_all(d.join("u")).unwrap();
        let env = Home::env(&d);
        let paths =
            Paths::from_lookup(|k| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone()))
                .unwrap();
        Home { d, paths }
    }

    fn env(d: &TestDir) -> [(&'static str, PathBuf); 2] {
        [
            ("HOME", d.join("u")),
            ("SEKIMORE_VM_HOME", d.join("u/state")),
        ]
    }

    /// Exit code, stdout, stderr.
    fn cli(&self, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
            .args(args)
            .envs(Home::env(&self.d))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("SEKIMORE_VM_CONFIG")
            .current_dir(self.d.join("u"))
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (o.status.code().unwrap(), text(o.stdout), text(o.stderr))
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.cli(args);
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}: {out}");
        out
    }

    /// The names `ls --json` lists, in its order.
    fn names(&self) -> Vec<String> {
        let l: ZoneVms = serde_json::from_str(&self.ok(&["ls", "--json"])).unwrap();
        l.vms.into_iter().map(|v| v.name).collect()
    }

    /// A daemon that answers the routes, with the default zone VM in `state`.
    fn daemon(&self, state: VmState) {
        let api = Daemon {
            paths: self.paths.clone(),
            state,
        };
        std::fs::create_dir_all(self.paths.api_dir()).unwrap();
        let l = UnixListener::bind(self.paths.api_socket()).unwrap();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                // whether one runs is asked by a connection alone
                let Ok(r) = read_request(&mut c) else {
                    continue;
                };
                let (code, b) = route(&api, &r.method, &r.path, &r.body);
                let _ = write_response(&mut c, code, &b);
            }
        });
    }
}

/// The routes of a daemon whose default zone VM is in `state`; the rest as the real one does it.
struct Daemon {
    paths: Paths,
    state: VmState,
}

impl Api for Daemon {
    fn status(&self) -> Status {
        unimplemented!()
    }
    fn up(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn ready(&self, _: Wait) -> Status {
        unimplemented!()
    }
    fn down(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn zone_vms(&self) -> Result<ZoneVms, VmsError> {
        vms::list(&self.paths, self.state)
    }
    fn create_vm(&self, c: &CreateVm) -> Result<ZoneVm, VmsError> {
        vms::create(&self.paths, c)
    }
    fn destroy_vm(&self, name: &str) -> Result<Destroyed, VmsError> {
        vms::destroy(&self.paths, name)
    }
    fn rename_vm(&self, name: &str, to: &str) -> Result<ZoneVm, VmsError> {
        vms::rename(&self.paths, name, to)
    }
    /// As the runtime answers: the named one, running; or the refusal of a start too big.
    fn up_vm(&self, name: &str) -> Result<ZoneVm, ApiError> {
        if name == "big" {
            return Err(ApiError::Busy(
                "big needs 64 GiB of memory and 10 GiB is free: this computer has 32 GiB".into(),
            ));
        }
        let mut v = self.one(name)?;
        v.state = VmState::Running;
        Ok(v)
    }
    fn down_vm(&self, name: &str) -> Result<ZoneVm, ApiError> {
        self.one(name)
    }
}

impl Daemon {
    fn one(&self, name: &str) -> Result<ZoneVm, ApiError> {
        vms::list(&self.paths, self.state)
            .unwrap()
            .vms
            .into_iter()
            .find(|v| v.name == name)
            .ok_or_else(|| ApiError::Busy(format!("{name}: no zone VM of that name")))
    }
}

/// The table's lines, each as its words.
fn table(out: &str) -> Vec<Vec<&str>> {
    out.lines()
        .map(|l| l.split_whitespace().collect())
        .collect()
}

#[test]
fn none_created_lists_the_default_one_only() {
    let h = Home::new();
    let out = h.ok(&["ls"]);
    let t = table(&out);
    assert_eq!(t.len(), 2, "{out}");
    assert_eq!(t[0], ["NAME", "STATE", "MEMORY", "CPUS", "DISK"]);
    assert_eq!(&t[1][..2], ["zone", "stopped"], "{out}");
    assert!(out.ends_with("(not made yet)\n"), "{out}");
    let l: ZoneVms = serde_json::from_str(&h.ok(&["ls", "--json"])).unwrap();
    assert_eq!(l.vms.len(), 1);
    assert!(l.vms[0].default && !l.vms[0].disk_made);
    // the sizes the settings' [vm] gives it (none: from this computer)
    assert!(l.vms[0].memory_mib.is_some_and(|m| m >= 2048));
    // ls keeps nothing behind but its lock
    assert!(!h.paths.home.join("state.sqlite3").exists());
}

#[test]
fn one_and_several_with_their_sizes() {
    let h = Home::new();
    assert_eq!(
        h.ok(&["create", "shop", "--memory", "4G", "--cpus", "1"]),
        "created shop\n"
    );
    assert_eq!(h.names(), ["zone", "shop"]);
    let out = h.ok(&["ls"]);
    let t = table(&out);
    assert_eq!(
        t[2],
        ["shop", "stopped", "4", "GiB", "1", "auto", "(not", "made", "yet)"],
        "{out}"
    );

    let v: ZoneVm =
        serde_json::from_str(&h.ok(&["create", "app", "--disk", "40G", "--json"])).unwrap();
    assert_eq!(
        (v.name.as_str(), v.default, v.disk_mib, v.memory_mib),
        ("app", false, Some(40960), None)
    );
    h.ok(&["create", "b2"]);
    // the default first, then by name
    assert_eq!(h.names(), ["zone", "app", "b2", "shop"]);
    let out = h.ok(&["ls"]);
    let t = table(&out);
    assert_eq!(t[1][0], "zone");
    assert_eq!(&t[2][..6], ["app", "stopped", "auto", "auto", "40", "GiB"]);
    // each its own disk, none the default one's
    let l: ZoneVms = serde_json::from_str(&h.ok(&["ls", "--json"])).unwrap();
    let disks: std::collections::HashSet<_> = l.vms.iter().map(|v| v.disk.clone()).collect();
    assert_eq!(disks.len(), 4);
    assert!(l.vms.iter().all(|v| v.default == (v.name == "zone")));
}

#[test]
fn what_create_refuses_changes_nothing() {
    let h = Home::new();
    h.ok(&["create", "shop"]);
    for (args, said) in [
        (
            &["create", "shop"][..],
            "sekimore-vm: create: shop is there already\n",
        ),
        (&["create", "Shop"], "a name is a-z 0-9 -"),
        (&["create", "a_b"], "a name is a-z 0-9 -"),
        (&["create", "ショップ"], "a name is a-z 0-9 -"),
        (&["create", "caf\u{e9}"], "a name is a-z 0-9 -"),
        (&["create", "a\u{200b}b"], "a name is a-z 0-9 -"),
        (&["create", "gw"], "gw: that name is the runtime's own"),
        (&["create", "zone"], "zone: that name is the runtime's own"),
        (
            &["create", "x", "--cpus", "0"],
            "--cpus \"0\": a number from 1",
        ),
        (
            &["create", "x", "--memory", "lots"],
            "--memory = \"lots\": write a size",
        ),
        (
            &["create", "x", "--memory", "100000G"],
            "for the gw VM do not fit in this computer's",
        ),
        (
            &["create", "x", "--cpus", "100000"],
            "cpus = 100000: this computer has",
        ),
        (
            &["create", "x", "--memory", "2G"],
            "do not fit in the zone VM's 2 GiB",
        ),
    ] {
        let (code, out, err) = h.cli(args);
        assert_eq!((code, out.as_str()), (1, ""), "{args:?}: {err}");
        assert!(err.contains(said), "{args:?}: {err}");
    }
    for args in [
        &["create"][..],
        &["create", "a", "b"],
        &["create", "a", "--cpus"],
        &["ls", "x"],
    ] {
        assert_eq!(h.cli(args).0, 2, "{args:?}");
    }
    assert_eq!(h.names(), ["zone", "shop"]);
}

#[test]
fn destroy_takes_the_name_typed_and_the_disk_with_it() {
    let h = Home::new();
    h.ok(&["create", "shop"]);
    h.ok(&["create", "app"]);
    // its disk, as a first start would have made it
    let l: ZoneVms = serde_json::from_str(&h.ok(&["ls", "--json"])).unwrap();
    let disk = PathBuf::from(&l.vms.iter().find(|v| v.name == "shop").unwrap().disk);
    std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
    std::fs::write(&disk, b"disk").unwrap();
    assert!(h
        .ok(&["ls"])
        .lines()
        .any(|l| l.starts_with("shop ") && !l.contains("not made")));

    // no terminal here: nothing is asked and nothing goes
    let (code, _, err) = h.cli(&["destroy", "shop"]);
    assert_eq!(code, 1);
    assert!(err.contains("not a terminal, nothing deleted. To delete shop and its disk: sekimore-vm destroy shop --yes"), "{err}");
    assert!(disk.exists());

    assert_eq!(h.ok(&["destroy", "shop", "--yes"]), "destroyed shop\n");
    assert!(!disk.exists() && !disk.parent().unwrap().exists());
    assert_eq!(h.names(), ["zone", "app"]);

    for (args, said) in [
        (
            &["destroy", "shop", "--yes"][..],
            "sekimore-vm: destroy: shop: no zone VM of that name\n",
        ),
        (
            &["destroy", "zone", "--yes"],
            "zone is the default zone VM: this version does not delete it",
        ),
        (&["destroy", "Nope", "--yes"], "no zone VM of that name"),
        (&["destroy", "ショップ", "--yes"], "no zone VM of that name"),
        // refused before a name is typed for it
        (&["destroy", "zone"], "zone is the default zone VM"),
    ] {
        let (code, out, err) = h.cli(args);
        assert_eq!((code, out.as_str()), (1, ""), "{args:?}");
        assert!(err.contains(said), "{args:?}: {err}");
    }
    assert_eq!(h.cli(&["destroy"]).0, 2);
    assert_eq!(h.cli(&["destroy", "a", "b", "--yes"]).0, 2);
    // the last one: none but the default one again
    let d: Destroyed = serde_json::from_str(&h.ok(&["destroy", "app", "--yes", "--json"])).unwrap();
    assert_eq!(d.name, "app");
    assert_eq!(h.names(), ["zone"]);
}

#[test]
fn through_the_daemon_the_same_and_the_default_ones_state() {
    let h = Home::new();
    h.ok(&["create", "before"]);
    h.daemon(VmState::Running);
    let out = h.ok(&["ls"]);
    let t = table(&out);
    // the daemon's answer: it knows that the default one runs
    assert_eq!(&t[1][..2], ["zone", "running"], "{out}");
    assert_eq!(&t[2][..2], ["before", "stopped"], "{out}");
    assert_eq!(h.ok(&["create", "shop", "--cpus", "1"]), "created shop\n");
    let (code, _, err) = h.cli(&["create", "shop"]);
    assert_eq!(
        (code, err.as_str()),
        (1, "sekimore-vm: create: shop is there already\n")
    );
    let (code, _, err) = h.cli(&["create", "gw"]);
    assert_eq!(
        (code, err.as_str()),
        (
            1,
            "sekimore-vm: create: gw: that name is the runtime's own\n"
        )
    );
    assert_eq!(h.names(), ["zone", "before", "shop"]);
    assert_eq!(h.ok(&["destroy", "before", "--yes"]), "destroyed before\n");
    let (code, _, err) = h.cli(&["destroy", "before", "--yes"]);
    assert_eq!(
        (code, err.as_str()),
        (1, "sekimore-vm: destroy: before: no zone VM of that name\n")
    );
    let (code, _, err) = h.cli(&["destroy", "zone", "--yes"]);
    assert_eq!(code, 1);
    assert!(err.contains("default zone VM"), "{err}");
    assert_eq!(h.names(), ["zone", "shop"]);
}

#[test]
fn rename_keeps_the_disk_and_refuses_what_it_cannot_take() {
    let h = Home::new();
    h.ok(&["create", "shop", "--memory", "4G"]);
    h.ok(&["create", "app"]);
    let l: ZoneVms = serde_json::from_str(&h.ok(&["ls", "--json"])).unwrap();
    let disk = PathBuf::from(&l.vms.iter().find(|v| v.name == "shop").unwrap().disk);
    std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
    std::fs::write(&disk, b"disk").unwrap();

    assert_eq!(
        h.ok(&["rename", "shop", "store"]),
        "renamed shop to store\n"
    );
    assert_eq!(h.names(), ["zone", "app", "store"]);
    let l: ZoneVms = serde_json::from_str(&h.ok(&["ls", "--json"])).unwrap();
    let v = l.vms.iter().find(|v| v.name == "store").unwrap();
    // the same disk, its sizes with it
    assert_eq!(
        (PathBuf::from(&v.disk), v.disk_made, v.memory_mib),
        (disk.clone(), true, Some(4096))
    );
    assert_eq!(std::fs::read(&disk).unwrap(), b"disk");

    for (args, said) in [
        (
            &["rename", "store", "app"][..],
            "sekimore-vm: rename: app is there already: nothing changed\n",
        ),
        (&["rename", "store", "Bad_Name"], "a name is a-z 0-9 -"),
        (
            &["rename", "store", "zone"],
            "zone: that name is the runtime's own",
        ),
        (
            &["rename", "store", "gw"],
            "gw: that name is the runtime's own",
        ),
        (&["rename", "nope", "x"], "nope: no zone VM of that name"),
        (&["rename", "Nope", "x"], "no zone VM of that name"),
        (
            &["rename", "zone", "x"],
            "zone is the default zone VM: this version does not rename it",
        ),
    ] {
        let (code, out, err) = h.cli(args);
        assert_eq!((code, out.as_str()), (1, ""), "{args:?}");
        assert!(err.contains(said), "{args:?}: {err}");
    }
    for args in [
        &["rename"][..],
        &["rename", "a"],
        &["rename", "a", "b", "c"],
        &["rename", "-a", "b"],
    ] {
        assert_eq!(h.cli(args).0, 2, "{args:?}");
    }
    assert_eq!(h.names(), ["zone", "app", "store"]);

    // through the daemon the same
    h.daemon(VmState::Running);
    let v: ZoneVm = serde_json::from_str(&h.ok(&["rename", "store", "shop", "--json"])).unwrap();
    assert_eq!((v.name.as_str(), PathBuf::from(&v.disk)), ("shop", disk));
    let (code, _, err) = h.cli(&["rename", "shop", "app"]);
    assert_eq!(
        (code, err.as_str()),
        (
            1,
            "sekimore-vm: rename: app is there already: nothing changed\n"
        )
    );
    assert_eq!(h.names(), ["zone", "app", "shop"]);
}

#[test]
fn up_and_down_of_a_named_one_say_its_state() {
    let h = Home::new();
    h.ok(&["create", "shop"]);
    // no daemon: nothing runs, so it is stopped; an unknown name is said
    assert_eq!(h.ok(&["down", "shop"]), "shop stopped\n");
    let (code, _, err) = h.cli(&["down", "nope"]);
    assert_eq!(
        (code, err.as_str()),
        (1, "sekimore-vm: down: nope: no zone VM of that name\n")
    );
    h.daemon(VmState::Stopped);
    assert_eq!(h.ok(&["up", "shop"]), "shop running\n");
    let v: ZoneVm = serde_json::from_str(&h.ok(&["up", "shop", "--json"])).unwrap();
    assert_eq!((v.name.as_str(), v.state), ("shop", VmState::Running));
    assert_eq!(h.ok(&["down", "shop"]), "shop stopped\n");
    h.ok(&["create", "big"]);
    let (code, out, err) = h.cli(&["up", "big"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(
        err,
        "sekimore-vm: up: big needs 64 GiB of memory and 10 GiB is free: this computer has 32 GiB\n"
    );
    let (code, _, err) = h.cli(&["up", "nope"]);
    assert_eq!(
        (code, err.as_str()),
        (1, "sekimore-vm: up: nope: no zone VM of that name\n")
    );
    let (code, _, err) = h.cli(&["up", "Bad_Name"]);
    assert_eq!(code, 1);
    assert!(err.contains("no zone VM of that name"), "{err}");
    for args in [
        &["up", "a", "b"][..],
        &["down", "a", "-v"],
        &["up", "a", "--x"],
    ] {
        assert_eq!(h.cli(args).0, 2, "{args:?}");
    }
}

/// A daemon without the routes: what it said, and no guess at its age.
#[test]
fn a_daemon_without_the_routes_is_said_as_it_says_it() {
    let h = Home::new();
    std::fs::create_dir_all(h.paths.api_dir()).unwrap();
    let l = UnixListener::bind(h.paths.api_socket()).unwrap();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            let r = read_request(&mut c).unwrap();
            let b = format!(r#"{{"error":"no such path: {}"}}"#, r.path);
            let _ = write_response(&mut c, 404, b.as_bytes());
        }
    });
    for args in [
        &["ls"][..],
        &["create", "a"],
        &["rename", "a", "b"],
        &["destroy", "a", "--yes"],
    ] {
        let (code, _, err) = h.cli(args);
        assert_eq!(code, 1, "{args:?}");
        assert!(
            err.contains("no such path: /v1/vms") && !err.contains("older"),
            "{args:?}: {err}"
        );
    }
    assert!(!h.paths.home.join("state.sqlite3").exists());
}

/// CLIs at once, as several terminals and scripts: each its own zone VM and id, none lost.
#[test]
fn creates_from_several_clis_at_once() {
    let h = std::sync::Arc::new(Home::new());
    let runs: Vec<_> = (0..6)
        .map(|i| {
            let h = h.clone();
            std::thread::spawn(move || h.cli(&["create", &format!("vm{i}"), "--json"]))
        })
        .collect();
    let mut disks = std::collections::HashSet::new();
    for r in runs {
        let (code, out, err) = r.join().unwrap();
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        let v: ZoneVm = serde_json::from_str(&out).unwrap();
        disks.insert(v.disk);
    }
    assert_eq!(disks.len(), 6);
    assert_eq!(h.names().len(), 7);
}

/// What the zone VM's disk has is read only from a record that says what was asked: one without
/// is nothing recorded, so a number for a part is refused until `up` has asked the VM.
#[test]
fn a_record_of_the_disk_without_what_was_asked_is_not_read() {
    use serde_json::json;
    let h = Home::new();
    let disk = h.paths.disk("zone");
    std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
    std::fs::File::create(&disk)
        .unwrap()
        .set_len(160 << 30)
        .unwrap();
    let part = |mib: u64| json!({"memory_mib": 1024, "cpus": 1, "processes": 100, "disk_mib": mib});
    let mut record = json!({
        "memory_mib": 4096, "cpus": 2, "disk_mib": 160 << 10, "work_mib": 100 << 10,
        "sandbox": part(12 << 10), "trusted": part(4 << 10),
    });
    let sizes = disk.with_file_name("sizes.json");
    std::fs::write(&sizes, record.to_string()).unwrap();
    h.ok(&["config", "vm.sandbox.disk", "60G"]);
    let refused = "the next up will refuse the settings: vm.sandbox.disk: nothing is recorded";
    let out = h.ok(&["status"]);
    assert!(out.contains(refused), "{out}");
    record["asked"] =
        json!({"disk": 160 << 10, "work": 100 << 10, "sandbox": 12 << 10, "trusted": 4 << 10});
    std::fs::write(&sizes, record.to_string()).unwrap();
    let out = h.ok(&["status"]);
    assert!(!out.contains("next up will refuse"), "{out}");
}
