//! The host config: the person's settings for this computer. They are kept in the runtime's state
//! file, `<home>/state.sqlite3` ([`crate::vms`]), and changed only through `sekimore-vm config` and
//! the daemon's API, never by hand.
//!
//! ```text
//! config       one row per key that is set: its value (JSON) and when it was set
//! config_log   when a key changed, and how (set, unset, import, migrate); never a value
//! config_moved the settings file that was moved in, by its SHA-256, so a move that was cut off
//!              after its commit is finished, and the file not taken twice
//! ```
//!
//! Every key has a kind and is checked when it is written; an unknown key is refused with its name.
//! The readers (the ceiling, the sizes, the folders, the signing key, the proxy) read the keys as one
//! TOML document, as they read the settings file before; each write is checked by all of them, so a
//! value that one of them would refuse is never kept. Rows are checked again on every read: the file
//! is the person's.
//!
//! The settings file of earlier versions (`~/.config/sekimore-vm/config.toml`, `SEKIMORE_VM_CONFIG`
//! for another one) is moved in by the first command that reads the host config: in one
//! transaction, after which it is renamed `config.toml.migrated`. A line that is not right stops
//! the move, names the line, and leaves nothing half-written. A home named by `SEKIMORE_VM_HOME`
//! moves it in only when `SEKIMORE_VM_CONFIG` names it; else the file stays where it is, and
//! `status` says how to load it (`config --import`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sekimore_vm_api::{ConfigChange, ConfigKey, HostConfig};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};

use crate::config::Paths;
use crate::settings::line;
use crate::vms::{self, VmsError};

/// The host config's tables, added to the state file without a new schema ([`crate::vms`]).
pub(crate) const TABLES: &str = "
CREATE TABLE IF NOT EXISTS config (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL,
    changed INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS config_log (
    at INTEGER NOT NULL,
    key TEXT NOT NULL,
    change TEXT NOT NULL CHECK (change IN ('set', 'unset', 'import', 'migrate'))
) STRICT;
CREATE TABLE IF NOT EXISTS config_moved (
    file TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    at INTEGER NOT NULL
) STRICT;
";

/// What a value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Bool,
    Count,
    Size,
    Names,
    /// Names, and hosts at private addresses: `{ host = "...", range = "...", ports = [22] }`.
    Entries,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Bool => "bool",
            Kind::Count => "count",
            Kind::Size => "size",
            Kind::Names => "list",
            Kind::Entries => "entries",
        }
    }

    /// What a value of it looks like, for an error.
    fn form(self) -> &'static str {
        match self {
            Kind::Text => "a text",
            Kind::Bool => "true or false",
            Kind::Count => "a whole number from 1",
            Kind::Size => "a size such as 8G or 512M",
            Kind::Names => "a list such as [\"a\", \"b\"]",
            Kind::Entries => {
                "a list of names and { host = \"...\", range = \"...\" } such as [\"a.example\"]"
            }
        }
    }
}

/// Every key: `*` is a name (of a project, a folder, a forge's host). With its kind and what holds
/// while it is not set.
const KEYS: &[(&str, Kind, &str)] = &[
    ("ceiling.deny_domains", Kind::Names, "[]"),
    ("ceiling.deny_private", Kind::Bool, "false"),
    (
        "forges.*.oauth_client_id",
        Kind::Text,
        "the forge's own for github.com, else none",
    ),
    ("forges.*.scopes", Kind::Names, "those login asks for"),
    (
        "git_signing.key",
        Kind::Text,
        "none: git in the sandbox does not sign",
    ),
    ("projects.*.folders.*.driver", Kind::Text, "sync"),
    (
        "projects.*.folders.*.host",
        Kind::Text,
        "none: the folder is not synced",
    ),
    (
        "projects.*.folders.*.options.direction",
        Kind::Text,
        "two-way",
    ),
    ("projects.*.folders.*.options.exclude", Kind::Names, "[]"),
    ("projects.*.folders.*.options.history", Kind::Size, "5G"),
    (
        "projects.*.folders.*.vm",
        Kind::Text,
        "/work for the folder work",
    ),
    ("projects.*.trusted.add", Kind::Entries, "[]"),
    ("projects.*.trusted.remove", Kind::Names, "[]"),
    ("proxy.ca", Kind::Text, "none: the system's"),
    ("proxy.url", Kind::Text, "none: straight out"),
    ("proxy.user", Kind::Text, "none"),
    ("vm.cpus", Kind::Count, "by this computer"),
    ("vm.disk", Kind::Size, "by this computer"),
    ("vm.memory", Kind::Size, "by this computer"),
    ("vm.sandbox.cpus", Kind::Count, "by the zone VM's"),
    ("vm.sandbox.disk", Kind::Size, "by the zone VM's"),
    ("vm.sandbox.memory", Kind::Size, "by the zone VM's"),
    ("vm.trusted.cpus", Kind::Count, "by the zone VM's"),
    ("vm.trusted.disk", Kind::Size, "by the zone VM's"),
    ("vm.trusted.memory", Kind::Size, "by the zone VM's"),
    ("vm.work", Kind::Size, "by the zone VM's"),
];

/// How a pattern's `*` is shown.
fn placeholder(pattern: &str, at: usize) -> &'static str {
    match pattern.split('.').nth(at.saturating_sub(1)) {
        Some("projects") => "<project>",
        Some("folders") => "<folder>",
        _ => "<host>",
    }
}

