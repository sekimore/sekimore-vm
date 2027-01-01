//! `suspend`, `up` and `status` of a zone VM whose state is saved, as a person sees them: the real
//! CLI without a daemon (the state on the disk is all there is after the host restarted) and
//! against a stand-in for the daemon's routes. The daemon's own part is in the service's tests.
#![cfg(target_os = "linux")]

use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use sekimore_vm_api::{Resumed, Status, Up, VmState, VmStatus, Wait, ZoneFiles};
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::handlers::route;
use sekimore_vm_service::http::{read_request, write_response};
use sekimore_vm_service::runtime::{Api, ApiError};
use sekimore_vm_service::saves;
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

    /// A state saved at `at`, as `suspend` leaves it.
    fn saved(&self, at: u64) {
        std::fs::create_dir_all(self.paths.disks.join("zone")).unwrap();
        std::fs::write(self.paths.disk("zone"), b"disk").unwrap();
        let w = saves::prepare(&self.paths, "zone").unwrap();
        std::fs::write(&w, vec![0u8; 3 << 20]).unwrap();
        let b = saves::binding(&self.paths, "zone", "ab", 2048, 2).unwrap();
        saves::keep(&self.paths, "zone", at, &b).unwrap();
    }

    fn daemon(&self, api: Stand) {
        std::fs::create_dir_all(self.paths.api_dir()).unwrap();
        let l = UnixListener::bind(self.paths.api_socket()).unwrap();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                // `up` looks whether a daemon runs by connecting alone
                let Ok(r) = read_request(&mut c) else {
                    continue;
                };
                api.calls.lock().unwrap().push(format!(
                    "{} {} {}",
                    r.method,
                    r.path,
                    String::from_utf8_lossy(&r.body)
                ));
                let (code, b) = route(&api, &r.method, &r.path, &r.body);
                let _ = write_response(&mut c, code, &b);
            }
        });
    }
}

fn zone(st: &Status) -> &VmStatus {
    st.vms.iter().find(|v| v.name == "zone").unwrap()
}

fn vm(name: &str, state: VmState) -> VmStatus {
    VmStatus {
        name: name.into(),
        state,
        pid: None,
        ctl: state == VmState::Running,
        boot: None,
        kernel: None,
        newer_kernel: None,
        kernel_checked: None,
        error: None,
        disk: String::new(),
        console: String::new(),
        saved: None,
        resumed: None,
    }
}

fn status(gw: VmState, mut z: VmStatus) -> Status {
    z.name = "zone".into();
    Status {
        daemon: None,
        vms: vec![vm("gw", gw), z],
        wires: vec![],
        folders: vec![],
        sizes: None,
        notes: vec![],
        not_ready: vec![],
    }
}

/// The daemon's routes: `up` answers with `resumed` for the zone VM.
#[derive(Clone)]
struct Stand {
    calls: Arc<Mutex<Vec<String>>>,
    resumed: Option<Resumed>,
}

impl Stand {
    fn new(resumed: Option<Resumed>) -> Stand {
        Stand {
            calls: Arc::default(),
            resumed,
        }
    }
    fn running(&self) -> Status {
        let mut z = vm("zone", VmState::Running);
        z.resumed = self.resumed.clone();
        status(VmState::Running, z)
    }
}

