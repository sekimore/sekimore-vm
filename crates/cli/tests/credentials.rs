//! Credentials for model providers, from the person on the host to the gateway: the real CLI and
//! the daemon's part, each a process of its own, and the guest agent between the daemon and a
//! stand-in for sekimore-gw's API that answers as sekimore-gw does (`PUT`, `GET`, `DELETE
//! /v1/tenants/{zone}/credentials/...`: its codes, its checks of instance, kind, hosts, fields and
//! expiry). No real AWS: a stand-in for the AWS CLI, and homes of their own.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sekimore_vm_api::{
    ApprovedCredential, ApprovedCredentials, DaemonInfo, Status, PATH_CREDENTIALS_APPROVED,
};
use sekimore_vm_guest_agent::Config;
use sekimore_vm_service::credentials::{Credentials, Timing};
use sekimore_vm_service::handlers::route;
use sekimore_vm_service::http::{read_request, roundtrip, write_response};
use sekimore_vm_service::runtime::{Api, ApiError};
use serde_json::{json, Value};

/// The gateway's API is at the socket.
struct Vm(PathBuf, Arc<Credentials>);

impl Api for Vm {
    fn status(&self) -> Status {
        Status {
            daemon: Some(DaemonInfo {
                pid: std::process::id(),
                version: "test".into(),
                openvmm_commit: String::new(),
                vmm: String::new(),
                signing: Default::default(),
                secrets: vec![],
                proxy: None,
                credentials: self.1.status(),
            }),
            vms: vec![serde_json::from_value(json!({
                "name": "gw", "state": "running", "ctl": true, "disk": "", "console": ""
            }))
            .unwrap()],
            wires: vec![],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
            folders: vec![],
        }
    }
    fn credentials(&self) -> Option<&Credentials> {
        Some(&self.1)
    }
    fn ready(&self, _: sekimore_vm_api::Wait) -> Status {
        unimplemented!()
    }
    fn up(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn down(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn open_gw(&self) -> Result<UnixStream, ApiError> {
        let (host, vm) = UnixStream::pair().unwrap();
        let cfg = Config {
            incus: "incus".into(),
            control: "/nonexistent".into(),
            build: "/nonexistent".into(),
            files: "/nonexistent".into(),
            hook: "/nonexistent".into(),
            signing: None,
            api: Some(self.0.clone()),
            sync: Vec::new(),
        };
        std::thread::spawn(move || sekimore_vm_guest_agent::serve(vm, &cfg));
        Ok(host)
    }
}

/// Not a test: the daemon of the others, which start it.
#[test]
#[ignore = "the daemon of another test"]
fn daemon() {
    let Some(home) = std::env::var_os("SEKIMORE_VM_HOME").map(PathBuf::from) else {
        return;
    };
    let timing = Timing {
        round: Duration::from_millis(300),
        renew: Duration::from_secs(60),
        retry: Duration::from_secs(1),
    };
    let log = |m: &str| {
        let _ = writeln!(std::io::stderr(), "credentials: {m}");
    };
    let synced = home.join("synced");
    let creds = Arc::new(Credentials::with(
        timing,
        Box::new(move || Ok(vec![synced.clone()])),
        Box::new(log),
    ));
    let vm = Arc::new(Vm(home.join("gw.sock"), creds.clone()));
    let api: Arc<dyn Api> = vm.clone();
    std::thread::spawn(move || creds.run(&api));
    for c in UnixListener::bind(home.join("api/api.sock"))
        .unwrap()
        .incoming()
    {
        let (mut c, vm) = (c.unwrap(), vm.clone());
        std::thread::spawn(move || {
            let Ok(r) = read_request(&mut c) else { return };
            let (code, body) = route(&*vm, &r.method, &r.path, &r.body);
            write_response(&mut c, code, &body).unwrap();
        });
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The gw VM's clock, which may be behind the host's.
fn gw_now() -> u64 {
    now() - 30
}

/// One credential of the gateway's rules for a zone.
#[derive(Clone)]
struct Rule {
    kind: &'static str,
    region: Option<&'static str>,
    header: Option<&'static str>,
    hosts: Vec<&'static str>,
}

#[derive(Default)]
struct Gw {
    instance: String,
    /// zone -> name -> rule
    rules: BTreeMap<String, BTreeMap<String, Rule>>,
    /// (zone, name) -> the last body it took, and its expiry
    values: BTreeMap<(String, String), (Value, u64)>,
    /// every request: method, path, body
    seen: Vec<(String, String, Value)>,
}

const PLACEHOLDERS_AWS: &str = r#"{"access_key_id": "ASIAPLACEHOLDER01", "secret_access_key": "sekimorePlaceholderSecret", "session_token": "sekimore-placeholder-token"}"#;

impl Gw {
    fn row(&self, zone: &str, name: &str, r: &Rule) -> Value {
        let v = self.values.get(&(zone.into(), name.into()));
        let t = gw_now();
        let state = match v {
            None => "missing",
            Some((_, e)) if t >= *e => "expired",
            Some(_) => "set",
        };
        let placeholders: Value = match r.kind {
            "aws-sigv4" => serde_json::from_str(PLACEHOLDERS_AWS).unwrap(),
            _ => json!({"token": format!("sekimore-placeholder-{name}")}),
        };
        let mut row = json!({
            "name": name, "kind": r.kind, "hosts": r.hosts, "state": state,
            "expires_unix": v.map(|(_, e)| *e), "placeholders": placeholders,
        });
        if let Some(reg) = r.region {
            row["region"] = reg.into();
        }
        if let Some(h) = r.header {
            row["header"] = h.into();
        }
        row
    }

    /// What sekimore-gw answers, in its order of checks (crates/sekimore-gw/src/credentials.rs).
    fn answer(&mut self, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
        let b: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        self.seen.push((method.into(), path.into(), b.clone()));
        let err = |c: u16, e: &str| (c, json!({"error": e}));
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let (zone, name) = match parts[..] {
            ["v1", "tenants", z, "credentials"] => (z, None),
            ["v1", "tenants", z, "credentials", n] => (z, Some(n)),
            _ => return err(404, "no such path"),
        };
        let Some(rules) = self.rules.get(zone).cloned() else {
            return err(404, &format!("no running tenant {zone}"));
        };
        let Some(name) = name else {
            assert_eq!(method, "GET");
            let rows: Vec<Value> = rules.iter().map(|(n, r)| self.row(zone, n, r)).collect();
            return (
                200,
                json!({"tenant": zone, "instance": self.instance, "credentials": rows}),
            );
        };
        let Some(o) = b.as_object() else {
            return err(
                400,
                "body: not as documented, or a field of the wrong type (line 1, column 1)",
            );
        };
        if o["instance"] != self.instance.as_str() {
            return err(
                409,
                &format!("tenant {zone} is another instance than the one named; nothing changed"),
            );
        }
        let Some(r) = rules.get(name) else {
            return err(
                404,
                &format!("the rules in force for tenant {zone} have no model credential {name}"),
            );
        };
        if method == "DELETE" {
            self.values.remove(&(zone.into(), name.into()));
            return (200, self.row(zone, name, r));
        }
        let known = [
            "instance",
            "kind",
            "hosts",
            "expires_unix",
            "region",
            "access_key_id",
            "secret_access_key",
            "session_token",
            "token",
            "header",
            "value",
        ];
        if o.keys().any(|k| !known.contains(&k.as_str())) {
            return err(
                400,
                "body: not as documented, or a field of the wrong type (line 1, column 1)",
            );
        }
        if o["kind"] != r.kind {
            return err(
                422,
                &format!("kind: {name} is of the kind {} in the rules", r.kind),
            );
        }
        let mut hosts: Vec<String> = serde_json::from_value(o["hosts"].clone()).unwrap_or_default();
        hosts.sort();
        hosts.dedup();
        let mut want: Vec<&str> = r.hosts.clone();
        want.sort();
        if hosts != want {
            return err(
                422,
                &format!(
                    "hosts: the rules in force send {name} to {}, not the hosts given",
                    want.join(", ")
                ),
            );
        }
        let e = o["expires_unix"].as_u64().unwrap_or(0);
        if e <= gw_now() || e > gw_now() + 7 * 24 * 3600 {
            return err(
                422,
                "expires_unix: after now and at most 604800 seconds ahead",
            );
        }
        let (need, not): (&[&str], &[&str]) = match r.kind {
            "aws-sigv4" => (
                &["access_key_id", "secret_access_key"],
                &["token", "header", "value"],
            ),
            "bearer" => (
                &["token"],
                &[
                    "region",
                    "access_key_id",
                    "secret_access_key",
                    "session_token",
                    "header",
                    "value",
                ],
            ),
            _ => (
                &["value"],
                &[
                    "region",
                    "access_key_id",
                    "secret_access_key",
                    "session_token",
                    "token",
                ],
            ),
        };
        if let Some(f) = not.iter().find(|f| o.contains_key(**f)) {
            return err(400, &format!("{f}: not for the kind {}", r.kind));
        }
        if let Some(f) = need.iter().find(|f| !o[**f].is_string()) {
            return err(400, &format!("{f}: missing"));
        }
        if r.kind == "aws-sigv4" && o["region"].as_str() != r.region {
            return err(
                422,
                &format!("region: the rules have {} for {name}", r.region.unwrap()),
            );
        }
        self.values
            .insert((zone.into(), name.into()), (b.clone(), e));
        (200, self.row(zone, name, r))
    }

    /// As a restart of the service: a new instance, and no values.
    fn restart(&mut self) {
        self.instance = format!("{}1", self.instance);
        self.values.clear();
    }

    fn puts(&self, name: &str) -> Vec<Value> {
        let path = format!("/credentials/{name}");
        let of = self
            .seen
            .iter()
            .filter(|(m, p, _)| m == "PUT" && p.ends_with(&path));
        of.map(|(_, _, b)| b.clone()).collect()
    }
}

fn gateway(home: &Path, gw: Arc<Mutex<Gw>>) {
    let l = UnixListener::bind(home.join("gw.sock")).unwrap();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let (mut c, gw) = (c.unwrap(), gw.clone());
            std::thread::spawn(move || {
                let Ok(r) = read_request(&mut c) else { return };
                let (code, v) = gw.lock().unwrap().answer(&r.method, &r.path, &r.body);
                write_response(&mut c, code, v.to_string().as_bytes()).unwrap();
            });
        }
    });
}

fn until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < end, "not in 30 s: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct Home(PathBuf, Option<Child>, Arc<Mutex<Gw>>);

impl Drop for Home {
    fn drop(&mut self) {
        if let Some(c) = &mut self.1 {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Home {
    fn new(test: &str, gw: Gw) -> Home {
        let d = std::env::temp_dir().join(format!("svm-creds-{test}-{}", std::process::id()));
        for sub in ["api", "log", "bin", "aws-home", "synced/bin", "open/bin"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        for sub in ["", "bin", "aws-home", "synced", "synced/bin", "open/bin"] {
            std::fs::set_permissions(d.join(sub), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::set_permissions(d.join("open"), std::fs::Permissions::from_mode(0o777)).unwrap();
        let gw = Arc::new(Mutex::new(gw));
        gateway(&d, gw.clone());
        Home(d, None, gw)
    }

    /// The environment of every process here: never the person's own AWS settings.
    fn env(&self, c: &mut Command) {
        c.env("SEKIMORE_VM_HOME", &self.0)
            .env("HOME", self.0.join("aws-home"))
            .env("AWS_CONFIG_FILE", self.0.join("aws-home/config"))
            .env(
                "AWS_SHARED_CREDENTIALS_FILE",
                self.0.join("aws-home/credentials"),
            )
            .env_remove("AWS_PROFILE")
            .env_remove("AWS_ACCESS_KEY_ID")
            .env_remove("AWS_SECRET_ACCESS_KEY")
            .env_remove("AWS_SESSION_TOKEN");
    }

    fn cli(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"));
        c.args(args);
        self.env(&mut c);
        c
    }

    fn starts(&mut self) -> u32 {
        let bin = self.0.join("bin");
        self.starts_on(&[bin])
    }

    /// With these folders before the system's on its PATH.
    fn starts_on(&mut self, dirs: &[PathBuf]) -> u32 {
        let mut all = dirs.to_vec();
        all.extend(["/usr/bin".into(), "/bin".into()]);
        let path = std::env::join_paths(all).unwrap();
        let d = &self.0;
        let log = std::fs::File::create(d.join("log/daemon.log")).unwrap();
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["daemon", "--exact", "--ignored", "--nocapture"])
            .env("TMPDIR", d.join("log"))
            .env("PATH", path)
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        self.env(&mut c);
        let daemon = c.spawn().unwrap();
        let pid = daemon.id();
        self.1 = Some(daemon);
        let socket = d.join("api/api.sock");
        until("a daemon", || UnixStream::connect(&socket).is_ok());
        pid
    }

    /// What the host read from its own copy of the approved rules.
    fn approve(&self, c: Vec<ApprovedCredential>) {
        let a = ApprovedCredentials {
            project: "shop".into(),
            credentials: c,
        };
        let mut s = UnixStream::connect(self.0.join("api/api.sock")).unwrap();
        let body = serde_json::to_vec(&a).unwrap();
        let r = roundtrip(&mut s, "POST", PATH_CREDENTIALS_APPROVED, &body).unwrap();
        assert_eq!(r.0, 200, "{}", String::from_utf8_lossy(&r.1));
    }

    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut c = self
            .cli(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        c.wait_with_output().unwrap()
    }

    fn says(&self, args: &[&str]) -> (i32, String) {
        let o = self.run(args, "");
        let t = String::from_utf8([o.stdout, o.stderr].concat()).unwrap();
        (o.status.code().unwrap_or(-1), t)
    }

    fn gw(&self) -> std::sync::MutexGuard<'_, Gw> {
        self.2.lock().unwrap()
    }
}

fn approved(zone: &str, name: &str, kind: &str, hosts: &[&str]) -> ApprovedCredential {
    ApprovedCredential {
        zone: zone.into(),
        name: name.into(),
        kind: kind.into(),
        region: (kind == "aws-sigv4").then(|| "us-east-1".into()),
        header: (kind == "header").then(|| "x-api-key".into()),
        hosts: hosts.iter().map(|h| h.to_string()).collect(),
    }
}

fn rules(zone: &str, name: &str, r: Rule) -> BTreeMap<String, BTreeMap<String, Rule>> {
    BTreeMap::from([(zone.into(), BTreeMap::from([(name.into(), r)]))])
}

/// Every file below `d`, with what is in it.
fn files(d: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    for e in std::fs::read_dir(d).unwrap() {
        let p = e.unwrap().path();
        let kind = std::fs::symlink_metadata(&p).unwrap().file_type();
        if kind.is_dir() {
            files(&p, out);
        } else if kind.is_file() {
            out.push((p.clone(), std::fs::read(&p).unwrap()));
        }
    }
}

fn nowhere(seen: &[(PathBuf, Vec<u8>)], values: &[&str]) {
    for (what, b) in seen {
        for t in values {
            let there = b.windows(t.len()).any(|w| w == t.as_bytes());
            assert!(!there, "a value is in {}", what.display());
        }
    }
}

const VALUE: &str = "sk-ant-test-Value0123456789";
const VALUE_64: &str = "c2stYW50LXRlc3QtVmFsdWUwMTIzNDU2Nzg5";

#[test]
fn a_typed_value_goes_to_the_gateway_is_given_again_after_a_restart_and_is_in_no_file() {
    let anthropic = Rule {
        kind: "header",
        region: None,
        header: Some("x-api-key"),
        hosts: vec!["api.anthropic.com"],
    };
    let gw = Gw {
        instance: "5f0c".into(),
        rules: rules("sandbox", "anthropic", anthropic),
        ..Gw::default()
    };
    let mut h = Home::new("typed", gw);
    // without a daemon nothing can be kept
    let (code, t) = h.says(&["credentials", "ls"]);
    assert_eq!(code, 1, "{t}");
    assert!(t.contains("no daemon runs"), "{t}");
    let pid = h.starts();
    h.approve(vec![approved(
        "sandbox",
        "anthropic",
        "header",
        &["api.anthropic.com"],
    )]);
    let (_, st) = h.says(&["status"]);
    assert!(
        st.contains("credential anthropic  header  sandbox  missing  not set: sekimore-vm credentials set anthropic"),
        "{st}"
    );

    // never an argument
    for args in [
        &["credentials", "set", "anthropic", VALUE][..],
        &["credentials", "set", "anthropic", "--value", VALUE],
        &["credentials", "set"],
    ] {
        let (code, t) = h.says(args);
        assert_eq!(code, 2, "{args:?}: {t}");
        assert!(t.contains("usage:"), "{t}");
    }
    let (code, t) = h.says(&["credentials", "set", "other"]);
    assert_eq!(code, 1, "{t}");
    let o = h.run(&["credentials", "set", "anthropic"], "");
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("no value, nothing changed"));

    let mut set = h
        .cli(&["credentials", "set", "anthropic", "--expires", "8h"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut seen = Vec::new();
    for p in [pid, set.id()] {
        for f in ["cmdline", "environ"] {
            let f = PathBuf::from(format!("/proc/{p}/{f}"));
            match std::fs::read(&f) {
                Ok(b) => seen.push((f.clone(), b)),
                // set has turned core dumps off, and with them the reading of its memory
                Err(e) if p == set.id() && e.kind() == std::io::ErrorKind::PermissionDenied => {}
                Err(e) => panic!("{}: {e}", f.display()),
            }
        }
    }
    set.stdin
        .take()
        .unwrap()
        .write_all(format!("{VALUE}\n").as_bytes())
        .unwrap();
    let o = set.wait_with_output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        o.status.success(),
        "{out}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(
        out,
        "credential anthropic  header  sandbox  set, ends in 8 h  typed\n"
    );
    seen.push(("the output of set".into(), [o.stdout, o.stderr].concat()));
    {
        let g = h.gw();
        let puts = g.puts("anthropic");
        assert_eq!(puts.len(), 1, "{puts:?}");
        let b = &puts[0];
        assert_eq!(
            (&b["instance"], &b["kind"], &b["hosts"], &b["value"]),
            (
                &json!("5f0c"),
                &json!("header"),
                &json!(["api.anthropic.com"]),
                &json!(VALUE)
            )
        );
        let e = b["expires_unix"].as_u64().unwrap();
        assert!(e.abs_diff(now() + 8 * 3600) < 60, "{e}");
        // the same GET after it, and nothing is given twice
    }
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(h.gw().puts("anthropic").len(), 1);

    for args in [
        &["credentials", "ls"][..],
        &["credentials", "ls", "--json"],
        &["status"],
        &["status", "-v"],
        &["status", "--json"],
    ] {
        let (code, t) = h.says(args);
        assert_eq!(code, 0, "{args:?}: {t}");
        assert!(t.contains("anthropic"), "{t}");
        seen.push((args.join(" ").into(), t.into_bytes()));
    }
    let (_, j) = h.says(&["status", "--json"]);
    let j: Value = serde_json::from_str(&j).unwrap();
    let row = &j["daemon"]["credentials"][0];
    assert_eq!(
        (
            &row["name"],
            &row["state"],
            &row["zones"],
            &row["source"],
            &row["variables"]
        ),
        (
            &json!("anthropic"),
            &json!("set"),
            &json!(["sandbox"]),
            &json!("typed"),
            &json!(["ANTHROPIC_API_KEY"])
        )
    );
    let (_, v) = h.says(&["status", "-v"]);
    assert!(
        v.contains("  in the containers as ANTHROPIC_API_KEY\n"),
        "{v}"
    );

    // the service starts again and has nothing: the daemon gives it again, for the new instance
    h.gw().restart();
    until("given again", || h.gw().puts("anthropic").len() == 2);
    assert_eq!(h.gw().puts("anthropic")[1]["instance"], "5f0c1");

    // rules of a zone that does not run: it waits
    let (code, t) = h.says(&["credentials", "clear", "anthropic"]);
    assert_eq!((code, t.as_str()), (0, "anthropic cleared\n"));
    {
        let g = h.gw();
        let del = g.seen.iter().rfind(|(m, _, _)| m == "DELETE").unwrap();
        assert_eq!(del.1, "/v1/tenants/sandbox/credentials/anthropic");
        assert_eq!(del.2, json!({"instance": "5f0c1"}));
        assert!(g.values.is_empty());
    }
    let (_, t) = h.says(&["credentials", "ls"]);
    assert_eq!(
        t,
        "credential anthropic  header  sandbox  missing  not set: sekimore-vm credentials set anthropic\n"
    );
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(
        h.gw().puts("anthropic").len(),
        2,
        "not given after the clear"
    );

    // without --expires: as long as the gateway takes, by its clock, which is behind
    let o = h.run(&["credentials", "set", "anthropic"], &format!("{VALUE}\n"));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let e = h.gw().puts("anthropic")[2]["expires_unix"]
        .as_u64()
        .unwrap();
    assert!(
        e <= gw_now() + 7 * 24 * 3600 && e + 3600 > now() + 7 * 24 * 3600,
        "{e}"
    );
    seen.push(("the second set".into(), [o.stdout, o.stderr].concat()));

    // the rules are withdrawn: the value goes, here and at the gateway, and approving them again
    // does not bring it back
    let deletes = |h: &Home| h.gw().seen.iter().filter(|s| s.0 == "DELETE").count();
    let before = deletes(&h);
    h.approve(vec![]);
    until("dropped at the gateway", || deletes(&h) > before);
    assert!(h.gw().values.is_empty());
    let (_, t) = h.says(&["credentials", "ls"]);
    assert!(!t.contains("anthropic"), "{t}");
    h.approve(vec![approved(
        "sandbox",
        "anthropic",
        "header",
        &["api.anthropic.com"],
    )]);
    std::thread::sleep(Duration::from_secs(1));
    let (_, t) = h.says(&["credentials", "ls"]);
    assert!(t.contains("anthropic  header  sandbox  missing"), "{t}");
    assert_eq!(h.gw().puts("anthropic").len(), 3, "not given again");

    files(&h.0, &mut seen);
    let log = seen
        .iter()
        .rfind(|(p, _)| p.ends_with("daemon.log"))
        .unwrap();
    let log = String::from_utf8_lossy(&log.1);
    assert!(log.contains("anthropic for sandbox: given"), "{log}");
    assert!(log.contains("anthropic: cleared had=true"), "{log}");
    assert!(
        log.contains("anthropic: the approved rules no longer name it: it was dropped"),
        "{log}"
    );
    nowhere(&seen, &[VALUE, VALUE_64]);
}

#[test]
fn the_hosts_are_those_of_the_hosts_own_copy_not_the_gateways_answer() {
    // the gateway's rules would send it to one more host than the person approved
    let openai = Rule {
        kind: "bearer",
        region: None,
        header: None,
        hosts: vec!["api.openai.com", "llm.other.example"],
    };
    let gw = Gw {
        instance: "a1".into(),
        rules: rules("trusted", "openai", openai),
        ..Gw::default()
    };
    let mut h = Home::new("hosts", gw);
    h.starts();
    h.approve(vec![approved(
        "trusted",
        "openai",
        "bearer",
        &["api.openai.com"],
    )]);
    let o = h.run(&["credentials", "set", "openai"], "sk-test-openai\n");
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(
        out.contains("credential openai  bearer  trusted  set, ends in 7 days  typed  the gateway refused it: hosts: the rules in force send openai to api.openai.com, llm.other.example, not the hosts given (422)"),
        "{out}"
    );
    let g = h.gw();
    let puts = g.puts("openai");
    assert_eq!(puts[0]["hosts"], json!(["api.openai.com"]));
    assert_eq!(puts[0]["token"], "sk-test-openai");
    assert!(g.values.is_empty());
}

/// A stand-in for the AWS CLI: what it is asked goes to `args`; `mode` says what it answers.
const AWS: &str = r#"#!/bin/sh
d=$(dirname "$0")
echo "$*" >> "$d/args"
n=$(($(cat "$d/n" 2>/dev/null || echo 0) + 1)); echo $n > "$d/n"
mode=$(cat "$d/mode" 2>/dev/null)
end=$(date -u -d "@$(($(date +%s) + $(cat "$d/secs")))" +%Y-%m-%dT%H:%M:%SZ)
case "$1 $2 $mode" in
  "configure export-credentials expired")
    echo "Error when retrieving token from sso: Token has expired and refresh failed" >&2; exit 255 ;;
  "configure export-credentials keys")
    printf '{"Version": 1, "AccessKeyId": "AKIALONGLIVED%s", "SecretAccessKey": "LongLivedSecret%s"}\n' $n $n ;;
  "configure export-credentials "*)
    printf '{"Version": 1, "AccessKeyId": "ASIAROLE%s", "SecretAccessKey": "RoleSecret%s", "SessionToken": "RoleToken%s", "Expiration": "%s"}\n' $n $n $n "$end" ;;
  "sts get-session-token "*)
    printf '{"Credentials": {"AccessKeyId": "ASIASESSION%s", "SecretAccessKey": "SessionSecret%s", "SessionToken": "SessionToken%s", "Expiration": "%s"}}\n' $n $n $n "$end" ;;
  *) echo "unknown" >&2; exit 2 ;;
