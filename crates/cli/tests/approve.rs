//! What a person sees and what the gateway gets: `approve`, `status` and `up` of the real binary
//! against a stand-in for the daemon. Its answers have the shape of sekimore-gw's (seen from
//! 0.5.0-dev at the pinned commit); what it says about a file is given by the test.
#![cfg(unix)]

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sekimore_vm_proto::enter::ToHost;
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
    /// Every check's body.
    checks: Vec<Value>,
    /// What the daemon may give the gateway.
    secrets: Value,
    /// The credentials for model providers it may give, and for which hosts.
    models: Value,
    /// Every list of them it was told, in turn: an empty one drops the values
    model_lists: Vec<Value>,
    /// One that knows nothing of secrets.
    old_daemon: bool,
    /// It answers of the secrets only once the zones are closed and the containers without the
    /// gateway's files, or after 20 s.
    waits_for_closed: bool,
    /// The wait for the containers takes 20 s.
    ready_held: bool,
    /// Requests whose path ends so are answered 500.
    broken: Option<&'static str>,
    /// Only the next of them.
    broken_once: bool,
    /// It does not say what it has once so many rules were put in force.
    silent_after: Option<usize>,
    /// What `up` answers of the containers.
    not_ready: Vec<String>,
    /// The key the gateway takes from the settings with the next rules, for the sandbox.
    signing: Option<&'static str>,
    /// What the gateway says of the hosts at private addresses, once there are rules.
    private: Value,
    applied_at_ready: usize,
    /// How many rules were in force when the containers got the gateway's files, each time.
    brought: Vec<(bool, usize)>,
    /// Why sandbox did not get them.
    not_brought: Option<&'static str>,
    /// The gateway has no network for a zone that is not up, as after its start.
    wires_need_rules: bool,
    /// The last wait was told that the zones are closed.
    told_closed: bool,
    /// The gw VM is gone by the time of the wait.
    gw_gone: bool,
    /// The gw VM did not end by itself before it was started.
    ended_by_force: bool,
    /// The daemon does not say which VMs run.
    status_unread: bool,
    /// The daemon says the gw VM is stopped.
    gw_stopped: bool,
    zone_stopped: bool,
    /// It does not know the form of the answer that is asked for.
    old_gateway: bool,
    /// A route the daemon answers with 404 "no such path".
    no_route: Option<&'static str>,
    /// The proxy of the settings, as the daemon would read it, and what the gateway has: `None`
    /// is one that starts and was not told yet.
    proxy: Value,
    way: Option<Value>,
    /// Its own file leaves the proxy to the host.
    from_host: bool,
    /// What is wrong when the gateway is told of the proxy.
    no_way: Option<&'static str>,
    /// The last one that was given for the proxy.
    password: Value,
    /// What came in which order.
    order: Vec<&'static str>,
    /// A check is answered by sekimore-gw's own code, as the gateway does, in place of `check`.
    real_check: bool,
    /// The bodies of the builds asked for, with their zone; each is answered as the zone VM's
    /// `ct-build.sh --image` does when it made the image's own container.
    builds: Vec<(String, Value)>,
    /// What the zone VM says to a start (`ct-build.sh --start`); nothing when all was as approved.
    start_says: Option<&'static str>,
    /// How many builds had been asked for at each wait for the containers.
    waited: Vec<usize>,
}

impl World {
    fn still_open(&self) -> bool {
        let files = self.brought.last().is_some_and(|(approved, _)| *approved);
        self.waits_for_closed && (files || self.tenants.iter().any(|t| t["state"] != "stopped"))
    }

    fn gateway(&mut self, c: &Value) -> (u16, Value) {
        let path: Vec<&str> = c["path"].as_str().unwrap().split('/').skip(2).collect();
        let body = &c["body"];
        self.turn += 1;
        if self
            .broken
            .is_some_and(|b| c["path"].as_str().unwrap().ends_with(b))
        {
            if self.broken_once {
                self.broken = None;
            }
            return (500, json!({"error": "broken"}));
        }
        let token = format!("token-{}", self.turn);
        match (c["method"].as_str().unwrap(), path.as_slice()) {
            ("GET", ["version"]) => (200, json!({"approval_schema": {"min": 1, "max": 1}})),
            ("GET", ["status"]) => (
                200,
                json!({"mode": if self.managed.is_some() { "managed" } else { "standalone" },
                       "approval_keys": self.managed}),
            ),
            ("GET", ["tenants"]) if self.silent_after.is_some_and(|n| self.applied.len() >= n) => {
                (500, json!({"error": "silent"}))
            }
            ("GET", ["tenants"]) => (200, json!({"tenants": self.tenants, "leftovers": []})),
            ("POST", ["requests:check"]) => {
                self.checks.push(body.clone());
                if self.real_check {
                    use base64::Engine as _;
                    let b64 = |v: &Value| {
                        let s = v.as_str()?;
                        base64::engine::general_purpose::STANDARD.decode(s).ok()
                    };
                    let keys: Vec<String> =
                        serde_json::from_value(body["caller_keys"].clone()).unwrap();
                    let v = sekimore_vm_approve::versions::check_here(
                        &b64(&body["config_base64"]).unwrap(),
                        b64(&body["approved_base64"]).as_deref(),
                        &b64(&body["settings_base64"]).unwrap(),
                        body["project"].as_str().unwrap(),
                        &keys,
                    );
                    return (200, v.unwrap());
                }
                let mut v = self.check.clone();
                if body["approved_base64"] == body["config_base64"] {
                    v["changes"] = json!({"opens": false, "added": [], "removed": []});
                }
                if self.old_gateway {
                    let e = "body: unknown field `forges_together`, expected one of ...";
                    return (400, json!({ "error": e }));
                }
                assert_eq!(body["forges_together"], true);
                if v["changes"].is_object() && v["changes"]["forges"].is_null() {
                    v["changes"]["forges"] = json!({"names": [], "lines": []});
                }
                (200, v)
            }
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
                row["allow_private"] = self.private.clone();
                row["git_signing"] = self.signing.filter(|_| *t == "sandbox").into();
                self.applied.push(body.clone());
                self.order.push("rules");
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
            ("GET", ["upstream-proxy"]) => match &self.way {
                None => (200, json!({"state": "not said"})),
                Some(Value::Null) => (200, json!({"state": "none"})),
                Some(p) => (
                    200,
                    json!({"state": "proxy", "url": p["url"], "user": p["user"], "error": p["error"]}),
                ),
            },
            _ => (404, json!({"error": "not found"})),
        }
    }

