//! What a person sees and what the gateway gets: `approve`, `status` and `up` of the real binary
//! against a stand-in for the daemon. Its answers have the shape of sekimore-gw's (seen from
//! 0.5.0-dev at the pinned commit); what it says about a file is given by the test.
#![cfg(unix)]

use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use sekimore_vm_service::http::{read_request, write_response};
use serde_json::{json, Value};

/// The gateway in the gw VM: it forgets its tenants when it starts.
struct World {
    managed: Option<Value>,
    tenants: Vec<Value>,
    check: Value,
    turn: u32,
    /// Every rules request that was put in force.
    applied: Vec<Value>,
}

impl World {
    fn gateway(&mut self, c: &Value) -> (u16, Value) {
        let path: Vec<&str> = c["path"].as_str().unwrap().split('/').skip(2).collect();
        let body = &c["body"];
        self.turn += 1;
        let token = format!("token-{}", self.turn);
        match (c["method"].as_str().unwrap(), path.as_slice()) {
            ("GET", ["version"]) => (200, json!({"approval_schema": {"min": 1, "max": 1}})),
            ("GET", ["status"]) => (
                200,
                json!({"mode": if self.managed.is_some() { "managed" } else { "standalone" },
                       "approval_keys": self.managed}),
            ),
            ("GET", ["tenants"]) => (200, json!({"tenants": self.tenants, "leftovers": []})),
            ("POST", ["requests:check"]) => (200, self.check.clone()),
            ("PUT", ["tenants", t]) => {
                self.tenants.retain(|r| r["name"] != *t);
                let row = json!({"name": t, "state": "up", "instance": format!("i-{t}"), "token": token,
                    "applied": null, "allow_domains": 0, "allow_tcp": 0});
                self.tenants.push(row.clone());
                (201, row)
            }
            ("PUT", ["tenants", t, "rules"]) => {
                let row = self.tenants.iter_mut().find(|r| r["name"] == *t).unwrap();
                assert_eq!(body["token"], row["token"]);
                row["applied"] = json!({"project": body["project"], "trusted": body["trusted"],
                    "approval_id": body["approval_id"], "key": self.managed.as_ref().unwrap()[0]});
                row["allow_domains"] = 1.into();
                self.applied.push(body.clone());
                (200, json!({"name": t, "token": token}))
            }
            ("POST", ["tenants", t, "stop"]) => {
                let row = self.tenants.iter_mut().find(|r| r["name"] == *t).unwrap();
                assert_eq!(body["instance"], row["instance"]);
                row["state"] = "stopped".into();
                row["applied"] = Value::Null;
                row["allow_domains"] = 0.into();
                (200, row.clone())
            }
            _ => (404, json!({"error": "not found"})),
        }
    }

    fn daemon(&mut self, path: &str, body: &[u8]) -> Value {
        let vm = |n: &str| json!({"name": n, "state": "running", "ctl": true, "disk": "d", "console": "c"});
        match path {
            "/v1/status" | "/v1/up" => json!({"vms": [vm("gw"), vm("zone")], "wires": []}),
            "/v1/vms/gw/gateway" => {
                let (code, body) = self.gateway(&serde_json::from_slice(body).unwrap());
                json!({"code": code, "body": body})
            }
            "/v1/vms/gw/gateway/keys" => {
                let k: Value = serde_json::from_slice(body).unwrap();
                self.managed = Some(k["keys"].clone());
                self.tenants.clear();
                json!({})
            }
            p => panic!("{p}"),
        }
    }
}

struct Host {
    dir: PathBuf,
    world: Arc<Mutex<World>>,
}

const CONFIG: &str =
    "name: shop\nallow_domains:\n  - pypi.org\ntrusted:\n  add: [deploy.example]\n";

