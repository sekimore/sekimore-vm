//! The person's token for a forge, from the sign-in to the gateway: the real CLI and the daemon's
//! part, each a process of its own, and the guest agent. The gateway is a stand-in here, but for
//! the last test. No real forge, and no key store of the system.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sekimore_vm_api::{
    ApprovedSecret, ApprovedSecrets, DaemonInfo, GatewayAnswer, GatewayCall, Login, SecretId,
    Status, PATH_LOGIN, PATH_PROXY, PATH_SECRETS_APPROVED,
};
use sekimore_vm_guest_agent::Config;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::handlers::route;
use sekimore_vm_service::http::{read_request, roundtrip, write_response};
use sekimore_vm_service::runtime::{Api, ApiError};
use sekimore_vm_service::secrets::store::{Memory, Store, Value};
use sekimore_vm_service::secrets::Secrets;

/// The gateway's API is at the socket.
struct Vm(PathBuf, Arc<Secrets>);

impl Api for Vm {
    fn status(&self) -> Status {
        Status {
            daemon: Some(DaemonInfo {
                pid: std::process::id(),
                version: "test".into(),
                openvmm_commit: String::new(),
                vmm: String::new(),
                signing: Default::default(),
                secrets: self.1.status(),
                proxy: self.1.proxy_status(),
                credentials: vec![],
            }),
            // as it says what the gateway has, too
            vms: vec![serde_json::from_value(serde_json::json!({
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
    fn secrets(&self) -> Option<&Secrets> {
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
    fn gateway(&self, c: &GatewayCall) -> Result<GatewayAnswer, ApiError> {
        let body = c.body.as_ref().map_or(String::new(), |b| b.to_string());
        let mut s = UnixStream::connect(&self.0).unwrap();
        let (code, b) = roundtrip(&mut s, &c.method, &c.path, body.as_bytes()).unwrap();
        Ok(GatewayAnswer {
            code,
            body: serde_json::from_slice(&b).unwrap(),
        })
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

/// Says that it lasts, so the daemon writes down what it has.
#[derive(Default)]
struct Lasting(Memory);

impl Store for Lasting {
    fn place(&self) -> &'static str {
        "a test"
    }
    fn lasts(&self) -> bool {
        true
    }
    fn put(&self, key: &str, value: &Value) -> Result<(), String> {
        self.0.put(key, value)
    }
    fn get(&self, key: &str) -> Result<Option<Value>, String> {
        self.0.get(key)
    }
    fn remove(&self, key: &str) -> Result<(), String> {
        self.0.remove(key)
    }
}

/// Not a test: the daemon of the next one, which starts it.
#[test]
#[ignore = "the daemon of another test"]
fn daemon() {
    let Some(home) = std::env::var_os("SEKIMORE_VM_HOME").map(PathBuf::from) else {
        return;
    };
    let config = Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => Some(home.clone()),
        "SEKIMORE_VM_CONFIG" => Some(home.join("config.toml")),
        _ => None,
    })
    .unwrap();
    let secrets = Arc::new(Secrets::new(
        Box::<Lasting>::default(),
        home.join("secrets.json"),
        config,
    ));
    let vm = Arc::new(Vm(home.join("gw.sock"), secrets.clone()));
    let api: Arc<dyn Api> = vm.clone();
    std::thread::spawn(move || secrets.run(&api));
    for c in UnixListener::bind(home.join("api/api.sock"))
        .unwrap()
        .incoming()
    {
        let (mut c, vm) = (c.unwrap(), vm.clone());
        std::thread::spawn(move || {
            let Ok(r) = read_request(&mut c) else { return };
            // as the daemon's own: a time limit for reads is not the client's end
            c.set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();
            if r.path == PATH_LOGIN {
                let l: Login = serde_json::from_slice(&r.body).unwrap();
                let gone = c.try_clone().ok();
                vm.1.login(&*vm, &l, &mut c, gone).unwrap();
                return;
            }
            let (code, body) = route(&*vm, &r.method, &r.path, &r.body);
            write_response(&mut c, code, &body).unwrap();
        });
    }
}

const TOKEN: &str = "gho_Test0123456789";
const TOKEN_64: &str = "Z2hvX1Rlc3QwMTIzNDU2Nzg5";
const ASKED: &str = "{\"event\":\"secret\",\"id\":\"5f\",\"tenant\":\"sandbox\",\"project\":\"shop\",\"name\":\"github\",\"reason\":\"needed\"}\n";

/// A gateway: a sign-in that waits for the file `who` after the token, and one question for it.
fn gateway(home: &Path) {
    let l = UnixListener::bind(home.join("gw.sock")).unwrap();
    let home = home.to_path_buf();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let (mut c, home) = (c.unwrap(), home.clone());
            std::thread::spawn(move || {
                let r = read_request(&mut c).unwrap();
                let head = "HTTP/1.1 200 OK\r\n\r\n";
                match r.path.as_str() {
                    "/v1/logins" => {
                        std::fs::write(home.join("asked"), &r.body).unwrap();
                        let mode = std::fs::read_to_string(home.join("mode")).unwrap_or_default();
                        let secs = if mode.starts_with("expire") { 1 } else { 900 };
                        let page = format!("{{\"event\":\"device\",\"url\":\"https://github.com/login/device\",\"code\":\"AB-12\",\"expires_secs\":{secs}}}");
                        writeln!(c, "{head}{page}").unwrap();
                        match mode.as_str() {
                            // as sekimore-gw does at the code's end
                            "expire-said" => {
                                std::thread::sleep(Duration::from_secs(1));
                                writeln!(c, "{{\"event\":\"failed\",\"why\":\"the code was not typed in time: sign in again\"}}").unwrap();
                                return;
                            }
                            "fail" => {
                                writeln!(c, "{{\"event\":\"failed\",\"why\":\"access_denied: the person said no\"}}").unwrap();
                                return;
                            }
                            // says nothing more, until the daemon closes the request
                            "hold" | "expire" => {
                                let mut b = [0u8; 64];
                                while !matches!(c.read(&mut b), Ok(0) | Err(_)) {}
                                std::fs::write(home.join("closed"), "").unwrap();
                                return;
                            }
                            _ => {}
                        }
                        writeln!(c, "{{\"event\":\"value\",\"value_base64\":\"{TOKEN_64}\",\"missing_scopes\":[]}}").unwrap();
                        until("who", || home.join("who").exists());
                        writeln!(
                            c,
                            "{{\"event\":\"who\",\"login\":\"octocat\",\"note\":null}}"
                        )
                        .unwrap();
                    }
                    "/v1/upstream-proxy" => {
                        let there = home.join("proxied").exists();
                        if r.method == "PUT" {
                            let b = String::from_utf8_lossy(&r.body).into_owned();
                            assert_eq!(
                                b,
                                format!(
                                    "{{\"proxy\":{{\"url\":\"{PROXY}\",\"user\":\"gateway\"}}}}"
                                )
                            );
                            std::fs::write(home.join("proxied"), "").unwrap();
                        }
                        let s = match there {
                            true => format!("{{\"state\":\"proxy\",\"url\":\"{PROXY}\",\"user\":\"gateway\",\"error\":null}}"),
                            false => "{\"state\":\"not said\"}".into(),
                        };
                        write_response(&mut c, 200, s.as_bytes()).unwrap();
                    }
                    "/v1/upstream-proxy/check" => {
                        let s = match home.join("refuse").exists() {
                            true => {
                                "{\"ok\":false,\"error\":\"no connection to the upstream proxy\"}"
                            }
                            false => "{\"ok\":true,\"error\":null}",
                        };
                        write_response(&mut c, 200, s.as_bytes()).unwrap();
                    }
                    "/v1/events" => {
                        writeln!(c, "{head}{{\"event\":\"listening\"}}").unwrap();
                        until("ask", || home.join("ask").exists());
                        c.write_all(ASKED.as_bytes()).unwrap();
                        std::thread::sleep(Duration::from_secs(60));
                    }
                    "/v1/events/5f/answer" => {
                        let given = String::from_utf8_lossy(&r.body).contains(TOKEN_64);
                        write_response(&mut c, 200, b"{}").unwrap();
                        // whether, not what: the folder is searched
                        std::fs::write(home.join("given"), given.to_string()).unwrap();
                    }
                    _ => write_response(&mut c, 200, b"{}").unwrap(),
                }
            });
        }
    });
}

fn until(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < end, "not in 30 s: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Home(PathBuf, Option<Child>);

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
    fn cli(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"));
        c.args(args)
            .env("SEKIMORE_VM_HOME", &self.0)
            .env("SEKIMORE_VM_CONFIG", self.0.join("config.toml"));
        c
    }

    /// The daemon, a process of its own; its number.
    fn starts(&mut self) -> u32 {
        let d = &self.0;
        let log = std::fs::File::create(d.join("log/daemon.log")).unwrap();
        let daemon = Command::new(std::env::current_exe().unwrap())
            .args(["daemon", "--exact", "--ignored", "--nocapture"])
            .env("SEKIMORE_VM_HOME", d)
            // whatever it would leave behind is searched, too
            .env("TMPDIR", d.join("log"))
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let pid = daemon.id();
        self.1 = Some(daemon);
        let socket = d.join("api/api.sock");
        until("a daemon", || UnixStream::connect(&socket).is_ok());
        pid
    }

    /// The host config `t`, in place of what was set, as the kits set it.
    fn settings(&self, t: &str) {
        let f = self.0.join("import.toml");
        std::fs::write(&f, t).unwrap();
        let o = self
            .cli(&["config", "--import", f.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    fn says(&self, args: &[&str]) -> String {
        let o = self.cli(args).output().unwrap();
        let t = [o.stdout, o.stderr].concat();
        String::from_utf8(t).unwrap()
    }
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

#[test]
fn the_token_is_in_no_file_no_log_no_argument_and_no_output_of_the_host() {
    let d = std::env::temp_dir().join(format!("svm-secrets-{}", std::process::id()));
    std::fs::create_dir_all(d.join("api")).unwrap();
    std::fs::create_dir_all(d.join("log")).unwrap();
    let mut h = Home(d.clone(), None);
    // never the app that real sign-ins use
    let settings = "[forges.\"github.com\"]\noauth_client_id = \"test-id\"\nscopes = [\"repo\"]\n";
    h.settings(settings);
    gateway(&d);
    let pid = h.starts();
    let socket = d.join("api/api.sock");
    let approved = ApprovedSecrets {
        project: "shop".into(),
        secrets: vec![ApprovedSecret {
            zone: "sandbox".into(),
            name: "github".into(),
            host: Some("github.com".into()),
        }],
    };
    let body = serde_json::to_vec(&approved).unwrap();
    let mut s = UnixStream::connect(&socket).unwrap();
    let r = roundtrip(&mut s, "POST", PATH_SECRETS_APPROVED, &body).unwrap();
    assert_eq!(r.0, 200);
    let row = "secret github  github.com  sandbox  not signed in: sekimore-vm login github";
    let st = h.says(&["status"]);
    assert!(st.contains(row), "{st}");

    let mut login = h
        .cli(&["login", "github"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // the token is kept, and the command still runs
    let note = d.join("secrets.json");
    until("a token", || note.exists());
    let mut seen = Vec::new();
    for p in [pid, login.id()] {
        for f in ["cmdline", "environ"] {
            let f = PathBuf::from(format!("/proc/{p}/{f}"));
            let b = std::fs::read(&f).unwrap();
            assert!(!b.is_empty(), "{}", f.display());
            seen.push((f, b));
        }
    }
    // also what is written over later
    files(&d, &mut seen);
    std::fs::write(d.join("who"), "").unwrap();
    let mut out = String::new();
    for l in BufReader::new(login.stdout.take().unwrap()).lines() {
        out += &(l.unwrap() + "\n");
    }
    let o = login.wait_with_output().unwrap();
    assert!(o.status.success());
    assert!(
        out.ends_with("signed in to github.com as octocat, kept in a test\n"),
        "{out}"
    );
    seen.push((
        "the output of login".into(),
        [out.into_bytes(), o.stderr].concat(),
    ));

    // it is there all the same
    std::fs::write(d.join("ask"), "").unwrap();
    until("an answer", || {
        std::fs::read(d.join("given")).is_ok_and(|b| !b.is_empty())
    });
    assert_eq!(std::fs::read_to_string(d.join("given")).unwrap(), "true");
    for args in [
        &["status"][..],
        &["status", "--json"],
        &["logout", "github"],
    ] {
        let t = h.says(args);
        assert!(t.contains("github.com"), "{t}");
        seen.push((args.join(" ").into(), t.into_bytes()));
    }
    files(&d, &mut seen);
    let log = seen
        .iter()
        .rfind(|(p, _)| p.ends_with("daemon.log"))
        .unwrap();
    let log = String::from_utf8_lossy(&log.1);
    assert!(log.contains("github for sandbox: given"), "{log}");
    assert!(seen.iter().any(|(p, _)| *p == note));
    for (what, b) in &seen {
        for t in [TOKEN, TOKEN_64] {
            let there = b.windows(t.len()).any(|w| w == t.as_bytes());
            assert!(!there, "the token is in {}", what.display());
        }
    }
}

const PROXY: &str = "http://proxy.example:8080";
const PASSWORD: &str = "pr0xy-Pass word";
const PASSWORD_64: &str = "cHIweHktUGFzcyB3b3Jk";

#[test]
fn the_password_of_the_proxy_is_kept_checked_and_shown_nowhere() {
    let d = std::env::temp_dir().join(format!("svm-proxy-{}", std::process::id()));
    std::fs::create_dir_all(d.join("api")).unwrap();
    std::fs::create_dir_all(d.join("log")).unwrap();
    let mut h = Home(d.clone(), None);
    gateway(&d);
    let pid = h.starts();
    let t = h.says(&["proxy", "check"]);
    assert!(
        t.contains("no upstream proxy: sekimore-vm config proxy.url http://"),
        "{t}"
    );
    assert_eq!(h.says(&["config", "proxy.url", PROXY]), "");
    assert_eq!(h.says(&["config", "proxy.user", "gateway"]), "");
    let t = h.says(&["status"]);
    let line = format!("proxy  {PROXY} as gateway");
    assert!(
        t.contains(&format!(
            "{line}  no password: sekimore-vm proxy password\n"
        )),
        "{t}"
    );
    let mut seen = vec![("status".into(), t.into_bytes())];
    let give = |v: &str| {
        let mut c = h
            .cli(&["proxy", "password"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(v.as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        let t = String::from_utf8([o.stdout, o.stderr].concat()).unwrap();
        (o.status.success(), t)
    };
    assert_eq!(
        give("\n"),
        (
            false,
            "sekimore-vm: proxy: no password, nothing changed\n".into()
        )
    );
    let (ok, t) = give(&format!("{PASSWORD}\n"));
    assert!(ok, "{t}");
    assert_eq!(t, "kept in a test\nthe proxy counts from the next up\n");
    let t = h.says(&["proxy", "check"]);
    assert!(
        t.contains("was not told of the proxy in your settings: sekimore-vm up"),
        "{t}"
    );

    // as `up` does it
    let mut s = UnixStream::connect(d.join("api/api.sock")).unwrap();
    let r = roundtrip(&mut s, "POST", PATH_PROXY, b"null").unwrap();
    assert_eq!((r.0, r.1.as_slice()), (200, &b"{\"taken\":true}"[..]));
    let takes = format!("the gateway reaches {PROXY}\nwhether it takes the password: sekimore-vm status, after something went out\n");
    assert_eq!(h.says(&["proxy", "check"]), takes);
    let (ok, t) = give(PASSWORD);
    assert!(ok && t == format!("kept in a test\n{takes}"), "{t}");
    std::fs::write(d.join("refuse"), "").unwrap();
    let (ok, t) = give(PASSWORD);
    assert!(
        !ok && t.ends_with("no connection to the upstream proxy\n"),
        "{t}"
    );
    seen.push(("password".into(), t.into_bytes()));

    for f in ["cmdline", "environ"] {
        let f = PathBuf::from(format!("/proc/{pid}/{f}"));
        seen.push((f.clone(), std::fs::read(f).unwrap()));
    }
    for args in [&["status"][..], &["status", "--json"], &["status", "-v"]] {
        seen.push((args.join(" ").into(), h.says(args).into_bytes()));
    }
    files(&d, &mut seen);
    assert!(seen.iter().any(|(p, _)| p.ends_with("secrets.json")));
    let forget = ["proxy", "password", "--forget"];
    assert_eq!(h.says(&forget), "the password is no longer in a test\n");
    assert_eq!(h.says(&forget), "no password was kept\n");
    for (what, b) in &seen {
        for t in [PASSWORD, PASSWORD_64] {
            let there = b.windows(t.len()).any(|w| w == t.as_bytes());
            assert!(!there, "the password is in {}", what.display());
        }
    }
}

/// Against a real sekimore-gw with `mode: managed` and a forge that is none, never a real one.
///
/// ```text
/// SEKIMORE_GW_API=/run/sekimore-gw/api.sock FORGE=<host> ZONE=<tenant> PROJECT=<project> STOP=<file>
/// ```
///
/// It signs in for the secret `npm` once `STOP`.login is there, signs out once `STOP`.logout is,
/// and answers the gateway until `STOP` is.
#[test]
#[ignore = "needs a sekimore-gw and a stand-in for a forge"]
fn a_real_gateway_signs_in_and_is_answered() {
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n} is not set"));
    let id = SecretId {
        name: "npm".into(),
        host: var("FORGE"),
    };
    let none = std::env::temp_dir().join(format!("svm-no-home-{}", std::process::id()));
    let config = Paths::from_lookup(|k| (k == "SEKIMORE_VM_HOME").then(|| none.clone())).unwrap();
    let s = Arc::new(Secrets::new(
        Box::<Memory>::default(),
        PathBuf::new(),
        config,
    ));
    let api: Arc<dyn Api> = Arc::new(Vm(var("SEKIMORE_GW_API").into(), s.clone()));
    s.approve(ApprovedSecrets {
        project: var("PROJECT"),
        secrets: vec![ApprovedSecret {
            zone: var("ZONE"),
            name: id.name.clone(),
            host: Some(id.host.clone()),
        }],
    })
    .unwrap();
    let (t, a) = (s.clone(), api.clone());
    std::thread::spawn(move || t.run(&a));
    let show = || println!("status {:?}", s.status());
    std::thread::sleep(Duration::from_secs(2));
    show();
    let wait = |f: &str| {
        while !PathBuf::from(var("STOP") + f).exists() {
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    println!("ready");
    wait(".login");
    let l = Login {
        id: id.clone(),
        client_id: "test-id".into(),
        scopes: vec!["repo".into(), "project".into()],
    };
    let mut out = Vec::new();
    s.login(&*api, &l, &mut out, None).unwrap();
    println!("{}", String::from_utf8(out).unwrap());
    show();
    println!("signed in");
    wait(".logout");
    println!("logout {:?}", s.logout(&*api, &id).unwrap());
    println!("logged out");
    wait("");
}

/// A home with the test app, a stand-in gateway that signs in as `mode` says, and a daemon.
fn json_home(tag: &str, mode: &str) -> Home {
    let d = std::env::temp_dir().join(format!("svm-json-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(d.join("api")).unwrap();
    std::fs::create_dir_all(d.join("log")).unwrap();
    let mut h = Home(d.clone(), None);
    // never the app that real sign-ins use
    h.settings("[forges.\"github.com\"]\noauth_client_id = \"test-id\"\nscopes = [\"repo\"]\n");
    std::fs::write(d.join("mode"), mode).unwrap();
    gateway(&d);
    h.starts();
    h
}

/// `login github --json`, with stdin kept open as a client does; its lines as they come.
fn json_login(h: &Home) -> (Child, std::sync::mpsc::Receiver<String>) {
    let mut c = h
        .cli(&["login", "github", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let out = c.stdout.take().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines() {
            if tx.send(l.unwrap()).is_err() {
                return;
            }
        }
    });
    (c, rx)
}

fn next(rx: &std::sync::mpsc::Receiver<String>, secs: u64) -> String {
    rx.recv_timeout(Duration::from_secs(secs))
        .expect("a line from login --json")
}

/// What is left of it: exit code, the lines after, stderr.
fn ends(
    mut c: Child,
    rx: &std::sync::mpsc::Receiver<String>,
) -> (Option<i32>, Vec<String>, String) {
    let st = c.wait().unwrap();
    let mut err = String::new();
    c.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    let mut rest = Vec::new();
    while let Ok(l) = rx.recv_timeout(Duration::from_secs(5)) {
        rest.push(l);
    }
    (st.code(), rest, err)
}

const CODE_LINE: &str = "{\"step\":\"code\",\"host\":\"github.com\",\"user_code\":\"AB-12\",\"verification_uri\":\"https://github.com/login/device\",\"expires_in\":900,\"app\":null,\"client_id\":\"test-id\",\"scopes\":[\"repo\"]}";

/// The daemon closes the gateway's request soon after the client stopped.
fn closed_soon(h: &Home) {
    let end = Instant::now() + Duration::from_secs(5);
    while !h.0.join("closed").exists() {
        assert!(Instant::now() < end, "the gateway's request is still open");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn login_json_tells_the_code_and_the_end_in_lines() {
    let h = json_home("done", "");
    let (c, rx) = json_login(&h);
    assert_eq!(next(&rx, 30), CODE_LINE);
    // the app and the scopes of the host config, not of the caller
    let asked = std::fs::read_to_string(h.0.join("asked")).unwrap();
    assert!(
        asked.contains("\"client_id\":\"test-id\",\"scopes\":[\"repo\"]"),
        "{asked}"
    );
    std::fs::write(h.0.join("who"), "").unwrap();
    let done = next(&rx, 30);
    let (code, rest, err) = ends(c, &rx);
    assert_eq!(
        done,
        "{\"step\":\"done\",\"login\":\"octocat\",\"missing_scopes\":[],\"extra_scopes\":[],\"note\":null,\"host\":\"github.com\",\"kept_in\":\"a test\",\"login_note\":null}"
    );
    assert_eq!((code, rest, err.as_str()), (Some(0), vec![], ""));
    for t in [TOKEN, TOKEN_64] {
        assert!(!done.contains(t) && !CODE_LINE.contains(t));
    }
}

#[test]
fn login_json_says_a_failure_in_a_line() {
    let h = json_home("fail", "fail");
    let (c, rx) = json_login(&h);
    assert_eq!(next(&rx, 30), CODE_LINE);
    let e = next(&rx, 30);
    let (code, rest, err) = ends(c, &rx);
    assert_eq!(
        e,
        "{\"step\":\"error\",\"reason\":\"failed\",\"error\":\"access_denied: the person said no\"}"
    );
    assert_eq!((code, rest, err.as_str()), (Some(1), vec![], ""));

    // before the daemon: no rules have a secret of that name
    let o = h.cli(&["login", "work", "--json"]).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "{\"step\":\"error\",\"reason\":\"failed\",\"error\":\"no approved rules have a secret work: sekimore-vm login work --host <forge>\"}\n"
    );
    assert!(o.stderr.is_empty());
    // a usage error is what a version without --json says: usage on stderr, nothing on stdout
    for args in [
        &["login", "github", "--json", "--bogus"][..],
        &["logout", "--json"],
    ] {
        let o = h.cli(args).output().unwrap();
        assert_eq!(o.status.code(), Some(2));
        assert!(o.stdout.is_empty());
        assert!(String::from_utf8_lossy(&o.stderr).starts_with("usage:"));
    }
}

#[test]
fn login_json_ends_itself_when_the_code_expires() {
    let h = json_home("expire", "expire");
    let (c, rx) = json_login(&h);
    assert_eq!(next(&rx, 30), CODE_LINE.replace("900", "1"));
    // the gateway says nothing: login stops after the code's end, and a little more
    let e = next(&rx, 30);
    closed_soon(&h);
    let (code, rest, err) = ends(c, &rx);
    assert_eq!(
        e,
        "{\"step\":\"error\",\"reason\":\"expired\",\"error\":\"the code expired: sekimore-vm login github\"}"
    );
    assert_eq!((code, rest, err.as_str()), (Some(1), vec![], ""));

    // the gateway says so at the code's end, which began a little earlier there
    let h = json_home("expire-said", "expire-said");
    let (c, rx) = json_login(&h);
    assert_eq!(next(&rx, 30), CODE_LINE.replace("900", "1"));
    let e = next(&rx, 30);
    let (code, rest, err) = ends(c, &rx);
    assert_eq!(
        e,
        "{\"step\":\"error\",\"reason\":\"expired\",\"error\":\"the code was not typed in time: sign in again\"}"
    );
    assert_eq!((code, rest, err.as_str()), (Some(1), vec![], ""));
}

#[test]
fn login_json_stops_at_sigterm_and_at_the_end_of_stdin() {
    for by in ["SIGTERM", "stdin"] {
        let h = json_home(by, "hold");
        let (mut c, rx) = json_login(&h);
        assert_eq!(next(&rx, 30), CODE_LINE);
        match by {
            "SIGTERM" => assert_eq!(unsafe { libc::kill(c.id() as i32, libc::SIGTERM) }, 0),
            _ => drop(c.stdin.take()),
        }
        let last = next(&rx, 10);
        closed_soon(&h);
        let (code, rest, err) = ends(c, &rx);
        assert_eq!(
            last,
            format!("{{\"step\":\"cancelled\",\"by\":\"{by}\",\"kept\":false,\"note\":\"a token may still be kept if the page was approved just before: read sekimore-vm status\"}}")
        );
        assert_eq!((code, rest, err.as_str()), (Some(1), vec![], ""), "{by}");
        let log = h.0.join("log/daemon.log");
        until("the daemon's log", || {
            std::fs::read_to_string(&log).is_ok_and(|t| t.contains("github for github.com"))
        });
        let log = std::fs::read_to_string(&log).unwrap();
        assert!(
            log.contains("github for github.com: not signed in: the command that asked is gone. An unused token may be left"),
            "{log}"
        );
    }
}

#[test]
fn logout_json_is_one_line() {
    let h = json_home("logout", "");
    let (c, rx) = json_login(&h);
    next(&rx, 30);
    std::fs::write(h.0.join("who"), "").unwrap();
    next(&rx, 30);
    assert_eq!(ends(c, &rx).0, Some(0));
    for kept in [true, false] {
        let o = h.cli(&["logout", "github", "--json"]).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&o.stdout),
            format!("{{\"kept\":{kept},\"revoke_url\":\"https://github.com/settings/applications\",\"gateway\":null,\"store\":null}}\n")
        );
        assert_eq!(o.status.code(), Some(0));
        assert!(o.stderr.is_empty());
    }
}
