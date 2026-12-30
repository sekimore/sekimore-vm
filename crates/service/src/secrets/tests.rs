//! Against a stand-in for sekimore-gw behind the gw VM's port, and stores in memory: no test
//! touches the key store of the system or a real forge.

use std::sync::atomic::AtomicBool;

use sekimore_vm_api::{ApprovedSecret, Login, Status};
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
}

impl Api for Gw {
    fn status(&self) -> Status {
        unimplemented!()
    }
    fn ready(&self) -> Status {
        unimplemented!()
    }
    fn up(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn down(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn open_gw(&self) -> Result<Stream, ApiError> {
        if !self.up.load(Ordering::SeqCst) {
            return Err(ApiError::Busy("not up".into()));
        }
        let (host, mut vm) = connection();
        let (got, events) = (self.got.clone(), self.events.clone());
        let (code, lines) = self.login.lock().unwrap().clone();
        std::thread::spawn(move || {
            let mut start = [0; 4 + HEADER];
            vm.read_exact(&mut start).unwrap();
            assert_eq!(start[..4], MAGIC);
            assert_eq!(asked(start[4..].try_into().unwrap()), Some(KIND_API));
            ToHost::Started.write(&mut vm).unwrap();
            let r = read_request(&mut vm).unwrap();
            let body = serde_json::from_slice(&r.body).unwrap_or_default();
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
                _ => write_response(&mut vm, 200, b"{}").unwrap(),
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
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let l = log.clone();
    let say = move |m: &str| l.lock().unwrap().push(m.into());
    let gw = Arc::new(Gw::default());
    gw.up.store(true, Ordering::SeqCst);
    Stage {
        gw,
        s: Arc::new(Secrets::with_log(store, file, Box::new(say))),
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
        self.gw.got.lock().unwrap().clear();
        let q = json!({"event": "secret", "id": "5f", "tenant": zone, "project": project, "name": name, "reason": reason, "answer_secs": 20});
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
        let r = self.s.login(&*self.gw, &l, &mut out);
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
            "not one of github.com",
        ),
        (
            page("https://evil.example/", "AB-12"),
            "not one of github.com",
        ),
        (
            page("https://github.com/x?next=y", "AB-12"),
            "not one of github.com",
        ),
        (
            page("https://github.com/x", "AB\u{1b}[2J"),
            "not one of github.com",
        ),
        (
            device() + "{\"event\":\"failed\",\"why\":\"you refused it\"}\n",
            "you refused it",
        ),
        (device(), "the gateway ended it"),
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
    assert_eq!(why, "no longer in a test: sekimore-vm login github");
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