    fn daemon(&mut self, path: &str, body: &[u8]) -> Value {
        let vm = |n: &str| json!({"name": n, "state": "running", "ctl": true, "disk": "d", "console": "c"});
        // it has a key and an agent, and does not know what the gateway has
        let daemon = json!({"pid": 7, "version": "0", "openvmm_commit": "", "signing": {"on": true},
                "proxy": if self.proxy.is_null() { Value::Null } else { json!({"url": self.proxy["url"], "user": self.proxy["user"]}) }});
        match path {
            "/v1/status" | "/v1/up" | "/v1/vms/gw/restart" => {
                let mut gw = vm("gw");
                // told in this answer only
                if path != "/v1/status" && self.ended_by_force {
                    gw["error"] = "before that: stopped by force".into();
                }
                if self.gw_stopped {
                    gw["state"] = "stopped".into();
                }
                let mut zone = vm("zone");
                if self.zone_stopped {
                    zone["state"] = "stopped".into();
                }
                json!({"daemon": daemon, "vms": [gw, zone], "wires": []})
            }
            // the gw VM alone: no zone VM starts
            "/v1/gw/up" => {
                self.order.push("gw up");
                self.gw_stopped = false;
                self.zone_stopped = true;
                self.daemon("/v1/status", body)
            }
            "/v1/ready" | "/v1/wires" => {
                // the rules do not wait for a container
                self.applied_at_ready = self.applied.len();
                if path == "/v1/ready" {
                    self.waited.push(self.builds.len());
                }
                let mut gw = vm("gw");
                if self.gw_gone {
                    gw["state"] = "failed".into();
                }
                let w: Value = serde_json::from_slice(body).unwrap();
                let mut not_ready = self.not_ready.clone();
                self.told_closed = w["closed"] == true;
                let up = self.tenants.iter().any(|t| t["state"] == "up");
                if self.wires_need_rules && !up && !self.told_closed {
                    not_ready.push("sandbox has no network: wire a".into());
                }
                json!({"daemon": daemon, "vms": [gw, vm("zone")], "wires": [], "not_ready": not_ready})
            }
            "/v1/zones/bundles" => {
                let b: Value = serde_json::from_slice(body).unwrap();
                let approved = b["approved"].as_bool().unwrap();
                self.brought.push((approved, self.applied.len()));
                json!([{"zone": "sandbox", "files": 4, "error": self.not_brought}, {"zone": "trusted", "files": 4}])
            }
            "/v1/vms/gw/gateway" => {
                let (code, body) = self.gateway(&serde_json::from_slice(body).unwrap());
                json!({"code": code, "body": body})
            }
            "/v1/vms/gw/gateway/keys" => {
                let k: Value = serde_json::from_slice(body).unwrap();
                self.managed = Some(k["keys"].clone());
                self.tenants.clear();
                self.from_host = true;
                self.way = None;
                self.order.push("keys");
                json!({})
            }
            "/v1/proxy/password" => {
                self.password = serde_json::from_slice(body).unwrap();
                json!({"url": self.proxy["url"], "user": self.proxy["user"], "place": "a test", "before": false})
            }
            "/v1/proxy" => {
                self.order.push("proxy");
                let taken = self.from_host || self.proxy.is_null();
                if taken {
                    self.way = Some(self.proxy.clone());
                }
                json!({ "taken": taken })
            }
            "/v1/secrets/approved" => {
                self.secrets = serde_json::from_slice(body).unwrap();
                json!({})
            }
            "/v1/credentials/approved" => {
                self.models = serde_json::from_slice(body).unwrap();
                self.model_lists.push(self.models.clone());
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
        std::fs::create_dir_all(dir.join("sekimore-vm")).unwrap();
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
            not_ready: vec![],
            signing: None,
            private: Value::Null,
            applied_at_ready: 0,
            brought: vec![],
            not_brought: None,
            wires_need_rules: false,
            told_closed: false,
            gw_gone: false,
            ended_by_force: false,
            status_unread: false,
            gw_stopped: false,
            zone_stopped: false,
            old_gateway: false,
            no_route: None,
            proxy: Value::Null,
            way: None,
            from_host: false,
            no_way: None,
            password: Value::Null,
            order: vec![],
            real_check: false,
            builds: vec![],
            start_says: None,
            waited: vec![],
            applied: vec![],
            checks: vec![],
            secrets: Value::Null,
            models: Value::Null,
            model_lists: vec![],
            old_daemon: false,
            waits_for_closed: false,
            ready_held: false,
            broken: None,
            broken_once: false,
            silent_after: None,
        }));
        let l = UnixListener::bind(dir.join("api/api.sock")).unwrap();
        let w = world.clone();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let (mut c, w) = (c.unwrap(), w.clone());
                // side by side, as the daemon does it
                std::thread::spawn(move || {
                    // `up` looks whether a daemon is there and says nothing
                    let Ok(r) = read_request(&mut c) else {
                        return;
                    };
                    if r.path == "/v1/secrets/approved" {
                        let end = Instant::now() + Duration::from_secs(20);
                        while Instant::now() < end && w.lock().unwrap().still_open() {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                    if let Some(z) = sekimore_vm_api::enter::build_zone(&r.path) {
                        let body: Value = serde_json::from_slice(&r.body).unwrap();
                        let start = body["start"] == true;
                        w.lock().unwrap().builds.push((z.into(), body));
                        let head = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: sekimore-vm-session\r\n\r\n";
                        c.write_all(head.as_bytes()).unwrap();
                        let said = match start {
                            true => w.lock().unwrap().start_says.unwrap_or_default().to_string(),
                            false => format!(
                                "the image's own {z} is ready: {z} uses it from its next start on\n"
                            ),
                        };
                        ToHost::Stdout(said.into_bytes()).write(&mut c).unwrap();
                        ToHost::Exit(0).write(&mut c).unwrap();
                        return;
                    }
                    if r.path == "/v1/ready" && w.lock().unwrap().ready_held {
                        std::thread::sleep(Duration::from_secs(20));
                    }
                    let mut w = w.lock().unwrap();
                    let (code, b) = if w.status_unread && r.path == "/v1/status" {
                        (500, json!({"error": "unread"}))
                    } else if r.path == "/v1/vms" {
                        // status asks for the named zone VMs; this daemon has none to tell
                        (404, json!({"error": "no such path: /v1/vms"}))
                    } else if w.no_route == Some(r.path.as_str()) {
                        (404, json!({"error": format!("no such path: {}", r.path)}))
                    } else if w.no_way.is_some() && r.path == "/v1/proxy" {
                        (500, json!({"error": w.no_way}))
                    } else if w.old_daemon && r.path == "/v1/secrets/approved" {
                        (404, json!({"error": "not found"}))
                    } else if w.old_daemon && r.path == "/v1/credentials/approved" {
                        (
                            404,
                            json!({"error": "no such path: /v1/credentials/approved"}),
                        )
                    } else {
                        (200, w.daemon(&r.path, &r.body))
                    };
                    drop(w);
                    write_response(&mut c, code, b.to_string().as_bytes()).unwrap();
                });
            }
        });
        Host { dir, world }
    }

    fn file(&self) -> String {
        self.dir.join("config.yml").display().to_string()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"));
        c.args(args)
            .env("SEKIMORE_VM_HOME", &self.dir)
            .env_remove("SEKIMORE_VM_APPROVALS")
            .stdin(Stdio::null());
        c
    }

    /// The host config `t` in place of what was set.
    fn settings(&self, t: &str) {
        let home = self.dir.clone();
        let paths = sekimore_vm_service::config::Paths::from_lookup(|k| match k {
            "SEKIMORE_VM_HOME" => Some(home.clone()),
            k => std::env::var_os(k).map(Into::into),
        })
        .unwrap();
        sekimore_vm_service::hostconfig::import_text(&paths, t).unwrap();
    }

    /// The exit code, stdout and stderr.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = self.command(args).output().unwrap();
        let t = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (o.status.code().unwrap(), t(&o.stdout), t(&o.stderr))
    }

    /// Looks at the file, then approves the version shown; its digits as they are shown.
    fn approve(&self) -> String {
        let (_, _, err) = self.run(&["approve", "shop", "--file", &self.file()]);
        let id = err.trim().rsplit(' ').next().unwrap().to_string();
        let (code, out, err) = self.run(&["approve", "shop", "--file", &self.file(), "--id", &id]);
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(id.len(), 64);
        id[..12].into()
    }

    /// At a terminal: `early` is typed before the program starts, `late` once it asks. The exit
    /// code and the screen.
    fn at_terminal(&self, args: &[&str], early: &str, late: &str) -> (i32, String) {
        let (mut a, mut b) = (0, 0);
        // SAFETY: two out-parameters of ours, no name, no settings.
        let r = unsafe {
            libc::openpty(
                &mut a,
                &mut b,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(r, 0);
        // SAFETY: openpty gave both to us alone.
        let (mut tty, end) = unsafe { (File::from_raw_fd(a), OwnedFd::from_raw_fd(b)) };
        tty.write_all(early.as_bytes()).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
            .args(args)
            .env("SEKIMORE_VM_HOME", &self.dir)
            .env_remove("SEKIMORE_VM_APPROVALS")
            .stdin(end.try_clone().unwrap())
            .stdout(end.try_clone().unwrap())
            .stderr(end)
            .spawn()
            .unwrap();
        let (mut screen, mut asked) = (Vec::new(), false);
        let mut buf = [0; 4096];
        // the read fails when the program has closed its end
        while let Ok(n @ 1..) = tty.read(&mut buf) {
            screen.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&screen);
            if !asked && (text.contains("[y/N] ") || text.contains("password of ")) {
                asked = true;
                tty.write_all(late.as_bytes()).unwrap();
            }
        }
        (
            c.wait().unwrap().code().unwrap(),
            String::from_utf8_lossy(&screen).replace("\r\n", "\n"),
        )
    }

    /// The gw VM's disk, as a fetch or a build leaves it.
    fn gw_disk(&self) -> PathBuf {
        let home = self.dir.clone();
        let paths = sekimore_vm_service::config::Paths::from_lookup(|k| match k {
            "SEKIMORE_VM_HOME" => Some(home.clone()),
            k => std::env::var_os(k).map(Into::into),
        })
        .unwrap();
        paths.disk("gw")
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
fn rules_for_a_forge_are_put_together_and_all_are_there_on_request() {
    let h = Host::new("forge");
    h.world.lock().unwrap().check["changes"]["forges"] = json!({"names": ["o/a", "o/b"], "lines": [
        {"host": "github.com", "subject": "repository", "of": [0, 1], "text": "pr:merge", "what": "pr:merge",
         "added": true, "effect": "opens", "weight": "harm"},
        {"host": "github.com", "subject": "repository", "of": [0, 1], "text": "pr:read", "what": "pr:read",
         "added": true, "effect": "opens", "weight": "ordinary"}]});
    let file = h.file();
    let (code, out, err) = h.run(&["approve", "shop", "--file", &file]);
    assert_eq!(code, 1, "{out}{err}");
    for want in [
        "\nopens on a forge, and can do harm:\n  github.com, 2 repositories, 2 rules:\n    o/a, o/b\n      - pr:merge\nopens:\n",
        "(line 5)\n  github.com, 2 repositories, 2 rules:\n    o/a, o/b\n      pr:read\n",
        "\nopens 6 (wildcards 0); 2 on a forge can do harm\n",
        "\neach rule for a forge by itself: --all\n",
    ] {
        assert!(out.contains(want), "{want}\n--\n{out}");
    }
    let (_, out, _) = h.run(&["approve", "shop", "--file", &file, "--all"]);
    for want in [
        "\n  github.com o/a pr:merge  (new)\n  github.com o/b pr:merge  (new)\nopens:\n",
        "\n  github.com o/a pr:read  (new)\n  github.com o/b pr:read  (new)\n",
    ] {
        assert!(out.contains(want), "{want}\n--\n{out}");
    }
    assert!(!out.contains("--all"), "{out}");
}

#[test]
fn a_gateway_that_refuses_the_form_is_said_as_it_says_it() {
    let h = Host::new("oldgw");
    h.world.lock().unwrap().old_gateway = true;
    let (code, out, err) = h.run(&["approve", "shop", "--file", &h.file()]);
    assert_eq!(code, 1, "{out}{err}");
    assert!(
        err.contains("check: body: unknown field `forges_together`"),
        "{err}"
    );
    assert!(!err.contains("too old"), "{err}");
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
        "cut off by your ceiling:\n  both zones  allow_domains gist.example: stays closed, by .example\n",
        "not supported yet, has no effect:\n  name\n",
        "no ceiling in the host config\n",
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
fn the_containers_get_the_gateways_files_after_the_rules() {
    let h = Host::new("files");
    // nothing approved: they are to have nothing, whatever they had before
    assert_eq!(h.run(&["up"]).0, 0);
    assert_eq!(h.world.lock().unwrap().brought, [(false, 0)]);
    h.approve();
    let (code, _, err) = h.run(&["up"]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert_eq!(h.run(&["restart", "gw"]).0, 0);
    // as many as were in force then: both zones' each time
    assert_eq!(
        h.world.lock().unwrap().brought[1..],
        [(true, 2), (true, 4), (true, 6)]
    );
    h.world.lock().unwrap().not_brought = Some("no\u{1b}[2J program");
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(out.contains(" in force\n"), "{out}");
    assert!(
        err.contains("not every container uses the gateway's files of now: sandbox: no"),
        "{err}"
    );
    assert!(
        !err.contains('\u{1b}') && !err.contains("trusted:"),
        "{err:?}"
    );
    // what they had is taken away with the rules. One that did not answer then is asked again, and
    // nobody is told that all is well before it did
    for cmd in [&["approve", "--withdraw"][..], &["up"], &["restart", "gw"]] {
        let (code, _, err) = h.run(cmd);
        assert_eq!(code, 1, "{cmd:?}");
        assert!(
            err.contains("nothing is approved, but the gateway's files are not out"),
            "{err}"
        );
        assert!(!h.world.lock().unwrap().brought.last().unwrap().0);
    }
    h.world.lock().unwrap().not_brought = None;
    assert_eq!(h.run(&["up"]).0, 0);
    let w = h.world.lock().unwrap();
    assert_eq!((w.brought.len(), w.brought[8].0), (9, false));
}

/// Nothing approved, and a container that never had the gateway's files does not take the empty
/// set: `up` does not say that none are there, whatever the agent answered.
#[test]
fn a_zone_vm_that_does_not_take_the_empty_set_fails_up() {
    let h = Host::new("filesnone");
    h.world.lock().unwrap().not_brought = Some("malformed session stream: unknown kind");
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("nothing is approved, but the gateway's files are not out of every container: sandbox: malformed session stream: unknown kind"),
        "{err}"
    );
    h.world.lock().unwrap().not_brought = None;
    let (code, _, err) = h.run(&["up"]);
    assert_eq!((code, err.as_str()), (0, ""));
}

/// They go when nobody can say whether the zone VM runs, not when it does not, and none come under
/// rules that are not in force.
#[test]
fn the_gateways_files_go_and_come_by_what_is_known() {
    let h = Host::new("filesknown");
    h.approve();
    let brought = |n: usize| h.world.lock().unwrap().brought[n..].to_vec();
    h.world.lock().unwrap().broken = Some("/rules");
    assert_eq!(h.run(&["up"]).0, 1);
    assert_eq!(brought(1), []);
    h.world.lock().unwrap().broken = None;

    h.world.lock().unwrap().status_unread = true;
    let (code, out, err) = h.run(&["approve", "shop", "--withdraw"]);
    assert_eq!(code, 1);
    assert!(
        !out.contains("closed") && err.contains("but not closed: "),
        "{out}{err}"
    );
    assert_eq!(brought(1), [(false, 2)]);
    assert_eq!(h.world.lock().unwrap().secrets["secrets"], json!([]));

    {
        let mut w = h.world.lock().unwrap();
        (w.status_unread, w.zone_stopped) = (false, true);
    }
    let (code, out, err) = h.run(&["approve", "--withdraw"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.ends_with("both zones are closed\n"), "{out}");
    assert_eq!(brought(2), []);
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

/// From the approved copy, not from the file as it is now or from the gateway.
#[test]
fn the_daemon_learns_which_secrets_are_approved() {
    let h = Host::new("secrets");
    let forge = "forges: [{host: github.com, repos: [{name: sekimore/x}]}]\n";
    let open = CONFIG.replace(
        "- pypi.org",
        "- pypi.org\n  - github.com\n  - api.github.com\n  - api.anthropic.com",
    );
    let models =
        "model_credentials: {anthropic: {to: [api.anthropic.com], as: 'header:X-Api-Key'}}\n";
    let yml = format!(
        "{open}{forge}secrets: {{github: {{to: [api.github.com], as: forge, zone: both}}}}\n{models}"
    );
    std::fs::write(h.file(), yml).unwrap();
    h.approve();
    let both = json!({"project": "shop", "secrets": [
        {"zone": "sandbox", "name": "github", "host": "github.com"},
        {"zone": "trusted", "name": "github", "host": "github.com"}]});
    assert_eq!(h.world.lock().unwrap().secrets, both);
    // the sandbox's only, as the rules say by default, with the hosts of the approved copy
    let sandbox = json!({"project": "shop", "credentials": [
        {"zone": "sandbox", "name": "anthropic", "kind": "header", "header": "x-api-key",
         "hosts": ["api.anthropic.com"]}]});
    assert_eq!(h.world.lock().unwrap().models, sandbox);
    // a new daemon knows none; the file asks for more meanwhile
    std::fs::write(
        h.file(),
        "secrets: {other: {to: [a.example], as: bearer}}\n",
    )
    .unwrap();
    h.world.lock().unwrap().secrets = Value::Null;
    h.world.lock().unwrap().models = Value::Null;
    h.world.lock().unwrap().model_lists.clear();
    h.run(&["up"]);
    assert_eq!(h.world.lock().unwrap().secrets, both);
    assert_eq!(h.world.lock().unwrap().models, sandbox);
    // never an empty list, nor another project's, on the way: either would drop the values set
    let lists = h.world.lock().unwrap().model_lists.clone();
    assert!(
        !lists.is_empty() && lists.iter().all(|l| *l == sandbox),
        "{lists:?}"
    );
    h.world.lock().unwrap().model_lists.clear();
    assert_eq!(h.run(&["restart", "gw"]).0, 0);
    let lists = h.world.lock().unwrap().model_lists.clone();
    assert!(
        !lists.is_empty() && lists.iter().all(|l| *l == sandbox),
        "{lists:?}"
    );
    h.run(&["approve", "shop", "--withdraw"]);
    assert_eq!(h.world.lock().unwrap().secrets["secrets"], json!([]));
    assert_eq!(h.world.lock().unwrap().models["credentials"], json!([]));
}

/// The daemon waits for a value that is on its way to the gw VM.
#[test]
fn a_withdrawal_closes_the_zones_before_the_daemon_answers_of_secrets() {
    let h = Host::new("secretslate");
    h.approve();
    h.world.lock().unwrap().waits_for_closed = true;
    let began = Instant::now();
    let (code, out, err) = h.run(&["approve", "shop", "--withdraw"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.ends_with("both zones are closed\n"), "{out}");
    assert!(
        began.elapsed() < Duration::from_secs(15),
        "{:?}",
        began.elapsed()
    );
    let w = h.world.lock().unwrap();
    assert_eq!(w.secrets["secrets"], json!([]));
    assert_eq!(w.brought.last(), Some(&(false, 2)));
}

#[test]
fn a_withdrawal_closes_the_zones_whatever_the_daemon_says_of_secrets() {
    let h = Host::new("olddaemon");
    h.approve();
    h.world.lock().unwrap().old_daemon = true;
    let (code, _, err) = h.run(&["approve", "shop", "--withdraw"]);
    for t in &h.world.lock().unwrap().tenants {
        assert_eq!(t["state"], "stopped");
    }
    assert_eq!(code, 1);
    assert!(
        err.contains("and closed, but the daemon was not told"),
        "{err}"
    );
    // both that failed are said
    {
        let mut w = h.world.lock().unwrap();
        assert_eq!(w.brought.last(), Some(&(false, 2)));
        w.broken = Some("/v1/status");
        w.not_brought = Some("why");
    }
    let (code, _, err) = h.run(&["approve", "--withdraw"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("but not closed: ")
            && err.contains(". And the daemon was not told")
            && err.contains(". And nothing is approved, but the gateway's files are not out"),
        "{err}"
    );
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

/// Two files with the same 12 digits are made in seconds: the digits shown decide nothing.
#[test]
fn only_the_whole_version_counts() {
    let h = Host::new("whole");
    let (_, _, err) = h.run(&["approve", "shop", "--file", &h.file()]);
    let v = err.trim().rsplit(' ').next().unwrap().to_string();
    let other = format!("{}{}", &v[..12], "0".repeat(52));
    for id in [&v[..12], &other] {
        let (code, _, err) = h.run(&["approve", "shop", "--file", &h.file(), "--id", id]);
        assert_eq!(code, 1);
        assert!(err.contains("not the one given"), "{err}");
    }
    assert_eq!(h.applied(), 0);
    h.approve();
    // as if the approved file had been another one with these digits
    let f = h.dir.join("approvals/current.json");
    let t = std::fs::read_to_string(&f).unwrap().replace(&v, &other);
    std::fs::write(&f, t).unwrap();
    let (_, out, _) = h.run(&["status"]);
    assert!(out.contains(" waits for you"), "{out}");
    assert!(out.contains("not in force: run up"), "{out}");
}

#[test]
fn a_withdrawal_that_did_not_reach_the_gateway_is_seen_and_made_good() {
    for again in [&["approve", "--withdraw"][..], &["up"]] {
        let h = Host::new(&format!("left-{}", again[0]));
        let id = h.approve();
        h.world.lock().unwrap().broken = Some("/stop");
        for _ in 0..2 {
            let (code, out, err) = h.run(&["approve", "--withdraw"]);
            assert_eq!(code, 1, "{out}{err}");
            assert!(err.contains("but not closed"), "{err}");
        }
        let (_, out, _) = h.run(&["status"]);
        assert!(
            out.contains(&format!(
                "rules  nothing approved\nrules sandbox  shop {id} is still in force, and not approved: sekimore-vm approve --withdraw\n"
            )),
            "{out}"
        );
        assert_eq!(h.run(&["up"]).0, 1);
        h.world.lock().unwrap().broken = None;
        let (code, out, err) = h.run(again);
        assert_eq!(code, 0, "{out}{err}");
        for t in &h.world.lock().unwrap().tenants {
            assert_eq!(t["state"], "stopped");
        }
        let (_, out, _) = h.run(&["status"]);
        assert!(out.ends_with("rules  nothing approved\n"), "{out}");
    }
}

#[test]
fn closed_is_only_said_when_the_gateway_confirms_it() {
    let h = Host::new("confirm");
    h.approve();
    h.world.lock().unwrap().broken = Some("/v1/status");
    let (code, out, err) = h.run(&["approve", "--withdraw"]);
    assert_eq!(code, 1);
    assert!(
        !out.contains("closed") && err.contains("but not closed"),
        "{out}{err}"
    );
    // the image's own rules
    {
        let mut w = h.world.lock().unwrap();
        w.broken = None;
        w.managed = None;
        for t in &mut w.tenants {
            t["applied"] = Value::Null;
            t["allow_domains"] = 2.into();
        }
    }
    let (code, out, err) = h.run(&["approve", "--withdraw"]);
    assert_eq!(code, 1);
    assert!(!out.contains("closed"), "{out}");
    assert!(
        err.contains("sandbox by 2 entries of the image's own rules, which stay"),
        "{err}"
    );
    let (_, out, _) = h.run(&["status"]);
    assert!(
        out.contains("rules sandbox  open by the image's own rules (2 entries)\n"),
        "{out}"
    );
}

#[test]
fn the_question_comes_after_the_count_and_takes_only_a_later_answer() {
    let h = Host::new("tty");
    let args = ["approve", "shop", "--file", &h.file()];
    let (code, screen) = h.at_terminal(&args, "y\n", "n\n");
    assert_eq!(code, 1, "{screen}");
    assert!(
        screen.contains("\nopens 2 (wildcards 0)\napprove? [y/N] "),
        "{screen}"
    );
    assert!(screen.contains("not approved, nothing changed"), "{screen}");
    assert_eq!(h.applied(), 0);
    let (code, screen) = h.at_terminal(&args, "", "y\n");
    assert_eq!(code, 0, "{screen}");
    assert_eq!(h.applied(), 2);
}

/// Without the keys named for it, the gateway cannot read the approved copy, and every line of
/// the new file would count as new.
#[test]
fn the_approved_copy_is_compared_with_the_keys_it_was_approved_with() {
    let h = Host::new("keys");
    h.approve();
    std::fs::write(h.file(), CONFIG.replace("name: shop\n", "")).unwrap();
    {
        let mut w = h.world.lock().unwrap();
        w.check["others_keys"] = json!([]);
        w.checks.clear();
    }
    h.approve();
    let w = h.world.lock().unwrap();
    for c in &w.checks {
        assert!(c["approved_base64"].is_string());
        assert_eq!(c["caller_keys"], json!(["name"]));
    }
    // and are not signed for a file that has none of them
    assert_eq!(w.applied[2]["caller_keys"], json!([]));
}

/// A `config.toml` with keys, left in the home by an earlier version, changes nothing: `config`
/// shows the defaults, `up` runs, and the file is neither read nor touched.
#[test]
fn a_leftover_config_toml_changes_nothing_for_up() {
    let h = Host::new("leftover");
    h.approve();
    let text = "[ceiling]\ndeny_domains = [\"gist.example\"]\n\n[vm]\nmemory = \"8G\"\n";
    let f = h.dir.join("sekimore-vm/config.toml");
    std::fs::create_dir_all(f.parent().unwrap()).unwrap();
    for f in [f.clone(), h.dir.join("config.toml")] {
        std::fs::write(f, text).unwrap();
    }
    let (code, out, err) = h.run(&["config", "--list", "--json"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v["keys"]
        .as_array()
        .unwrap()
        .iter()
        .all(|k| k.get("value").is_none_or(Value::is_null)));
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(!err.contains("config.toml"), "{err}");
    for f in [f, h.dir.join("config.toml")] {
        assert_eq!(std::fs::read_to_string(&f).unwrap(), text);
    }
    assert!(!h.dir.join("config.toml.migrated").exists());
}

/// A wire that is late keeps no zone closed: the rules are in force before the wait.
#[test]
fn restart_puts_the_rules_in_force_and_then_waits_for_the_wires() {
    let h = Host::new("restart");
    h.approve();
    let before = h.applied();
    h.world.lock().unwrap().not_ready = vec!["trusted has no network: wire b".into()];
    let (code, out, err) = h.run(&["restart", "gw"]);
    assert_eq!(code, 1, "{out}{err}");
    assert!(
        err.contains(
            "restart: trusted has no network: wire b. Run sekimore-vm up to wait once more"
        ),
        "{err}"
    );
    // both VMs run: that `up` ends no work
    assert!(!err.contains("starts both VMs again"), "{err}");
    assert!(out.contains("in force"), "{out}");
    let applied = h.applied();
    assert!(applied > before);
    assert_eq!(h.world.lock().unwrap().applied_at_ready, applied);
    h.world.lock().unwrap().not_ready.clear();
    let (code, out, err) = h.run(&["restart", "gw"]);
    assert_eq!(code, 0, "{out}{err}");
}

/// The daemon tells it with the start, and the CLI shows what it answers after the wait.
#[test]
fn how_a_vm_ended_before_its_start_is_shown() {
    let h = Host::new("ended");
    h.approve();
    h.world.lock().unwrap().ended_by_force = true;
    for args in [&["restart", "gw"][..], &["up"]] {
        let (code, out, err) = h.run(args);
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(out.matches("stopped by force").count(), 1, "{args:?} {out}");
    }
    let (_, out, _) = h.run(&["status"]);
    assert!(!out.contains("stopped by force"), "{out}");
}

/// Closed zones are what the person chose: a start of the gateway after a withdrawal is no failure.
#[test]
fn after_a_withdrawal_a_start_ends_well_and_an_approval_opens_the_zones_again() {
    let h = Host::new("closed");
    h.approve();
    assert_eq!(h.run(&["approve", "shop", "--withdraw"]).0, 0);
    // a gateway that starts knows no zone
    let start = |h: &Host| {
        let mut w = h.world.lock().unwrap();
        w.tenants.clear();
        w.wires_need_rules = true;
    };
    for args in [&["up"][..], &["restart", "gw"]] {
        start(&h);
        let (code, out, err) = h.run(args);
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        assert!(out.contains("rules  nothing approved\n"), "{out}");
    }
    // a container that is late is one all the same
    h.world.lock().unwrap().not_ready = vec!["trusted is not up".into()];
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(err.contains("trusted is not up"), "{err}");
    h.world.lock().unwrap().not_ready.clear();
    // and so are zones that nobody can say are closed
    h.world.lock().unwrap().broken = Some("/v1/tenants");
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(err.contains("has no network"), "{err}");
    // nor when the gateway did not answer at first: what it had is not known to be gone
    {
        let mut w = h.world.lock().unwrap();
        (w.broken, w.broken_once) = (Some("/v1/tenants"), true);
    }
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(err.contains("the zones may be open"), "{err}");
    let mut w = h.world.lock().unwrap();
    assert_eq!((w.broken, w.told_closed), (None, false));
    w.broken_once = false;
    drop(w);

    // without another `up`
    h.approve();
    assert_eq!(h.world.lock().unwrap().tenants.len(), 2);
    let (code, out, _) = h.run(&["status"]);
    assert_eq!(code, 0);
    assert_eq!(out.matches("in force\n").count(), 2, "{out}");
    // approved: no network is a failure again
    h.world.lock().unwrap().not_ready = vec!["sandbox has no network: wire a".into()];
    assert_eq!(h.run(&["up"]).0, 1);
}

/// No zone is open here either, but nobody chose that.
#[test]
fn zones_that_are_not_open_for_another_reason_are_waited_for() {
    let row = |n: &str, state: &str| json!({"name": n, "state": state, "applied": null, "allow_domains": 1, "allow_tcp": 0});
    let failed = || vec![row("sandbox", "failed"), row("trusted", "failed")];
    let half = || vec![row("sandbox", "stopped"), row("trusted", "failed")];
    let keys = || Some(json!(["ed25519:x"]));
    for (what, managed, tenants) in [
        ("the image's own rules, still starting", None, vec![]),
        ("the image's own rules, failed", None, failed()),
        ("managed, one failed", keys(), half()),
    ] {
        let h = Host::new("not-chosen");
        {
            let mut w = h.world.lock().unwrap();
            (w.managed, w.tenants, w.wires_need_rules) = (managed, tenants, true);
        }
        for args in [&["up"][..], &["restart", "gw"]] {
            let (code, out, err) = h.run(args);
            assert_eq!(code, 1, "{what}: {out}{err}");
            assert!(err.contains("has no network"), "{what}: {err}");
            assert!(!h.world.lock().unwrap().told_closed, "{what}");
        }
    }
}

/// `up` then powers off the VM that still runs, too: it is said before a person types it.
#[test]
fn with_a_vm_gone_the_next_up_is_said_to_end_the_work_in_the_containers() {
    let h = Host::new("gone");
    h.approve();
    {
        let mut w = h.world.lock().unwrap();
        w.gw_gone = true;
        w.not_ready = vec!["the gw VM does not run".into()];
    }
    let ends = "it starts both VMs again, what runs in the containers ends\n";
    for (args, next) in [
        (&["restart", "gw"][..], "Run sekimore-vm up"),
        (&["up"], "Run up again"),
    ] {
        let (code, out, err) = h.run(args);
        assert_eq!(code, 1, "{out}{err}");
        let want = format!("{}: the gw VM does not run. {next}: {ends}", args[0]);
        assert!(err.contains(&want), "{err}");
    }
}

/// A route the daemon does not have is said as the daemon says it, with no guess at its age.
#[test]
fn restart_says_what_the_daemon_said_of_a_route_it_does_not_have() {
    let h = Host::new("noroute");
    h.approve();
    h.world.lock().unwrap().no_route = Some("/v1/wires");
    let (code, out, err) = h.run(&["restart", "gw"]);
    assert_eq!(code, 1, "{out}{err}");
    assert!(out.contains("in force"), "{out}");
    assert!(err.contains("no such path: /v1/wires\n"), "{err}");
    assert!(!err.contains("older"), "{err}");
}

#[test]
fn a_host_in_the_persons_own_network_is_asked_for_by_name_and_shown_after() {
    let h = Host::new("private");
    let entry = "git.corp.example in 10.20.0.0/16";
    std::fs::write(
        h.file(),
        "allow_domains: [pypi.org]\nallow_private:\n  - host: git.corp.example\n    range: 10.20.0.0/16\n",
    )
    .unwrap();
    {
        let mut w = h.world.lock().unwrap();
        w.check["changes"]["added"].as_array_mut().unwrap().push(
            json!({"key": "allow_private", "entry": entry, "effect": "opens", "weight": "harm"}),
        );
        w.private = json!([entry]);
    }
    let args = ["approve", "shop", "--file", &h.file()];
    let (code, screen) = h.at_terminal(&args, "", "n\n");
    assert_eq!((code, h.applied()), (1, 0), "{screen}");
    let first = format!(
        "opens in your own network, and can do harm:\n  both zones  allow_private  {entry}: the AI in sandbox, and trusted, reach this host in your own network  (line 3)\nopens:\n"
    );
    assert!(screen.contains(&first), "{screen}");
    let count = "opens 3 (wildcards 0); 1 in your own network can do harm\n";
    let at = |s: &str| {
        screen
            .find(s)
            .unwrap_or_else(|| panic!("{s}\n--\n{screen}"))
    };
    assert!(
        at(&first) < at(count) && at(count) < at("[y/N] "),
        "{screen}"
    );

    let (code, screen) = h.at_terminal(&args, "", "y\n");
    assert_eq!((code, h.applied()), (0, 2), "{screen}");
    let (_, out, _) = h.run(&["status"]);
    for zone in ["sandbox ", "trusted "] {
        let line = format!("rules {zone} reaches {entry}, a private address\n");
        assert!(out.contains(&line), "{line}\n--\n{out}");
    }
    let (_, out, _) = h.run(&["status", "--json"]);
    let v: Value = serde_json::from_str(&out).unwrap();
    for z in v["rules"]["zones"].as_array().unwrap() {
        assert_eq!(z["private"], json!([entry]));
    }

    // the machine of the gateway is itself in all of the range: said, not promised
    for row in &mut h.world.lock().unwrap().tenants {
        row["allow_private_closed"] = json!([entry]);
    }
    let (_, out, _) = h.run(&["status"]);
    for zone in ["sandbox ", "trusted "] {
        let line = format!("rules {zone} does not reach {entry}: the gateway's own networks have all of this range\n");
        assert!(out.contains(&line), "{line}\n--\n{out}");
    }
    assert!(!out.contains(", a private address"), "{out}");
}

#[test]
fn a_ceiling_on_private_addresses_that_went_away_closes() {
    let h = Host::new("private-ceiling");
    h.settings("[ceiling]\ndeny_private = true\n");
    h.approve();
    h.settings("[ceiling]\n");
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 1, "{out}{err}");
    assert!(err.contains("up: closed both zones: "), "{err}");
    let (_, out, _) = h.run(&["status"]);
    let gone = "your settings no longer keep hosts at private addresses closed";
    assert!(out.contains(gone), "{out}");
}

#[test]
fn a_ceiling_that_went_away_opens_nothing_silently() {
    let h = Host::new("ceiling");
    h.settings(
        "[ceiling]\ndeny_domains = [\"gist.example\"]\n[projects.shop]\ntrusted.remove = [\"pypi.org\"]\n",
    );
    h.approve();
    let (code, out, _) = h.run(&["up"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("rules  ceiling: 1 entries of the host config\n"),
        "{out}"
    );
    assert_eq!(h.applied(), 4);
    // the gateway runs on with what it got: a new entry next to the lost one must count, too
    h.settings("[ceiling]\ndeny_domains = [\".shop.example\"]\n");
    let (_, out, _) = h.run(&["status"]);
    assert!(
        out.contains("in force\n") && out.contains("no longer keep gist.example"),
        "{out}"
    );
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(err.contains("up: closed both zones: "), "{err}");
    assert!(err.contains("sekimore-vm approve shop"), "{err}");
    let closed = "is approved, not in force: sekimore-vm approve shop\n";
    assert!(
        out.contains("rules sandbox  closed; ") && out.contains(closed),
        "{out}"
    );
    for t in &h.world.lock().unwrap().tenants {
        assert_eq!(t["state"], "stopped");
    }
    let (_, out, _) = h.run(&["status"]);
    assert!(out.contains(closed) && !out.contains("in force\n"), "{out}");
    // closing needs no key
    let k = h.dir.join("approvals/key");
    std::fs::set_permissions(&k, std::fs::Permissions::from_mode(0o666)).unwrap();
    for t in &mut h.world.lock().unwrap().tenants {
        t["state"] = "up".into();
    }
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(err.contains("up: closed both zones: "), "{err}");
    for t in &h.world.lock().unwrap().tenants {
        assert_eq!(t["state"], "stopped");
    }
    std::fs::set_permissions(&k, std::fs::Permissions::from_mode(0o600)).unwrap();
    // a close that does not get there is not called one
    h.world.lock().unwrap().broken = Some("/v1/status");
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(err.contains("may not be"), "{err}");
    assert!(!err.contains("was not told"), "{err}");
    // nor is what the daemon knows of secrets, whether the zones were closed or not
    h.world.lock().unwrap().old_daemon = true;
    let (_, _, err) = h.run(&["up"]);
    assert!(
        err.contains("may not be") && err.contains(". And the daemon was not told"),
        "{err}"
    );
    h.world.lock().unwrap().broken = None;
    let (_, _, err) = h.run(&["up"]);
    assert!(
        err.contains("up: closed both zones: ") && err.contains(". And the daemon was not told"),
        "{err}"
    );
    h.world.lock().unwrap().old_daemon = false;

    h.settings("");
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(
        out.contains("rules  no ceiling in the host config\n"),
        "{out}"
    );
    assert!(
        err.contains("no longer keeps gist.example, pypi.org (trusted) closed, as it did"),
        "{err}"
    );
    assert_eq!(h.applied(), 4);
    let (_, out, _) = h.run(&["approve", "shop"]);
    assert!(
        out.contains("no longer keep closed, as they did when you approved: gist.example, pypi.org (trusted)\n"),
        "{out}"
    );
    h.approve();
    assert_eq!(h.run(&["up"]).0, 0);
}

#[test]
fn approving_what_is_approved_but_closed_says_that_it_opens() {
    let h = Host::new("reopen");
    let id = h.approve();
    let says = format!(
        "opens the approved version {id} again: it is not in force now\nopens 2 (wildcards 0)\n"
    );
    let (_, out, _) = h.run(&["approve", "shop"]);
    assert!(!out.contains(&says), "{out}");
    // one of the two got its rules, the other did not
    h.world.lock().unwrap().tenants.pop();
    let (_, out, _) = h.run(&["approve", "shop"]);
    assert!(
        out.contains(&says) && out.contains("pypi.org  (line 3)"),
        "{out}"
    );
    std::fs::write(h.file(), format!("{CONFIG}# other\n")).unwrap();
    let (_, out, _) = h.run(&["approve", "shop"]);
    assert!(
        out.contains(&format!(
            "not the version you approved ({id}, not in force now); against that one: opens 2"
        )),
        "{out}"
    );
}

#[test]
fn a_key_others_can_read_signs_nothing() {
    let h = Host::new("key");
    h.approve();
    let k = h.dir.join("approvals/key");
    std::fs::set_permissions(&k, std::fs::Permissions::from_mode(0o666)).unwrap();
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(err.contains("others may know the key"), "{err}");
    let (_, out, _) = h.run(&["status"]);
    assert!(
        out.contains("what is in force is not known") && !out.contains("not in force"),
        "{out}"
    );
    assert_eq!(h.applied(), 2);
}

#[test]
fn up_says_which_container_is_late_after_it_put_the_rules_in_force() {
    let h = Host::new("late");
    h.approve();
    h.world.lock().unwrap().not_ready = vec!["trusted has no network".into()];
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("the VMs run, but not all in them does: trusted has no network. Run up again"),
        "{err}"
    );
    assert!(
        out.contains("zone  running") && out.contains("in force\n"),
        "{out}"
    );
    let applied = h.applied();
    assert!(applied > 0);
    assert_eq!(h.world.lock().unwrap().applied_at_ready, applied);
    h.world.lock().unwrap().not_ready.clear();
    assert_eq!(h.run(&["up"]).0, 0);
}

#[test]
fn a_key_that_comes_or_changes_after_the_approval_is_told() {
    const A: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const B: &str = "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA";
    let h = Host::new("signing");
    let settings = |k: &str| {
        let t = format!("[git_signing]\nkey = \"{k}\"\n");
        h.settings(&t);
    };
    let gateway_takes = |k| h.world.lock().unwrap().signing = Some(k);
    let status = || h.run(&["status"]).1;
    h.world.lock().unwrap().check["held_back"] = json!([{"key": "git_signing", "entry": "true",
        "whole": true, "by": ["no git_signing.key in the settings"], "by_count": 1}]);
    // the order of the README: the rules first, then the key
    let (_, out, _) = h.run(&["approve", "shop", "--file", &h.file()]);
    for want in [
        "any commit or tag, for any repository and with any author's name, unseen",
        "the next up opens it without a question",
        "; git_signing opens later, without a question: see above\n",
    ] {
        assert!(out.contains(want), "{want}\n--\n{out}");
    }
    h.approve();
    settings(A);
    let out = status();
    assert!(
        out.contains(&format!("signing  off  no zone has key {A}: ")),
        "{out}"
    );
    gateway_takes(A);
    let (code, out, _) = h.run(&["up"]);
    let on = format!("signing with key {A} is now on");
    assert_eq!((code, out.matches(&on).count()), (0, 1), "{out}");
    let out = status();
    assert!(out.contains("signing  on\n"), "{out}");
    assert!(out.contains(&format!("; git_signing: key {A}\n")), "{out}");
    // nothing new, nothing told
    let (_, out, _) = h.run(&["up"]);
    assert!(!out.contains("signing with key"), "{out}");
    // the gw VM started again: the same key is on, not a new one
    h.world.lock().unwrap().tenants.clear();
    let (_, out, _) = h.run(&["up"]);
    assert!(
        out.contains(&format!("signing with key {A} is on: ")),
        "{out}"
    );
    // it took the rules, and then does not say what it has
    let n = h.applied() + 2;
    h.world.lock().unwrap().silent_after = Some(n);
    let (_, out, _) = h.run(&["up"]);
    assert!(
        out.contains(&format!("cannot tell whether signing with key {A} is on: ")),
        "{out}"
    );
    h.world.lock().unwrap().silent_after = None;
    // off for a while: then the same key is news again
    h.world.lock().unwrap().signing = None;
    let (_, out, _) = h.run(&["up"]);
    assert!(!out.contains("signing with key"), "{out}");
    gateway_takes(A);
    let (_, out, _) = h.run(&["up"]);
    assert!(out.contains(&on), "{out}");

    settings(B);
    let out = status();
    assert!(
        out.contains(&format!("signing  off  key {B} counts after the next up")),
        "{out}"
    );
    let (_, out, _) = h.run(&["approve", "shop"]);
    assert!(out.contains(&format!("; git_signing: key {B}\n")), "{out}");
    gateway_takes(B);
    let (code, out, err) = h.run(&["up", "--json"]);
    assert_eq!(code, 0);
    assert!(
        err.contains(&format!("signing with key {B} is now on")),
        "{err}"
    );
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["daemon"]["signing"]["on"], true);
}

/// The rules hold, their secrets do not come: `up` fails, and still tells of the key.
#[test]
fn up_says_that_the_daemon_was_not_told_of_the_secrets_and_that_signing_is_on() {
    const A: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let h = Host::new("upnosecrets");
    h.approve();
    h.world.lock().unwrap().old_daemon = true;
    let up = || {
        let (code, out, err) = h.run(&["up"]);
        assert_eq!(code, 1, "{err}");
        let without = "the approved rules are in force, but without their secrets: ";
        assert!(err.contains(without), "{err}");
        // in force: so the containers get the files of this gateway all the same
        let w = h.world.lock().unwrap();
        assert_eq!(w.brought.last(), Some(&(true, w.applied.len())));
        out
    };
    let out = up();
    assert!(!out.contains("signing with key"), "{out}");
    h.world.lock().unwrap().signing = Some(A);
    let out = up();
    assert!(
        out.contains(&format!("signing with key {A} is now on")),
        "{out}"
    );
    // nor does the gateway say whether the key is on
    let t = format!("[git_signing]\nkey = \"{A}\"\n");
    h.settings(&t);
    h.world.lock().unwrap().silent_after = Some(8);
    let out = up();
    assert!(
        out.contains(&format!("cannot tell whether signing with key {A} is on: ")),
        "{out}"
    );
    assert_eq!(h.applied(), 8);
    // the rules do not get there either: both are said
    h.world.lock().unwrap().broken = Some("/rules");
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("the approved rules were not put in force: ")
            && err.contains(". And the daemon was not told which secrets they have: "),
        "{err}"
    );
    // an approval does as up does: in force, the files are there, and the secrets are said
    {
        let mut w = h.world.lock().unwrap();
        (w.broken, w.silent_after) = (None, None);
    }
    std::fs::write(h.file(), "allow_domains: [other.example]\n").unwrap();
    let (_, _, err) = h.run(&["approve", "shop", "--file", &h.file()]);
    let id = err.trim().rsplit(' ').next().unwrap();
    let n = h.world.lock().unwrap().brought.len();
    let args = ["approve", "shop", "--file", &h.file(), "--id", id];
    let (code, _, err) = h.run(&args);
    assert_eq!(code, 1);
    assert!(
        err.contains(" and in force, but without its secrets: "),
        "{err}"
    );
    let w = h.world.lock().unwrap();
    assert_eq!(w.brought[n..], [(true, w.applied.len())]);
}

/// A person may interrupt the wait for the containers, and the next `up` does not tell of the key again.
#[test]
fn the_key_is_told_before_the_wait_also_when_the_secrets_do_not_come() {
    const A: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let h = Host::new("keyfirst");
    h.approve();
    {
        let mut w = h.world.lock().unwrap();
        w.old_daemon = true;
        w.signing = Some(A);
        w.ready_held = true;
    }
    let began = Instant::now();
    let mut p = h
        .command(&["up"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let out = BufReader::new(p.stdout.take().unwrap());
    let told = out
        .lines()
        .map_while(Result::ok)
        .any(|l| l.contains(&format!("signing with key {A} is now on")));
    let waits = began.elapsed() < Duration::from_secs(15);
    let _ = p.kill();
    let _ = p.wait();
    assert!(told && waits, "told: {told}, during the wait: {waits}");
}

const PROXY: &str = "[proxy]\nurl = \"http://proxy.example:8080\"\nuser = \"gateway\"\n";

fn with_proxy(name: &str) -> Host {
    let h = Host::new(name);
    h.settings(PROXY);
    h.world.lock().unwrap().proxy = json!({"url": "http://proxy.example:8080", "user": "gateway"});
    h
}

#[test]
fn the_gateway_knows_the_way_out_before_it_has_rules() {
    let h = with_proxy("proxy-order");
    h.approve();
    let order = |h: &Host| std::mem::take(&mut h.world.lock().unwrap().order);
    assert_eq!(order(&h), ["keys", "proxy", "rules", "rules"]);
    // a file from before the proxy: written again, once
    h.world.lock().unwrap().from_host = false;
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(order(&h), ["proxy", "keys", "proxy", "rules", "rules"]);
    let line = "proxy  http://proxy.example:8080 as gateway  it looks the names up itself, and where they lead is not checked\n";
    assert_eq!(out.matches(line).count(), 1, "{out}");
    // the settings changed, and nobody ran up
    h.world.lock().unwrap().proxy["url"] = "http://other.example:8080".into();
    let (_, out, _) = h.run(&["status"]);
    assert!(
        out.contains("proxy  http://other.example:8080 as gateway  counts after the next up, the gateway has http://proxy.example:8080\n"),
        "{out}"
    );
    // the gateway's reason, and none of its escape sequences
    {
        let mut w = h.world.lock().unwrap();
        w.way = Some(
            json!({"url": "http://other.example:8080", "user": "gateway",
            "error": {"kind": "connect", "why": "no answer; is the VPN up?\u{1b}[2J"}}),
        );
    }
    let (_, out, _) = h.run(&["status"]);
    assert!(
        out.contains("other.example:8080 as gateway  no answer; is the VPN up?"),
        "{out}"
    );
    assert!(!out.contains('\u{1b}'));
    h.world.lock().unwrap().way.as_mut().unwrap()["error"] =
        json!({"kind": "password", "why": "refused"});
    let (_, out, _) = h.run(&["status"]);
    assert!(
        out.contains("as gateway  refused: sekimore-vm proxy password\n"),
        "{out}"
    );
    // taken out of the settings
    h.world.lock().unwrap().proxy = Value::Null;
    let (_, out, _) = h.run(&["status"]);
    assert!(out.contains("proxy  http://other.example:8080  not in your settings, and the gateway has it until the next up\n"), "{out}");
    h.settings("");
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains("proxy  "), "{out}");
}

#[test]
fn a_gateway_that_does_not_take_the_proxy_leaves_no_zone_open() {
    let h = with_proxy("proxy-refused");
    h.approve();
    let before = h.applied();
    h.world.lock().unwrap().no_way = Some("the upstream proxy: ca_pem: no certificate");
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("ca_pem: no certificate (both zones are closed)"),
        "{err}"
    );
    assert_eq!(out.matches("closed; shop").count(), 2, "{out}");
    let w = h.world.lock().unwrap();
    assert_eq!(w.applied.len(), before);
    assert!(w.tenants.iter().all(|t| t["state"] == "stopped"));
}

#[test]
fn with_a_proxy_the_images_own_rules_go_also_before_any_approval() {
    let h = with_proxy("proxy-first");
    h.world.lock().unwrap().tenants = vec![
        json!({"name": "sandbox", "state": "up", "applied": null, "allow_domains": 1, "allow_tcp": 0}),
    ];
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("rules  nothing approved\n"), "{out}");
    let w = h.world.lock().unwrap();
    assert!(w.tenants.is_empty() && w.told_closed);
    assert_eq!(w.order, ["keys", "proxy"]);
}

#[test]
fn without_a_proxy_a_start_tells_that_there_is_none() {
    let h = Host::new("proxy-none");
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(h.world.lock().unwrap().order, ["proxy"]);
    assert!(h.world.lock().unwrap().managed.is_none());
    h.approve();
    // a daemon that cannot say of the proxy is not taken for one without
    h.world.lock().unwrap().no_route = Some("/v1/proxy");
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("the approved rules were not put in force: no such path: /v1/proxy"),
        "{err}"
    );
    // with a proxy in the host config the zones are closed
    h.settings(PROXY);
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("no such path: /v1/proxy (both zones are closed)"),
        "{err}"
    );
}

#[test]
fn a_wildcard_with_a_proxy_says_what_it_can_open() {
    let h = with_proxy("proxy-wild");
    let note = "behind a wildcard: where only your upstream proxy knows a name, its address is not checked";
    let args = ["approve", "shop", "--file", &h.file()];
    let (_, out, _) = h.run(&args);
    assert!(!out.contains(note), "{out}");
    h.world.lock().unwrap().check["changes"]["added"][0]["entry"] = "*.pypi.org".into();
    let (_, out, _) = h.run(&args);
    assert!(out.contains(note), "{out}");
    h.settings("");
    let (_, out, _) = h.run(&args);
    assert!(!out.contains(note), "{out}");
}

#[test]
fn a_password_typed_at_a_terminal_is_not_on_the_screen() {
    let h = with_proxy("proxy-typed");
    let args = ["proxy", "password"];
    // with a mistake that is taken back
    let (code, screen) = h.at_terminal(&args, "", "s3x\u{7f}cret\r");
    assert_eq!(code, 0, "{screen}");
    assert_eq!(
        screen,
        "password of gateway at http://proxy.example:8080: \nkept in a test\nthe proxy counts from the next up\n"
    );
    let given = std::mem::take(&mut h.world.lock().unwrap().password);
    assert_eq!(given, json!({"value_base64": "czNjcmV0"}));
    let (code, screen) = h.at_terminal(&args, "", "s3\u{3}");
    assert_eq!(code, 1);
    assert!(
        screen.contains("stopped, nothing changed") && !screen.contains("s3"),
        "{screen}"
    );
    assert!(h.world.lock().unwrap().password.is_null());
}

/// `status --json` and `status -v`: what each version changes, worked out from the approved copies
/// and the project's file. The stand-in's check says something else on purpose and is not asked.
fn versions(h: &Host) -> (Value, String) {
    let checks = h.world.lock().unwrap().checks.len();
    let (code, out, err) = h.run(&["status", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let (code, text, err) = h.run(&["status", "-v"]);
    assert_eq!(code, 0, "{text}{err}");
    assert_eq!(h.world.lock().unwrap().checks.len(), checks);
    (v["rules"]["versions"].clone(), text)
}

/// When the `n`th approval of the history was made, as `status` has to give it.
fn approved_at(h: &Host, n: usize) -> String {
    let history = std::fs::read_to_string(h.dir.join("approvals/history.jsonl")).unwrap();
    let line = history
        .lines()
        .filter(|l| l.contains("\"approved\""))
        .nth(n);
    let at: Value = serde_json::from_str(line.unwrap()).unwrap();
    sekimore_vm_approve::versions::rfc3339(at["at_unix"].as_u64().unwrap())
}

/// What is to be in force, by `current.json`.
fn current_at(h: &Host) -> String {
    let c = std::fs::read(h.dir.join("approvals/current.json")).unwrap();
    let c: Value = serde_json::from_slice(&c).unwrap();
    sekimore_vm_approve::versions::rfc3339(c["at_unix"].as_u64().unwrap())
}

#[test]
fn status_tells_nothing_of_versions_when_nothing_is_approved() {
    let h = Host::new("versions-none");
    let (v, text) = versions(&h);
    assert!(v.is_null(), "{v}");
    assert!(!text.contains(" approved "), "{text}");
}

#[test]
fn status_tells_when_the_version_was_approved_and_what_it_opens() {
    let h = Host::new("versions-one");
    let id = h.approve();
    let (v, text) = versions(&h);
    let zones: Vec<&str> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|z| z["zone"].as_str().unwrap())
        .collect();
    assert_eq!(zones, ["sandbox", "trusted"]);
    for (z, opens) in v.as_array().unwrap().iter().zip([1, 2]) {
        let a = &z["approved"];
        assert!(a["version"].as_str().unwrap().starts_with(&id), "{a}");
        assert_eq!(a["approved_at"], current_at(&h), "{a}");
        assert_eq!(
            (&a["opens"], &a["closes"]),
            (&json!(opens), &json!(0)),
            "{z}"
        );
        assert!(
            z.get("earlier").is_none() && z.get("waiting").is_none(),
            "{z}"
        );
    }
    let at = v[0]["approved"]["approved_at"].as_str().unwrap();
    for (zone, opens) in [("sandbox", 1), ("trusted", 2)] {
        let line = format!("rules {zone}  approved {id} {at} opens {opens} closes 0\n");
        assert!(text.contains(&line), "{line}\n--\n{text}");
    }
    // not without -v
    let (_, text, _) = h.run(&["status"]);
    assert!(!text.contains(" approved "), "{text}");
    // the gateway is not asked: told also when it does not run
    h.world.lock().unwrap().gw_stopped = true;
    let (w, text) = versions(&h);
    assert_eq!(w, v);
    assert!(
        text.contains(&format!("rules sandbox  approved {id} {at} ")),
        "{text}"
    );
}

#[test]
fn status_gives_the_waiting_change_host_by_host() {
    let h = Host::new("versions-waiting");
    let id = h.approve();
    let wider = "name: shop\nallow_domains:\n  - \"*.cloud.example\"\nallow_tcp: [\"git.example:22\"]\ntrusted:\n  add: [deploy.example]\n";
    std::fs::write(h.file(), wider).unwrap();
    let (v, text) = versions(&h);
    let item = |op: &str, host: &str, port: u16, zone: &str| json!({"op": op, "host": host, "port": port, "zone": zone});
    for z in v.as_array().unwrap() {
        let zone = z["zone"].as_str().unwrap();
        let w = &z["waiting"];
        assert_eq!(w["version"].as_str().unwrap().len(), 64);
        assert!(!w["version"].as_str().unwrap().starts_with(&id));
        assert_eq!((&w["opens"], &w["closes"]), (&json!(2), &json!(1)), "{w}");
        assert_eq!(
            w["changes"],
            json!([
                item("+", "*.cloud.example", 80, zone),
                item("+", "*.cloud.example", 443, zone),
                item("+", "git.example", 22, zone),
                item("-", "pypi.org", 80, zone),
                item("-", "pypi.org", 443, zone),
            ]),
            "{zone}"
        );
        assert!(z["approved"]["version"].as_str().unwrap().starts_with(&id));
    }
    let short = &v[0]["waiting"]["version"].as_str().unwrap()[..12];
    let block = format!(
        "rules sandbox  waiting  {short} opens 2 closes 1\nrules sandbox    + *.cloud.example 80 443\nrules sandbox    + git.example 22\nrules sandbox    - pypi.org 80 443\n"
    );
    assert!(text.contains(&block), "{block}\n--\n{text}");

    // approved: the one before is kept, and what came is counted against it
    h.approve();
    let (v, text) = versions(&h);
    for z in v.as_array().unwrap() {
        assert!(z.get("waiting").is_none(), "{z}");
        assert_eq!(z["approved"]["opens"], json!(2), "{z}");
        assert_eq!(z["approved"]["closes"], json!(1), "{z}");
        let e = z["earlier"].as_array().unwrap();
        assert_eq!(e.len(), 1, "{z}");
        assert!(e[0]["version"].as_str().unwrap().starts_with(&id));
        assert_eq!(e[0]["approved_at"], approved_at(&h, 0), "{z}");
        assert_eq!(z["approved"]["approved_at"], current_at(&h), "{z}");
    }
    assert!(
        text.contains(&format!("rules sandbox  earlier  {id} ")),
        "{text}"
    );
}

#[test]
fn a_waiting_version_that_opens_nothing_new_has_no_changes_and_one_that_does_not_read_none() {
    let h = Host::new("versions-same");
    h.approve();
    std::fs::write(h.file(), format!("{CONFIG}# a comment\n")).unwrap();
    let (v, text) = versions(&h);
    for z in v.as_array().unwrap() {
        let w = &z["waiting"];
        assert_eq!((&w["opens"], &w["closes"]), (&json!(0), &json!(0)), "{w}");
        assert_eq!(w["changes"], json!([]), "{w}");
        assert_eq!(w["warnings"], json!([]), "{w}");
    }
    assert!(text.contains(" opens 0 closes 0\n"), "{text}");

    // the gateway's reader refuses it: the version is told, nothing of what it changes
    std::fs::write(h.file(), format!("{CONFIG}unknown_key: 1\n")).unwrap();
    let (v, text) = versions(&h);
    for z in v.as_array().unwrap() {
        let w = &z["waiting"];
        assert_eq!(w["version"].as_str().unwrap().len(), 64);
        for k in ["opens", "closes", "changes", "warnings"] {
            assert!(w.get(k).is_none(), "{k}: {w}");
        }
    }
    let short = &v[0]["waiting"]["version"].as_str().unwrap()[..12];
    assert!(
        text.contains(&format!("rules sandbox  waiting  {short}\n")),
        "{text}"
    );
}

#[test]
fn status_keeps_ten_earlier_versions_newest_first() {
    let h = Host::new("versions-ten");
    let mut ids = Vec::new();
    for n in 0..12 {
        std::fs::write(h.file(), format!("{CONFIG}# {n}\n")).unwrap();
        ids.push(h.approve());
    }
    let (v, text) = versions(&h);
    for z in v.as_array().unwrap() {
        assert!(z["approved"]["version"]
            .as_str()
            .unwrap()
            .starts_with(&ids[11]));
        let e = z["earlier"].as_array().unwrap();
        let shown: Vec<String> = e
            .iter()
            .map(|e| e["version"].as_str().unwrap()[..12].to_string())
            .collect();
        let want: Vec<String> = ids[1..11].iter().rev().cloned().collect();
        assert_eq!(shown, want, "{z}");
        // the oldest one shown is counted against the one before it, which is not shown
        assert_eq!(
            (&e[9]["opens"], &e[9]["closes"]),
            (&json!(0), &json!(0)),
            "{z}"
        );
    }
    assert_eq!(
        text.matches("rules sandbox  earlier  ").count(),
        10,
        "{text}"
    );
    assert!(!text.contains(&ids[0]), "{text}");
}

#[test]
fn status_gives_a_private_range_and_a_name_cut_out_of_a_wildcard() {
    let h = Host::new("versions-private");
    let cut = "name: shop\nallow_domains: [.x.example]\ntrusted:\n  remove: [a.x.example]\n";
    std::fs::write(h.file(), cut).unwrap();
    h.approve();
    let new = "name: shop\nallow_domains: [.x.example]\nallow_private:\n  - { host: db.example, range: 10.20.0.0/16, ports: [22] }\n";
    std::fs::write(h.file(), new).unwrap();
    let (v, text) = versions(&h);
    let db = |zone: &str| json!({"op": "+", "host": "db.example", "port": 22, "zone": zone, "range": "10.20.0.0/16"});
    let a = |port: u16| json!({"op": "+", "host": "a.x.example", "port": port, "zone": "trusted"});
    assert_eq!(v[0]["waiting"]["changes"], json!([db("sandbox")]));
    assert_eq!(
        v[1]["waiting"]["changes"],
        json!([db("trusted"), a(80), a(443)])
    );
    assert_eq!(v[1]["waiting"]["opens"], json!(2));
    for line in [
        "rules sandbox    + db.example in 10.20.0.0/16 22\n",
        "rules trusted    + a.x.example 80 443\n",
        "rules trusted    + db.example in 10.20.0.0/16 22\n",
    ] {
        assert!(text.contains(line), "{line}\n--\n{text}");
    }
}

#[test]
fn status_marks_what_changes_besides_hosts_and_reads_the_persons_ceiling() {
    let h = Host::new("versions-marks");
    let forge = "name: shop\nallow_domains: [github.com, api.github.com]\nforges: [{host: github.com, repos: [{name: o/r}]}]\n";
    std::fs::write(h.file(), forge).unwrap();
    h.settings("[ceiling]\ndeny_domains = [\"api.github.com\"]\n");
    h.approve();
    // the forge goes: under this ceiling github.com was closed with it, and opens
    let plain = "name: shop\nallow_domains: [github.com, api.github.com]\ngit_signing: true\n";
    std::fs::write(h.file(), plain).unwrap();
    let (v, text) = versions(&h);
    for z in v.as_array().unwrap() {
        let w = &z["waiting"];
        let zone = z["zone"].as_str().unwrap();
        let gh = |port: u16| json!({"op": "+", "host": "github.com", "port": port, "zone": zone});
        assert_eq!(w["changes"], json!([gh(80), gh(443)]), "{w}");
        assert_eq!(w["changed"], json!(["git_signing", "repos"]), "{w}");
    }
    assert!(
        text.contains(" opens 1 closes 0 changed git_signing repos\n"),
        "{text}"
    );
}

#[test]
fn a_waiting_version_with_a_key_the_gateway_does_not_have_yet_still_has_its_change() {
    let h = Host::new("versions-not-yet");
    h.approve();
    std::fs::write(
        h.file(),
        format!("{CONFIG}description: a shop\nallow_tcp: [\"git.example:22\"]\n"),
    )
    .unwrap();
    let (v, _) = versions(&h);
    for z in v.as_array().unwrap() {
        let zone = z["zone"].as_str().unwrap();
        let want = json!([{"op": "+", "host": "git.example", "port": 22, "zone": zone}]);
        assert_eq!(z["waiting"]["changes"], want, "{z}");
    }
}

/// `approve --history shop`: its exit code is 0, and its output.
fn history(h: &Host) -> String {
    let (code, out, err) = h.run(&["approve", "--history", "shop"]);
    assert_eq!(code, 0, "{out}{err}");
    out
}

/// The whole version of the `n`th approval of the history.
fn approved_version(h: &Host, n: usize) -> String {
    let history = std::fs::read_to_string(h.dir.join("approvals/history.jsonl")).unwrap();
    let line = history
        .lines()
        .filter(|l| l.contains("\"approved\""))
        .nth(n);
    let at: Value = serde_json::from_str(line.unwrap()).unwrap();
    at["sha256"].as_str().unwrap().into()
}

fn web(op: &str, host: &str, zone: &str) -> [Value; 2] {
    [80, 443].map(|port| json!({"op": op, "host": host, "port": port, "zone": zone}))
}

#[test]
fn the_first_approval_opens_all_it_has_and_the_history_says_so() {
    let h = Host::new("history-first");
    let (code, _, err) = h.run(&["approve", "--history", "shop"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("shop was never approved"), "{err}");
    let id = h.approve();
    let (v, _) = versions(&h);
    let pypi = |z| web("+", "pypi.org", z);
    assert_eq!(v[0]["approved"]["changes"], json!(pypi("sandbox")));
    let [d80, d443] = web("+", "deploy.example", "trusted");
    let [p80, p443] = pypi("trusted");
    assert_eq!(v[1]["approved"]["changes"], json!([d80, d443, p80, p443]));
    for z in v.as_array().unwrap() {
        assert!(z["approved"].get("unknown").is_none(), "{z}");
        assert!(z["approved"].get("changes_left_out").is_none(), "{z}");
    }
    let at = current_at(&h);
    assert_eq!(
        history(&h),
        format!(
            "approved {id} {at}\n  + pypi.org 80 sandbox\n  + pypi.org 443 sandbox\n  + deploy.example 80 trusted\n  + deploy.example 443 trusted\n  + pypi.org 80 trusted\n  + pypi.org 443 trusted\n"
        )
    );
    // another project's history is its own
    let (code, _, err) = h.run(&["approve", "--history", "other"]);
    assert_eq!(code, 1, "{err}");
    // and it takes nothing else
    let (code, _, _) = h.run(&["approve", "--history"]);
    assert_eq!(code, 2);
    let (code, _, _) = h.run(&["approve", "--history", "shop", "--withdraw"]);
    assert_eq!(code, 2);
    // withdrawn: still told, and not as approved
    let (code, out, err) = h.run(&["approve", "--withdraw"]);
    assert_eq!(code, 0, "{out}{err}");
    let out = history(&h);
    let first = format!("last     {id} {at}\n  + pypi.org 80 sandbox\n");
    assert!(out.starts_with(&first), "{out}");
    assert!(!out.contains("approved"), "{out}");
}

#[test]
fn an_earlier_version_keeps_what_it_changed_and_a_close_is_told() {
    let h = Host::new("history-close");
    let first = h.approve();
    let fewer = "name: shop\nallow_domains: [files.example]\ntrusted:\n  add: [deploy.example]\n";
    std::fs::write(h.file(), fewer).unwrap();
    let second = h.approve();
    // what waits is told first
    let wider = format!("{fewer}allow_tcp: [\"git.example:22\"]\n");
    std::fs::write(h.file(), wider).unwrap();
    let (v, _) = versions(&h);
    for z in v.as_array().unwrap() {
        let zone = z["zone"].as_str().unwrap();
        let [f80, f443] = web("+", "files.example", zone);
        let [p80, p443] = web("-", "pypi.org", zone);
        let a = &z["approved"];
        assert_eq!(a["changes"], json!([f80, f443, p80, p443]), "{z}");
        assert_eq!((&a["opens"], &a["closes"]), (&json!(1), &json!(1)), "{z}");
        let e = &z["earlier"][0];
        assert!(e["version"].as_str().unwrap().starts_with(&first));
        let mut opened: Vec<Value> = web("+", "pypi.org", zone).into();
        if zone == "trusted" {
            opened.splice(0..0, web("+", "deploy.example", zone));
        }
        assert_eq!(e["changes"], json!(opened), "{z}");
        assert!(e.get("rules").is_none(), "only the approved one: {e}");
    }
    let out = history(&h);
    let waiting = &v[0]["waiting"]["version"].as_str().unwrap()[..12];
    let want = format!(
        "waiting  {waiting}\n  + git.example 22 sandbox\n  + git.example 22 trusted\napproved {second} {}\n  + files.example 80 sandbox\n  + files.example 443 sandbox\n  - pypi.org 80 sandbox\n  - pypi.org 443 sandbox\n  + files.example 80 trusted\n  + files.example 443 trusted\n  - pypi.org 80 trusted\n  - pypi.org 443 trusted\nearlier  {first} {}\n  + pypi.org 80 sandbox\n",
        current_at(&h),
        approved_at(&h, 0)
    );
    assert!(out.starts_with(&want), "{want}\n--\n{out}");
}

#[test]
fn the_history_gives_a_private_range() {
    let h = Host::new("history-private");
    h.approve();
    let new = format!(
        "{CONFIG}allow_private:\n  - {{ host: db.example, range: 10.20.0.0/16, ports: [22] }}\n"
    );
    std::fs::write(h.file(), new).unwrap();
    h.approve();
    let (v, _) = versions(&h);
    let db = |zone: &str| json!({"op": "+", "host": "db.example", "port": 22, "zone": zone, "range": "10.20.0.0/16"});
    assert_eq!(v[0]["approved"]["changes"], json!([db("sandbox")]));
    assert_eq!(v[1]["approved"]["changes"], json!([db("trusted")]));
    let out = history(&h);
    let lines =
        "  + db.example 22 sandbox 10.20.0.0/16\n  + db.example 22 trusted 10.20.0.0/16\nearlier  ";
    assert!(out.contains(lines), "{lines}\n--\n{out}");
}

#[test]
fn a_version_whose_previous_copy_is_gone_says_so_and_broken_history_lines_are_counted() {
    let h = Host::new("history-gone");
    h.approve();
    std::fs::write(
        h.file(),
        format!("{CONFIG}allow_tcp: [\"git.example:22\"]\n"),
    )
    .unwrap();
    h.approve();
    let (old, new) = (approved_version(&h, 0), approved_version(&h, 1));
    let (old_at, new_at) = (approved_at(&h, 0), current_at(&h));
    std::fs::remove_file(
        h.dir
            .join("approvals/approved")
            .join(&old)
            .join("config.yml"),
    )
    .unwrap();
    // a cut-off line, one that is not text, and one far too long
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(h.dir.join("approvals/history.jsonl"))
        .unwrap();
    let long = format!("{{\"event\": \"{}\"}}\n", "x".repeat(200_000));
    let junk = [
        b"{\"at_unix\": 1, \"ev\n\xff\xfe\n".as_slice(),
        long.as_bytes(),
    ]
    .concat();
    f.write_all(&junk).unwrap();
    drop(f);
    let (v, _) = versions(&h);
    for z in v.as_array().unwrap() {
        let a = &z["approved"];
        assert_eq!(a["unknown"], json!("previous_missing"), "{a}");
        for k in ["opens", "closes", "changes"] {
            assert!(a.get(k).is_none(), "{k}: {a}");
        }
        // what it allows is its own copy's, which is there
        assert!(a["rules"].as_array().is_some_and(|r| !r.is_empty()), "{a}");
        let e = &z["earlier"][0];
        assert_eq!(e["version"], json!(old));
        assert_eq!(e["unknown"], json!("missing"), "{e}");
        assert_eq!(z["history_unreadable"], json!(3), "{z}");
    }
    let out = history(&h);
    let want = format!(
        "approved {} {}\n  not known: the version approved before it is gone\nearlier  {} {}\n  not known: its copy is gone\n3 lines of the history do not read\n",
        &new[..12],
        new_at,
        &old[..12],
        old_at
    );
    assert_eq!(out, want);
}

#[test]
fn the_changes_of_a_version_have_a_cap_and_a_count_of_the_rest() {
    let h = Host::new("history-cap");
    let many: Vec<String> = (0..120).map(|n| format!("h{n:03}.example")).collect();
    let text = format!("name: shop\nallow_domains: [{}]\n", many.join(", "));
    std::fs::write(h.file(), &text).unwrap();
    h.approve();
    // and what waits, with 60 more
    let more: Vec<String> = (120..180).map(|n| format!("h{n:03}.example")).collect();
    std::fs::write(
        h.file(),
        format!(
            "{text}allow_tcp: []\ntrusted:\n  add: [{}]\n",
            more.join(", ")
        ),
    )
    .unwrap();
    let (v, _) = versions(&h);
    for z in v.as_array().unwrap() {
        let a = &z["approved"];
        assert_eq!(a["opens"], json!(120), "{z}");
        assert_eq!(a["changes"].as_array().unwrap().len(), 100);
        assert_eq!(a["changes_left_out"], json!(140));
        assert_eq!(a["changes"][0]["host"], json!("h000.example"));
    }
    let w = &v[1]["waiting"];
    assert_eq!(w["opens"], json!(60), "{w}");
    assert_eq!(w["changes"].as_array().unwrap().len(), 100);
    assert_eq!(w["changes_left_out"], json!(20));
    assert!(v[0]["waiting"].get("changes_left_out").is_none());
    let out = history(&h);
    assert_eq!(out.matches("\n  and 280 more\n").count(), 1, "{out}");
    assert_eq!(out.matches("\n  and 20 more\n").count(), 1, "{out}");
    assert_eq!(out.lines().filter(|l| l.starts_with("  + ")).count(), 300);
}

#[test]
fn the_approved_version_lists_what_each_zone_allows_after_the_ceiling() {
    let h = Host::new("rules-list");
    let config = "name: shop\nallow_domains: [pypi.org, gist.example, .x.example, github.com, api.github.com]\nallow_tcp: [\"git.example:22\"]\nallow_private:\n  - { host: db.example, range: 10.20.0.0/16, ports: [22, 443] }\nforges: [{host: github.com, log_hosts: [.logs.example], repos: [{name: o/r}]}]\ntrusted:\n  add: [deploy.example]\n  remove: [pypi.org, a.x.example]\n";
    std::fs::write(h.file(), config).unwrap();
    h.settings("[ceiling]\ndeny_domains = [\"gist.example\", \"b.x.example\"]\n");
    h.approve();
    let (v, _) = versions(&h);
    let domain = |host: &str| json!({"kind": "domain", "host": host});
    let db = |port: u16| json!({"kind": "private", "host": "db.example", "port": port, "range": "10.20.0.0/16"});
    let git = json!({"kind": "tcp", "host": "git.example", "port": 22});
    // a wildcard says which names are taken out of it, here
    let x = |except: &[&str]| json!({"kind": "domain", "host": ".x.example", "except": except});
    let logs = json!({"kind": "domain", "host": ".logs.example", "port": 443});
    let gh = [domain("api.github.com"), domain("github.com")];
    let mut sandbox = vec![
        db(22),
        db(443),
        git.clone(),
        logs.clone(),
        x(&["b.x.example"]),
    ];
    sandbox.extend(gh.clone());
    sandbox.push(domain("pypi.org"));
    assert_eq!(v[0]["approved"]["rules"], json!(sandbox));
    let mut trusted = vec![db(22), db(443), git, logs];
    trusted.push(x(&["a.x.example", "b.x.example"]));
    trusted.extend([gh[0].clone(), domain("deploy.example"), gh[1].clone()]);
    assert_eq!(v[1]["approved"]["rules"], json!(trusted));
    assert!(v[0]["approved"].get("rules_left_out").is_none());

    // a forge's host that the ceiling closes with the forge is taken out of a wildcard
    let forge = "name: shop\nallow_domains: [.github.com]\nforges: [{host: github.com, repos: [{name: o/r}]}]\n";
    std::fs::write(h.file(), forge).unwrap();
    h.settings("[ceiling]\ndeny_domains = [\"api.github.com\"]\n");
    h.approve();
    let (v, _) = versions(&h);
    let cut = json!([{"kind": "domain", "host": ".github.com", "except": ["api.github.com", "github.com"]}]);
    for z in v.as_array().unwrap() {
        assert_eq!(z["approved"]["rules"], cut, "{}", z["zone"]);
    }

    // the cap
    let many: Vec<String> = (0..250).map(|n| format!("h{n:03}.example")).collect();
    std::fs::write(
        h.file(),
        format!("name: shop\nallow_domains: [{}]\n", many.join(", ")),
    )
    .unwrap();
    h.settings("");
    h.approve();
    let (v, _) = versions(&h);
    for z in v.as_array().unwrap() {
        let a = &z["approved"];
        assert_eq!(a["rules"].as_array().unwrap().len(), 200, "{}", z["zone"]);
        assert_eq!(a["rules_left_out"], json!(50));
        assert_eq!(a["rules"][199], domain("h199.example"));
    }
}

#[test]
fn a_version_after_a_history_line_that_does_not_read_is_not_taken_for_the_first() {
    let h = Host::new("history-torn");
    std::fs::create_dir_all(h.dir.join("approvals")).unwrap();
    // an approval of this project may have been on it
    std::fs::write(
        h.dir.join("approvals/history.jsonl"),
        b"{\"at_unix\": 1, \"eve\n",
    )
    .unwrap();
    h.approve();
    let (v, _) = versions(&h);
    for z in v.as_array().unwrap() {
        let a = &z["approved"];
        assert_eq!(a["unknown"], json!("previous_not_in_history"), "{a}");
        assert!(
            a.get("opens").is_none() && a.get("changes").is_none(),
            "{a}"
        );
    }
    // and one between two approvals
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(h.dir.join("approvals/history.jsonl"))
        .unwrap();
    f.write_all(b"\xff\n").unwrap();
    drop(f);
    std::fs::write(
        h.file(),
        format!("{CONFIG}allow_tcp: [\"git.example:22\"]\n"),
    )
    .unwrap();
    h.approve();
    let (v, _) = versions(&h);
    for z in v.as_array().unwrap() {
        assert_eq!(
            z["approved"]["unknown"],
            json!("previous_not_in_history"),
            "{z}"
        );
        assert_eq!(
            z["earlier"][0]["unknown"],
            json!("previous_not_in_history"),
            "{z}"
        );
        assert_eq!(z["history_unreadable"], json!(2), "{z}");
    }
    let out = history(&h);
    assert_eq!(
        out.matches("\n  not known: a line of the history before it does not read\n")
            .count(),
        2,
        "{out}"
    );
}

#[test]
fn a_cap_leaves_private_ranges_and_openings_in_before_closings() {
    let h = Host::new("history-cap-order");
    h.approve();
    let many: Vec<String> = (0..60).map(|n| format!("h{n:03}.example")).collect();
    let text = format!(
        "name: shop\nallow_domains: [{}]\nallow_private:\n  - {{ host: db.example, range: 10.20.0.0/16, ports: [22] }}\ntrusted:\n  add: [deploy.example]\n",
        many.join(", ")
    );
    std::fs::write(h.file(), text).unwrap();
    let (v, _) = versions(&h);
    for z in v.as_array().unwrap() {
        let w = &z["waiting"];
        let c = w["changes"].as_array().unwrap();
        assert_eq!(c.len(), 100, "{z}");
        // 1 private, 120 opening, 2 closing
        assert_eq!(w["changes_left_out"], json!(23), "{z}");
        assert_eq!(c[0]["host"], json!("db.example"), "{z}");
        assert_eq!(c[0]["range"], json!("10.20.0.0/16"), "{z}");
        assert!(
            c[1..]
                .iter()
                .all(|i| i["op"] == "+" && i.get("range").is_none()),
            "{z}"
        );
        assert_eq!(c[1]["host"], json!("h000.example"), "{z}");
    }
}

#[test]
fn after_a_withdrawal_a_copy_with_keys_the_gateway_does_not_have_yet_still_reads() {
    let h = Host::new("history-keys");
    h.world.lock().unwrap().check["others_keys"] = json!([
        {"key": "name", "shown": "name", "callers": false},
        {"key": "description", "shown": "description", "callers": false}
    ]);
    std::fs::write(h.file(), format!("{CONFIG}description: a shop\n")).unwrap();
    h.approve();
    let c: Value =
        serde_json::from_slice(&std::fs::read(h.dir.join("approvals/current.json")).unwrap())
            .unwrap();
    assert_eq!(c["caller_keys"], json!(["name", "description"]));
    let with_keys = history(&h);
    assert!(
        with_keys.contains("  + pypi.org 80 sandbox\n"),
        "{with_keys}"
    );
    let (code, out, err) = h.run(&["approve", "--withdraw"]);
    assert_eq!(code, 0, "{out}{err}");
    // without current.json, and so without its keys: the same changes
    let out = history(&h);
    assert_eq!(out, with_keys.replacen("approved", "last    ", 1));
}

/// The waiting version's `warnings` of `status --json`, and `rules.proxy`.
fn warnings(h: &Host) -> (Vec<Value>, Value) {
    let (code, out, err) = h.run(&["status", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let zones = v["rules"]["versions"].as_array().unwrap().clone();
    let w = &zones[0]["waiting"];
    assert!(w.is_object(), "{v}");
    // the same in each zone
    assert!(
        zones
            .iter()
            .all(|z| z["waiting"]["warnings"] == w["warnings"]),
        "{v}"
    );
    // known: there, also when empty
    let list = w["warnings"].as_array().cloned().unwrap();
    (list, v["rules"]["proxy"].clone())
}

/// Approved first: a forge that can push, and nothing to warn of.
const FORGED: &str = "name: shop\nallow_domains: [pypi.org, github.com, api.github.com]\nforges:\n  - host: github.com\n    repos: [{name: o/a, mode: read-write, push: [a], bases: [main]REPO}]\n";

fn forged(repo: &str, rest: &str) -> String {
    format!("{}{rest}", FORGED.replace("REPO", repo))
}

fn warned() -> String {
    let rest = "allow_private:\n  - host: git.corp.example\n    range: 10.20.0.0/16\ntrusted:\n  add: [.cloud.example]\ngit_signing: true\n";
    forged(", permissions: {allow: [pr:merge]}", rest)
}

#[test]
fn status_gives_the_warnings_approve_shows_before_its_question_in_its_order() {
    let h = with_proxy("warnings");
    h.world.lock().unwrap().real_check = true;
    std::fs::write(h.file(), forged("", "")).unwrap();
    h.approve();
    std::fs::write(h.file(), warned()).unwrap();
    let (list, proxy) = warnings(&h);
    assert_eq!(proxy, json!(true));
    let kinds: Vec<&str> = list.iter().map(|w| w["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        [
            "private_harm",
            "forge_harm",
            "git_signing_later",
            "proxy_wildcard"
        ],
        "{list:?}"
    );
    same_as_terminal(&h, &list);
    assert!(
        list[1]["lines"].to_string().contains("pr:merge"),
        "{list:?}"
    );
    assert!(
        list[3]["text"]
            .as_str()
            .unwrap()
            .starts_with("behind a wildcard:"),
        "{list:?}"
    );
}

/// `approve` at a terminal says `list` directly before its question, in its order, and the lines
/// each stands for are on its screen.
fn same_as_terminal(h: &Host, list: &[Value]) {
    let applied = h.applied();
    let args = ["approve", "shop", "--file", &h.file()];
    let (code, screen) = h.at_terminal(&args, "", "n\n");
    assert_eq!((code, h.applied()), (1, applied), "{screen}");
    let question = screen.find("[y/N] ").unwrap();
    // after the review, which ends with an empty line
    let mut at = screen[..question].rfind("\n\n").unwrap();
    for w in list {
        let text = w["text"].as_str().unwrap();
        let found = screen[at..question].find(text);
        let found = found.unwrap_or_else(|| panic!("{text}\n--\n{screen}"));
        at += found + text.len();
        // the lines it stands for are on the screen as they are in the JSON
        let lines: Vec<&str> = w["lines"]
            .as_array()
            .map(|l| l.iter().map(|l| l.as_str().unwrap()).collect())
            .unwrap_or_default();
        if !lines.is_empty() {
            let block = format!("\n{}\n", lines.join("\n"));
            assert!(screen.contains(&block), "{block}\n--\n{screen}");
        }
    }
    // and nothing else that warns
    let before = screen[..question].rfind("\n\n").unwrap();
    for word in [
        "can do harm",
        "opens later",
        "behind a wildcard",
        "no longer keep",
    ] {
        let said = list
            .iter()
            .any(|w| w["text"].as_str().unwrap().contains(word));
        let shown = screen[before..question].contains(word);
        assert_eq!(shown, said, "{word}\n--\n{screen}");
    }
}

fn kinds_of(list: &[Value]) -> Vec<&str> {
    list.iter().map(|w| w["kind"].as_str().unwrap()).collect()
}

#[test]
fn approved_and_not_in_force_the_warnings_are_of_all_of_the_file_as_at_the_terminal() {
    let h = with_proxy("warnings-closed");
    h.world.lock().unwrap().real_check = true;
    let base = forged(
        ", permissions: {allow: [pr:merge]}",
        "allow_private:\n  - host: git.corp.example\n    range: 10.20.0.0/16\n",
    );
    std::fs::write(h.file(), &base).unwrap();
    h.approve();
    std::fs::write(
        h.file(),
        format!("{base}trusted:\n  add: [deploy.example]\n"),
    )
    .unwrap();
    // in force: against the approved version, which has them already
    let (list, _) = warnings(&h);
    assert_eq!(list, Vec::<Value>::new());
    same_as_terminal(&h, &list);
    // one of the two zones lost its rules: all of the file opens
    h.world.lock().unwrap().tenants.pop();
    let (list, _) = warnings(&h);
    assert_eq!(kinds_of(&list), ["private_harm", "forge_harm"], "{list:?}");
    same_as_terminal(&h, &list);
}

#[test]
fn what_the_settings_no_longer_keep_closed_comes_first_as_at_the_terminal() {
    let h = with_proxy("warnings-limits");
    h.world.lock().unwrap().real_check = true;
    h.settings(&format!("{PROXY}[ceiling]\ndeny_private = true\n"));
    std::fs::write(h.file(), forged("", "")).unwrap();
    h.approve();
    h.settings(PROXY);
    let rest = "trusted:\n  add: [.cloud.example]\n";
    std::fs::write(h.file(), forged("", rest)).unwrap();
    let (list, _) = warnings(&h);
    assert_eq!(
        kinds_of(&list),
        ["limits_gone", "proxy_wildcard"],
        "{list:?}"
    );
    assert!(
        list[0]["text"]
            .as_str()
            .unwrap()
            .contains("hosts at private addresses"),
        "{list:?}"
    );
    same_as_terminal(&h, &list);
}

#[test]
fn each_warning_comes_only_with_its_cause_and_the_proxy_flag_follows_the_settings() {
    let h = with_proxy("warnings-each");
    h.world.lock().unwrap().real_check = true;
    std::fs::write(h.file(), forged("", "")).unwrap();
    h.approve();
    let kinds = |h: &Host| -> Vec<String> {
        let (list, _) = warnings(h);
        list.iter()
            .map(|w| w["kind"].as_str().unwrap().to_string())
            .collect()
    };
    let merge = ", permissions: {allow: [pr:merge]}";
    for (repo, rest, want) in [
        (
            "",
            "allow_private:\n  - host: git.corp.example\n    range: 10.20.0.0/16\n",
            vec!["private_harm"],
        ),
        (merge, "", vec!["forge_harm"]),
        ("", "git_signing: true\n", vec!["git_signing_later"]),
        (
            "",
            "trusted:\n  add: [.cloud.example]\n",
            vec!["proxy_wildcard"],
        ),
        ("", "trusted:\n  add: [deploy.example]\n", vec![]),
    ] {
        std::fs::write(h.file(), forged(repo, rest)).unwrap();
        assert_eq!(kinds(&h), want, "{repo} {rest}");
    }
    // the same wildcard without a proxy, and a key for signatures: nothing to warn of
    h.settings("[git_signing]\nkey = \"SHA256:eomEJOdcUphRs8qyRec1VM8LWI4HNJSgtt4BzZOoi1k\"\n");
    let rest = "trusted:\n  add: [.cloud.example]\ngit_signing: true\n";
    std::fs::write(h.file(), forged("", rest)).unwrap();
    let (list, proxy) = warnings(&h);
    assert_eq!((list, proxy), (vec![], json!(false)));
    // a host config that does not read: whether there is a proxy is not known
    #[cfg(target_os = "linux")]
    {
        let db = rusqlite::Connection::open(h.dir.join("state.sqlite3")).unwrap();
        db.execute(
            "INSERT OR REPLACE INTO config (key, value, changed) VALUES ('proxy.url', '3', 0)",
            [],
        )
        .unwrap();
        drop(db);
        let (code, out, err) = h.run(&["status", "--json"]);
        assert_eq!(code, 0, "{out}{err}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["rules"].get("proxy").is_none(), "{v}");
    }
}

const PINNED: &str =
    "FROM debian@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";

impl Host {
    fn dockerfile(&self, t: &str) {
        std::fs::write(self.dir.join("trusted.Dockerfile"), t).unwrap();
    }

    /// `--id <64> --trusted-id <64>` as the look without a terminal prints them.
    fn ids(&self) -> (String, String) {
        let (_, _, err) = self.run(&["approve", "shop", "--file", &self.file()]);
        let w: Vec<&str> = err.split_whitespace().collect();
        let after = |f: &str| {
            let i = w
                .iter()
                .position(|x| *x == f)
                .unwrap_or_else(|| panic!("{err}"));
            w[i + 1].to_string()
        };
        (after("--id"), after("--trusted-id"))
    }

    fn current(&self) -> Value {
        let b = std::fs::read(self.dir.join("approvals/current.json")).unwrap();
        serde_json::from_slice(&b).unwrap()
    }
}

fn sha256(b: &str) -> String {
    sekimore_vm_approve::store::sha256_hex(b.as_bytes())
}

/// The trusted Dockerfile beside the rules is shown with them, and its version is bound into
/// the approval: each of the two ids counts.
#[test]
fn the_trusted_dockerfile_is_shown_and_approved_with_the_rules() {
    let h = Host::new("df-approve");
    let v1 = format!("{PINNED}RUN apt-get install -y \\\n  git\n");
    h.dockerfile(&v1);
    let (code, out, err) = h.run(&["approve", "shop", "--file", &h.file()]);
    assert_eq!(code, 1, "{out}{err}");
    let (id, tid) = (sha256(CONFIG), sha256(&v1));
    let path = h.dir.join("trusted.Dockerfile");
    let shown = format!(
        "trusted  {} {}, new:\n       1 {PINNED}       2 RUN apt-get install -y \\\n       3   git\n",
        path.display(),
        &tid[..12]
    );
    assert!(out.contains(&shown), "{out}");
    assert!(
        out.contains("trusted gets a Dockerfile: after sekimore-vm build trusted, what it installs runs in trusted, with trusted's network and secrets\n"),
        "{out}"
    );
    assert!(
        err.trim_end()
            .ends_with(&format!("--id {id} --trusted-id {tid}")),
        "{err}"
    );
    // the rules' id alone, or another Dockerfile's, approves nothing
    let f = h.file();
    let (code, _, err) = h.run(&["approve", "shop", "--file", &f, "--id", &id]);
    assert_eq!(code, 1);
    assert!(
        err.contains(&format!(
            "trusted.Dockerfile is version {tid}, not the one given (--trusted-id"
        )),
        "{err}"
    );
    let (code, _, err) = h.run(&[
        "approve",
        "shop",
        "--file",
        &f,
        "--id",
        &id,
        "--trusted-id",
        &id,
    ]);
    assert_eq!(code, 1, "{err}");
    let (code, _, err) = h.run(&["approve", "shop", "--file", &f, "--trusted-id", &tid]);
    assert_eq!(code, 1);
    assert!(err.contains("--trusted-id goes with --id"), "{err}");
    assert_eq!(h.applied(), 0);
    assert!(!h.dir.join("approvals/current.json").exists());

    let (code, out, err) = h.run(&[
        "approve",
        "shop",
        "--file",
        &f,
        "--id",
        &id,
        "--trusted-id",
        &tid,
    ]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("build trusted from it: sekimore-vm build trusted\n"),
        "{out}"
    );
    assert_eq!(h.current()["trusted_dockerfile"], tid.as_str());
    let copy = h
        .dir
        .join("approvals/trusted")
        .join(&tid)
        .join("Dockerfile");
    assert_eq!(std::fs::read_to_string(copy).unwrap(), v1);
    let history = std::fs::read_to_string(h.dir.join("approvals/history.jsonl")).unwrap();
    assert!(
        history.contains(&format!("\"trusted_dockerfile\":\"{tid}\"")),
        "{history}"
    );
    let (_, out, _) = h.run(&["status"]);
    assert!(
        out.contains(&format!(
            "rules  trusted from trusted.Dockerfile {} approved\n",
            &tid[..12]
        )),
        "{out}"
    );
    assert!(!out.contains("waits for you"), "{out}");
    // the same again: nothing to warn of, and no question of the file
    let (_, out, _) = h.run(&["approve", "shop", "--file", &f]);
    assert!(
        out.contains(&format!("{}, the approved one\n", &tid[..12])),
        "{out}"
    );
    assert!(
        !out.contains("trusted gets") && !out.contains("trusted's Dockerfile"),
        "{out}"
    );
    // no file, and no id for one
    std::fs::remove_file(&path).unwrap();
    let (code, _, err) = h.run(&[
        "approve",
        "shop",
        "--file",
        &f,
        "--id",
        &id,
        "--trusted-id",
        &tid,
    ]);
    assert_eq!(code, 1);
    assert!(
        err.contains("there is no trusted.Dockerfile beside the file"),
        "{err}"
    );
    assert!(h.world.lock().unwrap().builds.is_empty());
}

/// A file that differs from the approved one waits, in `status` and in `status --json`, also when
/// the rules are the approved ones; `approve` shows the lines that changed.
#[test]
fn a_changed_trusted_dockerfile_waits() {
    let h = Host::new("df-waits");
    let v1 = format!("{PINNED}RUN echo one\nUSER 1000\n");
    h.dockerfile(&v1);
    let (id, tid) = h.ids();
    let f = h.file();
    let (code, _, err) = h.run(&[
        "approve",
        "shop",
        "--file",
        &f,
        "--id",
        &id,
        "--trusted-id",
        &tid,
    ]);
    assert_eq!(code, 0, "{err}");
    let v2 = format!("{PINNED}RUN echo two\nUSER 1000\n");
    h.dockerfile(&v2);
    let t2 = sha256(&v2);
    let (_, out, _) = h.run(&["status"]);
    assert!(
        out.contains(&format!(
            "rules  trusted.Dockerfile {} waits for you: sekimore-vm approve shop\n",
            &t2[..12]
        )),
        "{out}"
    );
    let (code, out, _) = h.run(&["status", "--json"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    let r = &v["rules"];
    assert!(
        r["waiting"].is_null(),
        "the rules are the approved ones: {r}"
    );
    assert_eq!(r["trusted_dockerfile"], tid.as_str());
    assert_eq!(
        r["trusted_dockerfile_waiting"],
        json!({"sha256": t2, "changed": true})
    );
    let zone = |z: &str| {
        r["versions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["zone"] == z)
            .unwrap()
            .clone()
    };
    let (t, sb) = (zone("trusted"), zone("sandbox"));
    assert_eq!(
        t["waiting"]["trusted_dockerfile"],
        json!({"sha256": t2, "changed": true})
    );
    assert_eq!(t["waiting"]["version"], id.as_str());
    assert_eq!(t["approved"]["trusted_dockerfile"], tid.as_str());
    assert!(sb["waiting"]["trusted_dockerfile"].is_null(), "{sb}");
    assert!(sb["approved"]["trusted_dockerfile"].is_null(), "{sb}");
    let kinds: Vec<&Value> = t["waiting"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| &w["kind"])
        .collect();
    assert_eq!(kinds, [&json!("trusted_image")], "{t}");
    assert_eq!(
        t["waiting"]["warnings"][0]["text"],
        "trusted's Dockerfile changes: after sekimore-vm build trusted, what it installs runs in trusted, with trusted's network and secrets"
    );
    // the terminal says the same, and shows only what changed
    let (_, out, _) = h.run(&["approve", "shop", "--file", &f]);
    let shown = format!(
        "{}, against the approved {}:\n  -    2 RUN echo one\n  +    2 RUN echo two\n",
        &t2[..12],
        &tid[..12]
    );
    assert!(out.contains(&shown), "{out}");
    assert!(out.contains("trusted's Dockerfile changes: "), "{out}");
    // gone: that waits too
    std::fs::remove_file(h.dir.join("trusted.Dockerfile")).unwrap();
    let (_, out, _) = h.run(&["status", "--json"]);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        v["rules"]["trusted_dockerfile_waiting"],
        json!({"changed": true, "removed": true})
    );
    let (_, out, _) = h.run(&["status"]);
    assert!(out.contains("rules  trusted.Dockerfile is gone; trusted keeps the approved one until you approve: sekimore-vm approve shop\n"), "{out}");
    let (_, out, _) = h.run(&["approve", "shop", "--file", &f]);
    assert!(
        out.contains(&format!(
            "trusted  no trusted.Dockerfile beside the file: the approved one ({}) goes\n",
            &tid[..12]
        )),
        "{out}"
    );
    assert!(out.contains("trusted's Dockerfile goes: trusted is the image's own container again after the next down and up\n"), "{out}");
}

/// What cannot be approved is refused before anything is asked, with its line.
#[test]
fn a_trusted_dockerfile_without_digests_or_as_a_link_is_refused() {
    let h = Host::new("df-refused");
    h.dockerfile("FROM debian:trixie\nCOPY . /src\n");
    let (code, out, err) = h.run(&["approve", "shop", "--file", &h.file()]);
    assert_eq!(code, 1, "{out}");
    let path = h.dir.join("trusted.Dockerfile");
    assert!(
        err.contains(&format!(
            "{} cannot be approved:\nline 1: FROM debian:trixie: name the image by its digest, as <name>@sha256:<64 hex digits>\nline 2: COPY .: a file of the project's folder, and a build has the Dockerfile alone\n",
            path.display()
        )),
        "{err}"
    );
    assert!(h.world.lock().unwrap().checks.is_empty());
    std::fs::remove_file(&path).unwrap();
    let real = h.dir.join("real.Dockerfile");
    std::fs::write(&real, PINNED).unwrap();
    std::os::unix::fs::symlink(&real, &path).unwrap();
    let (code, _, err) = h.run(&["approve", "shop", "--file", &h.file()]);
    assert_eq!(code, 1);
    assert!(
        err.contains(&format!("{}: a link, not a file", path.display())),
        "{err}"
    );
    assert!(!h.dir.join("approvals/current.json").exists());
}

/// A withdrawal, or an approval without the file or with another, makes the image's own trusted
/// wait while the zone VM runs; and every start tells the zone VM what is approved before the
/// containers are waited for, so that a trusted built from another Dockerfile is never started.
#[test]
fn without_the_approved_dockerfile_trusted_is_the_images_own() {
    let h = Host::new("df-back");
    let f = h.file();
    let builds = |h: &Host| h.world.lock().unwrap().builds.clone();
    let tr = |v: Value| ("trusted".to_string(), v);
    h.dockerfile(PINNED);
    let (id, tid) = h.ids();
    let both = [
        "approve",
        "shop",
        "--file",
        &f,
        "--id",
        &id,
        "--trusted-id",
        &tid,
    ];
    let (code, _, err) = h.run(&both);
    assert_eq!(code, 0, "{err}");
    assert!(builds(&h).is_empty());
    // a start: the zone VM hears which Dockerfile is approved, before the wait
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        builds(&h),
        [tr(
            json!({"args": [], "log": false, "start": true, "approved": tid})
        )]
    );
    assert_eq!(h.world.lock().unwrap().waited, [1], "told before the wait");
    let (code, out, err) = h.run(&["approve", "shop", "--withdraw"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.ends_with("trusted: the image's own trusted is ready: trusted uses it from its next start on. It is taken at the next sekimore-vm down and up\n"),
        "{out}"
    );
    assert_eq!(
        builds(&h)[1],
        tr(json!({"args": [], "log": false, "image": true}))
    );
    // withdrawn while the zone VM does not run: its next start is told that nothing is approved
    let (code, _, err) = h.run(&both);
    assert_eq!(code, 0, "{err}");
    h.world.lock().unwrap().zone_stopped = true;
    let (code, out, err) = h.run(&["approve", "shop", "--withdraw"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.ends_with("trusted is the image's own container from the next up on\n"),
        "{out}"
    );
    assert_eq!(builds(&h).len(), 2);
    {
        let mut w = h.world.lock().unwrap();
        w.zone_stopped = false;
        w.start_says =
            Some("the image's own trusted: no Dockerfile of it is approved, or another one, now");
    }
    let (code, _, err) = h.run(&["up"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        builds(&h)[2],
        tr(json!({"args": [], "log": false, "start": true}))
    );
    assert!(
        err.contains("sekimore-vm: up: trusted: the image's own trusted: no Dockerfile of it is approved, or another one, now\n"),
        "{err}"
    );
    // another Dockerfile approved: the one built from the first is not taken again either
    h.world.lock().unwrap().start_says = None;
    let (code, _, err) = h.run(&both);
    assert_eq!(code, 0, "{err}");
    h.dockerfile(&format!("{PINNED}USER 1000\n"));
    let (id2, tid2) = h.ids();
    let other = [
        "approve",
        "shop",
        "--file",
        &f,
        "--id",
        &id2,
        "--trusted-id",
        &tid2,
    ];
    let (code, out, err) = h.run(&other);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("It is taken at the next sekimore-vm down and up\n"),
        "{out}"
    );
    assert!(
        out.contains("build trusted from it: sekimore-vm build trusted\n"),
        "{out}"
    );
    assert_eq!(builds(&h).last().unwrap().1["image"], true);
    // the same one again: nothing
    let n = builds(&h).len();
    let (code, _, _) = h.run(&other);
    assert_eq!(code, 0);
    assert_eq!(builds(&h).len(), n);
}

// `approve --json`, for a client without a terminal (Issue #247)

/// What the terminal prints before its question, as `approve` lays it out, from the JSON look.
fn terminal_of(v: &Value) -> String {
    let s = |k: &str| v[k].as_str().unwrap().to_string();
    let strs = |x: &Value| -> Vec<String> {
        x.as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect()
    };
    let mut t = format!(
        "project {}  {}\nzones   {}\nversion {}\nnow     {}\n",
        s("project"),
        s("file"),
        strs(&v["zones"]).join(", "),
        &s("version")[..12],
        s("now")
    );
    if let Some(p) = v["others_go"].as_str() {
        t += &format!("        the rules of {p} go\n");
    }
    if let Some(e) = v["damaged"].as_str() {
        t += &format!("        all of the file counts as new: {e}\n");
    }
    t += &format!("{}\n\n", s("settings"));
    for l in strs(&v["lines"]) {
        t += &format!("{l}\n");
    }
    if v["together"] == true {
        t += "each rule for a forge by itself: --all\n";
    }
    t += "\n";
    if !v["dockerfile"].is_null() {
        for l in strs(&v["dockerfile"]["lines"]) {
            t += &format!("{l}\n");
        }
        t += "\n";
    }
    let kind = |k: &str| -> String {
        v["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["kind"] == k)
            .map(|w| format!("{}\n", w["text"].as_str().unwrap()))
            .collect()
    };
    t += &kind("limits_gone");
    if let Some(a) = v["again"].as_str() {
        t += &format!("{a}\n");
    }
    t += &format!("{}\n", s("count"));
    t += &kind("proxy_wildcard");
    t += &kind("trusted_image");
    t
}

impl Host {
    /// The look without a terminal and `--json`'s, of the same file: the JSON, whose every part
    /// is what the terminal printed, and which changed nothing.
    fn look_json(&self, args: &[&str]) -> Value {
        let (applied, current) = (self.applied(), self.current_bytes());
        let (code, term, err) = self.run(args);
        assert_eq!(code, 1, "{term}{err}");
        let mut with = args.to_vec();
        with.push("--json");
        let (code, out, err2) = self.run(&with);
        assert_eq!((code, err2.as_str()), (0, ""), "{out}");
        assert_eq!(out.lines().count(), 1, "{out}");
        println!("{} --json:\n{out}", args.join(" "));
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(terminal_of(&v), term, "{v:#}");
        assert!(
            err.trim_end().ends_with(&format!(
                "To approve this version: {}",
                v["command"].as_str().unwrap()
            )),
            "{err}\n{v:#}"
        );
        assert_eq!(v["version"].as_str().unwrap().len(), 64, "{v}");
        assert_eq!((self.applied(), self.current_bytes()), (applied, current));
        v
    }

    fn current_bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.dir.join("approvals/current.json")).ok()
    }
}

#[test]
fn approve_json_gives_what_the_terminal_shows_of_a_first_approval() {
    let h = Host::new("json-first");
    let f = h.file();
    let v = h.look_json(&["approve", "shop", "--file", &f]);
    assert_eq!(v["project"], "shop");
    assert_eq!(v["file"], f);
    assert_eq!(v["zones"], json!(["sandbox", "trusted"]));
    assert_eq!(v["version"], sha256(CONFIG));
    assert_eq!(v["trusted_id"], Value::Null);
    assert_eq!(v["now"], "sandbox closed, trusted closed");
    assert_eq!(v["others_go"], Value::Null);
    assert_eq!(v["dockerfile"], Value::Null);
    assert!(
        v["lines"]
            .as_array()
            .unwrap()
            .contains(&json!("  both zones  allow_domains  pypi.org  (line 3)")),
        "{v:#}"
    );
    assert_eq!(
        v["command"],
        format!(
            "sekimore-vm approve shop --file {f} --id {}",
            sha256(CONFIG)
        )
    );
    // a --trusted-id alone is refused as without --json
    let (code, out, err) = h.run(&[
        "approve",
        "shop",
        "--file",
        &f,
        "--json",
        "--trusted-id",
        &sha256(CONFIG),
    ]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("--trusted-id goes with --id"), "{err}");

    // then the id it gave approves, and stdout is the result alone
    let id = v["version"].as_str().unwrap();
    let (code, out, err) = h.run(&["approve", "shop", "--file", &f, "--id", id, "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    println!("approve --id --json:\n{out}");
    assert_eq!(out.lines().count(), 1, "{out}");
    let r: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(r, json!({"approved": id, "in_force": true, "error": null}));
    assert!(
        err.contains("withdraw it: sekimore-vm approve shop --withdraw"),
        "{err}"
    );
    assert_eq!(h.applied(), 2);
}

#[test]
fn approve_json_gives_a_change_and_the_approved_version_that_is_not_in_force() {
    let h = Host::new("json-change");
    let id = h.approve();
    std::fs::write(h.file(), format!("{CONFIG}# wider\n")).unwrap();
    h.world.lock().unwrap().check["changes"] = json!({"opens": true, "removed": [], "added": [
        {"key": "allow_domains", "entry": "wider.example", "effect": "opens"}]});
    let f = h.file();
    let v = h.look_json(&["approve", "shop", "--file", &f]);
    assert_eq!(v["now"], format!("sandbox shop {id}, trusted shop {id}"));
    assert_eq!(v["again"], Value::Null);
    // as the terminal: without --file, the approved file, and the command without it
    let v = h.look_json(&["approve", "shop"]);
    assert!(
        v["command"]
            .as_str()
            .unwrap()
            .starts_with("sekimore-vm approve shop --id "),
        "{v}"
    );
    // one zone lost its rules: all of the file, and the line that says so
    h.world.lock().unwrap().tenants.pop();
    let v = h.look_json(&["approve", "shop"]);
    assert!(
        v["again"].as_str().unwrap().starts_with(&format!(
            "not the version you approved ({id}, not in force now)"
        )),
        "{v:#}"
    );
    assert!(v["now"].as_str().unwrap().contains("not in force"), "{v}");
}

#[test]
fn approve_json_gives_the_trusted_dockerfile_and_both_ids() {
    let h = Host::new("json-df");
    let df = format!("{PINNED}RUN true\n");
    h.dockerfile(&df);
    let f = h.file();
    let v = h.look_json(&["approve", "shop", "--file", &f]);
    let (id, tid) = (sha256(CONFIG), sha256(&df));
    assert_eq!(v["trusted_id"], tid);
    let path = h.dir.join("trusted.Dockerfile").display().to_string();
    assert_eq!(v["dockerfile"]["path"], path);
    assert_eq!(
        v["dockerfile"]["lines"],
        json!([
            format!("trusted  {path} {}, new:", &tid[..12]),
            format!("       1 {}", PINNED.trim_end()),
            "       2 RUN true"
        ])
    );
    assert!(
        v["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kind"] == "trusted_image"),
        "{v:#}"
    );
    assert_eq!(
        v["command"],
        format!("sekimore-vm approve shop --file {f} --id {id} --trusted-id {tid}")
    );
    let (code, out, err) = h.run(&[
        "approve",
        "shop",
        "--file",
        &f,
        "--id",
        &id,
        "--trusted-id",
        &tid,
        "--json",
    ]);
    assert_eq!(code, 0, "{out}{err}");
    let r: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(r, json!({"approved": id, "in_force": true, "error": null}));
    // the Dockerfile approved: it is shown as such
    let v = h.look_json(&["approve", "shop", "--file", &f]);
    assert_eq!(
        v["dockerfile"]["lines"],
        json!([format!("trusted  {path} {}, the approved one", &tid[..12])])
    );
}

#[test]
fn approve_id_json_tells_an_approval_that_is_not_in_force_or_without_its_secrets() {
    let h = Host::new("json-fail");
    let f = h.file();
    let id = sha256(CONFIG);
    let args = ["approve", "shop", "--file", &f, "--id", &id, "--json"];
    h.world.lock().unwrap().broken = Some("/rules");
    let (code, out, err) = h.run(&args);
    assert_eq!(code, 1, "{out}{err}");
    assert_eq!(out.lines().count(), 1, "{out}");
    let r: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        (&r["approved"], &r["in_force"]),
        (&json!(id), &json!(false))
    );
    let e = r["error"].as_str().unwrap();
    assert!(e.contains(", but not in force (up tries again): "), "{e}");
    assert!(err.contains(e), "{err}");

    {
        let mut w = h.world.lock().unwrap();
        (w.broken, w.old_daemon) = (None, true);
    }
    let (code, out, err) = h.run(&args);
    assert_eq!(code, 1, "{out}{err}");
    let r: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(r["in_force"], true, "{r}");
    assert!(
        r["error"]
            .as_str()
            .unwrap()
            .contains(" and in force, but without its secrets: "),
        "{r}"
    );
    // a wrong id: nothing kept, nothing on stdout
    let (code, out, err) = h.run(&[
        "approve",
        "shop",
        "--file",
        &f,
        "--id",
        &"0".repeat(64),
        "--json",
    ]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("not the one given"), "{err}");
}

#[test]
fn approve_json_gives_forge_rules_and_their_warnings_as_the_terminal() {
    let h = Host::new("json-forge");
    h.world.lock().unwrap().check["changes"]["forges"] = json!({"names": ["o/a", "o/b"], "lines": [
        {"host": "github.com", "subject": "repository", "of": [0, 1], "text": "pr:merge", "what": "pr:merge",
         "added": true, "effect": "opens", "weight": "harm"},
        {"host": "github.com", "subject": "repository", "of": [0, 1], "text": "pr:read", "what": "pr:read",
         "added": true, "effect": "opens", "weight": "ordinary"}]});
    let f = h.file();
    let v = h.look_json(&["approve", "shop", "--file", &f]);
    assert_eq!(v["together"], true);
    let harm: Vec<&Value> = v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|w| w["kind"] == "forge_harm")
        .collect();
    assert_eq!(harm.len(), 1, "{v:#}");
    assert!(!harm[0]["lines"].as_array().unwrap().is_empty(), "{v:#}");
    let v = h.look_json(&["approve", "shop", "--file", &f, "--all"]);
    assert_eq!(v["together"], false);
}

#[test]
fn approve_json_gives_a_ceiling_that_went_away_first() {
    let h = Host::new("json-ceiling");
    h.settings("[ceiling]\ndeny_domains = [\"gist.example\"]\n");
    h.approve();
    h.settings("[ceiling]\n");
    let v = h.look_json(&["approve", "shop"]);
    let kinds: Vec<&str> = v["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.first(), Some(&"limits_gone"), "{v:#}");
}

#[test]
fn approve_json_at_a_terminal_asks_nothing_and_changes_nothing() {
    let h = Host::new("json-tty");
    let f = h.file();
    let (code, screen) = h.at_terminal(&["approve", "shop", "--file", &f, "--json"], "y\n", "y\n");
    assert_eq!(code, 0, "{screen}");
    assert!(!screen.contains("[y/N]"), "{screen}");
    // the terminal echoes what was typed early; the object is the last line
    let v: Value = serde_json::from_str(screen.trim().lines().last().unwrap()).unwrap();
    assert_eq!(v["version"], sha256(CONFIG));
    assert_eq!(h.applied(), 0);
    assert!(!h.dir.join("approvals/current.json").exists());
}

/// `up --gateway`: the rules are looked at and approved with the gw VM alone, before any zone VM
/// runs; what the person sees and what the gateway gets are as with both running.
#[test]
fn with_the_gw_vm_alone_rules_are_looked_at_and_approved_before_any_zone_vm_runs() {
    let h = Host::new("gwalone");
    let disk = h.gw_disk();
    std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
    std::fs::write(&disk, b"").unwrap();
    let models =
        "model_credentials: {anthropic: {to: [api.anthropic.com], as: 'header:X-Api-Key'}}\n";
    let open = CONFIG.replace("- pypi.org", "- pypi.org\n  - api.anthropic.com");
    std::fs::write(h.file(), format!("{open}{models}")).unwrap();
    let (code, out, err) = h.run(&["up", "--gateway", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let st: Value = serde_json::from_str(&out).unwrap();
    let vms: Vec<(&str, &str)> = st["vms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["name"].as_str().unwrap(), v["state"].as_str().unwrap()))
        .collect();
    assert_eq!(vms, [("gw", "running"), ("zone", "stopped")]);
    assert_eq!(st["rules"]["zones"][0]["in_force"], false, "{out}");
    {
        let w = h.world.lock().unwrap();
        // and the gateway told of the way out, as after every start of the gw VM
        assert_eq!(w.order, ["gw up", "proxy"]);
        // nothing approved, no container: nothing brought
        assert!(w.brought.is_empty() && w.applied.is_empty());
    }

    // the look, as a client without a terminal has it
    let (code, out, err) = h.run(&["approve", "shop", "--file", &h.file(), "--json"]);
    assert_eq!(code, 0, "{err}");
    let look: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(look["now"], "sandbox closed, trusted closed");
    let command = look["command"].as_str().unwrap();
    let id = look["version"].as_str().unwrap().to_string();
    assert!(command.ends_with(&format!(" --id {id}")), "{command}");
    assert!(h.world.lock().unwrap().applied.is_empty());
    // --trusted-id alone is still no approval
    let (code, _, err) = h.run(&[
        "approve",
        "shop",
        "--file",
        &h.file(),
        "--trusted-id",
        &id,
        "--json",
    ]);
    assert_eq!(code, 1);
    assert!(err.contains("--trusted-id goes with --id"), "{err}");

    let (code, out, err) = h.run(&[
        "approve",
        "shop",
        "--file",
        &h.file(),
        "--id",
        &id,
        "--json",
    ]);
    assert_eq!(code, 0, "{out}{err}");
    let done: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(done["approved"], id.as_str());
    assert_eq!(done["in_force"], true, "{out}{err}");
    assert!(done["error"].is_null(), "{out}");
    {
        let w = h.world.lock().unwrap();
        assert_eq!(w.applied.len(), 2);
        // the containers get the gateway's files at the next up
        assert!(w.brought.is_empty(), "{:?}", w.brought);
        // what credentials set takes
        assert_eq!(w.models["credentials"][0]["name"], "anthropic");
    }

    // again: the approved version in force again, nothing else starts
    let (code, _, err) = h.run(&["up", "--gateway"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(h.applied(), 4);
    assert!(h.world.lock().unwrap().brought.is_empty());

    // plain up: the zone VM, its containers with the gateway's files
    h.world.lock().unwrap().zone_stopped = false;
    let (code, out, err) = h.run(&["up"]);
    assert_eq!(code, 0, "{out}{err}");
    let w = h.world.lock().unwrap();
    assert_eq!(w.order.iter().filter(|o| **o == "gw up").count(), 2);
    assert_eq!(w.brought.last(), Some(&(true, 6)));
}

#[test]
fn up_gateway_refuses_what_it_cannot_do_and_says_why() {
    let h = Host::new("gwrefuse");
    for args in [
        &["up", "--gateway", "--fresh"][..],
        &["up", "--gateway", "shop"],
        &["up", "shop", "--gateway"],
        &["up", "--gateway", "--x"],
    ] {
        let (code, out, err) = h.run(args);
        assert_eq!(code, 2, "{args:?}: {out}{err}");
        assert_eq!(out, "", "{args:?}");
        assert!(err.starts_with("usage: "), "{args:?}: {err}");
    }
    // with a pin for this computer the disk has to be there: fetch places it, this does not, and
    // nothing is asked of a registry
    let target = format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS);
    let file = |title: &str, n: char| {
        let sha = n.to_string().repeat(64);
        json!({"title": title, "media_type": "application/octet-stream", "blob": format!("sha256:{sha}"),
            "size": 1, "sha256": sha, "raw_size": 1, "data_size": 1})
    };
    let pin = json!({"registry": "127.0.0.1:9", "repository": "x/vm-images", "version": "0.0.1",
        "made_from": "0000000", "targets": [{"target": target, "tag": "0.0.1", "manifest":
        format!("sha256:{}", "0".repeat(64)),
        "files": [file("gw/disk.raw", '1'), file("zone/disk.raw", '2')]}]});
    std::fs::write(h.dir.join("pin.json"), pin.to_string()).unwrap();
    let o = h
        .command(&["up", "--gateway", "--json"])
        .env("SEKIMORE_VM_IMAGES_PIN", h.dir.join("pin.json"))
        .output()
        .unwrap();
    assert_eq!((o.status.code(), o.stdout.as_slice()), (Some(1), &b""[..]));
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        "sekimore-vm: up: the gw VM's disk is missing: sekimore-vm fetch places it\n"
    );
    assert!(h.world.lock().unwrap().order.is_empty());
    let disk = h.gw_disk();
    std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
    std::fs::write(&disk, b"").unwrap();
    // a daemon of before has no such route
    h.world.lock().unwrap().no_route = Some("/v1/gw/up");
    let (code, out, err) = h.run(&["up", "--gateway", "--json"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(
        err,
        "sekimore-vm: up: the daemon is an older one: sekimore-vm down, then up --gateway, brings the new daemon\n"
    );
}
