//! The person's tokens for forges, for the gateway in the gw VM.
//!
//! The daemon opens a stream to sekimore-gw's API, over which the gateway asks for a value by its
//! name when a zone's request needs it. It gets one only if the rules a person approved have that
//! name for that zone, and the forge is the one the token is for: which names these are comes from
//! the host's own copy of the rules ([`Secrets::approve`]), not from the VM. Everything else is
//! answered with "missing" at once.
//!
//! A gw VM that was taken over gets the tokens of the rules in force. That is what it is there to
//! hold; see `logout`.
//!
//! The token comes from a sign-in ([`login`]), which the gateway runs and only a command of the
//! person starts. It is in the key store of the system ([`store`]) and in no log.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::prelude::{Engine, BASE64_STANDARD};
use sekimore_vm_api::{ApprovedSecrets, LoggedOut, SecretId, SecretStatus};
use sekimore_vm_proto::signing::KIND_API;
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

use crate::http::{ask, roundtrip};
use crate::runtime::Api;
use crate::signing::open_kind;
use crate::sock::Stream;
use crate::term::one_line;
use store::{Store, Value};

pub mod login;
pub mod store;

/// For the gw VM to take a connection, and for its answer to a short request.
const START: Duration = Duration::from_secs(15);
/// The gateway writes a line every 15 s: after this the stream is dead.
const SILENT: Duration = Duration::from_secs(50);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// Questions answered at once: the key store may ask the person.
const AT_ONCE: usize = 8;
const LINE_MAX: u64 = 64 * 1024;
/// Refusals of one value by the forge, in one zone within [`REFUSED`], until that zone does not get
/// it any more. The first can be chance, and a zone may know a request that is always refused: it
/// takes the token from itself only.
const REFUSALS: u32 = 2;
const REFUSED: Duration = Duration::from_secs(60 * 60);

type Log = Box<dyn Fn(&str) + Send + Sync>;

pub struct Secrets {
    store: Box<dyn Store>,
    /// What is kept, without the values: nobody is asked to open the key store for a `status`.
    file: Option<PathBuf>,
    inner: Mutex<Inner>,
    /// The approved names changed.
    changed: Condvar,
    asked: AtomicUsize,
    log: Log,
}

#[derive(Default)]
struct Inner {
    approved: ApprovedSecrets,
    kept: BTreeMap<String, Kept>,
    /// Why there is no stream to the gateway.
    stream: Option<String>,
    /// Lines of the log and when
    said: BTreeMap<String, Instant>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Kept {
    login: Option<String>,
    /// How often the forge refused it, by zone, and when the last time.
    #[serde(skip)]
    refused: BTreeMap<String, (u32, Instant)>,
    /// The key store failed the last time.
    #[serde(skip)]
    error: Option<String>,
}

fn key(id: &SecretId) -> String {
    format!("{}@{}", id.name, id.host)
}

fn unkey(k: &str) -> Option<SecretId> {
    let (name, host) = k.split_once('@')?;
    Some(SecretId {
        name: name.into(),
        host: host.into(),
    })
}

/// Names and hosts as the rules have them: safe in a path, a command to type and an entry's name.
pub fn is_id(id: &SecretId) -> bool {
    let is = |s: &str, more: &[u8]| {
        s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || more.contains(&b))
    };
    let name = id
        .name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (1..=64).contains(&id.name.len())
        && name
        && (1..=253).contains(&id.host.len())
        && is(&id.host, b".-")
        && !id.host.starts_with('-')
}

/// A question of the gateway. What is not in here is not looked at.
#[derive(Deserialize)]
struct Asked {
    event: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    tenant: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    reason: String,
}

impl Secrets {
    /// `file`: where to note what is kept, if the store lasts.
    pub fn new(store: Box<dyn Store>, file: PathBuf) -> Secrets {
        let log = |m: &str| {
            // not eprintln!, which panics when it cannot write
            let _ = writeln!(io::stderr(), "secrets: {m}");
        };
        Secrets::with_log(store, file, Box::new(log))
    }

