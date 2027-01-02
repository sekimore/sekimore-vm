//! Credentials for model providers (`model_credentials:` in the rules), for the gateway in the gw VM.
//!
//! The person gives a value on the host (`sekimore-vm credentials set`): typed, or an AWS profile
//! that is read here ([`aws`]). The daemon keeps it in memory only, and gives it to sekimore-gw
//! (`PUT /v1/tenants/{zone}/credentials/{name}`), which puts it on the requests to the provider;
//! the zone has placeholders in its place ([`variables`]).
//!
//! - Which names, kinds and hosts: from the host's own copy of the approved rules
//!   ([`Credentials::approve`]), never from the gateway's answer. A value goes for the hosts it was
//!   set for; rules approved later that send it elsewhere drop it here too, and so do rules that no
//!   longer name it, or rules of another project: a value is set again for each approval that
//!   takes it back.
//! - Given again whenever the gateway does not have it: after a restart of the gw VM, or of the
//!   gateway, and after rules were put in force again (each makes a new instance of a zone).
//! - A profile's credentials are read again before they end, while the daemon runs, by the AWS CLI
//!   that was found at `set` ([`aws::locate`]).
//! - Gone with the daemon (`down`), and with `clear`. Never in a log, a file, an answer or an error.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::net::Shutdown;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::prelude::{Engine, BASE64_STANDARD};
use sekimore_vm_api::{
    ApprovedCredential, ApprovedCredentials, ClearCredential, CredentialStatus, SetCredential,
};
use sekimore_vm_proto::enter::MODEL_VARS;
use sekimore_vm_proto::signing::KIND_API;
use serde::Serialize;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::host::Deadline;
use crate::http::roundtrip;
use crate::runtime::Api;
use crate::signing::open_kind;
use crate::term::one_line;

pub mod aws;

/// The longest the gateway keeps a value: 7 days.
pub const MAX_LIFETIME: u64 = 7 * 24 * 3600;
/// What is sent at most: the gateway counts from its own clock, which may be behind this one.
const SENT_MAX: u64 = MAX_LIFETIME - 600;
/// The longest typed value.
pub const VALUE_MAX: usize = 8192;
/// For the gw VM to take a connection, and for a short request from its start to its answer.
const CALL: Duration = Duration::from_secs(15);
/// Less than this left of a value that is not read again: `expiring`.
const SOON: u64 = 3600;
const NOT_RUNNING: &str = "the gw VM does not run";
/// How a value the gateway did not take is told.
pub const REFUSED: &str = "the gateway refused it";

type Log = Box<dyn Fn(&str) + Send + Sync>;
/// The host's folders that are synced with a zone, of every project.
pub type Synced = Box<dyn Fn() -> Result<Vec<PathBuf>, String> + Send + Sync>;

/// When the daemon looks and reads again.
#[derive(Debug, Clone)]
pub struct Timing {
    /// Between two looks at what the gateway has.
    pub round: Duration,
    /// A profile's credentials are read again when less than this is left of them.
    pub renew: Duration,
    /// After a read of a profile, until the next: also when what it gave ends within `renew`.
    pub retry: Duration,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            round: Duration::from_secs(30),
            renew: Duration::from_secs(15 * 60),
            retry: Duration::from_secs(60),
        }
    }
}

/// What is given to the gateway.
enum Secret {
    Token(Zeroizing<String>),
    Aws(aws::Keys),
}

enum Source {
    Typed,
    /// The profile, and the AWS CLI that reads it
    Profile(String, PathBuf),
}

impl Source {
    fn shown(&self) -> String {
        match self {
            Source::Typed => "typed".into(),
            Source::Profile(p, aws) => {
                format!("profile {p} by {}", one_line(&aws.display().to_string()))
            }
        }
    }
}