impl Api for Stand {
    fn status(&self) -> Status {
        self.running()
    }
    fn up(&self) -> Result<Status, ApiError> {
        Ok(self.running())
    }
    fn up_with(&self, _: Up) -> Result<Status, ApiError> {
        Ok(self.running())
    }
    /// As the daemon's: what up did with the saved state is in up's answer only.
    fn ready(&self, _: Wait) -> Status {
        let mut st = self.running();
        st.vms[1].resumed = None;
        st
    }
    fn down(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn bundles(&self, _: &sekimore_vm_api::Bundles) -> Result<Vec<ZoneFiles>, ApiError> {
        Ok(vec![])
    }
    fn suspend(&self, vm: &str) -> Result<Status, ApiError> {
        if vm == "gw" {
            return Err(ApiError::Bad("the gw VM is never saved".into()));
        }
        let mut z = self::vm("zone", VmState::Suspended);
        z.saved = Some(sekimore_vm_api::Saved {
            at: 1_798_740_120,
            bytes: 800 << 20,
        });
        Ok(status(VmState::Stopped, z))
    }
}

#[test]
fn without_a_daemon_a_saved_state_shows_as_suspended() {
    let h = Home::new();
    let (code, out, err) = h.cli(&["status"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("zone  stopped"), "{out}");
    // nothing runs: nothing to suspend, and nothing is made
    let (code, _, err) = h.cli(&["suspend"]);
    assert_eq!(code, 1);
    assert_eq!(
        err,
        "sekimore-vm: suspend: nothing runs: there is nothing to suspend\n"
    );
    assert!(!h.paths.home.join("state.sqlite3").exists());

    // after the host restarted: the state on the disk
    h.saved(1_798_740_120);
    let (code, out, err) = h.cli(&["status"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("\nzone  suspended  saved 2026-12-31 18:02 UTC, 3 MiB  "),
        "{out}"
    );
    let (_, out, _) = h.cli(&["status", "--json"]);
    let st: Status = serde_json::from_str(&out).unwrap();
    assert_eq!(zone(&st).state, VmState::Suspended);
    assert_eq!(zone(&st).saved.as_ref().unwrap().at, 1_798_740_120);
    assert_eq!(st.vms[0].state, VmState::Stopped);
    // suspended already: said so, not an error
    let (code, out, _) = h.cli(&["suspend"]);
    assert_eq!(code, 0);
    assert!(out.contains("zone  suspended"), "{out}");
    // a hand removed the file: not suspended any more
    std::fs::remove_file(saves::file(&h.paths, "zone")).unwrap();
    let (_, out, _) = h.cli(&["status"]);
    assert!(out.contains("zone  stopped"), "{out}");
}

#[test]
fn suspend_asks_the_daemon_for_the_zone_and_says_what_it_answers() {
    let h = Home::new();
    let api = Stand::new(None);
    let calls = api.calls.clone();
    h.daemon(api);
    let (code, out, err) = h.cli(&["suspend"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("zone  suspended  saved 2026-12-31 18:02 UTC, 800 MiB"),
        "{out}"
    );
    assert!(out.contains("gw    stopped"), "{out}");
    let (code, out, _) = h.cli(&["suspend", "zone", "--json"]);
    assert_eq!(code, 0);
    let st: Status = serde_json::from_str(&out).unwrap();
    assert_eq!(zone(&st).state, VmState::Suspended);
    let (code, _, err) = h.cli(&["suspend", "gw"]);
    assert_eq!(code, 1);
    assert_eq!(err, "sekimore-vm: suspend: the gw VM is never saved\n");
    assert_eq!(
        *calls.lock().unwrap(),
        [
            "POST /v1/vms/zone/suspend ",
            "POST /v1/vms/zone/suspend ",
            "POST /v1/vms/gw/suspend "
        ]
    );
    // not an option of suspend, nor --fresh
    for bad in [
        &["suspend", "--fresh"][..],
        &["suspend", "zone", "extra"],
        &["down", "--fresh"],
    ] {
        let (code, _, err) = h.cli(bad);
        assert_eq!(code, 2, "{bad:?}");
        assert!(err.starts_with("usage:"), "{err}");
    }
}

fn resumed(restored: bool, why: Option<&str>) -> Option<Resumed> {
    Some(Resumed {
        saved_at: 1_798_740_120,
        restored,
        why: why.map(String::from),
    })
}

#[test]
fn up_says_whether_the_zone_was_restored_and_fails_when_its_state_was_not_used() {
    // restored
    let h = Home::new();
    let api = Stand::new(resumed(true, None));
    let calls = api.calls.clone();
    h.daemon(api);
    let (code, out, err) = h.cli(&["up"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("resumed (saved 2026-12-31 18:02 UTC)"),
        "{out}"
    );
    // the options always, with --fresh or without
    let (code, _, err) = h.cli(&["up", "--fresh"]);
    assert_eq!(code, 0, "{err}");
    let ups: Vec<String> = calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.starts_with("POST /v1/up "))
        .cloned()
        .collect();
    assert_eq!(
        ups,
        [
            r#"POST /v1/up {"fresh":false}"#,
            r#"POST /v1/up {"fresh":true}"#
        ]
    );

    // not used: the zone VM runs, booted from its disk, and up says what was lost
    let h = Home::new();
    h.daemon(Stand::new(resumed(
        false,
        Some("its disk changed since the save"),
    )));
    let (code, out, err) = h.cli(&["up"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("zone  running"), "{out}");
    assert_eq!(
        without_trusted(&err),
        "sekimore-vm: up: the saved state of the zone VM was not used (its disk changed since the save): it booted from its disk; what was in its memory is lost, its files are kept\n"
    );

    // discarded because the person asked: no error
    let h = Home::new();
    h.daemon(Stand::new(resumed(false, None)));
    let (code, out, err) = h.cli(&["up", "--fresh"]);
    assert_eq!((code, without_trusted(&err).as_str()), (0, ""), "{out}");
    assert!(out.contains("its saved state discarded"), "{out}");
}

/// What `up` said, without the line about trusted: this stand-in daemon has no zone VM to ask
/// (approve.rs tests that part).
fn without_trusted(err: &str) -> String {
    err.lines()
        .filter(|l| !l.starts_with("sekimore-vm: up: trusted is not started"))
        .map(|l| format!("{l}\n"))
        .collect()
}