/// Why a host config is not read or not changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// A key or a value that cannot be taken: nothing is changed.
    Invalid(String),
    /// The state file, or the settings file to move in.
    Failed(String),
}

impl ConfigError {
    pub fn code(&self) -> u16 {
        match self {
            ConfigError::Invalid(_) => 400,
            ConfigError::Failed(_) => 500,
        }
    }
    pub fn message(&self) -> &str {
        match self {
            ConfigError::Invalid(m) | ConfigError::Failed(m) => m,
        }
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl From<ConfigError> for String {
    fn from(e: ConfigError) -> String {
        e.message().to_owned()
    }
}

fn invalid<T>(m: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError::Invalid(m.into()))
}

fn from_vms(e: VmsError) -> ConfigError {
    ConfigError::Failed(e.message().to_owned())
}

fn failed(paths: &Paths) -> impl Fn(rusqlite::Error) -> ConfigError + '_ {
    move |e| ConfigError::Failed(format!("{}: {e}", vms::file(paths).display()))
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

// ---- keys ----

fn bare(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The parts of a key as TOML writes it: `forges."ghes.example".scopes`.
fn split_key(k: &str) -> Result<Vec<String>, String> {
    let bad = || {
        format!(
            "{k:?}: not a key; a part with a dot in it is quoted: forges.\"ghes.example\".scopes"
        )
    };
    let mut out = Vec::new();
    let mut rest = k;
    loop {
        if let Some(q) = rest.strip_prefix('"') {
            // to the first quote that is not escaped
            let mut end = None;
            let mut esc = false;
            for (i, c) in q.char_indices() {
                match c {
                    _ if esc => esc = false,
                    '\\' => esc = true,
                    '"' => {
                        end = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            let end = end.ok_or_else(bad)?;
            let part: String = serde_json::from_str(&rest[..end + 2]).map_err(|_| bad())?;
            if part.is_empty() || part.contains(char::is_control) {
                return Err(bad());
            }
            out.push(part);
            rest = &q[end + 1..];
        } else {
            let end = rest.find('.').unwrap_or(rest.len());
            if !bare(&rest[..end]) {
                return Err(bad());
            }
            out.push(rest[..end].to_owned());
            rest = &rest[end..];
        }
        match rest.strip_prefix('.') {
            Some(r) => rest = r,
            None if rest.is_empty() => return Ok(out),
            None => return Err(bad()),
        }
    }
}

/// A key as it is shown and kept: parts quoted only where they have to be.
fn join_key(parts: &[String]) -> String {
    let p: Vec<String> = parts
        .iter()
        .map(|p| match bare(p) {
            true => p.clone(),
            false => serde_json::to_string(p).unwrap_or_default(),
        })
        .collect();
    p.join(".")
}

/// The entry of the key's parts, and why a name in it cannot be one.
fn find(parts: &[String]) -> Option<Result<(&'static str, Kind), String>> {
    let (pattern, kind, _) = KEYS.iter().find(|(p, _, _)| {
        let p: Vec<&str> = p.split('.').collect();
        p.len() == parts.len() && p.iter().zip(parts).all(|(p, k)| *p == "*" || p == k)
    })?;
    for (i, (p, k)) in pattern.split('.').zip(parts).enumerate() {
        if p != "*" {
            continue;
        }
        let ok = match placeholder(pattern, i) {
            "<host>" => !k.contains(char::is_whitespace) && k.len() <= 253,
            _ => crate::folders::valid_name(k),
        };
        if !ok {
            let what = placeholder(pattern, i);
            return Some(Err(format!(
                "{}: {what} {k:?} cannot be one; a name is a-z 0-9 -",
                join_key(parts)
            )));
        }
    }
    Some(Ok((pattern, *kind)))
}

/// Whether some key begins with these parts (a table on the way to one).
fn on_the_way(parts: &[String]) -> bool {
    KEYS.iter().any(|(p, _, _)| {
        let p: Vec<&str> = p.split('.').collect();
        p.len() > parts.len() && p.iter().zip(parts).all(|(p, k)| *p == "*" || p == k)
    })
}

/// The key's kind, by its text; an unknown key is refused with its name.
fn key_of(k: &str) -> Result<(String, Kind), ConfigError> {
    let parts = split_key(k).map_err(ConfigError::Invalid)?;
    match find(&parts) {
        Some(Ok((_, kind))) => Ok((join_key(&parts), kind)),
        Some(Err(e)) => invalid(e),
        None => invalid(format!(
            "{}: no such key; sekimore-vm config --list shows them",
            join_key(&parts)
        )),
    }
}

// ---- values ----

/// A value as the CLI gives it: a text as it is, anything else as in TOML.
pub fn value_of_text(key: &str, text: &str) -> Result<Json, ConfigError> {
    let (key, kind) = key_of(key)?;
    let wrong = || ConfigError::Invalid(format!("{key}: {}", kind.form()));
    let v = match kind {
        Kind::Text | Kind::Size => Json::String(text.to_owned()),
        Kind::Bool => match text {
            "true" => Json::Bool(true),
            "false" => Json::Bool(false),
            _ => return Err(wrong()),
        },
        Kind::Count => text.parse::<u64>().map_err(|_| wrong())?.into(),
        Kind::Names | Kind::Entries => {
            // one value, and nothing after it
            let mut t: toml::Table = toml::from_str(&format!("v = {text}")).map_err(|_| wrong())?;
            match t.remove("v") {
                Some(v) if t.is_empty() => serde_json::to_value(v).map_err(|_| wrong())?,
                _ => return Err(wrong()),
            }
        }
    };
    check(&key, kind, &v)?;
    Ok(v)
}

/// Whether `v` is of the kind. Never quotes the value: a person may have put a secret where it
/// does not belong.
fn check(key: &str, kind: Kind, v: &Json) -> Result<(), ConfigError> {
    let text = |s: &str| !s.is_empty() && !s.contains(char::is_control) && s.len() <= 4096;
    let names = |v: &Json| {
        v.as_array()
            .is_some_and(|a| a.iter().all(|n| n.as_str().is_some_and(text)))
    };
    let ok = match kind {
        Kind::Text => v.as_str().is_some_and(text),
        Kind::Bool => v.is_boolean(),
        Kind::Count => v
            .as_u64()
            .is_some_and(|n| (1..=u32::MAX as u64).contains(&n)),
        Kind::Size => match v.as_str() {
            Some(s) => {
                crate::sizes::parse_size(key, s)
                    .map_err(|e| ConfigError::Invalid(e.to_string()))?;
                true
            }
            None => false,
        },
        Kind::Names => names(v),
        Kind::Entries => v.as_array().is_some_and(|a| {
            a.iter()
                .all(|e| e.as_str().is_some_and(text) || e.is_object())
        }),
    };
    match ok {
        true => Ok(()),
        false => invalid(format!("{key}: {}", kind.form())),
    }
}

/// A JSON value written as TOML. serde_json's strings are TOML's basic strings.
fn toml_value(v: &Json, out: &mut String) {
    match v {
        Json::Array(a) => {
            out.push('[');
            for (i, e) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                toml_value(e, out);
            }
            out.push(']');
        }
        Json::Object(m) => {
            out.push_str("{ ");
            for (i, (k, e)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&join_key(std::slice::from_ref(k)));
                out.push_str(" = ");
                toml_value(e, out);
            }
            out.push_str(" }");
        }
        // checked before: no null, and only whole numbers
        v => out.push_str(&v.to_string()),
    }
}

/// The keys as one TOML document, one line each, and the key of each line.
fn render(rows: &BTreeMap<String, Json>) -> (String, Vec<String>) {
    let mut text = String::new();
    let mut keys = Vec::new();
    for (k, v) in rows {
        let _ = write!(text, "{k} = ");
        toml_value(v, &mut text);
        text.push('\n');
        keys.push(k.clone());
    }
    (text, keys)
}

/// `line N: why` of a document made by [`render`], said of its key.
fn of_key(e: &str, keys: &[String]) -> String {
    let n = e
        .find("line ")
        .and_then(|i| e[i + 5..].split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse::<usize>().ok());
    match n.and_then(|n| keys.get(n.wrapping_sub(1)).map(|k| (n, k))) {
        Some((n, k)) => {
            let why = e.split_once(&format!("line {n}: ")).map_or(e, |(_, w)| w);
            format!("{k}: {why}")
        }
        None => e.to_owned(),
    }
}

/// What every reader says of the document: the first that refuses it.
fn readers(text: &str, user: Option<&Path>) -> Result<(), String> {
    sekimore_vm_approve::settings::from_text(Some(text))?;
    crate::secrets::proxy::parse(text)?;
    crate::sizes::parse(text)?;
    crate::folders::parse(text, user)?;
    Ok(())
}

// ---- the store ----

/// Every row, checked once more: a file changed by hand past this program is refused, never read
/// in part.
fn rows(paths: &Paths, c: &Connection) -> Result<BTreeMap<String, Json>, ConfigError> {
    let (rows, bad) = all_rows(paths, c)?;
    match bad.into_iter().next() {
        Some((k, why)) => Err(broken(paths, &k, &why)),
        None => Ok(rows),
    }
}

fn broken(paths: &Paths, key: &str, why: &str) -> ConfigError {
    let unset = match key_of(key) {
        Ok(_) => format!("unset it (sekimore-vm config {key} --unset), or "),
        Err(_) => String::new(),
    };
    ConfigError::Failed(format!(
        "{}: {why}: {unset}load all keys anew (sekimore-vm config --import <file>)",
        vms::file(paths).display()
    ))
}

/// The rows that are right, and those that are not with why: by key.
#[allow(clippy::type_complexity)]
fn all_rows(
    paths: &Paths,
    c: &Connection,
) -> Result<(BTreeMap<String, Json>, BTreeMap<String, String>), ConfigError> {
    let mut q = c
        .prepare("SELECT key, value FROM config ORDER BY key")
        .map_err(failed(paths))?;
    let read = q
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(failed(paths))?;
    let (mut good, mut bad) = (BTreeMap::new(), BTreeMap::new());
    for r in read {
        let (k, v) = r.map_err(failed(paths))?;
        let why = match key_of(&k) {
            Err(e) => Some(e.to_string()),
            Ok((key, _)) if key != k => {
                Some(format!("{k:?} is not a key as this program writes it"))
            }
            Ok((_, kind)) => match serde_json::from_str::<Json>(&v) {
                Err(_) => Some(format!("{k}: not JSON")),
                Ok(v) => match check(&k, kind, &v) {
                    Err(e) => Some(e.to_string()),
                    Ok(()) => {
                        good.insert(k.clone(), v);
                        None
                    }
                },
            },
        };
        if let Some(why) = why {
            bad.insert(k, why);
        }
    }
    Ok((good, bad))
}

fn changed_at(paths: &Paths, c: &Connection) -> Result<BTreeMap<String, i64>, ConfigError> {
    let mut q = c
        .prepare("SELECT key, changed FROM config")
        .map_err(failed(paths))?;
    let r = q
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(failed(paths))?;
    r.collect::<Result<_, _>>().map_err(failed(paths))
}

/// Writes `new` in place of `old`: the keys that changed, each with a line in the log. `new` has
/// been checked by every reader.
fn write(
    paths: &Paths,
    t: &Transaction<'_>,
    old: &BTreeMap<String, Json>,
    new: &BTreeMap<String, Json>,
    how: &str,
) -> Result<Vec<String>, ConfigError> {
    let at = now();
    let mut changed = Vec::new();
    for k in old.keys().filter(|k| !new.contains_key(*k)) {
        t.execute("DELETE FROM config WHERE key = ?1", params![k])
            .map_err(failed(paths))?;
        t.execute(
            "INSERT INTO config_log (at, key, change) VALUES (?1, ?2, 'unset')",
            params![at, k],
        )
        .map_err(failed(paths))?;
        changed.push(k.clone());
    }
    for (k, v) in new.iter().filter(|(k, v)| old.get(*k) != Some(v)) {
        t.execute(
            "INSERT INTO config (key, value, changed) VALUES (?1, ?2, ?3)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, changed = excluded.changed",
            params![k, v.to_string(), at],
        )
        .map_err(failed(paths))?;
        t.execute(
            "INSERT INTO config_log (at, key, change) VALUES (?1, ?2, ?3)",
            params![at, k, how],
        )
        .map_err(failed(paths))?;
        changed.push(k.clone());
    }
    Ok(changed)
}

/// The rows as they would be, checked by every reader.
fn checked(paths: &Paths, new: &BTreeMap<String, Json>) -> Result<(), ConfigError> {
    let (text, keys) = render(new);
    readers(&text, paths.user.as_deref()).map_err(|e| ConfigError::Invalid(of_key(&e, &keys)))
}

/// Refuses a folder to sync that a change sets (`touched`; all for an import) and that the zones
/// must not have: one that holds sekimore-vm's state, the approvals, the disks, the person's home or
/// what programs believe ([`Paths::not_shareable`]), or that `up` would not follow.
fn shareable(
    paths: &Paths,
    new: &BTreeMap<String, Json>,
    touched: Option<&[String]>,
) -> Result<(), ConfigError> {
    let (text, keys) = render(new);
    let all = crate::folders::parse(&text, paths.user.as_deref())
        .map_err(|e| ConfigError::Invalid(of_key(&e, &keys)))?;
    for f in all {
        let key = join_key(&[
            "projects".into(),
            f.project.clone(),
            "folders".into(),
            f.name.clone(),
        ]);
        let prefix = format!("{key}.");
        if !touched.is_none_or(|t| t.iter().any(|k| k.starts_with(&prefix))) {
            continue;
        }
        if let Some(why) = paths.not_shareable(&f.host).or(f.wrong) {
            return Err(ConfigError::Invalid(format!(
                "{prefix}host: {} is not synced: {why}",
                f.host.display()
            )));
        }
    }
    Ok(())
}

/// One change of the rows, in one transaction that no other writer shares. An import does not
/// move the settings file in first: it is what is done when both are there.
fn change(
    paths: &Paths,
    touched: Option<&[String]>,
    f: impl FnOnce(&mut BTreeMap<String, Json>) -> Result<(), ConfigError>,
    how: &str,
) -> Result<Vec<String>, ConfigError> {
    if how != "import" {
        moved_in(paths)?;
    }
    let mut db = vms::open(paths, true)
        .map_err(from_vms)?
        .ok_or_else(|| ConfigError::Failed("no state".into()))?;
    let t = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(failed(paths))?;
    // a row that is not right stays in the way until this change sets or unsets it, or an import
    // replaces all
    let (mut old, bad) = all_rows(paths, &t)?;
    let mut new = old.clone();
    f(&mut new)?;
    for (k, why) in bad {
        if !touched.is_none_or(|t| t.contains(&k)) {
            return Err(broken(paths, &k, &why));
        }
        old.insert(k, Json::Null);
    }
    checked(paths, &new)?;
    shareable(paths, &new, touched)?;
    let changed = write(paths, &t, &old, &new, how)?;
    t.commit().map_err(failed(paths))?;
    Ok(changed)
}

/// Keys set (to a value) and unset (to none), in one transaction; each value checked as the CLI's
/// is. The keys that changed.
pub fn set_many(
    paths: &Paths,
    changes: &[(&str, Option<Json>)],
) -> Result<Vec<String>, ConfigError> {
    let changes = kept(changes)?;
    let keys: Vec<String> = changes.iter().map(|(k, _)| k.clone()).collect();
    change(
        paths,
        Some(&keys),
        |m| {
            apply(m, changes);
            Ok(())
        },
        "set",
    )
}

/// The changes with the keys as they are kept, each value checked.
fn kept(changes: &[(&str, Option<Json>)]) -> Result<Vec<(String, Option<Json>)>, ConfigError> {
    let mut out = Vec::new();
    for (k, v) in changes {
        let (key, kind) = key_of(k)?;
        if let Some(v) = v {
            check(&key, kind, v)?;
        }
        out.push((key, v.clone()));
    }
    Ok(out)
}

fn apply(m: &mut BTreeMap<String, Json>, changes: Vec<(String, Option<Json>)>) {
    for (k, v) in changes {
        match v {
            Some(v) => m.insert(k, v),
            None => m.remove(&k),
        };
    }
}

/// The document as it would be after the changes, checked as a write would be; nothing written.
pub fn preview(paths: &Paths, changes: &[(&str, Option<Json>)]) -> Result<String, ConfigError> {
    let changes = kept(changes)?;
    let mut m = current(paths)?;
    apply(&mut m, changes);
    checked(paths, &m)?;
    Ok(render(&m).0)
}

/// Sets a key; the value as JSON (the API's) is checked as the CLI's is.
pub fn set(paths: &Paths, key: &str, value: Json) -> Result<ConfigChange, ConfigError> {
    let changed = set_many(paths, &[(key, Some(value))])?;
    Ok(ConfigChange {
        key: key_of(key)?.0,
        changed: !changed.is_empty(),
    })
}

/// Takes a key out: its default holds again.
pub fn unset(paths: &Paths, key: &str) -> Result<ConfigChange, ConfigError> {
    let changed = set_many(paths, &[(key, None)])?;
    Ok(ConfigChange {
        key: key_of(key)?.0,
        changed: !changed.is_empty(),
    })
}

/// A value as a person writes it: a text as it is, anything else as in TOML.
pub fn shown(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        v => {
            let mut out = String::new();
            toml_value(v, &mut out);
            out
        }
    }
}

/// A key's value, `None` while it is not set.
pub fn get(paths: &Paths, key: &str) -> Result<Option<Json>, ConfigError> {
    let (key, _) = key_of(key)?;
    Ok(current(paths)?.remove(&key))
}

/// Every key that is set.
fn current(paths: &Paths) -> Result<BTreeMap<String, Json>, ConfigError> {
    moved_in(paths)?;
    match vms::open(paths, false).map_err(from_vms)? {
        Some(c) => rows(paths, &c),
        None => Ok(BTreeMap::new()),
    }
}

/// The host config as the readers take it: a TOML document, `None` when nothing is set.
pub fn text(paths: &Paths) -> Result<Option<String>, String> {
    let rows = current(paths)?;
    if rows.is_empty() {
        return Ok(None);
    }
    let (text, keys) = render(&rows);
    // what an older or newer version kept is checked here as a write would be
    readers(&text, paths.user.as_deref()).map_err(|e| {
        format!(
            "the host config: {}: put it right with sekimore-vm config",
            of_key(&e, &keys)
        )
    })?;
    Ok(Some(text))
}

/// Every key, the patterns with a placeholder, and what is set.
pub fn list(paths: &Paths) -> Result<HostConfig, ConfigError> {
    moved_in(paths)?;
    let (rows, at) = match vms::open(paths, false).map_err(from_vms)? {
        Some(c) => (rows(paths, &c)?, changed_at(paths, &c)?),
        None => Default::default(),
    };
    let mut keys = Vec::new();
    for (pattern, kind, default) in KEYS {
        let shown: Vec<String> = pattern
            .split('.')
            .enumerate()
            .map(|(i, p)| match p {
                "*" => placeholder(pattern, i).to_owned(),
                p => p.to_owned(),
            })
            .collect();
        let shown = shown.join(".");
        let of_it: Vec<(&String, &Json)> = rows
            .iter()
            .filter(|(k, _)| {
                split_key(k)
                    .ok()
                    .and_then(|p| find(&p))
                    .is_some_and(|f| f.is_ok_and(|(p, _)| p == *pattern))
            })
            .collect();
        let entry = |key: String, value: Option<Json>, changed: Option<i64>| ConfigKey {
            key,
            kind: kind.name().into(),
            default: (*default).into(),
            value,
            changed,
        };
        if pattern.contains('*') || of_it.is_empty() {
            keys.push(entry(shown, None, None));
        }
        for (k, v) in of_it {
            keys.push(entry(k.clone(), Some(v.clone()), at.get(k).copied()));
        }
    }
    Ok(HostConfig { keys })
}

/// The log of changes, oldest first: when, how, which key.
pub fn log(paths: &Paths) -> Result<Vec<(i64, String, String)>, ConfigError> {
    moved_in(paths)?;
    let Some(c) = vms::open(paths, false).map_err(from_vms)? else {
        return Ok(Vec::new());
    };
    let mut q = c
        .prepare("SELECT at, change, key FROM config_log ORDER BY rowid")
        .map_err(failed(paths))?;
    let r = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(failed(paths))?;
    r.collect::<Result<_, _>>().map_err(failed(paths))
}

// ---- files: the move and the import ----

/// The keys of a settings file, each checked, with its line; a mistake names the line.
fn keys_of_file(text: &str) -> Result<BTreeMap<String, Json>, String> {
    let doc = toml::de::DeTable::parse(text).map_err(|e| {
        let at = e.span().map_or(0, |s| s.start);
        format!("line {}: {}", line(text, at), e.message().trim_end())
    })?;
    let mut out = BTreeMap::new();
    walk(text, doc.get_ref(), &mut Vec::new(), &mut out)?;
    // what each reader says, with the lines of this file
    readers(text, None).map_err(|e| e.trim_end().to_owned())?;
    Ok(out)
}

fn walk(
    text: &str,
    table: &toml::de::DeTable<'_>,
    at: &mut Vec<String>,
    out: &mut BTreeMap<String, Json>,
) -> Result<(), String> {
    for (k, v) in table {
        at.push(k.get_ref().to_string());
        let n = line(text, k.span().start);
        match find(at) {
            Some(Ok((_, kind))) => {
                let key = join_key(at);
                let json = json_of(v.get_ref())
                    .ok_or_else(|| format!("line {n}: {key}: {}", kind.form()))?;
                check(&key, kind, &json).map_err(|e| format!("line {n}: {e}"))?;
                out.insert(key, json);
            }
            Some(Err(e)) => return Err(format!("line {n}: {e}")),
            None => match v.get_ref().as_table() {
                Some(t) if on_the_way(at) => walk(text, t, at, out)?,
                _ => return Err(format!("line {n}: {}: no such key", join_key(at))),
            },
        }
        at.pop();
    }
    Ok(())
}

fn json_of(v: &toml::de::DeValue<'_>) -> Option<Json> {
    use toml::de::DeValue as V;
    Some(match v {
        V::String(s) => Json::String(s.to_string()),
        V::Integer(i) => i
            .as_str()
            .replace('_', "")
            .parse::<i64>()
            .ok()
            .filter(|_| i.radix() == 10)?
            .into(),
        V::Boolean(b) => Json::Bool(*b),
        V::Array(a) => Json::Array(
            a.iter()
                .map(|e| json_of(e.get_ref()))
                .collect::<Option<_>>()?,
        ),
        V::Table(t) => Json::Object(
            t.iter()
                .map(|(k, e)| Some((k.get_ref().to_string(), json_of(e.get_ref())?)))
                .collect::<Option<_>>()?,
        ),
        _ => return None,
    })
}

fn read_file(f: &Path) -> Result<String, ConfigError> {
    std::fs::read_to_string(f).map_err(|e| ConfigError::Failed(format!("{}: {e}", f.display())))
}

/// For the tests and the evaluation kits, until the host config can be exported: the keys of a
/// settings file in place of all that are set, checked as each `config <key> <value>` is.
pub fn import(paths: &Paths, file: &Path) -> Result<Vec<String>, ConfigError> {
    let text = read_file(file)?;
    let keys = import_text(paths, &text)
        .map_err(|e| ConfigError::Invalid(format!("{}: {e}", file.display())))?;
    if !paths.take_settings && same_file(file, &paths.settings) {
        // the home records that this settings file is loaded, so `up` does not refuse it
        let mut db = vms::open(paths, true)
            .map_err(from_vms)?
            .ok_or_else(|| ConfigError::Failed("no state".into()))?;
        let t = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed(paths))?;
        t.execute(
            "INSERT INTO config_moved (file, sha256, at) VALUES (?1, ?2, ?3)",
            params![paths.settings.to_string_lossy(), sha256(&text), now()],
        )
        .map_err(failed(paths))?;
        t.commit().map_err(failed(paths))?;
    }
    Ok(keys)
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// [`import`] of a text.
pub fn import_text(paths: &Paths, text: &str) -> Result<Vec<String>, ConfigError> {
    let keys = keys_of_file(text).map_err(ConfigError::Invalid)?;
    change(
        paths,
        None,
        |m| {
            *m = keys;
            Ok(())
        },
        "import",
    )
}

/// For tests: a home in `dir` with nothing to move in, its host config `text`.
#[doc(hidden)]
pub fn test_home(dir: &Path, text: &str) -> Paths {
    let at = |p: &str| Some(dir.join(p));
    let paths = Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => at("home"),
        "SEKIMORE_VM_CONFIG" => at("no-settings.toml"),
        _ => None,
    })
    .expect("a home");
    import_text(&paths, text).expect("a host config");
    paths
}