/// A value the person set.
struct Held {
    /// What the approved rules had for it when it was set: it goes there and nowhere else
    kind: String,
    region: Option<String>,
    header: Option<String>,
    hosts: Vec<String>,
    source: Source,
    /// The person's end of it
    until: u64,
    /// The value now, and when it ends at the gateway
    now: Option<(Secret, u64)>,
    /// Why there is no value now, or why the gateway does not have it
    why: Option<String>,
    /// The last read of a profile, and whether it failed
    read: Option<(Instant, bool)>,
    /// Zone by zone, the instance and expiry the gateway took it for
    sent: BTreeMap<String, (String, u64)>,
}

impl Held {
    fn fits(&self, a: &ApprovedCredential) -> bool {
        self.kind == a.kind
            && self.region == a.region
            && self.header == a.header
            && self.hosts == a.hosts
    }

    fn expires(&self) -> Option<u64> {
        self.now.as_ref().map(|(_, e)| *e)
    }
}

#[derive(Default)]
struct Inner {
    approved: ApprovedCredentials,
    held: BTreeMap<String, Held>,
    /// Why the gateway cannot be asked
    gateway: Option<String>,
    said: BTreeMap<String, Instant>,
    /// Values that were dropped, and the zones whose gateway may still have them
    gone: BTreeMap<String, BTreeSet<String>>,
}

pub struct Credentials {
    inner: Mutex<Inner>,
    changed: Condvar,
    /// One round with the gateway at a time.
    turn: Mutex<()>,
    timing: Timing,
    synced: Synced,
    log: Log,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A credential's name as the rules have it.
pub fn is_name(n: &str) -> bool {
    (1..=64).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_lowercase())
        && n.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A region of AWS, or a header's name as the rules keep it (lower case).
fn is_word(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
}

fn is_host(h: &str) -> bool {
    (1..=253).contains(&h.len())
        && !h.starts_with(['-', '.'])
        && h.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.".contains(&b))
}

/// What the person types to give one.
pub fn command(name: &str, kind: &str) -> String {
    match kind {
        "aws-sigv4" => format!("sekimore-vm credentials set {name} --profile <AWS profile>"),
        _ => format!("sekimore-vm credentials set {name}"),
    }
}

/// `bedrock-runtime.REGION.amazonaws.com`: its region.
fn bedrock_region(h: &str) -> Option<&str> {
    let r = h
        .strip_prefix("bedrock-runtime.")?
        .strip_suffix(".amazonaws.com")?;
    (!r.is_empty() && !r.contains('.')).then_some(r)
}

/// Which variable gets which placeholder (or setting) for a credential: by its kind and its hosts.
/// A credential of another provider gets none.
fn names(c: &ApprovedCredential) -> Vec<(&'static str, Var)> {
    let has = |h: &str| c.hosts.iter().any(|x| x == h);
    let bedrock = c.hosts.iter().find_map(|h| bedrock_region(h));
    match (c.kind.as_str(), c.header.as_deref()) {
        ("aws-sigv4", _) => vec![
            ("AWS_ACCESS_KEY_ID", Var::Placeholder("access_key_id")),
            (
                "AWS_SECRET_ACCESS_KEY",
                Var::Placeholder("secret_access_key"),
            ),
            ("AWS_SESSION_TOKEN", Var::Placeholder("session_token")),
            (
                "AWS_REGION",
                Var::Text(c.region.clone().unwrap_or_default()),
            ),
            ("CLAUDE_CODE_USE_BEDROCK", Var::Text("1".into())),
        ],
        ("bearer", _) if bedrock.is_some() => vec![
            ("AWS_BEARER_TOKEN_BEDROCK", Var::Placeholder("token")),
            (
                "AWS_REGION",
                Var::Text(bedrock.unwrap_or_default().to_string()),
            ),
            ("CLAUDE_CODE_USE_BEDROCK", Var::Text("1".into())),
        ],
        ("header", Some("x-api-key")) if has("api.anthropic.com") => {
            vec![("ANTHROPIC_API_KEY", Var::Placeholder("token"))]
        }
        ("bearer", _) if has("api.anthropic.com") => {
            vec![("ANTHROPIC_AUTH_TOKEN", Var::Placeholder("token"))]
        }
        ("bearer", _) if has("api.openai.com") => {
            vec![("OPENAI_API_KEY", Var::Placeholder("token"))]
        }
        _ => vec![],
    }
}

enum Var {
    /// The gateway's placeholder of this part
    Placeholder(&'static str),
    Text(String),
}

/// A placeholder as the gateway gives it: text, and not long. It is no secret.
fn fine_placeholder(p: &str) -> bool {
    (1..=512).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_graphic())
}

/// The variables of the credentials that `approved` has for `zone`, with the placeholders of the
/// gateway's answer to `GET /v1/tenants/{zone}/credentials`. Which credentials, and so which
/// variables, is the host's; the gateway gives only the placeholders. The first of two that want one
/// variable has it.
pub fn variables(
    approved: &ApprovedCredentials,
    zone: &str,
    answer: &Value,
) -> Result<Vec<(String, String)>, String> {
    let rows = answer["credentials"]
        .as_array()
        .ok_or("the gateway's credentials: not an answer this version knows")?;
    let mut out: Vec<(String, String)> = Vec::new();
    for c in approved.credentials.iter().filter(|c| c.zone == zone) {
        let Some(row) = rows.iter().find(|r| r["name"] == c.name.as_str()) else {
            return Err(format!(
                "the gateway's rules for {zone} have no credential {}",
                c.name
            ));
        };
        for (name, v) in names(c) {
            debug_assert!(MODEL_VARS.contains(&name));
            let value = match v {
                Var::Text(t) => t,
                Var::Placeholder(part) => {
                    let p = row["placeholders"][part].as_str().unwrap_or_default();
                    if !fine_placeholder(p) {
                        return Err(format!(
                            "the gateway gave no placeholder for {} that this version takes",
                            c.name
                        ));
                    }
                    p.to_string()
                }
            };
            if !out.iter().any(|(n, _)| n == name) {
                out.push((name.to_string(), value));
            }
        }
    }
    Ok(out)
}

impl Credentials {
    pub fn new(synced: Synced) -> Credentials {
        let log = |m: &str| {
            // not eprintln!, which panics when it cannot write
            let _ = writeln!(std::io::stderr(), "credentials: {m}");
        };
        Credentials::with(Timing::default(), synced, Box::new(log))
    }

