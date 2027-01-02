//! `clone` of the real binary against a stand-in for the daemon: what a client reads, what the
//! gateway gets and when, what trusted is asked to run, and what the host's folder and config end
//! with. The gateway's answers have the shape of sekimore-gw's at the pinned commit (as in
//! `approve.rs`); a check is answered by its own code. The zone's side is played by the test: it
//! says what git printed and how it ended.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sekimore_vm_proto::enter::ToHost;
use sekimore_vm_service::http::{read_request, write_response};
use serde_json::{json, Value};

#[derive(Clone)]
enum Zone {
    /// stderr, stdout and the exit code of the script.
    Ends(&'static str, &'static str, i32),
    /// Runs until the client goes.
    Hangs,
}

struct World {
    managed: Option<Value>,
    tenants: Vec<Value>,
    /// Every rules request put in force, with its tenant.
    applied: Vec<(String, Value)>,
    /// The command of each exec, and whether trusted had rules in force then.
    execs: Vec<(String, Vec<String>, bool)>,
    zone: Zone,
    zone_stopped: bool,
    /// The host's folder that the sync fills, once it is set.
    folder: Option<PathBuf>,
    /// Status answers of the folder before it is synced.
    syncing_for: u32,
    folder_state: Option<&'static str>,
    /// The repository has a config.yml.
    has_config: bool,
    /// So many stops of a tenant fail first.
    stop_fails: u32,
    /// The tenants stopped, in order.
    stops: Vec<String>,
    /// How often the zones were given the gateway's files.
    bundles: u32,
    /// So many rules of this project fail first.
    rules_fail: Option<(&'static str, u32)>,
    /// Rules of this project reach the gateway so late; `putting` while one is on its way.
    rules_late: Option<(&'static str, Duration)>,
    putting: bool,
    instances: u32,
}

impl World {
    fn gateway(&mut self, c: &Value) -> (u16, Value) {
        let path: Vec<&str> = c["path"].as_str().unwrap().split('/').skip(2).collect();
        let body = &c["body"];
        let token = format!("token-{}", self.applied.len() + self.tenants.len());
        match (c["method"].as_str().unwrap(), path.as_slice()) {
            ("GET", ["version"]) => (200, json!({"approval_schema": {"min": 1, "max": 1}})),
            ("GET", ["status"]) => (
                200,
                json!({"mode": if self.managed.is_some() { "managed" } else { "standalone" },
                       "approval_keys": self.managed}),
            ),
            ("GET", ["tenants"]) => (200, json!({"tenants": self.tenants, "leftovers": []})),
            ("POST", ["requests:check"]) => {
                use base64::Engine as _;
                let b64 = |v: &Value| {
                    base64::engine::general_purpose::STANDARD
                        .decode(v.as_str()?)
                        .ok()
                };
                let v = sekimore_vm_approve::versions::check_here(
                    &b64(&body["config_base64"]).unwrap(),
                    b64(&body["approved_base64"]).as_deref(),
                    &b64(&body["settings_base64"]).unwrap(),
                    body["project"].as_str().unwrap(),
                    &[],
                );
                (200, v.unwrap())
            }
            // a tenant that runs is left as it is, with its rules; a stopped one starts again as
            // another instance, closed
            ("PUT", ["tenants", t]) => {
                if let Some(r) = self
                    .tenants
                    .iter()
                    .find(|r| r["name"] == *t && r["state"] == "up")
                {
                    return (200, r.clone());
                }
                self.tenants.retain(|r| r["name"] != *t);
                self.instances += 1;
                let row = json!({"name": t, "state": "up", "instance": format!("i-{t}-{}", self.instances),
                    "token": token, "applied": null, "allow_domains": 0, "allow_tcp": 0});
                self.tenants.push(row.clone());
                (201, row)
            }
            ("PUT", ["tenants", t, "rules"]) => {
                if let Some((p, n)) = &mut self.rules_fail {
                    if *n > 0 && body["project"] == *p {
                        *n -= 1;
                        return (500, json!({"error": "tenant trusted: no random numbers"}));
                    }
                }
                let key = self.managed.as_ref().unwrap()[0].clone();
                let row = self.tenants.iter_mut().find(|r| r["name"] == *t).unwrap();
                if row["state"] != "up" || body["instance"] != row["instance"] {
                    return (
                        409,
                        json!({"error": format!("tenant {t} is another instance than the one named; nothing changed")}),
                    );
                }
                if body["token"] != row["token"] {
                    return (
                        409,
                        json!({"error": format!("tenant {t}: the token is not its present one; nothing applied")}),
                    );
                }
                row["applied"] = json!({"project": body["project"], "trusted": body["trusted"],
                    "approval_id": body["approval_id"], "key": key});
                row["allow_domains"] = 1.into();
                // each rules have their own token
                row["token"] = token.clone().into();
                self.applied.push((t.to_string(), body.clone()));
                (
                    200,
                    json!({"name": t, "instance": row["instance"], "project": body["project"],
                    "approval_id": body["approval_id"], "key": key, "token": token}),
                )
            }
            ("POST", ["tenants", _, "stop"]) if self.stop_fails > 0 => {
                self.stop_fails -= 1;
                (500, json!({"error": "incus: the instance is busy"}))
            }
            ("POST", ["tenants", t, "stop"]) => {
                let row = self.tenants.iter_mut().find(|r| r["name"] == *t).unwrap();
                if body["instance"] != row["instance"] {
                    return (
                        409,
                        json!({"error": format!("tenant {t} is another instance than the one named; nothing changed")}),
                    );
                }
                row["state"] = "stopped".into();
                row["applied"] = Value::Null;
                row["token"] = Value::Null;
                row["allow_domains"] = 0.into();
                self.stops.push(t.to_string());
                (200, row.clone())
            }
            _ => (404, json!({"error": "not found"})),
        }
    }

    /// The rules in force in a tenant that runs: their project and version.
    fn rules(&self, t: &str) -> Option<(String, String)> {
        let r = self
            .tenants
            .iter()
            .find(|r| r["name"] == t && r["state"] == "up")?;
        let a = &r["applied"];
        Some((
            a["project"].as_str()?.into(),
            a["approval_id"].as_str()?.into(),
        ))
    }

    fn trusted_open(&self) -> bool {
        self.tenants
            .iter()
            .any(|t| t["name"] == "trusted" && t["state"] == "up" && !t["applied"].is_null())
    }

    fn daemon(&mut self, path: &str, body: &[u8]) -> (u16, Value) {
        let vm = |n: &str| json!({"name": n, "state": "running", "ctl": true, "disk": "d", "console": "c"});
        let daemon = json!({"pid": 7, "version": "0", "openvmm_commit": ""});
        match path {
            "/v1/status" | "/v1/folders" => {
                let mut zone = vm("zone");
                if self.zone_stopped {
                    zone["state"] = "stopped".into();
                }
                if path == "/v1/folders" {
                    self.syncing_for = 2;
                }
                let mut folders = vec![];
                if let Some(f) = &self.folder {
                    let mut state = "syncing";
                    if self.syncing_for > 0 {
                        self.syncing_for -= 1;
                    } else {
                        // the sync brings the files, never .git
                        if self.has_config {
                            std::fs::create_dir_all(f.join(".sekimore")).unwrap();
                            std::fs::write(
                                f.join(".sekimore/config.yml"),
                                "allow_domains: [pypi.org]\n",
                            )
                            .unwrap();
                        }
                        state = self.folder_state.unwrap_or("synced");
                    }
                    folders.push(json!({"project": "shop", "name": "work", "host": f, "vm": "/work/shop",
                        "state": state, "synced": 3, "pending": 0, "conflict_count": 0,
                        "skipped_count": 0, "history": 0, "error": (state == "failed").then_some("broken")}));
                }
                (
                    200,
                    json!({"daemon": daemon, "vms": [vm("gw"), zone], "wires": [], "folders": folders}),
                )
            }
            "/v1/vms/gw/gateway" => {
                let (code, body) = self.gateway(&serde_json::from_slice(body).unwrap());
                (200, json!({"code": code, "body": body}))
            }
            "/v1/vms/gw/gateway/keys" => {
                let k: Value = serde_json::from_slice(body).unwrap();
                self.managed = Some(k["keys"].clone());
                self.tenants.clear();
                (200, json!({}))
            }
            "/v1/proxy" => (200, json!({ "taken": true })),
            "/v1/zones/bundles" => {
                let b: Value = serde_json::from_slice(body).unwrap();
                assert_eq!(b, json!({"approved": true}));
                self.bundles += 1;
                (
                    200,
                    json!([{"zone": "sandbox", "files": 3}, {"zone": "trusted", "files": 3}]),
                )
            }
            "/v1/vms" => (404, json!({"error": "no such path: /v1/vms"})),
            p => panic!("{p}"),
        }
    }
}

struct Host {
    dir: PathBuf,
    /// The host's folder for the project: outside sekimore-vm's own.
    to: PathBuf,
    world: Arc<Mutex<World>>,
}

impl Host {
    fn new(name: &str) -> Host {
        let dir = PathBuf::from(format!("/tmp/svcl-{}-{name}", std::process::id()));
        let to = PathBuf::from(format!(
            "/tmp/svcl-{}-{name}-folder/shop",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(to.parent().unwrap());
        std::fs::create_dir_all(dir.join("api")).unwrap();
        let world = Arc::new(Mutex::new(World {
            managed: None,
            tenants: vec![],
            applied: vec![],
            execs: vec![],
            zone: Zone::Ends(
                "Cloning into '/home/dev/.sekimore-clone-x/r'...\rReceiving objects:  50% (1/2)\rReceiving objects: 100% (2/2), done.\n",
                "commit=0123456789abcdef0123456789abcdef01234567\nconfig=yes\n",
                0,
            ),
            zone_stopped: false,
            folder: None,
            syncing_for: 0,
            folder_state: None,
            has_config: true,
            stop_fails: 0,
            stops: vec![],
            bundles: 0,
            rules_fail: None,
            rules_late: None,
            putting: false,
            instances: 0,
        }));
        let l = UnixListener::bind(dir.join("api/api.sock")).unwrap();
        let (w, home) = (world.clone(), dir.clone());
        std::thread::spawn(move || {
            for c in l.incoming() {
                let (mut c, w, home) = (c.unwrap(), w.clone(), home.clone());
                std::thread::spawn(move || {
                    let Ok(r) = read_request(&mut c) else {
                        return;
                    };
                    if let Some(z) = sekimore_vm_api::enter::exec_zone(&r.path) {
                        let body: Value = serde_json::from_slice(&r.body).unwrap();
                        let cmd: Vec<String> =
                            serde_json::from_value(body["command"].clone()).unwrap();
                        let zone = {
                            let mut w = w.lock().unwrap();
                            let open = w.trusted_open();
                            w.execs.push((z.into(), cmd, open));
                            w.zone.clone()
                        };
                        let head = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: sekimore-vm-session\r\n\r\n";
                        c.write_all(head.as_bytes()).unwrap();
                        ToHost::Started.write(&mut c).unwrap();
                        match zone {
                            Zone::Ends(err, out, code) => {
                                ToHost::Stderr(err.into()).write(&mut c).unwrap();
                                ToHost::Stdout(out.into()).write(&mut c).unwrap();
                                ToHost::Exit(code).write(&mut c).unwrap();
                            }
                            Zone::Hangs => {
                                ToHost::Stderr(b"Receiving objects:  1% (1/100)\r".to_vec())
                                    .write(&mut c)
                                    .unwrap();
                                let mut b = [0u8; 256];
                                while matches!(c.read(&mut b), Ok(1..)) {}
                            }
                        }
                        return;
                    }
                    if r.path == "/v1/vms/gw/gateway" {
                        let c: Value = serde_json::from_slice(&r.body).unwrap();
                        let late = w.lock().unwrap().rules_late;
                        if let Some((p, d)) = late {
                            let path = c["path"].as_str().unwrap();
                            if path.ends_with("/rules") && c["body"]["project"] == p {
                                w.lock().unwrap().putting = true;
                                std::thread::sleep(d);
                            }
                        }
                    }
                    let mut w = w.lock().unwrap();
                    if r.path == "/v1/folders" {
                        // as the daemon reads the host config: the folder that was set
                        let paths = paths_of(&home);
                        let f = sekimore_vm_service::folders::settings(&paths).unwrap();
                        assert_eq!(f.len(), 1);
                        w.folder = Some(f[0].host.clone());
                    }
                    let (code, b) = w.daemon(&r.path, &r.body);
                    drop(w);
                    write_response(&mut c, code, b.to_string().as_bytes()).unwrap();
                });
            }
        });
        Host { dir, to, world }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"));
        c.args(args)
            .env("SEKIMORE_VM_HOME", &self.dir)
            .env_remove("SEKIMORE_VM_APPROVALS")
            .stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = self.command(args).output().unwrap();
        let t = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (o.status.code().unwrap(), t(&o.stdout), t(&o.stderr))
    }

    /// `clone --json`, with stdin kept open as a client does: the exit code and the lines.
    fn clone_json(&self, url: &str, more: &[&str]) -> (i32, Vec<Value>, String) {
        let to = self.to.display().to_string();
        let mut args = vec!["clone", url, "shop", "--to", &to, "--json"];
        args.extend_from_slice(more);
        let mut c = self.command(&args);
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // held until the end: wait_with_output would close it first
        let stdin = child.stdin.take();
        let mut err = child.stderr.take().unwrap();
        let err = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        let mut stdout = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut stdout)
            .unwrap();
        let status = child.wait().unwrap();
        drop(stdin);
        let lines = String::from_utf8_lossy(&stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
            .collect();
        (status.code().unwrap(), lines, err.join().unwrap())
    }

    fn settings(&self, t: &str) {
        sekimore_vm_service::hostconfig::import_text(&paths_of(&self.dir), t).unwrap();
    }

    /// Nothing reached the gateway's rules or the zone.
    fn untouched(&self) {
        let w = self.world.lock().unwrap();
        assert!(w.applied.is_empty() && w.execs.is_empty() && w.managed.is_none());
        assert!(sekimore_vm_service::folders::settings(&paths_of(&self.dir))
            .unwrap()
            .iter()
            .all(|f| f.project != "shop"));
    }
}

fn paths_of(home: &Path) -> sekimore_vm_service::config::Paths {
    let home = home.to_path_buf();
    sekimore_vm_service::config::Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => Some(home.clone()),
        "SEKIMORE_VM_APPROVALS" => None,
        k => std::env::var_os(k).map(Into::into),
    })
    .unwrap()
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_dir_all(self.to.parent().unwrap());
    }
}

fn events(lines: &[Value]) -> Vec<&str> {
    let mut v: Vec<&str> = lines.iter().map(|l| l["event"].as_str().unwrap()).collect();
    v.dedup();
    v
}

#[test]
fn a_public_repository_is_cloned_in_trusted_with_its_host_open_there_alone_then_synced() {
    let h = Host::new("ok");
    let (code, lines, err) = h.clone_json("https://Git.Example/org/app.git", &[]);
    assert_eq!(code, 0, "{lines:?} {err}");
    assert_eq!(
        events(&lines),
        ["opened", "progress", "closed", "syncing", "done"],
        "{lines:?}"
    );
    assert_eq!(
        lines[0],
        json!({"event": "opened", "host": "git.example", "zone": "trusted"})
    );
    let p: Vec<&Value> = lines.iter().filter(|l| l["event"] == "progress").collect();
    assert_eq!(p.last().unwrap()["percent"], 100);
    let to = h.to.display().to_string();
    let done = lines.last().unwrap();
    assert_eq!(
        *done,
        json!({"event": "done", "project": "shop", "url": "https://git.example/org/app.git",
               "folder": to, "zone_folder": "/work/shop",
               "commit": "0123456789abcdef0123456789abcdef01234567",
               "config": format!("{to}/.sekimore/config.yml")})
    );
    assert!(h.to.join(".sekimore/config.yml").is_file());

    let w = h.world.lock().unwrap();
    // one rule, for trusted alone, of the URL's host alone
    assert_eq!(w.applied.len(), 1);
    let (tenant, body) = &w.applied[0];
    assert_eq!(
        (tenant.as_str(), &body["trusted"]),
        ("trusted", &json!(true))
    );
    use base64::Engine as _;
    let config = base64::engine::general_purpose::STANDARD
        .decode(body["config_base64"].as_str().unwrap())
        .unwrap();
    assert_eq!(
        String::from_utf8(config).unwrap(),
        "trusted:\n  add: [\"git.example\"]\n"
    );
    assert!(w.tenants.iter().all(|t| t["name"] != "sandbox"));
    // git ran while it was open, in trusted, with the URL as an argument; closed afterwards
    assert_eq!(w.execs.len(), 1);
    let (zone, cmd, open) = &w.execs[0];
    assert_eq!((zone.as_str(), *open), ("trusted", true));
    assert_eq!(cmd[..2], ["sh", "-c"]);
    assert_eq!(
        cmd[3..],
        ["sekimore-clone", "https://git.example/org/app.git", "shop"]
    );
    assert!(!w.trusted_open());
    drop(w);
    // nothing is approved by it, and the folder is the project's
    let paths = paths_of(&h.dir);
    let store = sekimore_vm_approve::store::Store::new(paths.approvals.clone());
    assert!(store.current().unwrap().is_none());
    let f = sekimore_vm_service::folders::settings(&paths).unwrap();
    assert_eq!(
        (f[0].project.as_str(), f[0].vm().as_str()),
        ("shop", "/work/shop")
    );
    assert_eq!(f[0].host, h.to);
}

#[test]
fn for_a_person_it_says_what_is_open_and_what_comes_next() {
    let h = Host::new("text");
    let to = h.to.display().to_string();
    let (code, out, err) = h.run(&["clone", "https://git.example/org/app", "shop", "--to", &to]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        err.contains("opened git.example for trusted while git runs"),
        "{err}"
    );
    assert!(err.contains("Receiving objects: 100%"), "{err}");
    assert!(err.contains("closed git.example again"), "{err}");
    assert_eq!(
        out,
        format!("cloned https://git.example/org/app into {to}\nlook at its rules: sekimore-vm approve shop --file {to}/.sekimore/config.yml\n")
    );
}

#[test]
fn a_repository_without_rules_is_said_to_have_none() {
    let h = Host::new("norules");
    {
        let mut w = h.world.lock().unwrap();
        w.zone = Zone::Ends("", "commit=\nconfig=no\n", 0);
        w.has_config = false;
    }
    let (code, lines, err) = h.clone_json("https://git.example/org/empty", &[]);
    assert_eq!(code, 0, "{lines:?} {err}");
    let done = lines.last().unwrap();
    assert_eq!(
        (&done["config"], &done["commit"]),
        (&Value::Null, &Value::Null)
    );
}

#[test]
fn a_failed_clone_closes_the_rule_and_leaves_the_host_alone() {
    let h = Host::new("gitfail");
    h.world.lock().unwrap().zone = Zone::Ends(
        "Cloning into '/home/dev/.sekimore-clone-x/r'...\nremote: Repository not found.\nfatal: repository 'https://git.example/org/none/' not found\n",
        "",
        128,
    );
    let (code, lines, _) = h.clone_json("https://git.example/org/none", &[]);
    assert_eq!(code, 1);
    assert_eq!(
        events(&lines),
        ["opened", "progress", "closed", "error"],
        "{lines:?}"
    );
    let e = lines.last().unwrap();
    assert_eq!((&e["reason"], &e["closed"]), (&json!("git"), &json!(true)));
    assert_eq!(
        e["error"],
        "git ended with 128: fatal: repository 'https://git.example/org/none/' not found"
    );
    assert!(!h.world.lock().unwrap().trusted_open());
    assert!(!h.to.exists());
    assert!(sekimore_vm_service::folders::settings(&paths_of(&h.dir))
        .unwrap()
        .is_empty());

    h.world.lock().unwrap().zone = Zone::Ends("/work/shop is there already\n", "", 90);
    let (code, lines, _) = h.clone_json("https://git.example/org/app", &[]);
    assert_eq!(code, 1);
    let e = lines.last().unwrap();
    assert_eq!(
        (&e["reason"], &e["closed"]),
        (&json!("exists"), &json!(true))
    );
    assert!(!h.world.lock().unwrap().trusted_open());
}

#[test]
fn what_cannot_be_cloned_is_refused_before_anything_opens() {
    let h = Host::new("refused");
    let (code, lines, _) = h.clone_json("git@github.com:org/app.git", &[]);
    assert_eq!(code, 1);
    assert_eq!(
        lines,
        [json!({"event": "error", "reason": "ssh", "closed": null,
                "https": "https://github.com/org/app.git",
                "error": "ssh needs a key, and no key may be in a zone: clone https://github.com/org/app.git"})]
    );
    for (url, reason) in [
        ("ext::sh -c x", "url"),
        ("file:///srv/repo", "url"),
        ("https://me:secret@git.example/a", "url"),
        ("-uhttps://git.example/a", "url"),
    ] {
        let (code, lines, _) = h.clone_json(url, &["--"]);
        assert_eq!(
            (code, &lines[0]["reason"]),
            (1, &json!(reason)),
            "{url}: {lines:?}"
        );
        assert!(!lines[0]["error"].as_str().unwrap().contains("secret"));
    }
    let (code, _, err) = h.run(&["clone", "https://git.example/a", "shop"]);
    assert_eq!(code, 2, "{err}");
    // a name that is never synced is refused before the clone, not after it
    let to = h.to.display().to_string();
    let (code, out, _) = h.run(&[
        "clone",
        "https://git.example/a",
        "target",
        "--to",
        &to,
        "--json",
    ]);
    let e: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!((code, &e["reason"]), (1, &json!("project")), "{e}");

    // a folder with something in it is not cloned over
    std::fs::create_dir_all(&h.to).unwrap();
    std::fs::write(h.to.join("notes.txt"), "mine").unwrap();
    let (_, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(lines[0]["reason"], "folder", "{lines:?}");
    assert_eq!(
        std::fs::read_to_string(h.to.join("notes.txt")).unwrap(),
        "mine"
    );
    std::fs::remove_file(h.to.join("notes.txt")).unwrap();

    // the ceiling holds
    h.settings("[ceiling]\ndeny_domains = [\"git.example\"]\n");
    let (_, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(lines[0]["reason"], "ceiling", "{lines:?}");
    assert_eq!(lines[0]["closed"], Value::Null);

    // another folder is synced already
    let other = h.to.parent().unwrap().join("other");
    std::fs::create_dir_all(&other).unwrap();
    h.settings(&format!(
        "[projects.blog.folders.work]\nhost = \"{}\"\n",
        other.display()
    ));
    let (_, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(lines[0]["reason"], "folder-taken", "{lines:?}");
    h.settings("");

    // the zone VM does not run
    h.world.lock().unwrap().zone_stopped = true;
    let (_, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(lines[0]["reason"], "not-running", "{lines:?}");
    h.world.lock().unwrap().zone_stopped = false;

    h.untouched();
}

/// `blog` approved and in force in both zones, with a key of the test: its version.
fn approved(h: &Host, limits: Vec<String>) -> String {
    use sekimore_vm_approve::store::{Request, Store};
    let paths = paths_of(&h.dir);
    std::fs::create_dir_all(&paths.approvals).unwrap();
    let store = Store::new(paths.approvals.clone());
    let key = sekimore_vm_approve::key::Key::load_or_create(&store.key_file()).unwrap();
    let file = h.dir.join("config.yml");
    std::fs::write(&file, "allow_domains: [pypi.org]\n").unwrap();
    let req = Request::read(&file).unwrap();
    let a = store
        .approve("blog", &file, &req, None, vec![], limits)
        .unwrap();
    let mut w = h.world.lock().unwrap();
    w.managed = Some(json!([key.public()]));
    for (t, trusted) in [("sandbox", false), ("trusted", true)] {
        w.tenants.push(
            json!({"name": t, "state": "up", "instance": format!("i-{t}-0"),
            "token": format!("token-{t}"), "allow_domains": 1, "allow_tcp": 0,
            "applied": {"project": "blog", "trusted": trusted, "approval_id": a.sha256,
                        "key": key.public()}}),
        );
    }
    a.sha256
}

fn config_of(body: &Value, key: &str) -> String {
    use base64::Engine as _;
    let b = base64::engine::general_purpose::STANDARD
        .decode(body[key].as_str().unwrap())
        .unwrap();
    String::from_utf8(b).unwrap()
}

/// The approved rules are in force in trusted again, the sandbox's were never touched.
fn back(h: &Host, version: &str, sandbox: &Value) {
    let w = h.world.lock().unwrap();
    assert_eq!(
        w.rules("trusted"),
        Some(("blog".into(), version.into())),
        "{:?}",
        w.tenants
    );
    let s = w.tenants.iter().find(|r| r["name"] == "sandbox").unwrap();
    assert_eq!(s, sandbox);
    assert!(w.applied.iter().all(|(t, _)| t == "trusted"));
    assert!(w.stops.iter().all(|t| t == "trusted"), "{:?}", w.stops);
}

fn sandbox_row(h: &Host) -> Value {
    let w = h.world.lock().unwrap();
    w.tenants
        .iter()
        .find(|r| r["name"] == "sandbox")
        .unwrap()
        .clone()
}

#[test]
fn while_a_project_is_approved_its_rules_are_back_in_trusted_after_the_clone() {
    let h = Host::new("approved");
    h.settings("[projects.blog]\ntrusted.add = [\"more.example\"]\n");
    let version = approved(&h, vec![]);
    let sandbox = sandbox_row(&h);
    let (code, lines, err) = h.clone_json("https://git.example/org/app", &[]);
    assert_eq!(code, 0, "{lines:?} {err}");
    assert_eq!(
        events(&lines),
        ["opened", "progress", "closed", "syncing", "done"],
        "{lines:?}"
    );
    let closed = lines.iter().find(|l| l["event"] == "closed").unwrap();
    assert_eq!(
        *closed,
        json!({"event": "closed", "host": "git.example", "approved": "blog"})
    );
    back(&h, &version, &sandbox);
    let w = h.world.lock().unwrap();
    // the clone's rule, then the approved copy again with the person's whole settings, signed anew
    assert_eq!(w.applied.len(), 2);
    let (rule, again) = (&w.applied[0].1, &w.applied[1].1);
    assert_eq!(rule["project"], "shop");
    assert!(!config_of(rule, "settings_base64").contains("more.example"));
    assert_eq!(
        (&again["project"], &again["trusted"], &again["approval_id"]),
        (&json!("blog"), &json!(true), &json!(version))
    );
    assert_eq!(
        config_of(again, "config_base64"),
        "allow_domains: [pypi.org]\n"
    );
    assert!(config_of(again, "settings_base64").contains("more.example"));
    assert_ne!(rule["signature_base64"], again["signature_base64"]);
    // git ran under the clone's rule; trusted was never stopped, so its files stay as they are
    assert!(w.execs[0].2);
    assert!(w.stops.is_empty() && w.bundles == 0);
    let t = w.tenants.iter().find(|r| r["name"] == "trusted").unwrap();
    assert_eq!(t["instance"], "i-trusted-0");
    drop(w);
    let store = sekimore_vm_approve::store::Store::new(paths_of(&h.dir).approvals);
    assert_eq!(store.current().unwrap().unwrap().project, "blog");

    // for a person
    let h2 = Host::new("approved-text");
    h2.settings("[projects.blog]\ntrusted.add = [\"more.example\"]\n");
    let version = approved(&h2, vec![]);
    let to = h2.to.display().to_string();
    let (code, out, err) = h2.run(&["clone", "https://git.example/org/app", "shop", "--to", &to]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        err.contains("closed git.example again: blog's approved rules are in force in trusted"),
        "{err}"
    );
    assert_eq!(
        h2.world.lock().unwrap().rules("trusted"),
        Some(("blog".into(), version))
    );
}

#[test]
fn while_a_project_is_approved_a_failed_or_cancelled_clone_puts_its_rules_back() {
    let h = Host::new("approved-fail");
    let version = approved(&h, vec![]);
    let sandbox = sandbox_row(&h);
    h.world.lock().unwrap().zone = Zone::Ends("fatal: repository not found\n", "", 128);
    let (code, lines, _) = h.clone_json("https://git.example/org/none", &[]);
    assert_eq!(code, 1);
    let e = lines.last().unwrap();
    assert_eq!(
        (&e["reason"], &e["closed"], &e["restored"]),
        (&json!("git"), &json!(true), &json!(true)),
        "{lines:?}"
    );
    back(&h, &version, &sandbox);

    let c = started(&h);
    unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
    let (code, e) = last_line(c);
    assert_eq!(
        (code, &e["reason"], &e["closed"], &e["restored"]),
        (1, &json!("cancelled"), &json!(true), &json!(true))
    );
    back(&h, &version, &sandbox);

    let mut c = started(&h);
    drop(c.stdin.take());
    let (_, e) = last_line(c);
    assert_eq!(
        (&e["reason"], &e["restored"]),
        (&json!("cancelled"), &json!(true))
    );
    back(&h, &version, &sandbox);

    h.world.lock().unwrap().zone = Zone::Hangs;
    let (code, lines, _) = h.clone_json("https://git.example/a", &["--timeout", "2s"]);
    let e = lines.last().unwrap();
    assert_eq!(
        (code, &e["reason"], &e["closed"], &e["restored"]),
        (1, &json!("timeout"), &json!(true), &json!(true))
    );
    back(&h, &version, &sandbox);
    assert!(h.world.lock().unwrap().stops.is_empty());
}

#[test]
fn approved_rules_that_neither_go_back_nor_close_are_put_back_over_the_rule_by_the_guard() {
    let h = Host::new("approved-open");
    let version = approved(&h, vec![]);
    let sandbox = sandbox_row(&h);
    {
        let mut w = h.world.lock().unwrap();
        w.rules_fail = Some(("blog", 1));
        w.stop_fails = 1;
    }
    let (code, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(code, 1);
    assert_eq!(events(&lines), ["opened", "progress", "error"], "{lines:?}");
    let e = lines.last().unwrap();
    assert_eq!(
        (&e["reason"], &e["closed"], &e["restored"]),
        (&json!("not-closed"), &json!(false), &json!(false)),
        "{lines:?}"
    );
    until("the guard puts blog back over the clone's rule", || {
        h.world.lock().unwrap().rules("trusted") == Some(("blog".into(), version.clone()))
    });
    back(&h, &version, &sandbox);
    // put over the rule, never stopped: the containers keep their files
    let w = h.world.lock().unwrap();
    assert!(w.stops.is_empty());
    let t = w.tenants.iter().find(|r| r["name"] == "trusted").unwrap();
    assert_eq!(t["instance"], "i-trusted-0");
}

#[test]
fn while_a_project_is_approved_the_guard_puts_its_rules_back_for_a_killed_client() {
    let h = Host::new("approved-killed");
    let version = approved(&h, vec![]);
    let sandbox = sandbox_row(&h);
    let mut c = started(&h);
    c.kill().unwrap();
    c.wait().unwrap();
    until("the guard puts blog back", || {
        h.world.lock().unwrap().rules("trusted") == Some(("blog".into(), version.clone()))
    });
    back(&h, &version, &sandbox);
    assert!(!h.to.exists());
}

#[test]
fn a_rule_on_its_way_when_the_client_is_killed_is_replaced_by_the_approved_one() {
    let h = Host::new("approved-late");
    let version = approved(&h, vec![]);
    let sandbox = sandbox_row(&h);
    h.world.lock().unwrap().rules_late = Some(("shop", Duration::from_secs(3)));
    let to = h.to.display().to_string();
    let mut c = h
        .command(&[
            "clone",
            "https://git.example/a",
            "shop",
            "--to",
            &to,
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until("the rule is on its way", || h.world.lock().unwrap().putting);
    // the approved rules are what the guard sees first: it does not take them for the end
    c.kill().unwrap();
    c.wait().unwrap();
    until("the late rule is in force", || {
        h.world
            .lock()
            .unwrap()
            .rules("trusted")
            .is_some_and(|(p, _)| p == "shop")
    });
    until("the guard puts blog back over it", || {
        h.world.lock().unwrap().rules("trusted") == Some(("blog".into(), version.clone()))
    });
    back(&h, &version, &sandbox);
    assert!(h.world.lock().unwrap().execs.is_empty());
}

#[test]
fn approved_rules_that_do_not_go_back_leave_trusted_closed_until_the_guard_puts_them_back() {
    let h = Host::new("approved-notback");
    let version = approved(&h, vec![]);
    let sandbox = sandbox_row(&h);
    // the client's try and the guard's first one fail
    h.world.lock().unwrap().rules_fail = Some(("blog", 2));
    let (code, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(code, 1);
    let e = lines.last().unwrap();
    assert_eq!(
        (&e["reason"], &e["closed"], &e["restored"], &e["kept"]),
        (
            &json!("not-restored"),
            &json!(true),
            &json!(false),
            &json!("/work/shop")
        ),
        "{lines:?}"
    );
    assert!(e["error"]
        .as_str()
        .unwrap()
        .contains("sekimore-vm up puts blog's approved rules back"));
    // the rule is gone: closed, not the approved rules
    let closed = lines.iter().find(|l| l["event"] == "closed").unwrap();
    assert_eq!(closed["approved"], Value::Null);
    assert_eq!(h.world.lock().unwrap().stops, ["trusted"]);
    until("the guard puts blog back", || {
        h.world.lock().unwrap().rules("trusted") == Some(("blog".into(), version.clone()))
    });
    back(&h, &version, &sandbox);
    assert_eq!(h.world.lock().unwrap().rules_fail, Some(("blog", 0)));
    // trusted is another instance of the gateway now: its containers get its files
    until("the files go to the containers", || {
        h.world.lock().unwrap().bundles >= 1
    });
}

#[test]
fn what_is_approved_and_cannot_go_back_is_refused_before_anything_opens() {
    let h = Host::new("approved-refused");
    // a limit of the host config that was there at the approval is gone
    approved(&h, vec!["gone.example".into()]);
    let before = h.world.lock().unwrap().tenants.clone();
    let (code, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(code, 1);
    assert_eq!(lines[0]["reason"], "approved", "{lines:?}");
    assert_eq!(lines[0]["closed"], Value::Null);
    assert!(lines[0]["error"].as_str().unwrap().contains("gone.example"));
    let w = h.world.lock().unwrap();
    assert!(w.applied.is_empty() && w.execs.is_empty());
    assert_eq!(w.tenants, before);
    drop(w);

    // the approval key is gone
    let h = Host::new("approved-nokey");
    approved(&h, vec![]);
    let store = sekimore_vm_approve::store::Store::new(paths_of(&h.dir).approvals);
    std::fs::remove_file(store.key_file()).unwrap();
    let (_, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(lines[0]["reason"], "approved", "{lines:?}");
    assert!(lines[0]["error"]
        .as_str()
        .unwrap()
        .contains("the approval key is gone"));
    assert!(h.world.lock().unwrap().applied.is_empty());
}

/// Waits until `f` holds, for up to 20 s.
fn until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn started(h: &Host) -> Child {
    h.world.lock().unwrap().zone = Zone::Hangs;
    let to = h.to.display().to_string();
    let c = h
        .command(&[
            "clone",
            "https://git.example/a",
            "shop",
            "--to",
            &to,
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until("git runs with the host open", || {
        let w = h.world.lock().unwrap();
        !w.execs.is_empty() && w.rules("trusted").is_some_and(|(p, _)| p == "shop")
    });
    c
}

/// Its exit code and last line; its stdin stays open until it has ended.
fn last_line(mut c: Child) -> (i32, Value) {
    let stdin = c.stdin.take();
    let lines: Vec<String> = BufReader::new(c.stdout.take().unwrap())
        .lines()
        .map(Result::unwrap)
        .collect();
    let code = c.wait().unwrap().code().unwrap_or(-1);
    drop(stdin);
    (code, serde_json::from_str(lines.last().unwrap()).unwrap())
}

#[test]
fn a_rule_that_does_not_close_is_closed_again_by_the_guard() {
    let h = Host::new("notclosed");
    // the client's close and the guard's first try fail
    h.world.lock().unwrap().stop_fails = 2;
    let (code, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(code, 1);
    assert_eq!(events(&lines), ["opened", "progress", "error"], "{lines:?}");
    let e = lines.last().unwrap();
    assert_eq!(
        (&e["reason"], &e["closed"], &e["kept"]),
        (&json!("not-closed"), &json!(false), &json!("/work/shop"))
    );
    until("the guard closes trusted", || {
        !h.world.lock().unwrap().trusted_open()
    });
    assert_eq!(h.world.lock().unwrap().stop_fails, 0);
}

#[test]
fn a_client_that_is_killed_leaves_nothing_open() {
    let h = Host::new("killed");
    let mut c = started(&h);
    // SIGKILL: no handler of its own runs, the guard closes the rule
    c.kill().unwrap();
    c.wait().unwrap();
    until("the guard closes trusted", || {
        !h.world.lock().unwrap().trusted_open()
    });
    assert!(!h.to.exists());
}

#[test]
fn a_signal_the_end_of_stdin_and_the_time_limit_cancel_and_close() {
    let h = Host::new("stops");
    let c = started(&h);
    unsafe { libc::kill(c.id() as i32, libc::SIGTERM) };
    let (code, e) = last_line(c);
    assert_eq!(code, 1);
    assert_eq!(
        (&e["reason"], &e["closed"], &e["error"]),
        (
            &json!("cancelled"),
            &json!(true),
            &json!("cancelled by SIGTERM")
        )
    );
    assert!(!h.world.lock().unwrap().trusted_open());

    let mut c = started(&h);
    drop(c.stdin.take());
    let (_, e) = last_line(c);
    assert_eq!(e["error"], "cancelled: stdin ended");
    assert_eq!(
        (&e["reason"], &e["closed"]),
        (&json!("cancelled"), &json!(true))
    );
    assert!(!h.world.lock().unwrap().trusted_open());

    h.world.lock().unwrap().zone = Zone::Hangs;
    let (code, lines, _) = h.clone_json("https://git.example/a", &["--timeout", "2s"]);
    let e = lines.last().unwrap();
    assert_eq!(
        (code, &e["reason"], &e["closed"]),
        (1, &json!("timeout"), &json!(true))
    );
    assert!(!h.world.lock().unwrap().trusted_open());
    assert!(!h.to.exists());
}

#[test]
fn a_sync_that_stops_is_said() {
    let h = Host::new("sync");
    h.world.lock().unwrap().folder_state = Some("failed");
    let (code, lines, _) = h.clone_json("https://git.example/a", &[]);
    assert_eq!(code, 1);
    let e = lines.last().unwrap();
    assert_eq!(
        (&e["reason"], &e["closed"]),
        (&json!("sync"), &json!(true)),
        "{lines:?}"
    );
    assert!(e["error"]
        .as_str()
        .unwrap()
        .contains("The clone stays in the zones' /work/shop"));
    assert_eq!(e["kept"], "/work/shop");
}

#[test]
fn a_client_gets_the_folder_as_it_is_named() {
    let mut h = Host::new("unicode");
    h.to = h.to.parent().unwrap().join("café");
    let (code, lines, err) = h.clone_json("https://git.example/org/app", &[]);
    assert_eq!(code, 0, "{lines:?} {err}");
    let done = lines.last().unwrap();
    let to = h.to.display().to_string();
    assert_eq!(done["folder"], to);
    assert_eq!(done["config"], format!("{to}/.sekimore/config.yml"));
    assert!(Path::new(done["config"].as_str().unwrap()).is_file());
}