esac
"#;

const BEDROCK: [&str; 2] = [
    "bedrock-runtime.us-east-1.amazonaws.com",
    "bedrock.us-east-1.amazonaws.com",
];

fn aws_home(test: &str, secs: u64, mode: &str) -> Home {
    let mut h = aws_home_without_daemon(test, secs, mode);
    h.starts();
    h.approve(vec![approved("sandbox", "bedrock", "aws-sigv4", &BEDROCK)]);
    h
}

fn aws_home_without_daemon(test: &str, secs: u64, mode: &str) -> Home {
    let bedrock = Rule {
        kind: "aws-sigv4",
        region: Some("us-east-1"),
        header: None,
        hosts: BEDROCK.to_vec(),
    };
    let gw = Gw {
        instance: "b2".into(),
        rules: rules("sandbox", "bedrock", bedrock),
        ..Gw::default()
    };
    let h = Home::new(test, gw);
    let bin = h.0.join("bin");
    std::fs::write(bin.join("aws"), AWS).unwrap();
    std::fs::set_permissions(bin.join("aws"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(bin.join("secs"), secs.to_string()).unwrap();
    std::fs::write(bin.join("mode"), mode).unwrap();
    h
}

#[test]
fn an_aws_profile_is_read_on_the_host_and_read_again_before_it_ends() {
    // ends within the minute the daemon of the test reads again before the end
    let h = aws_home("sso", 45, "sso");
    let (code, t) = h.says(&["credentials", "set", "bedrock"]);
    assert_eq!(code, 1, "{t}");
    assert!(t.contains("bedrock is an AWS credential: --profile"), "{t}");
    let (code, t) = h.says(&["credentials", "set", "bedrock", "--profile", "-x"]);
    assert_eq!(code, 1, "{t}");
    let (code, t) = h.says(&["credentials", "set", "bedrock", "--profile", "dev"]);
    assert_eq!(code, 0, "{t}");
    assert!(
        t.starts_with(&format!(
            "credential bedrock  aws-sigv4  sandbox  set, ends in 1 min  profile dev by {}",
            h.0.join("bin/aws").display()
        )),
        "{t}"
    );
    let first = h.gw().puts("bedrock")[0].clone();
    assert_eq!(
        (
            &first["kind"],
            &first["region"],
            &first["hosts"],
            &first["access_key_id"],
            &first["secret_access_key"],
            &first["session_token"]
        ),
        (
            &json!("aws-sigv4"),
            &json!("us-east-1"),
            &json!(BEDROCK),
            &json!("ASIAROLE1"),
            &json!("RoleSecret1"),
            &json!("RoleToken1")
        )
    );
    until("read again", || h.gw().puts("bedrock").len() >= 2);
    let second = h.gw().puts("bedrock")[1].clone();
    assert_eq!(second["access_key_id"], "ASIAROLE2");
    assert!(second["expires_unix"].as_u64() >= first["expires_unix"].as_u64());
    let args = std::fs::read_to_string(h.0.join("bin/args")).unwrap();
    assert!(
        args.starts_with("configure export-credentials --profile dev --format process\n"),
        "{args}"
    );
    assert!(!args.contains("sts"), "{args}");

    let mut seen = Vec::new();
    files(&h.0.join("log"), &mut seen);
    for args in [&["credentials", "ls", "--json"][..], &["status", "--json"]] {
        seen.push((args.join(" ").into(), h.says(args).1.into_bytes()));
    }
    nowhere(&seen, &["RoleSecret", "RoleToken"]);
}

#[test]
fn access_keys_go_only_as_a_session_of_sts() {
    let h = aws_home("keys", 3600, "keys");
    let (code, t) = h.says(&["credentials", "set", "bedrock", "--profile", "ci"]);
    assert_eq!(code, 0, "{t}");
    let args = std::fs::read_to_string(h.0.join("bin/args")).unwrap();
    assert_eq!(
        args,
        "configure export-credentials --profile ci --format process\n\
         sts get-session-token --profile ci --duration-seconds 43200 --output json\n"
    );
    let b = h.gw().puts("bedrock")[0].clone();
    assert_eq!(
        (&b["access_key_id"], &b["session_token"]),
        (&json!("ASIASESSION2"), &json!("SessionToken2"))
    );
    let all = h
        .gw()
        .seen
        .iter()
        .map(|s| s.2.to_string())
        .collect::<String>();
    assert!(
        !all.contains("LongLived"),
        "the long-lived key went to the gateway"
    );
}

#[test]
fn a_profile_that_cannot_be_read_says_why_and_nothing_is_given() {
    let h = aws_home("expired", 3600, "expired");
    let (code, t) = h.says(&["credentials", "set", "bedrock", "--profile", "dev"]);
    assert_eq!(code, 1, "{t}");
    let aws = h.0.join("bin/aws").display().to_string();
    assert_eq!(
        t,
        format!("credential bedrock  aws-sigv4  sandbox  missing  profile dev by {aws}  profile dev: the AWS CLI ended with 255 and 75 bytes on stderr: in a terminal, aws configure export-credentials --profile dev says why; after aws sso login --profile dev it is read again within a minute\n")
    );
    // what it said is in no log: it may quote what it read
    let log = std::fs::read_to_string(h.0.join("log/daemon.log")).unwrap();
    assert!(!log.contains("Token has expired"), "{log}");
    assert!(h.gw().puts("bedrock").is_empty());
    // the person signs in again: the next try, a while later, gives it
    std::fs::write(h.0.join("bin/mode"), "sso").unwrap();
    until("given after the sign-in", || {
        !h.gw().puts("bedrock").is_empty()
    });
    let (_, t) = h.says(&["credentials", "ls"]);
    assert!(
        t.contains(&format!(
            "bedrock  aws-sigv4  sandbox  set, ends in 60 min  profile dev by {aws}\n"
        )),
        "{t}"
    );
}

/// The AWS CLI runs with the person's rights: never one that a zone, or anybody else, can change.
#[test]
fn an_aws_cli_that_others_can_write_is_refused() {
    let mut h = aws_home_without_daemon("refused", 3600, "sso");
    for dir in ["synced/bin", "open/bin"] {
        let p = h.0.join(dir).join("aws");
        std::fs::copy(h.0.join("bin/aws"), &p).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (synced, open, bin) = (
        h.0.join("synced/bin"),
        h.0.join("open/bin"),
        h.0.join("bin"),
    );
    h.starts_on(&[synced, open, bin]);
    h.approve(vec![approved("sandbox", "bedrock", "aws-sigv4", &BEDROCK)]);
    let (code, t) = h.says(&["credentials", "set", "bedrock", "--profile", "dev"]);
    assert_eq!(code, 1, "{t}");
    assert!(
        t.contains("aws is in") && t.contains("which is synced with a zone"),
        "{t}"
    );
    assert!(!h.0.join("bin/args").exists(), "it ran");
    let (_, t) = h.says(&["credentials", "ls"]);
    assert!(
        t.contains("bedrock  aws-sigv4  sandbox  missing  not set"),
        "{t}"
    );
    drop(h);

    let mut h = aws_home_without_daemon("open", 3600, "sso");
    let p = h.0.join("open/bin/aws");
    std::fs::copy(h.0.join("bin/aws"), &p).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (open, bin) = (h.0.join("open/bin"), h.0.join("bin"));
    h.starts_on(&[open, bin]);
    h.approve(vec![approved("sandbox", "bedrock", "aws-sigv4", &BEDROCK)]);
    let (code, t) = h.says(&["credentials", "set", "bedrock", "--profile", "dev"]);
    assert_eq!(code, 1, "{t}");
    assert!(t.contains("which everyone can write"), "{t}");
    assert!(!h.0.join("open/bin/args").exists(), "it ran");
}