impl Host {
    fn new(name: &str) -> Host {
        let dir = PathBuf::from(format!("/tmp/sva-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("api")).unwrap();
        std::fs::write(dir.join("config.yml"), CONFIG).unwrap();
        let world = Arc::new(Mutex::new(World {
            managed: None,
            tenants: vec![],
            check: json!({"ok": true, "errors": [], "others_keys": [{"key": "name", "shown": "name", "callers": false}],
                "changes": {"opens": true, "removed": [], "added": [
                    {"key": "allow_domains", "entry": "pypi.org", "effect": "opens"},
                    {"key": "trusted.add", "entry": "deploy.example", "effect": "opens"}]},
                "over_ceiling": [{"key": "allow_domains", "entry": "gist.example", "whole": true, "by": [".example"], "by_count": 1}],
                "held_back": [], "approved_error": null}),
            turn: 0,
            applied: vec![],
        }));
        let l = UnixListener::bind(dir.join("api/api.sock")).unwrap();
        let w = world.clone();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                // `up` looks whether a daemon is there and says nothing
                let Ok(r) = read_request(&mut c) else {
                    continue;
                };
                let b = w.lock().unwrap().daemon(&r.path, &r.body);
                write_response(&mut c, 200, b.to_string().as_bytes()).unwrap();
            }
        });
        Host { dir, world }
    }

    fn file(&self) -> String {
        self.dir.join("config.yml").display().to_string()
    }

    /// The exit code, stdout and stderr.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
            .args(args)
            .env("SEKIMORE_VM_HOME", &self.dir)
            .env("SEKIMORE_VM_CONFIG", self.dir.join("config.toml"))
            .env_remove("SEKIMORE_VM_APPROVALS")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let t = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (o.status.code().unwrap(), t(&o.stdout), t(&o.stderr))
    }

    /// Looks at the file, then approves the version shown.
    fn approve(&self) -> String {
        let (_, _, err) = self.run(&["approve", "shop", "--file", &self.file()]);
        let id = err.trim().rsplit(' ').next().unwrap().to_string();
        let (code, out, err) = self.run(&["approve", "shop", "--file", &self.file(), "--id", &id]);
        assert_eq!(code, 0, "{out}{err}");
        id
    }

    fn applied(&self) -> usize {
        self.world.lock().unwrap().applied.len()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn without_a_terminal_it_shows_the_changes_and_changes_nothing() {
    let h = Host::new("look");
    let (code, out, err) = h.run(&["approve", "shop", "--file", &h.file()]);
    assert_eq!(code, 1, "{out}{err}");
    for want in [
        "zones   sandbox, trusted\n",
        "now     sandbox closed, trusted closed\n",
        "opens:\n  both zones  allow_domains  pypi.org  (line 3)\n  trusted     trusted.add    deploy.example  (line 5)\n",
        "cut off by your ceiling:\n  allow_domains gist.example: stays closed, by .example\n",
        "not supported yet, has no effect:\n  name\n",
    ] {
        assert!(out.contains(want), "{want}\n--\n{out}");
    }
    assert!(err.contains("not a terminal, nothing changed"), "{err}");
    let w = h.world.lock().unwrap();
    assert!(w.applied.is_empty() && w.managed.is_none());
    drop(w);
    assert!(!h.dir.join("approvals/current.json").exists());
}

#[test]
fn what_was_shown_is_in_force_until_a_person_approves_another() {
    let h = Host::new("force");
    let id = h.approve();
    {
        let w = h.world.lock().unwrap();
        let trusted: Vec<&Value> = w.applied.iter().map(|a| &a["trusted"]).collect();
        assert_eq!(trusted, [false, true]);
        assert_eq!(w.applied[0]["caller_keys"], json!(["name"]));
    }
    std::fs::write(h.file(), format!("{CONFIG}# wider\n")).unwrap();
    let (code, out, _) = h.run(&["status"]);
    assert_eq!(code, 0);
    assert!(
        out.contains(&format!(
            "rules sandbox  shop {id} in force\nrules trusted  shop {id} in force\n"
        )),
        "{out}"
    );
    assert!(
        out.contains(" waits for you: sekimore-vm approve shop\n"),
        "{out}"
    );
    assert_eq!(h.applied(), 2);
    // the id of the version seen before does not approve the one that is there now
    let (code, _, err) = h.run(&["approve", "shop", "--id", &id]);
    assert_eq!(code, 1);
    assert!(err.contains("not the one given"), "{err}");
    assert_eq!(h.applied(), 2);
}

#[test]
fn a_gateway_that_forgot_gets_the_approved_version_again_without_a_question() {
    let h = Host::new("again");
    let id = h.approve();
    std::fs::write(h.file(), "allow_domains: [other.example]\n").unwrap();
    h.world.lock().unwrap().tenants.clear();
    let (_, out, _) = h.run(&["status"]);
    assert!(
        out.contains(&format!(
            "rules sandbox  closed; shop {id} is approved, not in force: run up\n"
        )),
        "{out}"
    );
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains(&format!("rules sandbox  shop {id} in force\n")),
        "{out}"
    );
    let w = h.world.lock().unwrap();
    assert_eq!(w.applied.len(), 4);
    let (a, b) = (&w.applied[0], &w.applied[2]);
    assert_eq!(a["config_base64"], b["config_base64"]);
    assert_ne!(a["signature_base64"], b["signature_base64"]);
}

#[test]
fn a_changed_copy_is_not_applied() {
    let h = Host::new("copy");
    h.approve();
    let d = h.dir.join("approvals/approved");
    let copy = std::fs::read_dir(d)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(copy.join("config.yml"), "allow_domains: [other.example]\n").unwrap();
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("is not what was approved: approve again"),
        "{err}"
    );
    assert_eq!(h.applied(), 2);
    // and approving again is possible
    h.approve();
    assert_eq!(h.run(&["up"]).0, 0);
}

#[test]
fn withdrawing_closes_both_zones() {
    let h = Host::new("off");
    h.approve();
    let (code, out, _) = h.run(&["approve", "shop", "--withdraw"]);
    assert_eq!(code, 0);
    assert!(out.ends_with("both zones are closed\n"), "{out}");
    for t in &h.world.lock().unwrap().tenants {
        assert_eq!(t["state"], "stopped");
    }
    let (_, out, _) = h.run(&["up"]);
    assert!(out.ends_with("rules  nothing approved\n"), "{out}");
    assert_eq!(h.applied(), 2);
}

#[test]
fn a_refused_file_names_its_line() {
    let h = Host::new("bad");
    h.world.lock().unwrap().check = json!({"ok": false, "errors": ["config: allow_domains: \"pypi.org\": why"],
        "others_keys": [], "changes": null, "over_ceiling": null, "held_back": null, "approved_error": null});
    let (code, _, err) = h.run(&["approve", "shop", "--file", &h.file()]);
    assert_eq!(code, 1);
    assert!(
        err.contains("line 3: config: allow_domains: \"pypi.org\": why"),
        "{err}"
    );
}
