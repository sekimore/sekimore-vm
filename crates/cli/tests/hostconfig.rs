//! The host config as a person sees it: `sekimore-vm config` of the real CLI, the settings file of
//! before moved in, and the daemon's route.
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::Command;

use sekimore_vm_api::{ConfigChange, HostConfig, SetConfig, Status};
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::handlers::route;
use sekimore_vm_service::hostconfig::{self, ConfigError};
use sekimore_vm_service::runtime::{Api, ApiError};
use sekimore_vm_sync::testdir::TestDir;
use serde_json::{json, Value};

struct Home {
    d: TestDir,
}

impl Home {
    fn new() -> Home {
        let d = TestDir::new();
        std::fs::create_dir_all(d.join("u")).unwrap();
        Home { d }
    }

    fn env(&self) -> [(&'static str, PathBuf); 3] {
        [
            ("HOME", self.d.join("u")),
            ("SEKIMORE_VM_HOME", self.d.join("u/state")),
            ("SEKIMORE_VM_CONFIG", self.old()),
        ]
    }

    fn paths(&self) -> Paths {
        let env = self.env();
        Paths::from_lookup(|k| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())).unwrap()
    }

    /// The settings file of before.
    fn old(&self) -> PathBuf {
        self.d.join("config.toml")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"));
        c.args(args)
            .envs(self.env())
            .env_remove("XDG_CONFIG_HOME")
            .current_dir(self.d.join("u"));
        c
    }

    /// Exit code, stdout, stderr.
    fn cli(&self, args: &[&str]) -> (i32, String, String) {
        let o = self.command(args).output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (o.status.code().unwrap(), text(o.stdout), text(o.stderr))
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.cli(args);
        assert_eq!((code, err.as_str()), (0, ""), "{args:?}: {out}");
        out
    }

    /// Refused: the exit code is 1, nothing on stdout; stderr.
    #[track_caller]
    fn refused(&self, args: &[&str]) -> String {
        let (code, out, err) = self.cli(args);
        assert_eq!((code, out.as_str()), (1, ""), "{args:?}: {err}");
        err
    }

    fn list(&self) -> HostConfig {
        serde_json::from_str(&self.ok(&["config", "--list", "--json"])).unwrap()
    }

    /// The keys that are set, with their values.
    fn set(&self) -> Vec<(String, Value)> {
        let l = self.list().keys.into_iter();
        l.filter_map(|k| Some((k.key, k.value?))).collect()
    }

    /// The log: (change, key).
    fn log(&self) -> Vec<(String, String)> {
        let v: Value = serde_json::from_str(&self.ok(&["config", "--log", "--json"])).unwrap();
        let l = v.as_array().unwrap().iter();
        l.map(|c| {
            (
                c["change"].as_str().unwrap().into(),
                c["key"].as_str().unwrap().into(),
            )
        })
        .collect()
    }
}