    /// With other times and another log: for tests.
    pub fn with(timing: Timing, synced: Synced, log: Log) -> Credentials {
        Credentials {
            inner: Mutex::default(),
            changed: Condvar::new(),
            turn: Mutex::new(()),
            timing,
            synced,
            log,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The credentials of the rules a person approved, in place of those before. A value that was
    /// set for other hosts, or another kind, goes; so does one the rules no longer name, and every
    /// one when the rules are another project's. The gateway is told to drop them in the next
    /// round.
    pub fn approve(&self, a: ApprovedCredentials) -> Result<(), String> {
        let ok = a.credentials.len() <= 64
            && a.credentials.iter().all(|c| {
                is_name(&c.name)
                    && matches!(c.zone.as_str(), "sandbox" | "trusted")
                    && matches!(c.kind.as_str(), "aws-sigv4" | "bearer" | "header")
                    && (1..=8).contains(&c.hosts.len())
                    && c.hosts.iter().all(|h| is_host(h))
                    && c.hosts.windows(2).all(|w| w[0] < w[1])
                    && c.region.iter().chain(&c.header).all(|s| is_word(s))
            });
        if !ok {
            return Err("not credentials of rules".into());
        }
        let mut g = self.lock();
        let other = g.approved.project != a.project;
        let mut gone = Vec::new();
        for (name, h) in &g.held {
            let of: Vec<_> = a.credentials.iter().filter(|c| c.name == *name).collect();
            let why = match () {
                _ if other => "the approved rules are another project's now",
                _ if of.is_empty() => "the approved rules no longer name it",
                _ if of.iter().any(|c| !h.fits(c)) => {
                    "the approved rules send it elsewhere, or as another kind, now"
                }
                _ => continue,
            };
            gone.push((name.clone(), why));
        }
        for (name, _) in &gone {
            let old = g.approved.credentials.iter().filter(|c| c.name == *name);
            let mut zones: BTreeSet<String> = old.map(|c| c.zone.clone()).collect();
            if let Some(h) = g.held.remove(name) {
                zones.extend(h.sent.into_keys());
            }
            g.gone.entry(name.clone()).or_default().extend(zones);
        }
        g.approved = a;
        drop(g);
        for (name, why) in gone {
            (self.log)(&format!("{name}: {why}: it was dropped"));
        }
        self.changed.notify_all();
        Ok(())
    }

    /// What the approved rules have, as the host read them.
    pub fn approved(&self) -> ApprovedCredentials {
        self.lock().approved.clone()
    }

    /// Takes a value and gives it to the gateway at once; what came of that.
    pub fn set(&self, api: &dyn Api, s: SetCredential) -> Result<CredentialStatus, String> {
        if !is_name(&s.name) {
            return Err("not the name of a credential".into());
        }
        let now = now_unix();
        let approved = {
            let g = self.lock();
            g.approved
                .credentials
                .iter()
                .find(|c| c.name == s.name)
                .cloned()
        };
        let Some(a) = approved else {
            return Err(format!(
                "the approved rules have no model credential {}: approve rules that name it first",
                s.name
            ));
        };
        let until = match s.expires_unix {
            Some(u) if u <= now => return Err("--expires: it would have ended already".into()),
            Some(u) => u,
            None => u64::MAX,
        };
        let (source, secret, until) = match (a.kind.as_str(), s.value_base64, s.profile) {
            ("aws-sigv4", None, Some(p)) => {
                if !aws::valid_profile(&p) {
                    return Err("--profile: not the name of an AWS profile".into());
                }
                let synced = (self.synced)()?;
                let program = aws::locate(std::env::var_os("PATH").as_deref(), &synced)?;
                aws::Env::new(|k| std::env::var_os(k), &synced)?;
                (Source::Profile(p, program), None, until)
            }
            ("aws-sigv4", _, _) => {
                return Err(format!(
                    "{} is an AWS credential: --profile <name of an AWS profile on this host>",
                    s.name
                ))
            }
            (_, Some(v), None) => {
                if until != u64::MAX && until > now + MAX_LIFETIME {
                    return Err("--expires: at most 7 days ahead".into());
                }
                // without --expires, as long as the gateway keeps it: then it is set again
                (Source::Typed, Some(token(&v)?), until.min(now + SENT_MAX))
            }
            _ => {
                return Err(format!(
                    "{} takes a value from stdin or the terminal, not --profile",
                    s.name
                ))
            }
        };
        let now_value = secret.map(|t| {
            let ends = until.min(now + SENT_MAX);
            (Secret::Token(t), ends)
        });
        {
            // not while a round has the value before it in hand: it would count this one as given
            let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
            let mut g = self.lock();
            g.gone.remove(&s.name);
            g.held.insert(
                s.name.clone(),
                Held {
                    kind: a.kind.clone(),
                    region: a.region.clone(),
                    header: a.header.clone(),
                    hosts: a.hosts.clone(),
                    source,
                    until,
                    now: now_value,
                    why: None,
                    read: None,
                    sent: BTreeMap::new(),
                },
            );
        }
        (self.log)(&format!("{}: set", s.name));
        self.round(api);
        self.changed.notify_all();
        self.status()
            .into_iter()
            .find(|r| r.name == s.name)
            .ok_or_else(|| "it was dropped meanwhile".into())
    }

    /// Forgets a value, here first, then in the gateway.
    pub fn clear(&self, api: &dyn Api, c: ClearCredential) -> Result<CredentialStatus, String> {
        if !is_name(&c.name) {
            return Err("not the name of a credential".into());
        }
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let (held, approved) = {
            let mut g = self.lock();
            let of = g.approved.credentials.iter().filter(|a| a.name == c.name);
            let zones: Vec<String> = of.map(|a| a.zone.clone()).collect();
            (g.held.remove(&c.name), zones)
        };
        let had = held.is_some();
        // every zone that may have it: also one whose answer to a PUT was lost. The value is wiped
        // as it goes
        let mut zones: Vec<String> = held
            .map(|h| h.sent.into_keys().collect())
            .unwrap_or_default();
        zones.extend(approved);
        zones.sort();
        zones.dedup();
        let mut failed = Vec::new();
        for zone in zones {
            if let Err(e) = self.delete(api, &zone, &c.name) {
                failed.push(format!("{zone}: {e}"));
            }
        }
        (self.log)(&format!("{}: cleared had={had}", c.name));
        let mut row = self
            .status()
            .into_iter()
            .find(|r| r.name == c.name)
            .unwrap_or_else(|| CredentialStatus {
                name: c.name.clone(),
                kind: String::new(),
                zones: vec![],
                state: "missing".into(),
                source: None,
                expires_unix: None,
                variables: vec![],
                hosts: vec![],
                headers: vec![],
                why: None,
            });
        if !failed.is_empty() {
            row.why = Some(format!(
                "the gateway may still have it until its end ({}): sekimore-vm restart gw",
                failed.join("; ")
            ));
        }
        Ok(row)
    }

    /// Drops every value: the daemon ends.
    pub fn forget_all(&self) {
        let mut g = self.lock();
        g.held.clear();
        g.gone.clear();
    }

    pub fn status(&self) -> Vec<CredentialStatus> {
        let g = self.lock();
        let now = now_unix();
        let mut rows: Vec<CredentialStatus> = Vec::new();
        for a in &g.approved.credentials {
            if let Some(r) = rows.iter_mut().find(|r| r.name == a.name) {
                r.zones.push(a.zone.clone());
                r.hosts.extend(a.hosts.iter().cloned());
                r.hosts.sort();
                r.hosts.dedup();
                r.headers.extend(a.header.iter().cloned());
                r.headers.sort();
                r.headers.dedup();
                continue;
            }
            let held = g.held.get(&a.name);
            let (state, why) = match held {
                None => (
                    "missing",
                    Some(format!("not set: {}", command(&a.name, &a.kind))),
                ),
                Some(h) => self.state(h, now, &a.name, g.gateway.as_deref()),
            };
            rows.push(CredentialStatus {
                name: a.name.clone(),
                kind: a.kind.clone(),
                zones: vec![a.zone.clone()],
                state: state.into(),
                source: held.map(|h| h.source.shown()),
                expires_unix: held.and_then(Held::expires),
                variables: names(a).into_iter().map(|(n, _)| n.to_string()).collect(),
                hosts: {
                    let mut h = a.hosts.clone();
                    h.sort();
                    h.dedup();
                    h
                },
                headers: a.header.iter().cloned().collect(),
                why,
            });
        }
        for (name, h) in &g.held {
            if !rows.iter().any(|r| r.name == *name) {
                rows.push(CredentialStatus {
                    name: name.clone(),
                    kind: h.kind.clone(),
                    zones: vec![],
                    state: self.state(h, now, name, None).0.into(),
                    source: Some(h.source.shown()),
                    expires_unix: h.expires(),
                    variables: vec![],
                    hosts: vec![],
                    headers: vec![],
                    why: None,
                });
            }
        }
        rows
    }

    fn state(
        &self,
        h: &Held,
        now: u64,
        name: &str,
        gateway: Option<&str>,
    ) -> (&'static str, Option<String>) {
        let again = command(name, &h.kind);
        let renews = matches!(h.source, Source::Profile(..)) && h.until > now;
        match h.expires() {
            None => ("missing", Some(h.why.clone().unwrap_or(again))),
            Some(e) if e <= now => (
                "expired",
                Some(h.why.clone().unwrap_or(format!("its time is up: {again}"))),
            ),
            Some(e) if renews && e - now < self.timing.renew.as_secs() && h.why.is_some() => {
                ("expiring", h.why.clone())
            }
            Some(e) if !renews && e - now < SOON => {
                ("expiring", Some(format!("it ends soon: {again}")))
            }
            Some(_) => ("set", h.why.clone().or(gateway.map(str::to_string))),
        }
    }

    /// Looks at what the gateway has and gives it what it lacks, for good: at once after a change,
    /// else every [`Timing::round`]. Only while there are values.
    pub fn run(self: &Arc<Self>, api: &Arc<dyn Api>) {
        loop {
            let mut g = self.lock();
            while g.held.is_empty() && g.gone.is_empty() {
                g = self.changed.wait(g).unwrap_or_else(PoisonError::into_inner);
            }
            drop(g);
            self.round(&**api);
            let g = self.lock();
            // a zone that does not run yet, as while rules are put in force: soon again
            let wait = match g.gateway.is_some() {
                true => self.timing.round.min(Duration::from_secs(5)),
                false => self.timing.round,
            };
            let _ = self
                .changed
                .wait_timeout(g, wait)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// One look: reads the profiles that end soon, and gives the gateway each value it does not
    /// have for the instance of a zone that runs now.
    fn round(&self, api: &dyn Api) {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let now = now_unix();
        self.drop_gone(api);
        self.renew(now);
        let zones: Vec<String> = {
            let g = self.lock();
            let mut z: Vec<String> = g
                .approved
                .credentials
                .iter()
                .filter(|c| g.held.get(&c.name).is_some_and(|h| h.now.is_some()))
                .map(|c| c.zone.clone())
                .collect();
            z.dedup();
            z
        };
        let mut gateway = None;
        for zone in zones {
            if let Err(e) = self.give_zone(api, &zone, now) {
                gateway = Some(e);
            }
        }
        if let Some(e) = &gateway {
            self.seldom(e);
        }
        self.lock().gateway = gateway;
    }

    /// Reads again the profiles whose credentials end within [`Timing::renew`], or have none.
    fn renew(&self, now: u64) {
        let due: Vec<(String, String, PathBuf)> = {
            let mut g = self.lock();
            for h in g.held.values_mut() {
                if h.until <= now && h.now.is_some() {
                    h.now = None;
                    h.why = Some("its time is up: set it again".into());
                }
            }
            g.held
                .iter()
                .filter_map(|(name, h)| {
                    let Source::Profile(p, aws) = &h.source else {
                        return None;
                    };
                    let soon = h
                        .expires()
                        .is_none_or(|e| e.saturating_sub(now) < self.timing.renew.as_secs());
                    let waited = h.read.is_none_or(|(t, _)| t.elapsed() >= self.timing.retry);
                    (h.until > now && soon && waited)
                        .then(|| (name.clone(), p.clone(), aws.clone()))
                })
                .collect()
        };
        for (name, profile, program) in due {
            // without the lock: it may take its time
            let got = self.read_profile(&program, &profile, now);
            let mut g = self.lock();
            let Some(h) = g.held.get_mut(&name) else {
                continue;
            };
            if !matches!(&h.source, Source::Profile(p, a) if *p == profile && *a == program) {
                continue;
            }
            match got {
                Ok(k) => {
                    let ends = k.expires_unix.min(h.until).min(now + SENT_MAX);
                    h.now = Some((Secret::Aws(k), ends));
                    h.why = None;
                    h.read = Some((Instant::now(), false));
                    drop(g);
                    (self.log)(&format!("{name}: read from profile {profile}"));
                }
                Err(e) => {
                    let e = format!("profile {profile}: {e}");
                    h.why = Some(e.clone());
                    h.read = Some((Instant::now(), true));
                    drop(g);
                    self.seldom(&format!("{name}: {e}"));
                }
            }
        }
    }

    /// Gives the gateway, for one zone, each value it lacks.
    fn give_zone(&self, api: &dyn Api, zone: &str, now: u64) -> Result<(), String> {
        let (code, body) =
            self.call(api, "GET", &format!("/v1/tenants/{zone}/credentials"), b"")?;
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        match code {
            200 => {}
            404 => return Err(format!("no running {zone} in the gateway")),
            _ => {
                return Err(refused(
                    &format!("the gateway's credentials of {zone}"),
                    code,
                    &v,
                ))
            }
        }
        let Some(instance) = v["instance"].as_str().map(str::to_string) else {
            return Err(format!("the gateway named no instance of {zone}"));
        };
        let approved: Vec<ApprovedCredential> = {
            let g = self.lock();
            let of = g.approved.credentials.iter().filter(|c| c.zone == zone);
            of.cloned().collect()
        };
        for a in approved {
            let row = v["credentials"]
                .as_array()
                .and_then(|r| r.iter().find(|r| r["name"] == a.name.as_str()));
            let has = row.is_some_and(|r| r["state"] == "set");
            let expires = row.and_then(|r| r["expires_unix"].as_u64());
            let body = {
                let g = self.lock();
                let Some(h) = g.held.get(&a.name).filter(|h| h.fits(&a)) else {
                    continue;
                };
                let Some((secret, ends)) = &h.now else {
                    continue;
                };
                if *ends <= now {
                    continue;
                }
                let sent = h.sent.get(zone) == Some(&(instance.clone(), *ends));
                if has && sent && expires == Some(*ends) {
                    continue;
                }
                put_body(&instance, &a, secret, *ends)?
            };
            let path = format!("/v1/tenants/{zone}/credentials/{}", a.name);
            let r = self.call(api, "PUT", &path, &body);
            drop(body);
            let mut g = self.lock();
            let Some(h) = g.held.get_mut(&a.name) else {
                continue;
            };
            match r {
                Ok((200, _)) => {
                    let ends = h.expires().unwrap_or_default();
                    h.sent.insert(zone.to_string(), (instance.clone(), ends));
                    if !h.read.is_some_and(|(_, failed)| failed) {
                        h.why = None;
                    }
                    drop(g);
                    self.seldom(&format!("{} for {zone}: given", a.name));
                }
                Ok((code, b)) => {
                    let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
                    let e = refused(REFUSED, code, &v);
                    h.why = Some(e.clone());
                    h.sent.remove(zone);
                    drop(g);
                    self.seldom(&format!("{} for {zone}: {e}", a.name));
                }
                Err(e) => {
                    h.sent.remove(zone);
                    drop(g);
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// A profile's credentials, by the AWS CLI found at `set`: still only if no zone can have
    /// changed it or its settings since.
    fn read_profile(
        &self,
        program: &std::path::Path,
        profile: &str,
        now: u64,
    ) -> Result<aws::Keys, String> {
        let synced = (self.synced)()?;
        aws::trusted(program, &synced)?;
        let env = aws::Env::new(|k| std::env::var_os(k), &synced)?;
        aws::fetch(program, &env, profile, now)
    }

    /// Tells the gateway to drop the values that were dropped here; a zone that cannot be asked
    /// now is asked again in the next round.
    fn drop_gone(&self, api: &dyn Api) {
        let gone = std::mem::take(&mut self.lock().gone);
        let mut left: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (name, zones) in gone {
            for zone in zones {
                if let Err(e) = self.delete(api, &zone, &name) {
                    self.seldom(&format!(
                        "{name}: dropped, but not yet at the gateway of {zone}: {e}"
                    ));
                    left.entry(name.clone()).or_default().insert(zone);
                }
            }
        }
        let mut g = self.lock();
        for (name, zones) in left {
            if !g.held.contains_key(&name) {
                g.gone.entry(name).or_default().extend(zones);
            }
        }
    }

    fn delete(&self, api: &dyn Api, zone: &str, name: &str) -> Result<(), String> {
        let (code, body) =
            self.call(api, "GET", &format!("/v1/tenants/{zone}/credentials"), b"")?;
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        match (code, v["instance"].as_str()) {
            // nothing runs there, and so it has nothing
            (404, _) => return Ok(()),
            (200, Some(_)) => {}
            _ => return Err(refused("the gateway's credentials", code, &v)),
        }
        let b = serde_json::json!({"instance": v["instance"]}).to_string();
        let path = format!("/v1/tenants/{zone}/credentials/{name}");
        match self.call(api, "DELETE", &path, b.as_bytes())? {
            // 404: its rules do not have it, so it has no value for it
            (200 | 404, _) => Ok(()),
            (code, b) => Err(refused(
                "the gateway",
                code,
                &serde_json::from_slice(&b).unwrap_or(Value::Null),
            )),
        }
    }

    /// One request to sekimore-gw's API, on a connection of its own to the gw VM: not through a
    /// command there, which would have the value in a file and on a command line.
    fn call(
        &self,
        api: &dyn Api,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Result<(u16, Vec<u8>), String> {
        let end = Instant::now() + CALL;
        let mut s =
            open_kind(api, CALL, KIND_API).map_err(|e| e.unwrap_or_else(|| NOT_RUNNING.into()))?;
        let mut d = Deadline { s: &mut s, end };
        let r = roundtrip(&mut d, method, path, body).map_err(|e| one_line(&e.to_string()));
        let _ = s.shutdown(Shutdown::Both);
        r
    }

    /// The same line once in 10 minutes at most.
    fn seldom(&self, m: &str) {
        let now = Instant::now();
        let mut g = self.lock();
        g.said.retain(|_, at| now - *at < Duration::from_secs(600));
        if !g.said.contains_key(m) {
            g.said.insert(m.into(), now);
            drop(g);
            (self.log)(m);
        }
    }
}

/// The gateway's refusal in its own words, made safe to show.
fn refused(what: &str, code: u16, v: &Value) -> String {
    match v["error"].as_str() {
        Some(e) => format!("{what}: {} ({code})", one_line(e)),
        None => format!("{what}: the gateway answered {code}"),
    }
}

/// A typed value: text without control characters.
fn token(b64: &str) -> Result<Zeroizing<String>, String> {
    let bytes = Zeroizing::new(
        BASE64_STANDARD
            .decode(b64.as_bytes())
            .map_err(|_| "not base64".to_string())?,
    );
    let ok = (1..=VALUE_MAX).contains(&bytes.len())
        && std::str::from_utf8(&bytes).is_ok_and(|s| !s.contains(char::is_control));
    if !ok {
        return Err(format!(
            "a value has 1 to {VALUE_MAX} bytes of text, and no control characters"
        ));
    }
    let mut s = Zeroizing::new(String::with_capacity(bytes.len()));
    s.push_str(std::str::from_utf8(&bytes).unwrap_or_default());
    Ok(s)
}

#[derive(Serialize)]
struct Put<'a> {
    instance: &'a str,
    kind: &'a str,
    hosts: &'a [String],
    expires_unix: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    region: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    access_key_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    secret_access_key: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<&'a str>,
}

/// The body of a PUT, in memory that is wiped: with room from the start, so it does not move.
fn put_body(
    instance: &str,
    a: &ApprovedCredential,
    s: &Secret,
    ends: u64,
) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut p = Put {
        instance,
        kind: &a.kind,
        // the host's own: from the approved copy, never the gateway's answer
        hosts: &a.hosts,
        expires_unix: ends,
        region: None,
        access_key_id: None,
        secret_access_key: None,
        session_token: None,
        token: None,
        value: None,
    };
    match (s, a.kind.as_str()) {
        (Secret::Aws(k), "aws-sigv4") => {
            p.region = a.region.as_deref();
            p.access_key_id = Some(&k.access_key_id);
            p.secret_access_key = Some(&k.secret_access_key);
            p.session_token = Some(&k.session_token);
        }
        (Secret::Token(t), "bearer") => p.token = Some(t),
        (Secret::Token(t), "header") => p.value = Some(t),
        _ => return Err("the value is not of the kind of the rules".into()),
    }
    let mut out = Zeroizing::new(Vec::with_capacity(4 * VALUE_MAX + 16 * 1024));
    serde_json::to_writer(&mut *out, &p).map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests;