    fn with_log(store: Box<dyn Store>, file: PathBuf, log: Log) -> Secrets {
        let file = store.lasts().then_some(file);
        let kept = file.as_ref().map(std::fs::read);
        let kept = match kept {
            Some(Ok(b)) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                log(&format!("the note of what is kept cannot be read: {e}"));
                BTreeMap::new()
            }),
            _ => BTreeMap::new(),
        };
        Secrets {
            store,
            file,
            inner: Mutex::new(Inner {
                kept,
                stream: Some("no stream to the gateway yet".into()),
                ..Inner::default()
            }),
            changed: Condvar::new(),
            asked: AtomicUsize::new(0),
            log,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The names of the rules a person approved, in place of those before.
    pub fn approve(&self, a: ApprovedSecrets) -> Result<(), String> {
        let ids = a.secrets.iter().map(|s| SecretId {
            name: s.name.clone(),
            host: s.host.clone().unwrap_or_else(|| "none".into()),
        });
        if a.secrets.len() > 256 || !ids.clone().all(|i| is_id(&i)) {
            return Err("not names of secrets".into());
        }
        self.lock().approved = a;
        self.changed.notify_all();
        Ok(())
    }

    fn note(&self, g: &Inner) -> Result<(), String> {
        let Some(f) = &self.file else { return Ok(()) };
        let failed = |e: io::Error| format!("{}: {e}", f.display());
        let b = serde_json::to_vec_pretty(&g.kept).map_err(|e| e.to_string())?;
        let new = f.with_extension("new");
        std::fs::write(&new, b).map_err(failed)?;
        std::fs::rename(&new, f).map_err(failed)
    }

    pub fn status(&self) -> Vec<SecretStatus> {
        let g = self.lock();
        let mut rows: Vec<SecretStatus> = Vec::new();
        for s in &g.approved.secrets {
            let same = |r: &&mut SecretStatus| r.name == s.name && r.host == s.host;
            if let Some(r) = rows.iter_mut().find(same) {
                r.zones.push(s.zone.clone());
                continue;
            }
            let id = s.host.clone().map(|host| SecretId {
                name: s.name.clone(),
                host,
            });
            let k = id.as_ref().and_then(|id| g.kept.get(&key(id)));
            rows.push(SecretStatus {
                name: s.name.clone(),
                host: s.host.clone(),
                zones: vec![s.zone.clone()],
                kept: k.is_some(),
                login: k.and_then(|k| k.login.clone()),
                why: match (&id, k) {
                    (None, _) => Some(NO_SIGN_IN.into()),
                    (Some(id), None) => Some(format!("not signed in: {}", command(id))),
                    (Some(id), Some(k)) => k.why(id).or_else(|| g.stream.clone()),
                },
            });
        }
        for (k, v) in &g.kept {
            let Some(id) = unkey(k) else { continue };
            let host = Some(id.host);
            if !rows.iter().any(|r| r.name == id.name && r.host == host) {
                rows.push(SecretStatus {
                    name: id.name,
                    host,
                    zones: vec![],
                    kept: true,
                    login: v.login.clone(),
                    why: None,
                });
            }
        }
        rows
    }

    /// The value for a question; or why there is none, for the zone to read.
    fn answer(&self, q: &Asked) -> Result<Value, String> {
        let id = {
            let mut g = self.lock();
            let of = |s: &&sekimore_vm_api::ApprovedSecret| s.zone == q.tenant && s.name == q.name;
            let s = g.approved.secrets.iter().find(of);
            let Some(s) = s.filter(|_| g.approved.project == q.project) else {
                return Err(NOT_APPROVED.into());
            };
            let Some(host) = s.host.clone() else {
                return Err(NO_SIGN_IN.into());
            };
            let id = SecretId {
                name: s.name.clone(),
                host,
            };
            let Some(k) = g.kept.get_mut(&key(&id)) else {
                return Err(format!("on the host, run {}", command(&id)));
            };
            k.refused.retain(|_, (_, at)| at.elapsed() < REFUSED);
            if q.reason == "rejected" {
                let n = k.refused.get(&q.tenant).map_or(0, |(n, _)| *n);
                k.refused.insert(q.tenant.clone(), (n + 1, Instant::now()));
            }
            if k.refused
                .get(&q.tenant)
                .is_some_and(|(n, _)| *n >= REFUSALS)
            {
                return Err(format!(
                    "{} refuses the token: on the host, run {}",
                    id.host,
                    command(&id)
                ));
            }
            id
        };
        // without the lock: the system may ask the person first
        let got = self.store.get(&key(&id));
        let mut g = self.lock();
        let error = match &got {
            Ok(Some(_)) => None,
            Ok(None) => Some(format!("no longer in {}", self.store.place())),
            Err(e) => Some(one_line(e)),
        };
        if let Some(k) = g.kept.get_mut(&key(&id)) {
            k.error = error;
        }
        match got {
            Ok(Some(v)) => Ok(v),
            _ => Err("the host cannot read it: sekimore-vm status there says why".into()),
        }
    }

    /// Asks the gateway something short, on a connection of its own.
    fn call(&self, api: &dyn Api, path: &str, body: &[u8]) -> Result<u16, String> {
        let mut s = open(api)?;
        s.set_read_timeout(Some(START)).map_err(|e| e.to_string())?;
        let r = roundtrip(&mut s, "POST", path, body).map_err(|e| one_line(&e.to_string()));
        let _ = s.shutdown(Shutdown::Both);
        r.map(|(code, _)| code)
    }

    fn reply(&self, api: &dyn Api, q: &Asked) {
        let answer = self.answer(q);
        let what = answer.as_ref().map_or_else(|e| e.as_str(), |_| "given");
        match what == NOT_APPROVED {
            // the VM chose the name: no line of its own for each
            true => self.seldom("asked for a name the approved rules do not have"),
            false => self.seldom(&format!("{} for {}: {what}", q.name, q.tenant)),
        }
        let mut b = json!({"tenant": q.tenant, "name": q.name});
        let body = match &answer {
            Err(hint) => {
                b["missing"] = true.into();
                b["hint"] = hint.as_str().into();
                Zeroizing::new(b.to_string())
            }
            Ok(v) => {
                // not a part of `b`, which nobody would overwrite
                let v = Zeroizing::new(BASE64_STANDARD.encode(&**v));
                let b = b.to_string();
                let open = b.trim_end_matches('}');
                Zeroizing::new(format!("{open},\"value_base64\":\"{}\"}}", v.as_str()))
            }
        };
        let path = format!("/v1/events/{}/answer", q.id);
        match self.call(api, &path, body.as_bytes()) {
            Ok(200 | 404) => {}
            Ok(code) => self.seldom(&format!("the gateway took the answer with {code}")),
            Err(_) => self.seldom("an answer did not reach the gateway"),
        }
    }

    /// The same line once a minute at most: a VM can ask as often as it likes. There are only a few
    /// different ones.
    fn seldom(&self, m: &str) {
        let now = Instant::now();
        let mut g = self.lock();
        g.said.retain(|_, at| now - *at < Duration::from_secs(60));
        if !g.said.contains_key(m) {
            g.said.insert(m.into(), now);
            drop(g);
            (self.log)(m);
        }
    }

    /// Has the gateway ask again.
    fn forget(&self, api: &dyn Api, name: &str) -> Result<(), String> {
        match self.call(api, &format!("/v1/secrets/{name}/forget"), b"")? {
            200 => Ok(()),
            code => Err(format!("the gateway answered {code}")),
        }
    }

    pub fn logout(&self, api: &dyn Api, id: &SecretId) -> Result<LoggedOut, String> {
        if !is_id(id) {
            return Err("not the name of a secret and a host".into());
        }
        self.store.remove(&key(id))?;
        let kept = {
            let mut g = self.lock();
            let kept = g.kept.remove(&key(id)).is_some();
            self.note(&g)?;
            kept
        };
        (self.log)(&format!("{} for {}: logged out", id.name, id.host));
        Ok(LoggedOut {
            kept,
            gateway: match self.forget(api, &id.name) {
                Err(e) if e != NOT_RUNNING => Some(e),
                _ => None,
            },
        })
    }

    /// Keeps the stream open and answers what comes over it, for good. Only while there are
    /// approved names: without, there is nothing to answer.
    pub fn run(self: &Arc<Self>, api: &Arc<dyn Api>) {
        let mut wait = Duration::from_secs(1);
        let mut said = String::new();
        loop {
            let mut g = self.lock();
            while g.approved.secrets.is_empty() {
                g = self.changed.wait(g).unwrap_or_else(PoisonError::into_inner);
            }
            drop(g);
            let began = Instant::now();
            let why = match self.listen(api) {
                Ok(()) => "the stream to the gateway ended".to_string(),
                Err(e) => e,
            };
            if began.elapsed() > RETRY_MAX || why == NOT_RUNNING {
                wait = Duration::from_secs(1);
            }
            let mut g = self.lock();
            g.stream = Some(why.clone());
            if why != said && why != NOT_RUNNING {
                (self.log)(&why);
                said = why;
            }
            // new rules: the gateway may just have started for them
            let (_g, t) = self
                .changed
                .wait_timeout(g, wait)
                .unwrap_or_else(PoisonError::into_inner);
            wait = match t.timed_out() {
                true => (wait * 2).min(RETRY_MAX),
                false => Duration::from_secs(1),
            };
        }
    }

    fn listen(self: &Arc<Self>, api: &Arc<dyn Api>) -> Result<(), String> {
        let mut s = open(&**api)?;
        let text = |e: io::Error| one_line(&e.to_string());
        s.set_read_timeout(Some(SILENT)).map_err(text)?;
        let (code, _, rest) =
            ask(&mut s, "GET", "/v1/events", b"").map_err(|e| one_line(&e.to_string()))?;
        match code {
            200 => {}
            404 => return Err(TOO_OLD.into()),
            _ => return Err(format!("the gateway takes no answers now ({code})")),
        }
        let mut lines = Lines(BufReader::new(rest.as_slice().chain(&s)));
        let end = loop {
            let l = match lines.next() {
                Ok(Some(l)) => l,
                Ok(None) => break Ok(()),
                Err(e) => break Err(format!("the stream to the gateway: {}", text(e))),
            };
            let Ok(q) = serde_json::from_slice::<Asked>(&l) else {
                break Err("the gateway wrote something that is no event".into());
            };
            match q.event.as_str() {
                "listening" => self.lock().stream = None,
                "secret" if is_hex(&q.id) => self.reply_beside(api, q),
                _ => {}
            }
        };
        let _ = s.shutdown(Shutdown::Both);
        end
    }

    fn reply_beside(self: &Arc<Self>, api: &Arc<dyn Api>, q: Asked) {
        struct One(Arc<Secrets>);
        impl Drop for One {
            fn drop(&mut self) {
                self.0.asked.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let more = self.asked.fetch_add(1, Ordering::SeqCst) >= AT_ONCE;
        let one = One(self.clone());
        // the gateway stops waiting by itself
        if more {
            return;
        }
        let api = api.clone();
        std::thread::spawn(move || one.0.reply(&*api, &q));
    }
}

const NO_SIGN_IN: &str = "this version of sekimore-vm can only sign in to a forge";
const NOT_APPROVED: &str = "the approved rules do not have it";
const NOT_RUNNING: &str = "the gw VM does not run";
const TOO_OLD: &str = "the gw VM's sekimore-gw takes no secrets: build the gw image again";

/// What the person types.
pub fn command(id: &SecretId) -> String {
    format!("sekimore-vm login {}", id.name)
}

impl Kept {
    fn why(&self, id: &SecretId) -> Option<String> {
        let recent =
            |(z, (_, at)): (&String, &(u32, Instant))| (at.elapsed() < REFUSED).then(|| z.clone());
        let zones: Vec<String> = self.refused.iter().filter_map(recent).collect();
        if !zones.is_empty() {
            return Some(format!(
                "{} refused it for {}, it may be revoked: {}",
                id.host,
                zones.join(", "),
                command(id)
            ));
        }
        let e = self.error.as_ref()?;
        Some(format!("{e}: {}", command(id)))
    }
}

fn is_hex(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A connection to sekimore-gw's API in the gw VM.
fn open(api: &dyn Api) -> Result<Stream, String> {
    open_kind(api, START, KIND_API).map_err(|e| e.unwrap_or_else(|| NOT_RUNNING.into()))
}

/// Lines of a VM: none is longer than [`LINE_MAX`]. They may have a value.
struct Lines<R>(R);

impl<R: BufRead> Lines<R> {
    fn next(&mut self) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        let mut l = Zeroizing::new(Vec::new());
        let n = (&mut self.0).take(LINE_MAX).read_until(b'\n', &mut l)?;
        match l.last() {
            None => Ok(None),
            Some(b'\n') => Ok(Some(l)),
            _ if n as u64 == LINE_MAX => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a line without end",
            )),
            // cut off
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests;