fn pairs(v: &[(&str, Value)]) -> Vec<(String, Value)> {
    v.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

#[test]
fn a_key_is_set_read_listed_and_unset() {
    let h = Home::new();
    let (code, _, err) = h.cli(&["config", "vm.memory"]);
    assert_eq!(
        (code, err.as_str()),
        (1, "sekimore-vm: config: vm.memory: not set\n")
    );
    assert_eq!(h.ok(&["config", "vm.memory", "8G"]), "");
    assert_eq!(h.ok(&["config", "vm.memory"]), "8G\n");
    assert_eq!(h.ok(&["config", "vm.cpus", "4"]), "");
    h.ok(&[
        "config",
        "ceiling.deny_domains",
        "[\"gist.example\", 'paste.example']",
    ]);
    h.ok(&["config", "ceiling.deny_private", "true"]);
    h.ok(&["config", "forges.\"ghes.example\".scopes", "[\"repo\"]"]);
    assert_eq!(
        h.ok(&["config", "forges.\"ghes.example\".scopes"]),
        "[\"repo\"]\n"
    );
    assert_eq!(
        h.set(),
        pairs(&[
            (
                "ceiling.deny_domains",
                json!(["gist.example", "paste.example"])
            ),
            ("ceiling.deny_private", json!(true)),
            ("forges.\"ghes.example\".scopes", json!(["repo"])),
            ("vm.cpus", json!(4)),
            ("vm.memory", json!("8G")),
        ])
    );

    // what is not set is listed with its default, a key with a name in it with a placeholder
    let text = h.ok(&["config", "--list"]);
    let line = |k: &str| {
        text.lines()
            .find(|l| l.split_whitespace().next() == Some(k))
            .map(|l| l.split_whitespace().skip(1).collect::<Vec<_>>().join(" "))
    };
    assert_eq!(line("vm.memory").as_deref(), Some("8G"));
    assert_eq!(line("vm.disk").as_deref(), Some("(by this computer)"));
    assert_eq!(
        line("projects.<project>.trusted.add").as_deref(),
        Some("([])")
    );
    assert_eq!(
        line("ceiling.deny_domains").as_deref(),
        Some("[\"gist.example\", \"paste.example\"]")
    );
    let l = h.list();
    let memory = l.keys.iter().find(|k| k.key == "vm.memory").unwrap();
    assert_eq!(
        (memory.kind.as_str(), memory.changed.is_some()),
        ("size", true)
    );

    assert_eq!(h.ok(&["config", "vm.memory", "--unset"]), "");
    assert_eq!(
        h.refused(&["config", "vm.memory"]),
        "sekimore-vm: config: vm.memory: not set\n"
    );
    // the same value again, and an unset of what is not set: no change, no line
    h.ok(&["config", "vm.cpus", "4"]);
    h.ok(&["config", "vm.memory", "--unset"]);
    let log = h.log();
    assert_eq!(
        log.iter()
            .map(|(c, k)| format!("{c} {k}"))
            .collect::<Vec<_>>(),
        [
            "set vm.memory",
            "set vm.cpus",
            "set ceiling.deny_domains",
            "set ceiling.deny_private",
            "set forges.\"ghes.example\".scopes",
            "unset vm.memory",
        ]
    );
    let text = h.ok(&["config", "--log"]);
    assert!(
        text.lines()
            .all(|l| l.starts_with("20") && l.contains("Z  ")),
        "{text}"
    );
}

#[test]
fn a_wrong_value_or_key_is_refused_and_nothing_changes() {
    let h = Home::new();
    h.ok(&["config", "vm.cpus", "2"]);
    for (args, said) in [
        (
            &["config", "vm.cpus", "four"][..],
            "vm.cpus: a whole number from 1",
        ),
        (
            &["config", "vm.cpus", "0"],
            "vm.cpus: a whole number from 1",
        ),
        (&["config", "vm.memory", "lots"], "vm.memory"),
        (
            &["config", "ceiling.deny_private", "yes"],
            "ceiling.deny_private: true or false",
        ),
        (
            &["config", "ceiling.deny_domains", "gist.example"],
            "ceiling.deny_domains: a list such as",
        ),
        (
            &["config", "vm.memry", "8G"],
            "vm.memry: no such key; sekimore-vm config --list shows them",
        ),
        (&["config", "vm.memry"], "vm.memry: no such key"),
        (&["config", "vm.memry", "--unset"], "vm.memry: no such key"),
        (
            &["config", "projects.Shop.trusted.add", "[]"],
            "<project> \"Shop\" cannot be one",
        ),
        (
            &["config", "forges.ghes.example.scopes", "[]"],
            "forges.ghes.example.scopes: no such key",
        ),
        // checked with the others: a CA only for a proxy at https://
        (&["config", "proxy.ca", "/ca.pem"], "proxy.ca: "),
        (
            &["config", "git_signing.key", "SHA256:x"],
            "git_signing.key: ",
        ),
        (
            &[
                "config",
                "proxy.url",
                "http://me:hunter2@proxy.example:8080",
            ],
            "proxy.url: ",
        ),
    ] {
        let err = h.refused(args);
        assert!(
            err.starts_with("sekimore-vm: config: ") && err.contains(said),
            "{args:?}: {err}"
        );
        assert!(!err.contains("hunter2"), "{err}");
    }
    h.ok(&["config", "proxy.url", "http://proxy.example:8080"]);
    let err = h.refused(&["config", "proxy.ca", "/ca.pem"]);
    assert_eq!(
        err,
        "sekimore-vm: config: proxy.ca: only for a proxy at https://\n"
    );
    assert_eq!(
        h.set(),
        pairs(&[
            ("proxy.url", json!("http://proxy.example:8080")),
            ("vm.cpus", json!(2))
        ])
    );
    assert_eq!(h.log().len(), 2);
}

#[test]
fn the_settings_file_of_before_is_moved_in_once() {
    let h = Home::new();
    let text = "# mine\n[vm]\nmemory = \"8G\"\ncpus = 4\n\n[ceiling]\ndeny_domains = [\"gist.example\"]\n\n[projects.shop]\ntrusted.add = [\"a.example\", { host = \"db.example\", range = \"10.20.0.0/16\", ports = [5432] }]\n\n[projects.shop.folders.work]\nhost = \"~/shop\"\noptions.exclude = [\"logs\"]\n\n[forges.\"ghes.example\"]\noauth_client_id = \"id-1\"\n";
    std::fs::write(h.old(), text).unwrap();
    let want = pairs(&[
        ("ceiling.deny_domains", json!(["gist.example"])),
        ("forges.\"ghes.example\".oauth_client_id", json!("id-1")),
        ("projects.shop.folders.work.host", json!("~/shop")),
        (
            "projects.shop.folders.work.options.exclude",
            json!(["logs"]),
        ),
        (
            "projects.shop.trusted.add",
            json!(["a.example", {"host": "db.example", "range": "10.20.0.0/16", "ports": [5432]}]),
        ),
        ("vm.cpus", json!(4)),
        ("vm.memory", json!("8G")),
    ]);
    assert_eq!(h.set(), want);
    assert!(!h.old().exists());
    let moved = hostconfig::migrated(&h.old());
    assert_eq!(std::fs::read_to_string(&moved).unwrap(), text);
    assert!(h.log().iter().all(|(c, _)| c == "migrate"));
    assert_eq!(h.log().len(), want.len());

    // another file beside the one it became: neither is taken, and both are named
    std::fs::write(h.old(), "[vm]\ncpus = 2\n").unwrap();
    let err = h.refused(&["config", "vm.memory"]);
    assert!(
        err.contains("config.toml is there, and ") && err.contains("config.toml.migrated too"),
        "{err}"
    );
    assert!(err.contains("Take ") && err.contains("away"), "{err}");
    // the very file, not renamed yet (a move cut off after its commit): the rename is finished
    std::fs::copy(&moved, h.old()).unwrap();
    std::fs::remove_file(&moved).unwrap();
    assert_eq!(h.set(), want);
    assert!(!h.old().exists() && moved.exists());
    assert_eq!(h.log().len(), want.len());
    // another one, while keys are set: refused too
    std::fs::remove_file(&moved).unwrap();
    std::fs::write(h.old(), "[vm]\ncpus = 2\n").unwrap();
    let err = h.refused(&["up"]);
    assert!(
        err.contains("config.toml is there, and keys are set already"),
        "{err}"
    );
    std::fs::remove_file(h.old()).unwrap();
    assert_eq!(h.set(), want);
}

/// Commands at once, each the first after an upgrade: the file is moved in once, and none fails.
#[test]
fn the_file_is_moved_in_once_by_commands_at_once() {
    let h = Home::new();
    std::fs::write(h.old(), "[vm]\ncpus = 4\n").unwrap();
    let children: Vec<_> = (0..8)
        .map(|_| {
            h.command(&["config", "vm.cpus"])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for c in children {
        let o = c.wait_with_output().unwrap();
        assert!(o.status.success());
        assert_eq!(String::from_utf8(o.stdout).unwrap(), "4\n");
    }
    assert!(!h.old().exists() && hostconfig::migrated(&h.old()).exists());
    assert_eq!(h.log(), [("migrate".to_owned(), "vm.cpus".to_owned())]);
}

/// A home of its own (SEKIMORE_VM_HOME, as a test or a second runtime has) leaves the person's own
/// settings file alone, and says how to load it; the default home takes it.
#[test]
fn another_home_does_not_take_the_persons_own_file() {
    let h = Home::new();
    let own = h.d.join("u/.config/sekimore-vm/config.toml");
    std::fs::create_dir_all(own.parent().unwrap()).unwrap();
    let text = "[ceiling]\ndeny_domains = [\"gist.example\"]\n";
    std::fs::write(&own, text).unwrap();
    let run = |home: bool, args: &[&str]| {
        let mut c = h.command(args);
        c.env_remove("SEKIMORE_VM_CONFIG")
            .env_remove("XDG_STATE_HOME");
        if !home {
            c.env_remove("SEKIMORE_VM_HOME");
        }
        let o = c.output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (o.status.code().unwrap(), text(o.stdout), text(o.stderr))
    };
    let (code, out, err) = run(true, &["config", "vm.cpus", "2"]);
    assert_eq!(code, 0, "{out}{err}");
    let note = format!(
        "{} is not taken into this home (SEKIMORE_VM_HOME): sekimore-vm config --import {} loads it",
        own.display(),
        own.display()
    );
    assert!(err.contains(&note), "{err}");
    let (_, out, _) = run(true, &["config", "ceiling.deny_domains"]);
    assert_eq!(out, "");
    let (code, out, _) = run(true, &["status"]);
    assert_eq!(code, 0);
    assert!(out.contains(&note), "{out}");
    // up refuses before it starts any VM, with a key set or not: the ceiling would be gone
    for unset in [false, true] {
        if unset {
            run(true, &["config", "vm.cpus", "--unset"]);
        }
        let (code, out, err) = run(true, &["up"]);
        assert_eq!((code, out.as_str()), (1, ""), "{err}");
        assert_eq!(err, format!("sekimore-vm: up: {note}\n"));
    }
    // once loaded with `config --import`, the file is no longer named
    assert_eq!(
        run(true, &["config", "--import", own.to_str().unwrap()]).0,
        0
    );
    let (_, out, _) = run(true, &["status"]);
    assert!(!out.contains(&note), "{out}");
    assert_eq!(
        run(true, &["config", "ceiling.deny_domains"]).1,
        "[\"gist.example\"]\n"
    );
    // a changed file is named again
    std::fs::write(&own, "[ceiling]\ndeny_domains = []\n").unwrap();
    let (code, _, err) = run(true, &["up"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains(&note), "{err}");
    std::fs::write(&own, text).unwrap();
    assert!(!h.d.join("u/state/log/daemon.log").exists());
    assert_eq!(std::fs::read_to_string(&own).unwrap(), text);
    assert!(!hostconfig::migrated(&own).exists());

    // the default home is the one it belongs to
    let (code, out, err) = run(false, &["config", "ceiling.deny_domains"]);
    assert_eq!((code, out.as_str()), (0, "[\"gist.example\"]\n"), "{err}");
    assert!(!own.exists() && hostconfig::migrated(&own).exists());
    assert!(h
        .d
        .join("u/.local/state/sekimore-vm/state.sqlite3")
        .exists());
}

/// A folder to sync that the zones must not have is refused when its key is set, by any key and by
/// the daemon's route, not only by the folder's shortcut.
#[test]
fn a_folder_the_zones_must_not_have_is_refused_by_any_key() {
    let h = Home::new();
    let u = h.d.join("u");
    std::fs::create_dir_all(u.join("state")).unwrap();
    std::fs::create_dir_all(u.join("shop")).unwrap();
    std::os::unix::fs::symlink(&u, h.d.join("link")).unwrap();
    let key = "projects.shop.folders.work.host";
    for (f, why) in [
        (
            u.join("state"),
            "it is or contains the folder of sekimore-vm",
        ),
        (u.clone(), "it is or contains your home folder"),
        (h.d.join("link"), "it is or contains your home folder"),
        (u.join(".ssh"), "is not synced"),
    ] {
        let f = f.to_str().unwrap();
        let err = h.refused(&["config", key, f]);
        assert!(
            err.contains(&format!("{key}: {f} is not synced")) && err.contains(why),
            "{f}: {err}"
        );
    }
    let d = Daemon(h.paths());
    let (code, b) = route(
        &d,
        "POST",
        "/v1/config",
        json!({"key": key, "value": u.to_str().unwrap()})
            .to_string()
            .as_bytes(),
    );
    assert_eq!(code, 400);
    assert!(String::from_utf8_lossy(&b).contains("your home folder"));
    assert!(h.set().is_empty());
    h.ok(&["config", key, u.join("shop").to_str().unwrap()]);
    // another key of the same folder checks it again; an unrelated key does not
    h.ok(&["config", "vm.cpus", "2"]);
}

#[test]
fn a_proxy_user_without_its_url_says_what_to_set_first() {
    let h = Home::new();
    let err = h.refused(&["config", "proxy.user", "gateway"]);
    assert!(
        err.contains("proxy.user: it goes with a proxy.url, which is not set: set that first (sekimore-vm config proxy.url "),
        "{err}"
    );
    h.ok(&["config", "proxy.url", "http://proxy.example:8080"]);
    h.ok(&["config", "proxy.user", "gateway"]);
}

#[test]
fn a_settings_file_with_a_wrong_line_moves_nothing() {
    let h = Home::new();
    for (text, said) in [
        (
            "[vm]\nmemory = \"8G\"\n\n[ceiling]\ndeny = [\"a\"]\n",
            "line 5: ceiling.deny: no such key",
        ),
        (
            "[vm]\nmemory = \"8G\"\ncpus = \"4\"\n",
            "line 3: vm.cpus: a whole number from 1",
        ),
        ("[vm]\nmemory = \"8G\"\n[vm\n", "line 3: "),
        (
            "[proxy]\nurl = \"http://p.example:8080\"\nca = \"/ca.pem\"\n",
            "line 3: only for a proxy at https://",
        ),
        (
            "[projects.Shop]\ntrusted.add = []\n",
            "line 2: projects.Shop.trusted.add: <project> \"Shop\"",
        ),
    ] {
        std::fs::write(h.old(), text).unwrap();
        for args in [
            &["config", "--list"][..],
            &["config", "vm.memory", "4G"],
            &["up"],
        ] {
            let err = h.refused(args);
            assert!(
                err.contains(&format!("config.toml: {said}")),
                "{text}\n{args:?}: {err}"
            );
            assert!(err.contains("nothing was moved in"), "{err}");
        }
        let out = h.ok(&["status"]);
        assert!(
            out.contains("note  the next up will refuse the settings: "),
            "{out}"
        );
        assert_eq!(std::fs::read_to_string(h.old()).unwrap(), text);
    }
    std::fs::remove_file(h.old()).unwrap();
    assert_eq!(h.set(), []);
    assert_eq!(h.log(), []);
}

#[test]
fn a_file_is_imported_in_place_of_all_keys() {
    let h = Home::new();
    h.ok(&["config", "vm.cpus", "2"]);
    let f = h.d.join("small.toml");
    std::fs::write(&f, "[vm]\nmemory = \"6G\"\n").unwrap();
    assert_eq!(h.ok(&["config", "--import", f.to_str().unwrap()]), "");
    assert_eq!(h.set(), pairs(&[("vm.memory", json!("6G"))]));
    assert_eq!(
        h.log()[1..],
        [
            ("unset".into(), "vm.cpus".into()),
            ("import".into(), "vm.memory".into())
        ]
    );
    std::fs::write(&f, "[vm]\nmemory = \"6G\"\ndisk = 7\n").unwrap();
    let err = h.refused(&["config", "--import", f.to_str().unwrap()]);
    assert!(err.contains("small.toml: line 3: vm.disk: a size"), "{err}");
    std::fs::write(&f, "").unwrap();
    h.ok(&["config", "--import", f.to_str().unwrap()]);
    assert_eq!(h.set(), []);
    // a settings file of before may be loaded so, and taken away after
    std::fs::write(h.old(), "[vm]\ncpus = 3\n").unwrap();
    h.ok(&["config", "--import", h.old().to_str().unwrap()]);
    assert!(h
        .refused(&["config", "vm.cpus"])
        .contains("keys are set already"));
    std::fs::remove_file(h.old()).unwrap();
    assert_eq!(h.ok(&["config", "vm.cpus"]), "3\n");
}

#[test]
fn writers_at_once_lose_nothing() {
    let h = Home::new();
    let children: Vec<_> = (0..8)
        .map(|i| {
            h.command(&[
                "config",
                &format!("forges.\"h{i}.example\".scopes"),
                "[\"repo\"]",
            ])
            .spawn()
            .unwrap()
        })
        .collect();
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    assert_eq!(h.set().len(), 8);
    assert_eq!(h.log().len(), 8);
}

/// The daemon's route, as a GUI would use it.
struct Daemon(Paths);

impl Api for Daemon {
    fn status(&self) -> Status {
        unimplemented!()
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
    fn host_config(&self) -> Result<HostConfig, ConfigError> {
        hostconfig::list(&self.0)
    }
    fn set_config(&self, c: &SetConfig) -> Result<ConfigChange, ConfigError> {
        match &c.value {
            Some(v) => hostconfig::set(&self.0, &c.key, v.clone()),
            None => hostconfig::unset(&self.0, &c.key),
        }
    }
}

#[test]
fn the_route_sets_what_the_cli_reads() {
    let h = Home::new();
    let d = Daemon(h.paths());
    let post = |b: Value| route(&d, "POST", "/v1/config", b.to_string().as_bytes());
    let (code, b) = post(json!({"key": "vm.cpus", "value": 3}));
    assert_eq!(code, 200);
    let c: ConfigChange = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        c,
        ConfigChange {
            key: "vm.cpus".into(),
            changed: true
        }
    );
    assert_eq!(h.ok(&["config", "vm.cpus"]), "3\n");
    for bad in [
        json!({"key": "vm.cpus", "value": "3"}),
        json!({"key": "vm.cpu", "value": 3}),
    ] {
        let (code, b) = post(bad);
        assert_eq!(code, 400, "{}", String::from_utf8_lossy(&b));
    }
    let (code, _) = post(json!({"key": "vm.cpus"}));
    assert_eq!(code, 200);
    let (code, b) = route(&d, "GET", "/v1/config", b"");
    assert_eq!(code, 200);
    let l: HostConfig = serde_json::from_slice(&b).unwrap();
    assert!(l.keys.iter().all(|k| k.value.is_none()));
    assert_eq!(route(&d, "DELETE", "/v1/config", b"").0, 405);
}