/// The name the settings file gets once it is moved in.
pub fn migrated(file: &Path) -> PathBuf {
    let mut n = file.as_os_str().to_owned();
    n.push(".migrated");
    PathBuf::from(n)
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// When the person's settings file of earlier versions is there but not this home's to move in: what
/// to do with it.
pub fn untaken(paths: &Paths) -> Option<String> {
    let file = &paths.settings;
    (!paths.take_settings && matches!(file.try_exists(), Ok(true)) && !imported(paths)).then(|| {
        format!(
            "{} is not taken into this home (SEKIMORE_VM_HOME): sekimore-vm config --import {} loads it",
            file.display(),
            file.display()
        )
    })
}

/// Whether this home records that the settings file, as it is now, was loaded by `config --import`.
fn imported(paths: &Paths) -> bool {
    let Ok(text) = std::fs::read_to_string(&paths.settings) else {
        return false;
    };
    let Ok(Some(db)) = vms::open(paths, false) else {
        return false;
    };
    db.query_row(
        "SELECT 1 FROM config_moved WHERE file = ?1 AND sha256 = ?2",
        params![paths.settings.to_string_lossy(), sha256(&text)],
        |_| Ok(()),
    )
    .is_ok()
}

/// What `up` checks, for every client: the settings file of earlier versions is moved in (or
/// refused), or is named when this home does not take it and has not loaded it, so a ceiling in it
/// is never dropped without a word. The host config must also read right.
pub fn check_up(paths: &Paths) -> Result<(), String> {
    text(paths)?;
    match untaken(paths) {
        Some(n) => Err(n),
        None => Ok(()),
    }
}

/// Moves the settings file of earlier versions in, when there is one; see the module's text.
fn moved_in(paths: &Paths) -> Result<(), ConfigError> {
    let file = &paths.settings;
    if !paths.take_settings || !matches!(file.try_exists(), Ok(true)) {
        return Ok(());
    }
    let shown = file.display();
    let both = |why: &str| {
        ConfigError::Failed(format!(
            "{shown} is there, and {why}: the host config is in {} now. Take {shown} away (sekimore-vm config --import {shown} loads it first, in place of what is set)",
            vms::file(paths).display()
        ))
    };
    let done = migrated(file);
    let mut db = vms::open(paths, true)
        .map_err(from_vms)?
        .ok_or_else(|| ConfigError::Failed("no state".into()))?;
    // the lock is held until the file is renamed: no other command moves it or looks at it meanwhile
    let t = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(failed(paths))?;
    // another command may have moved it while this one waited
    if !matches!(file.try_exists(), Ok(true)) {
        return Ok(());
    }
    let text = read_file(file)?;
    let hash = sha256(&text);
    let moved: Option<String> = t
        .query_row(
            "SELECT sha256 FROM config_moved WHERE file = ?1 ORDER BY rowid DESC LIMIT 1",
            params![file.to_string_lossy()],
            |r| r.get(0),
        )
        .optional()
        .map_err(failed(paths))?;
    if moved.as_deref() == Some(hash.as_str()) {
        // moved in before; only the rename did not happen
        return rename(file, &done);
    }
    if done.exists() {
        return Err(both(&format!("{} too", done.display())));
    }
    let old = rows(paths, &t)?;
    if !old.is_empty() || moved.is_some() {
        return Err(both("keys are set already"));
    }
    let new = keys_of_file(&text)
        .map_err(|e| ConfigError::Failed(format!("{shown}: {e}; nothing was moved in")))?;
    write(paths, &t, &old, &new, "migrate")?;
    t.execute(
        "INSERT INTO config_moved (file, sha256, at) VALUES (?1, ?2, ?3)",
        params![file.to_string_lossy(), hash, now()],
    )
    .map_err(failed(paths))?;
    t.commit().map_err(failed(paths))?;
    rename(file, &done)
}

/// Renames the file that was moved in. One gone already, with its new name there, was renamed by
/// another command.
fn rename(file: &Path, done: &Path) -> Result<(), ConfigError> {
    match std::fs::rename(file, done) {
        Ok(()) => Ok(()),
        Err(_) if !matches!(file.try_exists(), Ok(true)) && done.exists() => Ok(()),
        Err(e) => Err(ConfigError::Failed(format!(
            "{} was moved into the host config, but not renamed {}: {e}",
            file.display(),
            done.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_split_as_toml_writes_them() {
        let s = |k: &str| split_key(k).unwrap();
        assert_eq!(s("vm.memory"), ["vm", "memory"]);
        assert_eq!(
            s("forges.\"ghes.example\".scopes"),
            ["forges", "ghes.example", "scopes"]
        );
        assert_eq!(
            join_key(&s("forges.\"ghes.example\".scopes")),
            "forges.\"ghes.example\".scopes"
        );
        assert_eq!(
            join_key(&s("forges.\"github\".scopes")),
            "forges.github.scopes"
        );
        for bad in [
            "",
            "vm.",
            ".vm",
            "vm..memory",
            "vm.\"x",
            "vm.\"\"",
            "vm memory",
            "vm.\"a\"b",
        ] {
            assert!(split_key(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_key_has_its_kind() {
        assert_eq!(key_of("vm.cpus").unwrap().1, Kind::Count);
        assert_eq!(
            key_of("projects.shop.trusted.add").unwrap().1,
            Kind::Entries
        );
        let e = key_of("vm.memry").unwrap_err();
        assert!(e.message().starts_with("vm.memry: no such key"), "{e}");
        let e = key_of("projects.Shop.trusted.add").unwrap_err();
        assert!(e.message().contains("a-z 0-9 -"), "{e}");
        assert!(key_of("vm").is_err() && key_of("vm.sandbox").is_err());
    }

    #[test]
    fn values_of_the_cli() {
        let v = |k: &str, t: &str| value_of_text(k, t);
        assert_eq!(v("vm.cpus", "4").unwrap(), Json::from(4));
        assert_eq!(v("ceiling.deny_private", "true").unwrap(), Json::Bool(true));
        assert_eq!(v("vm.memory", "8G").unwrap(), Json::from("8G"));
        assert_eq!(
            v("ceiling.deny_domains", "[\"a\", 'b']").unwrap(),
            serde_json::json!(["a", "b"])
        );
        let e = v(
            "projects.p.trusted.add",
            "[\"a\", { host = \"db\", range = \"10.0.0.0/8\" }]",
        )
        .unwrap();
        assert_eq!(e[1]["range"], "10.0.0.0/8");
        for (k, t) in [
            ("vm.cpus", "0"),
            ("vm.cpus", "four"),
            ("vm.memory", "lots"),
            ("ceiling.deny_private", "yes"),
            ("ceiling.deny_domains", "a"),
            ("ceiling.deny_domains", "[1]"),
            ("ceiling.deny_domains", "[]\nproxy.url = \"x\""),
            ("proxy.user", ""),
            ("proxy.user", "a\nb"),
        ] {
            assert!(v(k, t).is_err(), "{k} {t:?}");
        }
    }

    #[test]
    fn a_document_names_its_keys_by_line() {
        let mut m = BTreeMap::new();
        m.insert(
            "ceiling.deny_domains".to_owned(),
            serde_json::json!(["a\"b"]),
        );
        m.insert(
            "forges.\"ghes.example\".scopes".to_owned(),
            serde_json::json!(["repo"]),
        );
        m.insert(
            "projects.p.trusted.add".to_owned(),
            serde_json::json!([{ "host": "db", "range": "10.0.0.0/8", "ports": [22] }]),
        );
        let (text, keys) = render(&m);
        let back = keys_of_file(&text).unwrap();
        assert_eq!(back, m);
        assert_eq!(
            of_key("line 2: wrong", &keys),
            "forges.\"ghes.example\".scopes: wrong"
        );
        assert_eq!(of_key("other", &keys), "other");
    }

    /// The gateway gets the same document from the keys as it got from the file: the first `up`
    /// after the move shows no change of the rules.
    #[test]
    fn the_gateway_gets_what_the_file_gave() {
        let file = "# mine\n[ceiling]\ndeny_private = true\ndeny_domains = [\"gist.example\"]\n\n[projects.shop]\ntrusted.add = [\"a.example\", { range = \"10.0.0.0/8\", host = \"db.example\", ports = [22] }]\ntrusted.remove = [\"pypi.org\"]\n[projects.shop.folders.work]\nhost = \"~/shop\"\n\n[git_signing]\nkey = \"SHA256:eomEJOdcUphRs8qyRec1VM8LWI4HNJSgtt4BzZOoi1k\"\n[vm]\nmemory = \"8G\"\n";
        let (text, _) = render(&keys_of_file(file).unwrap());
        let of = |t: &str| sekimore_vm_approve::settings::from_text(Some(t)).unwrap();
        let (a, b) = (of(file), of(&text));
        assert_eq!(a.document, b.document);
        assert_eq!(a, b);
    }

    /// A row changed by hand past the checks: no reader takes any of it, and the change that sets
    /// or unsets that key, or an import, puts it right.
    #[test]
    fn a_row_changed_by_hand_is_refused_until_it_is_put_right() {
        let d = sekimore_vm_sync::testdir::TestDir::new();
        let p = test_home(&d.join("h"), "[vm]\ncpus = 2\nmemory = \"4G\"\n");
        let by_hand = |sql: &str| {
            Connection::open(vms::file(&p))
                .unwrap()
                .execute_batch(sql)
                .unwrap();
        };
        by_hand("UPDATE config SET value = '0' WHERE key = 'vm.cpus'");
        for e in [text(&p).unwrap_err(), list(&p).unwrap_err().to_string()] {
            assert!(
                e.contains("vm.cpus: a whole number") && e.contains("config vm.cpus --unset"),
                "{e}"
            );
        }
        let e = set(&p, "vm.memory", "6G".into()).unwrap_err();
        assert!(e.message().contains("vm.cpus"), "{e}");
        set(&p, "vm.cpus", 3.into()).unwrap();
        assert!(text(&p).unwrap().unwrap().contains("vm.cpus = 3\n"));

        by_hand("INSERT INTO config (key, value, changed) VALUES ('vm.memry', '\"1G\"', 0)");
        let e = text(&p).unwrap_err();
        assert!(
            e.contains("vm.memry: no such key") && !e.contains("--unset"),
            "{e}"
        );
        assert!(unset(&p, "vm.memry").is_err());
        import_text(&p, "[vm]\ncpus = 1\n").unwrap();
        assert_eq!(text(&p).unwrap().unwrap(), "vm.cpus = 1\n");
    }

    #[test]
    fn a_file_with_a_wrong_line_is_named_by_it() {
        let e = keys_of_file("[vm]\nmemory = \"8G\"\n\n[ceiling]\ndeny = []\n").unwrap_err();
        assert!(e.starts_with("line 5: ceiling.deny: no such key"), "{e}");
        let e = keys_of_file("[vm]\ncpus = \"4\"\n").unwrap_err();
        assert!(e.starts_with("line 2: vm.cpus: a whole number"), "{e}");
        let e = keys_of_file("[vm\n").unwrap_err();
        assert!(e.starts_with("line 1:"), "{e}");
        let e = keys_of_file("[proxy]\nurl = \"http://p.example:8080\"\nca = \"/ca.pem\"\n")
            .unwrap_err();
        assert!(e.contains("only for a proxy at https://"), "{e}");
    }
}
