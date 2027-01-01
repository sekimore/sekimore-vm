//! Against a stand-in for sekimore-gw behind the gw VM's port, and stores in memory: no test
//! touches the key store of the system or a real forge.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use sekimore_vm_api::{ApprovedSecret, GatewayAnswer, GatewayCall, Login, ProxyPassword, Status};
use sekimore_vm_proto::enter::{ToHost, MAGIC};
use sekimore_vm_proto::signing::{asked, HEADER};
use serde_json::Value as Json;

use super::*;
use crate::http::{read_request, write_response};
use crate::runtime::ApiError;
use crate::signing::tests::connection;
use store::Memory;

const TOKEN: &str = "gho_Test0123456789";

/// The way to a gateway that says what a test wants.
#[derive(Default)]
struct Gw {
    up: AtomicBool,
    /// What it answers to `/v1/logins`: a code and lines.
    login: Mutex<(u16, String)>,
    got: Arc<Mutex<Vec<(String, Json)>>>,
    /// The stream of questions.
    events: Arc<Mutex<Option<Stream>>>,
    /// While it is set, a value that came is not answered.
    holds: Arc<AtomicBool>,
    /// From where on a short request gets one byte in 100 ms and never an end.
    trickles: Mutex<Option<&'static str>>,
    /// The code it answers to what it is told of the upstream proxy, and why.
    proxy: Mutex<(u16, &'static str)>,
    told: Mutex<Vec<Json>>,
}

fn trickle(vm: &mut Stream) {
    while vm.write_all(b"x").is_ok() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

impl Api for Gw {
    fn status(&self) -> Status {
        unimplemented!()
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
        assert_eq!(
            (c.method.as_str(), c.path.as_str()),
            ("PUT", "/v1/upstream-proxy")
        );
        self.told.lock().unwrap().push(c.body.clone().unwrap());
        let (code, why) = *self.proxy.lock().unwrap();
        Ok(GatewayAnswer {
            code: if code == 0 { 200 } else { code },
            body: json!({ "error": why }),
        })
    }
    fn open_gw(&self) -> Result<Stream, ApiError> {
        if !self.up.load(Ordering::SeqCst) {
            return Err(ApiError::Busy("not up".into()));
        }
        let (host, mut vm) = connection();
        let (got, events) = (self.got.clone(), self.events.clone());
        let (code, lines) = self.login.lock().unwrap().clone();
        let holds = self.holds.clone();
        let slow = *self.trickles.lock().unwrap();
        std::thread::spawn(move || {
            let mut start = [0; 4 + HEADER];
            vm.read_exact(&mut start).unwrap();
            assert_eq!(start[..4], MAGIC);
            assert_eq!(asked(start[4..].try_into().unwrap()), Some(KIND_API));
            if slow == Some("the start") {
                // a message for the person, longer than it ever gets
                let mut m = Vec::new();
                ToHost::Failed("x".repeat(200)).write(&mut m).unwrap();
                let _ = vm.write_all(&m[..8]);
                return trickle(&mut vm);
            }
            ToHost::Started.write(&mut vm).unwrap();
            let r = read_request(&mut vm).unwrap();
            let body: Json = serde_json::from_slice(&r.body).unwrap_or_default();
            let given = body["value_base64"].is_string();
            got.lock().unwrap().push((r.path.clone(), body));
            let head = b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n";
            match r.path.as_str() {
                "/v1/events" => {
                    vm.write_all(head).unwrap();
                    vm.write_all(b"{\"event\":\"listening\"}\n").unwrap();
                    *events.lock().unwrap() = Some(vm);
                }
                "/v1/logins" if code == 200 => {
                    vm.write_all(head).unwrap();
                    let _ = vm.write_all(lines.as_bytes());
                }
                "/v1/logins" => write_response(&mut vm, code, lines.as_bytes()).unwrap(),
                _ if slow == Some("the head") => {
                    let _ = vm.write_all(b"HTTP/1.1 200 OK\r\nX: ");
                    trickle(&mut vm);
                }
                _ if slow == Some("the body") => {
                    let _ = vm.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9999\r\n\r\n");
                    trickle(&mut vm);
                }
                _ => {
                    while given && holds.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let _ = write_response(&mut vm, 200, b"{}");
                }
            }
        });
        Ok(host)
    }
}

/// Its values are there after the daemon ended.
struct Lasting(Arc<Memory>);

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

/// Takes everything and gives nothing back.
struct Leaking;

impl Store for Leaking {
    fn place(&self) -> &'static str {
        "a sieve"
    }
    fn lasts(&self) -> bool {
        false
    }
    fn put(&self, _: &str, _: &Value) -> Result<(), String> {
        Ok(())
    }
    fn get(&self, _: &str) -> Result<Option<Value>, String> {
        Ok(None)
    }
    fn remove(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

struct Stage {
    gw: Arc<Gw>,
    s: Arc<Secrets>,
    log: Arc<Mutex<Vec<String>>>,
}

fn stage_with(store: Box<dyn Store>, file: PathBuf) -> Stage {
    stage_of(store, file, no_config())
}

/// A home that is not there: no host config.
fn no_config() -> Paths {
    let home = std::env::temp_dir().join(format!("svm-no-home-{}", std::process::id()));
    Paths::from_lookup(|k| (k == "SEKIMORE_VM_HOME").then(|| home.clone())).unwrap()
}

fn stage_of(store: Box<dyn Store>, file: PathBuf, settings: Paths) -> Stage {
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let l = log.clone();
    let say = move |m: &str| l.lock().unwrap().push(m.into());
    let gw = Arc::new(Gw::default());
    gw.up.store(true, Ordering::SeqCst);
    Stage {
        gw,
        s: Arc::new(Secrets::with_log(store, file, settings, Box::new(say))),
        log,
    }
}

fn stage() -> Stage {
    stage_with(Box::<Memory>::default(), PathBuf::new())
}

fn id() -> SecretId {
    SecretId {
        name: "github".into(),
        host: "github.com".into(),
    }
}

fn approved() -> ApprovedSecrets {
    let of = |zone: &str, name: &str, host: Option<&str>| ApprovedSecret {
        zone: zone.into(),
        name: name.into(),
        host: host.map(String::from),
    };
    ApprovedSecrets {
        project: "shop".into(),
        secrets: vec![
            of("sandbox", "github", Some("github.com")),
            of("trusted", "github", Some("github.com")),
            of("sandbox", "npm", None),
        ],
    }
}

fn b64(s: &str) -> String {
    BASE64_STANDARD.encode(s)
}

fn device() -> String {
    "{\"event\":\"device\",\"url\":\"https://github.com/login/device\",\"code\":\"AB-12\",\"expires_secs\":900,\"scopes\":[]}\n".into()
}

fn value() -> String {
    format!(
        "{{\"event\":\"value\",\"value_base64\":\"{}\",\"scopes\":[],\"missing_scopes\":[\"project\"],\"extra_scopes\":[]}}\n",
        b64(TOKEN)
    )
}

const LEFT: &str =
    "An unused token may be left: see the applications at https://github.com/settings/applications";
const WHO: &str = "{\"event\":\"who\",\"login\":\"octocat\",\"note\":null}\n";

impl Stage {
    fn wait<T>(&self, what: &str, f: impl Fn() -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if let Some(t) = f() {
                return t;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no {what}: {:?}", self.log.lock().unwrap());
    }

    fn listens(&self) {
        let (s, api) = (self.s.clone(), self.gw.clone() as Arc<dyn Api>);
        std::thread::spawn(move || s.run(&api));
        self.wait("stream", || {
            self.gw.events.lock().unwrap().as_ref().map(|_| ())
        });
        self.wait("listening", || self.s.lock().stream.is_none().then_some(()));
    }

    /// The gateway's question, and the answer it gets.
    fn question(&self, zone: &str, project: &str, name: &str, reason: &str) -> Json {
        self.asks(json!({"event": "secret", "id": "5f", "tenant": zone, "project": project, "name": name, "reason": reason, "answer_secs": 20}))
    }

    fn proxy_question(&self, proxy: &str, user: &str) -> Json {
        self.asks(json!({"event": "proxy_password", "id": "5f", "proxy": proxy, "user": user, "answer_secs": 20}))
    }

    fn asks(&self, q: Json) -> Json {
        self.gw.got.lock().unwrap().clear();
        let g = self.gw.events.lock().unwrap();
        writeln!(g.as_ref().unwrap(), "{{\"event\":\"later\"}}\n{q}").unwrap();
        drop(g);
        self.wait("answer", || {
            let g = self.gw.got.lock().unwrap();
            let a = g.iter().find(|(p, _)| p == "/v1/events/5f/answer");
            a.map(|(_, b)| b.clone())
        })
    }

    fn login(&self, code: u16, lines: &str) -> (Result<(), (u16, String)>, String) {
        *self.gw.login.lock().unwrap() = (code, lines.into());
        let l = Login {
            id: id(),
            client_id: "test-id".into(),
            scopes: vec!["repo".into()],
        };
        let mut out = Vec::new();
        let r = self.s.login(&*self.gw, &l, &mut out, None);
        (r, String::from_utf8(out).unwrap())
    }
}

#[test]
fn only_what_the_approved_rules_name_is_given() {
    let s = stage();
    s.s.approve(approved()).unwrap();
    s.listens();
    let a = s.question("sandbox", "shop", "github", "needed");
    assert_eq!(a["missing"], true);
    assert_eq!(a["hint"], "on the host, run sekimore-vm login github");
    assert_eq!(
        s.s.status()[0].why.as_deref(),
        Some("not signed in: sekimore-vm login github")
    );
    let (r, _) = s.login(200, &(device() + &value() + WHO));
    r.unwrap();
    let a = s.question("sandbox", "shop", "github", "needed");
    assert_eq!(
        a,
        json!({"tenant": "sandbox", "name": "github", "value_base64": b64(TOKEN)})
    );
    for (zone, project, name) in [
        ("other", "shop", "github"),
        ("sandbox", "other", "github"),
        ("sandbox", "shop", "npm"),
        ("sandbox", "shop", "GitHub"),
        ("sandbox", "shop", "try"),
        ("sandbox", "shop", "\u{1b}[31m"),
    ] {
        let a = s.question(zone, project, name, "needed");
        assert_eq!(a["missing"], true, "{zone} {project} {name}");
        assert!(!a.to_string().contains(&b64(TOKEN)));
    }
    // withdrawn
    s.s.approve(ApprovedSecrets::default()).unwrap();
    assert_eq!(
        s.question("sandbox", "shop", "github", "needed")["missing"],
        true
    );
    let log = s.log.lock().unwrap().join("\n");
    assert_eq!(log.matches("github for sandbox: given").count(), 1, "{log}");
    assert_eq!(log.matches("asked for a name").count(), 1, "{log}");
    assert!(!log.contains(TOKEN) && !log.contains(&b64(TOKEN)) && !log.contains('\u{1b}'));
}

#[test]
fn one_that_the_forge_refuses_twice_is_not_given_again() {
    let s = stage();
    s.s.approve(approved()).unwrap();
    s.listens();
    s.login(200, &(device() + &value() + WHO)).0.unwrap();
    assert!(s.question("sandbox", "shop", "github", "rejected")["value_base64"].is_string());
    let a = s.question("sandbox", "shop", "github", "rejected");
    assert_eq!(
        a["hint"],
        "github.com refuses the token: on the host, run sekimore-vm login github"
    );
    let why = s.s.status()[0].why.clone().unwrap();
    assert!(
        why.contains("may be revoked: sekimore-vm login github"),
        "{why}"
    );
    // a zone cannot take it from the other one
    assert!(s.question("trusted", "shop", "github", "needed")["value_base64"].is_string());
    // and not for good
    let mut g = s.s.lock();
    let r = &mut g.kept.get_mut("github@github.com").unwrap().refused;
    match Instant::now().checked_sub(REFUSED) {
        Some(t) => r.values_mut().for_each(|(_, at)| *at = t),
        // the machine has just started
        None => r.clear(),
    }
    drop(g);
    assert!(s.question("sandbox", "shop", "github", "needed")["value_base64"].is_string());
    s.question("sandbox", "shop", "github", "rejected");
    s.question("sandbox", "shop", "github", "rejected");
    s.login(200, &(device() + &value() + WHO)).0.unwrap();
    assert!(s.question("sandbox", "shop", "github", "needed")["value_base64"].is_string());
    assert_eq!(s.s.status()[0].why, None);
}

#[test]
fn a_sign_in_keeps_the_token_and_shows_it_to_nobody() {
    let s = stage();
    let (r, out) = s.login(
        200,
        &(device() + "{\"event\":\"alive\"}\n" + &value() + WHO),
    );
    r.unwrap();
    let (_, lines) = out.split_once("\r\n\r\n").unwrap();
    let events: Vec<Json> = lines
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let names: Vec<_> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["device", "alive", "stored", "who"]);
    assert_eq!(events[2]["missing_scopes"], json!(["project"]));
    assert!(!out.contains(TOKEN) && !out.contains(&b64(TOKEN)));
    let got = s.gw.got.lock().unwrap().clone();
    assert_eq!(
        got[0],
        (
            "/v1/logins".to_string(),
            json!({"name": "github", "host": "github.com", "client_id": "test-id", "scopes": ["repo"]})
        )
    );
    // so the gateway asks for the new one
    assert_eq!(got[1].0, "/v1/secrets/github/forget");
    let st = &s.s.status()[0];
    assert_eq!((st.kept, st.login.as_deref()), (true, Some("octocat")));
}

#[test]
fn a_sign_in_that_fails_says_why_and_keeps_nothing() {
    let page = |url: &str, code: &str| {
        json!({"event": "device", "url": url, "code": code, "expires_secs": 1}).to_string() + "\n"
    };
    for (lines, why) in [
        (
            page("https://github.com.evil.example/x", "AB-12"),
            "another page than https://github.com/login/device",
        ),
        (
            page("https://evil.example/", "AB-12"),
            "another page than https://github.com/login/device",
        ),
        (
            page("https://github.com/x?next=y", "AB-12"),
            "another page than https://github.com/login/device",
        ),
        (
            page("https://github.com/x", "AB\u{1b}[2J"),
            "another page than https://github.com/login/device",
        ),
        (
            device() + "{\"event\":\"failed\",\"why\":\"you refused it\"}\n",
            "you refused it",
        ),
        // also a token's line without its end
        (device(), LEFT),
        (device() + value().trim_end(), LEFT),
        (device() + &value()[..60], LEFT),
        (device() + &device(), "a second page"),
        (value(), "before you were asked"),
        (
            page("https://github.com/apps/other/installations/new", "AB-12"),
            "another page than",
        ),
        (
            page("https://github.com//evil.example/", "AB-12"),
            "another page than",
        ),
        (device() + "gho_Test0123456789\n", "no sign-in"),
        (
            device() + "{\"event\":\"value\",\"value_base64\":\"\",\"missing_scopes\":[]}\n",
            "revoke it at https://github.com/settings/applications",
        ),
    ] {
        let s = stage();
        let (r, out) = s.login(200, &lines);
        r.unwrap();
        let last: Json = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        assert_eq!(last["event"], "failed");
        assert!(last["why"].as_str().unwrap().contains(why), "{last}");
        assert!(s.s.status().is_empty());
        assert!(!out.contains(TOKEN) && !s.log.lock().unwrap().join("").contains(TOKEN));
    }
    let s = stage();
    let (r, _) = s.login(422, "{\"error\":\"no client ID for x\"}");
    assert_eq!(r.unwrap_err(), (500, "no client ID for x".into()));
    s.gw.up.store(false, Ordering::SeqCst);
    assert_eq!(s.login(200, "").0.unwrap_err().1, NOT_RUNNING);
}

#[test]
fn nobody_signs_in_when_the_token_could_not_be_kept() {
    let s = stage_with(Box::new(Leaking), PathBuf::new());
    let (r, _) = s.login(200, &(device() + &value()));
    assert!(r.unwrap_err().1.contains("no token could be kept: a sieve"));
    assert!(s.gw.got.lock().unwrap().is_empty());
}

#[test]
fn it_lasts_over_a_restart_and_ends_with_logout() {
    let d = std::env::temp_dir().join(format!("sv-secrets-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let (file, store) = (d.join("secrets.json"), Arc::new(Memory::default()));
    let s = stage_with(Box::new(Lasting(store.clone())), file.clone());
    s.login(200, &(device() + &value() + WHO)).0.unwrap();
    let note = std::fs::read_to_string(&file).unwrap();
    assert!(note.contains("octocat") && !note.contains("gho_"), "{note}");
    let s = stage_with(Box::new(Lasting(store.clone())), file.clone());
    s.s.approve(approved()).unwrap();
    s.listens();
    assert!(s.question("sandbox", "shop", "github", "needed")["value_base64"].is_string());
    // somebody took it out of the key store by hand
    store.remove("github@github.com").unwrap();
    let a = s.question("sandbox", "shop", "github", "needed");
    assert_eq!(
        a["hint"],
        "the host cannot read it: sekimore-vm status there says why"
    );
    let why = s.s.status()[0].why.clone().unwrap();
    assert_eq!(
        why,
        "no longer in a test: asked again in 5 min, or sekimore-vm login github"
    );
    s.login(200, &(device() + &value() + WHO)).0.unwrap();
    let r = s.s.logout(&*s.gw, &id()).unwrap();
    assert_eq!((r.kept, r.gateway), (true, None));
    assert_eq!(store.get("github@github.com").unwrap(), None);
    assert!(s
        .gw
        .got
        .lock()
        .unwrap()
        .iter()
        .any(|(p, _)| p == "/v1/secrets/github/forget"));
    assert!(!s.s.logout(&*s.gw, &id()).unwrap().kept);
    let s = stage_with(Box::new(Lasting(store)), file);
    assert!(s.s.status().is_empty());
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn names_and_hosts_that_are_safe_everywhere() {
    let of = |name: &str, host: &str| {
        is_id(&SecretId {
            name: name.into(),
            host: host.into(),
        })
    };
    assert!(of("github", "github.com") && of("a_B1", "ghes.example"));
    for (n, h) in [
        ("", "github.com"),
        ("a@b", "github.com"),
        ("a/b", "github.com"),
        ("github", ""),
        ("github", "GitHub.com"),
        ("github", "-x"),
        ("github", "a/b"),
        ("github", "a@b"),
    ] {
        assert!(!of(n, h), "{n:?} {h:?}");
    }
}

/// A key store that asks the person: each question waits until `open`.
#[derive(Default)]
struct Asking {
    inner: Memory,
    asked: Arc<AtomicUsize>,
    open: Arc<AtomicBool>,
    says_no: bool,
    keeps: bool,
}

impl Store for Asking {
    fn place(&self) -> &'static str {
        "a test"
    }
    fn lasts(&self) -> bool {
        false
    }
    fn put(&self, key: &str, value: &Value) -> Result<(), String> {
        self.inner.put(key, value)
    }
    fn get(&self, key: &str) -> Result<Option<Value>, String> {
        let v = self.inner.get(key);
        if !key.starts_with("try-") {
            self.asked.fetch_add(1, Ordering::SeqCst);
            while !self.open.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            if self.says_no {
                return Err("the person said no".into());
            }
        }
        v
    }
    fn remove(&self, key: &str) -> Result<(), String> {
        match self.keeps && !key.starts_with("try-") {
            true => Err("locked".into()),
            false => self.inner.remove(key),
        }
    }
}

impl Stage {
    /// Signed in, with the rules in force.
    fn with_asking(a: Asking) -> (Stage, Arc<AtomicUsize>, Arc<AtomicBool>) {
        let (asked, open) = (a.asked.clone(), a.open.clone());
        let s = stage_with(Box::new(a), PathBuf::new());
        s.s.approve(approved()).unwrap();
        s.listens();
        s.login(200, &(device() + &value() + WHO)).0.unwrap();
        s.gw.got.lock().unwrap().clear();
        (s, asked, open)
    }

    fn ask(&self, zone: &str) {
        let q = json!({"event": "secret", "id": "5f", "tenant": zone, "project": "shop", "name": "github", "reason": "needed"});
        writeln!(self.gw.events.lock().unwrap().as_ref().unwrap(), "{q}").unwrap();
    }

    fn answers(&self) -> Vec<Json> {
        let g = self.gw.got.lock().unwrap();
        let of = g.iter().filter(|(p, _)| p.ends_with("/answer"));
        of.map(|(_, b)| b.clone()).collect()
    }
}

#[test]
fn a_logout_or_a_withdrawal_while_the_person_is_asked_wins() {
    for what in ["logout", "withdraw", "a new sign-in"] {
        let (s, asked, open) = Stage::with_asking(Asking::default());
        s.ask("sandbox");
        s.wait("question", || {
            (asked.load(Ordering::SeqCst) == 1).then_some(())
        });
        match what {
            "logout" => assert!(s.s.logout(&*s.gw, &id()).unwrap().kept),
            "withdraw" => s.s.approve(ApprovedSecrets::default()).unwrap(),
            _ => s.login(200, &(device() + &value() + WHO)).0.unwrap(),
        }
        open.store(true, Ordering::SeqCst);
        s.wait("answer", || s.answers().pop());
        assert_eq!(s.answers()[0]["missing"], true, "{what}");
        assert_eq!(s.answers().len(), 1);
    }
}

#[test]
fn the_person_is_asked_once_at_a_time_and_left_alone_after_a_no() {
    let (s, asked, open) = Stage::with_asking(Asking {
        says_no: true,
        ..Asking::default()
    });
    for zone in ["sandbox", "trusted", "sandbox", "trusted"] {
        s.ask(zone);
    }
    s.wait("question", || {
        (asked.load(Ordering::SeqCst) == 1).then_some(())
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    open.store(true, Ordering::SeqCst);
    s.wait("four answers", || (s.answers().len() == 4).then_some(()));
    assert_eq!(
        s.question("sandbox", "shop", "github", "needed")["hint"],
        CANNOT_READ
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    let why = s.s.status()[0].why.clone().unwrap();
    assert_eq!(
        why,
        "the person said no: asked again in 5 min, or sekimore-vm login github"
    );
}

#[test]
fn a_logout_does_all_it_can_and_says_what_failed() {
    let (s, _, open) = Stage::with_asking(Asking {
        keeps: true,
        ..Asking::default()
    });
    open.store(true, Ordering::SeqCst);
    let r = s.s.logout(&*s.gw, &id()).unwrap();
    assert_eq!((r.gateway, r.store.as_deref()), (None, Some("locked")));
    assert_eq!(s.gw.got.lock().unwrap()[0].0, "/v1/secrets/github/forget");
    // still in the store, and given to nobody
    assert_eq!(
        s.question("sandbox", "shop", "github", "needed")["missing"],
        true
    );
}

#[test]
fn what_comes_after_the_token_does_not_undo_it() {
    let second = value().replace(&b64(TOKEN), &b64("gho_Other0123456789"));
    for more in [
        String::new(),
        "{\"event\":\"failed\",\"why\":\"no\"}\n".into(),
        "junk\n".into(),
        second + WHO,
        device(),
    ] {
        let s = stage();
        let (_, out) = s.login(200, &(device() + &value() + &more));
        let last: Json = serde_json::from_str(out.lines().last().unwrap()).unwrap();
        assert_eq!(last["event"], "stored", "{more}");
        assert!(s
            .log
            .lock()
            .unwrap()
            .join("")
            .contains("github.com: signed in"));
        let v = s.s.store.get("github@github.com").unwrap().unwrap();
        assert_eq!(v.as_slice(), TOKEN.as_bytes(), "{more}");
    }
}

#[test]
fn two_sign_ins_try_the_store_side_by_side() {
    let s = stage();
    std::thread::scope(|t| {
        for _ in 0..8 {
            t.spawn(|| (0..200).for_each(|_| s.s.try_store().unwrap()));
        }
    });
}

/// Runs `f` beside the test; what it gives comes over the channel.
fn beside<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(f()));
    rx
}

#[test]
fn a_logout_and_a_withdrawal_end_after_the_value_that_is_on_its_way() {
    for what in ["logout", "withdraw"] {
        let (s, _, open) = Stage::with_asking(Asking::default());
        open.store(true, Ordering::SeqCst);
        s.gw.holds.store(true, Ordering::SeqCst);
        s.ask("sandbox");
        let v = s.wait("value", || s.answers().pop());
        assert!(v["value_base64"].is_string(), "{v}");
        let (secrets, gw) = (s.s.clone(), s.gw.clone());
        let done = beside(move || match what {
            "logout" => secrets.logout(&*gw, &id()).map(|_| ()),
            _ => secrets.approve(ApprovedSecrets::default()),
        });
        let early = done.recv_timeout(Duration::from_millis(500));
        assert!(early.is_err(), "{what} did not wait");
        s.gw.holds.store(false, Ordering::SeqCst);
        done.recv_timeout(CALL * 2).expect(what).unwrap();
    }
}

#[test]
fn a_gateway_that_trickles_holds_up_no_logout_and_no_withdrawal() {
    std::thread::scope(|t| {
        for from in ["the start", "the head", "the body"] {
            for what in ["logout", "withdraw"] {
                t.spawn(move || trickled(from, what));
            }
        }
    });
}

fn trickled(from: &'static str, what: &'static str) {
    let (s, asked, open) = Stage::with_asking(Asking::default());
    open.store(true, Ordering::SeqCst);
    *s.gw.trickles.lock().unwrap() = Some(from);
    s.ask("sandbox");
    s.wait("question", || {
        (asked.load(Ordering::SeqCst) == 1).then_some(())
    });
    s.wait("value on its way", || {
        s.s.giving.try_lock().is_err().then_some(())
    });
    let began = Instant::now();
    let (secrets, gw) = (s.s.clone(), s.gw.clone());
    let done = beside(move || match what {
        "logout" => secrets.logout(&*gw, &id()).map(|r| r.gateway.is_some()),
        _ => secrets.approve(ApprovedSecrets::default()).map(|()| true),
    });
    if what == "logout" {
        s.wait("empty store", || {
            let v = s.s.store.get("github@github.com").unwrap();
            v.is_none().then_some(())
        });
        assert!(done.try_recv().is_err(), "the store waited for the VM");
    }
    // for the value on its way, and for the gateway to forget it
    let said = done.recv_timeout(CALL * 2 + Duration::from_secs(5));
    let said = said.unwrap_or_else(|_| panic!("{what} hangs, {from}"));
    assert!(said.unwrap(), "{what}, {from}: {:?}", began.elapsed());
}

#[test]
fn an_error_of_the_store_is_not_put_on_a_newer_token() {
    let (s, asked, open) = Stage::with_asking(Asking {
        says_no: true,
        ..Asking::default()
    });
    s.ask("sandbox");
    s.wait("question", || {
        (asked.load(Ordering::SeqCst) == 1).then_some(())
    });
    s.login(200, &(device() + &value() + WHO)).0.unwrap();
    open.store(true, Ordering::SeqCst);
    s.wait("answer", || s.answers().pop());
    assert_eq!(s.answers()[0]["hint"], CANNOT_READ);
    assert_eq!(s.s.status()[0].why, None);
}

#[test]
fn a_code_is_shown_as_good_for_15_minutes_at_most() {
    for (said, shown) in [(86400, 900), (600, 600)] {
        let s = stage();
        let page = device().replace("900", &said.to_string());
        let (_, out) = s.login(200, &(page + &value() + WHO));
        let (_, lines) = out.split_once("\r\n\r\n").unwrap();
        let first: Json = serde_json::from_str(lines.lines().next().unwrap()).unwrap();
        assert_eq!(first["expires_secs"], shown);
    }
}

const URL: &str = "http://proxy.example:8080";
const PASSWORD: &str = "pr0xy-Pass";

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("svm-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    /// Its home, with the host config `t` in place of what was set.
    fn settings(&self, t: &str) -> Paths {
        crate::hostconfig::test_home(&self.0, t)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn of_url(url: &str) -> String {
    format!("[ceiling]\ndeny_domains = []\n[proxy]\nurl = \"{url}\"\nuser = \"gateway\"\n")
}

fn password(v: Option<&str>) -> ProxyPassword {
    ProxyPassword {
        value_base64: v.map(|v| b64(v).into()),
    }
}

#[test]
fn the_password_goes_only_to_the_proxy_the_gateway_was_told_of() {
    let d = Dir::new("proxy-password");
    let note = d.0.join("secrets.json");
    let s = stage_of(
        Box::new(Lasting(Arc::default())),
        note.clone(),
        d.settings(&of_url(URL)),
    );
    let api = &*s.gw;
    assert_eq!(
        s.s.proxy_status().unwrap().why.as_deref(),
        Some("no password: sekimore-vm proxy password")
    );
    // no rules are approved: the stream is there for the proxy
    assert!(s.s.tell_proxy(api).unwrap().taken);
    assert_eq!(
        *s.gw.told.lock().unwrap(),
        [json!({"proxy": {"url": URL, "user": "gateway"}})]
    );
    s.listens();
    let a = s.proxy_question(URL, "gateway");
    assert_eq!(
        a,
        json!({"proxy": URL, "missing": true, "hint": "on the host, run sekimore-vm proxy password"})
    );
    let r = s.s.proxy_password(api, password(Some(PASSWORD))).unwrap();
    assert_eq!((r.before, r.gateway), (false, None));
    let forgot = |p: &(String, Json)| p.0 == "/v1/upstream-proxy/forget";
    assert!(s.gw.got.lock().unwrap().iter().any(forgot));
    assert_eq!(s.s.proxy_status().unwrap().why, None);
    let given = json!({"proxy": URL, "value_base64": b64(PASSWORD)});
    assert_eq!(s.proxy_question(URL, "gateway"), given);
    // a gateway that was taken over asks for more
    for (url, user) in [
        ("http://evil.example:8080", "gateway"),
        ("https://proxy.example:8080", "gateway"),
        (URL, "other"),
        (URL, ""),
    ] {
        let a = s.proxy_question(url, user);
        assert_eq!(a["missing"], true, "{url} {user}");
        assert!(a.get("value_base64").is_none());
    }
    // it is no secret of the rules
    assert_eq!(s.s.status(), []);
    s.s.approve(ApprovedSecrets {
        project: "shop".into(),
        secrets: vec![],
    })
    .unwrap();
    let a = s.question(
        "sandbox",
        "shop",
        &format!("upstream-proxy gateway@{URL}"),
        "needed",
    );
    assert_eq!(a["missing"], true);

    // another proxy in the settings: what is kept is for the one before
    let new = "http://new.example:8080";
    d.settings(&of_url(new));
    assert!(s.s.proxy_status().unwrap().why.is_some());
    assert_eq!(s.proxy_question(new, "gateway")["missing"], true);
    s.s.tell_proxy(api).unwrap();
    assert_eq!(s.proxy_question(new, "gateway")["missing"], true);
    assert_eq!(s.proxy_question(URL, "gateway")["missing"], true);
    d.settings(&of_url(URL));
    s.s.tell_proxy(api).unwrap();
    assert_eq!(s.proxy_question(URL, "gateway"), given);

    assert!(s.s.proxy_password(api, password(None)).unwrap().before);
    assert_eq!(s.proxy_question(URL, "gateway")["missing"], true);
    let seen = s.log.lock().unwrap().join("\n") + &std::fs::read_to_string(note).unwrap();
    assert!(
        !seen.contains(PASSWORD) && !seen.contains(&b64(PASSWORD)),
        "{seen}"
    );
    assert!(!seen.contains("evil"), "{seen}");
}

#[test]
fn what_cannot_be_a_password_is_not_kept() {
    let d = Dir::new("proxy-bad");
    let s = stage_of(
        Box::<Memory>::default(),
        PathBuf::new(),
        d.settings(&of_url(URL)),
    );
    for bad in ["", "a\nb", "a\0", &"x".repeat(1025)] {
        assert!(s.s.proxy_password(&*s.gw, password(Some(bad))).is_err());
    }
    s.s.proxy_password(&*s.gw, password(Some(&"x".repeat(1024))))
        .unwrap();
    // without a user there is nobody whose it is
    d.settings(&format!("[proxy]\nurl = \"{URL}\"\n"));
    let e = s.s.proxy_password(&*s.gw, password(Some("x")));
    assert!(e.unwrap_err().contains("no proxy.user"));
}

#[test]
fn a_gateway_without_a_proxy_of_its_own_is_fine_only_without_one() {
    let d = Dir::new("proxy-old");
    let s = stage_of(Box::<Memory>::default(), PathBuf::new(), d.settings(""));
    let tell = |code: u16| {
        *s.gw.proxy.lock().unwrap() = (code, "ca_pem: not PEM");
        s.s.tell_proxy(&*s.gw)
    };
    for (code, with_one) in [(409, Some(false)), (200, Some(true))] {
        d.settings("");
        assert!(tell(code).unwrap().taken, "{code}");
        assert_eq!(
            s.gw.told.lock().unwrap().pop(),
            Some(json!({"proxy": null}))
        );
        assert_eq!(s.s.proxy_status(), None);
        d.settings(&of_url(URL));
        let r = tell(code);
        assert_eq!(r.as_ref().ok().map(|t| t.taken), with_one, "{r:?}");
    }
    assert_eq!(
        tell(422).unwrap_err(),
        "the upstream proxy: ca_pem: not PEM"
    );
    // one that does not know the route is refused, with a proxy in the settings or without
    for settings in [String::new(), of_url(URL)] {
        d.settings(&settings);
        assert_eq!(
            tell(404).unwrap_err(),
            "the upstream proxy: ca_pem: not PEM"
        );
    }
}

#[test]
fn a_mistake_in_the_settings_is_said_with_its_line_and_not_quoted() {
    let d = Dir::new("proxy-settings");
    let read = |t: &str| proxy::parse(t);
    assert_eq!(proxy::read(&no_config()).unwrap(), None);
    assert_eq!(proxy::read(&d.settings("[ceiling]\n")).unwrap(), None);
    assert_eq!(read("[ceiling]\n").unwrap(), None);
    for (bad, why) in [
        ("url = \"http://me:hunter2@proxy.example:8080\"", "line 2"),
        ("url = \"proxy.example\"", "line 2"),
        ("url = \"http://127.0.0.1:3128\"", "loopback"),
        (
            "url = \"http://p.example:1\"\nuser = \"me:hunter2\"",
            "line 3",
        ),
        (
            "url = \"http://p.example:1\"\npassword = \"hunter2\"",
            "line 3",
        ),
        ("url = \"http://p.example:1\"\nca = \"/ca.pem\"", "https://"),
        (
            "url = \"https://p.example:1\"\nca = \"ca.pem\"",
            "whole path",
        ),
        ("user = \"me\"", "url"),
        ("url = 5", "line 2"),
        ("url = \"http://me:hunter2@proxy.example:8080", "not TOML"),
        (
            "\"http://me:hunter2@proxy.example\" = 1",
            "a section with url",
        ),
        // the string in place of the section, and the like
        ("proxy = \"http://me:hunter2@proxy.example:8080\"", "line 1"),
        ("proxy = http://me:hunter2@proxy.example:8080", "line 1"),
        (
            "proxy = [\"http://me:hunter2@proxy.example:8080\"]",
            "line 1",
        ),
    ] {
        let form = match bad.starts_with("proxy") {
            true => format!("{bad}\n"),
            false => format!("[proxy]\n{bad}\n"),
        };
        let e = read(&form).unwrap_err();
        assert!(e.contains(why) && !e.contains("hunter2"), "{bad}: {e}");
        assert!(!e.contains('\n'), "{e}");
    }
}

#[test]
fn the_ca_goes_to_the_gateway_but_never_a_key() {
    let d = Dir::new("proxy-ca");
    let ca = d.0.join("ca.pem");
    let f = d.settings(&format!(
        "[proxy]\nurl = \"https://p.example:443\"\nca = {:?}\n",
        ca.display().to_string()
    ));
    let s = stage_of(Box::<Memory>::default(), PathBuf::new(), f);
    assert!(s.s.tell_proxy(&*s.gw).unwrap_err().contains("proxy.ca"));
    std::fs::write(&ca, "-----BEGIN CERTIFICATE-----\n").unwrap();
    s.s.tell_proxy(&*s.gw).unwrap();
    assert_eq!(
        s.gw.told.lock().unwrap().pop().unwrap()["proxy"]["ca_pem"],
        "-----BEGIN CERTIFICATE-----\n"
    );
    std::fs::write(&ca, "-----BEGIN EC PRIVATE KEY-----\n").unwrap();
    let e = s.s.tell_proxy(&*s.gw).unwrap_err();
    assert!(e.contains("private key"), "{e}");
    assert!(s.gw.told.lock().unwrap().is_empty());
}
