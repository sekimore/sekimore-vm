//! A person's approval of a project's rules.
//!
//! The project's `.sekimore/config.yml` is a request: what runs in the sandbox can write it. The
//! gateway says what it would change, a person looks at that on the host and says yes, and only
//! the bytes that were shown are kept ([`store`]), signed ([`key`]) and put in force.
//!
//! This is the orchestrator's part, not the VM runtime's: the daemon does not link this crate and
//! has no key. It needs from the runtime only [`Gateway`], the way to sekimore-gw's API. An
//! orchestrator takes over the crate, or the folder it keeps and the key in it.

pub mod dockerfile;
pub mod groups;
pub mod key;
pub mod review;
pub mod settings;
pub mod store;
pub mod versions;

use base64::prelude::{Engine, BASE64_STANDARD};
use serde::Deserialize;
use serde_json::{json, Value};

use key::Key;
use store::{Approval, Request};

/// The way to sekimore-gw in the gw VM.
pub trait Gateway {
    /// One request to its API: the status code and the answer.
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value), String>;
    /// Makes it take its rules over the API, signed by one of `keys`, and nothing else.
    fn manage(&self, keys: &[String]) -> Result<(), String>;
    /// Tells it which upstream proxy the person's settings have, or that there is none. `false`:
    /// its own file does not leave that to the host; [`Gateway::manage`] writes one that does.
    fn way_out(&self) -> Result<bool, String>;
}

/// A zone as the gateway has to have it: from the host's own definition, never from the gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    pub name: String,
    /// Gets the project's `trusted` difference.
    pub trusted: bool,
    pub mac: String,
    /// With the prefix length.
    pub address: String,
    pub peer_mac: String,
    pub peer_address: String,
}

/// A secret of a project's rules, for one zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Secret {
    pub trusted: bool,
    pub name: String,
    /// The one forge it is for, if it is for one.
    pub forge: Option<String>,
}

/// The secrets of an approved copy, read by the gateway's own reader, but here: the gw VM does not
/// say which names it may ask for.
pub fn secrets(config: &[u8], caller_keys: &[String]) -> Result<Vec<Secret>, String> {
    use sekimore_gw_config::rules::Project;
    use sekimore_gw_config::secrets::As;
    let p = Project::read(config, caller_keys).map_err(|e| review::safe(&e.to_string()))?;
    let mut out: Vec<Secret> = Vec::new();
    for trusted in [false, true] {
        let all = p
            .secrets(trusted)
            .map_err(|e| review::safe(&e.to_string()))?;
        let mut names: Vec<&str> = all.iter().map(|b| b.name.as_str()).collect();
        names.dedup();
        for name in names {
            if out.iter().any(|s| s.trusted == trusted && s.name == name) {
                continue;
            }
            let of = |host: &str| {
                all.iter()
                    .any(|b| b.name == name && b.host == host && b.r#as == As::Forge)
            };
            let mut forges = p
                .forges
                .iter()
                // only github.com may leave its API out
                .filter(|f| of(&f.host) || of(f.api.as_deref().unwrap_or("api.github.com")))
                .map(|f| &f.host);
            let forge = forges.next().filter(|_| forges.next().is_none());
            out.push(Secret {
                trusted,
                name: name.into(),
                forge: forge.cloned(),
            });
        }
    }
    Ok(out)
}

/// A credential for a model provider of a project's rules, for one zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub trusted: bool,
    pub name: String,
    /// `aws-sigv4`, `bearer` or `header`, as the gateway's API names them
    pub kind: String,
    pub region: Option<String>,
    pub header: Option<String>,
    /// Where the rules send it, sorted
    pub hosts: Vec<String>,
}

/// The credentials for model providers of an approved copy, read by the gateway's own reader, but
/// here: the hosts a value is given for come from the host, never from the gateway's answer.
pub fn models(config: &[u8], caller_keys: &[String]) -> Result<Vec<Model>, String> {
    use sekimore_gw_config::models::Kind;
    use sekimore_gw_config::rules::Project;
    let p = Project::read(config, caller_keys).map_err(|e| review::safe(&e.to_string()))?;
    let mut out: Vec<Model> = Vec::new();
    for trusted in [false, true] {
        let all = p
            .models(trusted)
            .map_err(|e| review::safe(&e.to_string()))?;
        for b in &all {
            if out.iter().any(|m| m.trusted == trusted && m.name == b.name) {
                continue;
            }
            let (region, header) = match &b.kind {
                Kind::AwsSigV4 { region } => (Some(region.clone()), None),
                Kind::Header(h) => (None, Some(h.clone())),
                Kind::Bearer => (None, None),
            };
            out.push(Model {
                trusted,
                name: b.name.clone(),
                kind: b.kind.name().into(),
                region,
                header,
                hosts: b.to.clone(),
            });
        }
    }
    Ok(out)
}

/// The keys of today's `config.yml` that sekimore-gw does not have (yet), and what that means.
/// Any other key it does not know makes it refuse the file.
pub const NOT_YET: [(&str, &str); 16] = [
    ("allow_ips", "these addresses stay closed"),
    (
        "block_domains",
        "NOT enforced: put them in the host config: sekimore-vm config ceiling.deny_domains",
    ),
    ("block_ips", "NOT enforced"),
    ("database_path", ""),
    ("description", ""),
    (
        "domain_handlers",
        "NOT enforced: no upload limits, no filters by method or path",
    ),
    ("ignore_domains", ""),
    ("name", ""),
    ("network", ""),
    ("ports", ""),
    ("proxy", "NOT enforced"),
    (
        "relay",
        "no git push, pull requests or issues through the gateway",
    ),
    (
        "relays",
        "no git push, pull requests or issues through the gateway",
    ),
    ("reload", ""),
    ("ui", ""),
    ("upstream_proxy", "not used"),
];

/// The gateway's answer to a check.
#[derive(Debug, Clone, Deserialize)]
pub struct Checked {
    pub ok: bool,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub others_keys: Option<Vec<OtherKey>>,
    #[serde(default)]
    pub changes: Option<Changes>,
    #[serde(default)]
    pub over_ceiling: Option<Vec<Cut>>,
    #[serde(default)]
    pub held_back: Option<Vec<Cut>>,
    #[serde(default)]
    pub approved_error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OtherKey {
    pub key: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Changes {
    pub opens: bool,
    pub added: Vec<Change>,
    pub removed: Vec<Change>,
    /// What changes on forges; asked for in this form, so an answer without it is not whole.
    pub forges: Option<groups::Forges>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Change {
    pub key: String,
    pub entry: String,
    /// `opens`, `closes` or `none`
    #[serde(deserialize_with = "effect")]
    pub effect: String,
    /// `harm` with a line that opens a host at a private address, nothing with the others
    #[serde(default)]
    pub weight: Option<String>,
}

impl Change {
    /// Opens a host in the person's own network. A weight this program does not know is one to
    /// look at, and an entry with a range (`host in range`) is one without a weight too.
    pub(crate) fn harm(&self) -> bool {
        let weight = self.weight.as_ref().is_some_and(|w| w != "ordinary");
        self.effect == "opens" && (weight || self.entry.contains(" in "))
    }
}

/// One that this program does not know counts as opening.
pub(crate) fn effect<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let e = String::deserialize(d)?;
    Ok(match e.as_str() {
        "closes" | "none" => e,
        _ => "opens".into(),
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct Cut {
    pub key: String,
    pub entry: String,
    pub whole: bool,
    pub by: Vec<String>,
    pub by_count: usize,
}

fn b64(b: &[u8]) -> String {
    BASE64_STANDARD.encode(b)
}

/// The gateway's refusal in its own words, made safe to show.
fn refused(what: &str, code: u16, v: &Value) -> String {
    match v["error"].as_str() {
        Some(e) => format!("{what}: {}", review::safe(e)),
        None => format!("{what}: the gateway answered {code}"),
    }
}

fn answer<T: serde::de::DeserializeOwned>(what: &str, v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("{what}: not an answer this program knows: {e}"))
}

/// Has sekimore-gw read the request and say what it would change against `approved`: the approved
/// copy with the keys that were named for it, or that copy would not read any more. The second
/// value is the keys of the request that are named as not the gateway's.
pub fn check(
    gw: &dyn Gateway,
    req: &Request,
    project: &str,
    approved: Option<(&[u8], &[String])>,
    settings: &[u8],
) -> Result<(Checked, Vec<String>), String> {
    let ask = |keys: &[String]| -> Result<Checked, String> {
        let mut body = json!({
            "config_base64": b64(&req.bytes),
            "settings_base64": b64(settings),
            "project": project,
            "caller_keys": keys,
            "forges_together": true,
        });
        if let Some((a, _)) = approved {
            body["approved_base64"] = b64(a).into();
        }
        let said = gw.call("POST", "/v1/requests:check", Some(&body));
        // the control channel's limit and the daemon's
        let said = said.map_err(|e| match e.contains("output over") || e.contains("too large") {
            true => format!("the rules are too many to be shown at once, ask for fewer repositories or permissions: {e}"),
            false => e,
        });
        match said? {
            (200, v) => answer("check", v),
            (404, _) => Err(OLD_GATEWAY.into()),
            // one that does not know the form asked for
            (400, v)
                if v["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("forges_together")) =>
            {
                Err(OLD_GATEWAY.into())
            }
            (code, v) => Err(refused("check", code, &v)),
        }
    };
    let mut named = approved.map_or(Vec::new(), |(_, k)| k.to_vec());
    let first = ask(&named)?;
    let keys: Vec<String> = first
        .others_keys
        .iter()
        .flatten()
        .filter(|k| NOT_YET.iter().any(|(n, _)| *n == k.key))
        .map(|k| k.key.clone())
        .collect();
    let more: Vec<String> = keys
        .iter()
        .filter(|k| !named.contains(k))
        .cloned()
        .collect();
    if more.is_empty() {
        return Ok((first, keys));
    }
    named.extend(more);
    Ok((ask(&named)?, keys))
}

const OLD_GATEWAY: &str =
    "the gw VM's sekimore-gw is too old for this sekimore-vm: build the gw image again";

/// Whether the gateway takes its rules over the API and by `key` alone.
fn is_managed(gw: &dyn Gateway, key: &str) -> Result<bool, String> {
    let (code, v) = gw.call("GET", "/v1/status", None)?;
    if code != 200 {
        return Err(refused("the gateway's status", code, &v));
    }
    Ok(v["mode"] == "managed" && v["approval_keys"] == json!([key]))
}

fn managed(gw: &dyn Gateway, key: &String) -> Result<(), String> {
    if !is_managed(gw, key)? {
        gw.manage(std::slice::from_ref(key))?;
        if !is_managed(gw, key)? {
            return Err("the gateway did not take the approval key".into());
        }
    }
    Ok(())
}

/// Has the gateway go out as the settings say, before any rules. `proxy`: through one. If that does
/// not work, both zones are closed: nothing may go around it.
pub fn way_out(gw: &dyn Gateway, zones: &[Zone], key: &Key, proxy: bool) -> Result<(), String> {
    let key = key.public();
    let told = || {
        // the image's own rules know no proxy, so they go also when nothing is approved
        managed(gw, &key)?;
        if gw.way_out()? {
            return Ok(());
        }
        gw.manage(std::slice::from_ref(&key))?;
        match gw.way_out()? {
            true => Ok(()),
            false => Err("the gateway does not take the upstream proxy from here".to_string()),
        }
    };
    told().map_err(|e| match proxy.then(|| close(gw, zones)) {
        None => e,
        Some(Ok(())) => format!("{e} (both zones are closed)"),
        Some(Err(c)) => format!("{e} (and the zones may be open: {c})"),
    })
}

/// Puts the approved copy in force in every zone, each with a new signature: the gateway keeps
/// nothing over a restart, and a signature is good once.
pub fn apply(
    gw: &dyn Gateway,
    zones: &[Zone],
    key: &Key,
    a: &Approval,
    config: &[u8],
    settings: &[u8],
) -> Result<(), String> {
    let (code, v) = gw.call("GET", "/v1/version", None)?;
    if code != 200 || v["approval_schema"]["min"] != 1 {
        return Err(OLD_GATEWAY.into());
    }
    let public = key.public();
    managed(gw, &public)?;
    for z in zones {
        apply_one(gw, z, key, a, config, settings)?;
    }
    Ok(())
}

/// Another apply, or a stop, between the reading of the token and ours: read it again.
const TRIES: usize = 3;

fn apply_one(
    gw: &dyn Gateway,
    z: &Zone,
    key: &Key,
    a: &Approval,
    config: &[u8],
    settings: &[u8],
) -> Result<(), String> {
    let path = format!("/v1/tenants/{}", z.name);
    let tenant = json!({
        "mac": z.mac,
        "address": z.address,
        "peer": {"mac": z.peer_mac, "address": z.peer_address},
    });
    let mut last = String::new();
    for _ in 0..TRIES {
        let row = match gw.call("PUT", &path, Some(&tenant))? {
            (200 | 201, v) => v,
            (code, v) => return Err(refused(&z.name, code, &v)),
        };
        let (Some(instance), Some(token)) = (row["instance"].as_str(), row["token"].as_str())
        else {
            return Err(format!("{}: the gateway gave no token", z.name));
        };
        let s = key::Statement {
            zone: z,
            instance,
            token,
            approval_id: &a.sha256,
            project: &a.project,
            caller_keys: &a.caller_keys,
            config,
            settings,
        };
        let body = json!({
            "instance": instance,
            "token": token,
            "config_base64": b64(config),
            "settings_base64": b64(settings),
            "project": a.project,
            "trusted": z.trusted,
            "caller_keys": a.caller_keys,
            "approval_id": a.sha256,
            "signature_base64": b64(&key.sign(&s.message())),
        });
        match gw.call("PUT", &format!("{path}/rules"), Some(&body))? {
            (200, _) => return Ok(()),
            (409, v) => last = refused(&z.name, 409, &v),
            (code, v) => return Err(refused(&z.name, code, &v)),
        }
    }
    Err(last)
}

/// Closes every zone: drops its rules and its connections. `Ok` only when the gateway says
/// afterwards that nothing passes in any of them.
pub fn close(gw: &dyn Gateway, zones: &[Zone]) -> Result<(), String> {
    let (code, v) = gw.call("GET", "/v1/status", None)?;
    if code != 200 {
        return Err(refused("the gateway's status", code, &v));
    }
    match v["mode"].as_str() {
        Some("managed") => {
            for z in zones {
                stop(gw, z)?;
            }
        }
        // its rules are its file's, and not from here
        Some("standalone") => {}
        _ => return Err("the gateway's status: no mode this program knows".into()),
    }
    let open: Vec<String> = in_force(gw, zones, "")?
        .iter()
        .zip(zones)
        .filter_map(|(f, z)| match f {
            InForce::Closed => None,
            InForce::OwnFile { entries } => Some(format!(
                "{} by {entries} entries of the image's own rules, which stay until something is approved",
                z.name
            )),
            InForce::Approved { version, .. } => {
                Some(format!("{} by version {}", z.name, store::short(version)))
            }
        })
        .collect();
    if open.is_empty() {
        Ok(())
    } else {
        Err(format!("still open: {}", open.join(", ")))
    }
}

/// Whether the gateway has every zone closed because nobody opened it. More than [`InForce::Closed`],
/// which a zone also is that failed; and one that has its rules from its own file lists no zone
/// while it starts.
pub fn closed_by_choice(gw: &dyn Gateway, zones: &[Zone]) -> Result<bool, String> {
    let (code, v) = gw.call("GET", "/v1/status", None)?;
    if code != 200 || v["mode"] != "managed" {
        return Ok(false);
    }
    let rows = tenants(gw)?;
    Ok(zones.iter().all(|z| {
        let mut its = rows.iter().filter(|r| r["name"] == z.name.as_str());
        its.all(|r| r["state"] == "stopped")
    }))
}

fn stop(gw: &dyn Gateway, z: &Zone) -> Result<(), String> {
    let rows = tenants(gw)?;
    let Some(row) = rows.iter().find(|r| r["name"] == z.name.as_str()) else {
        return Ok(());
    };
    if row["state"] == "stopped" {
        return Ok(());
    }
    let body = json!({"instance": row["instance"]});
    match gw.call("POST", &format!("/v1/tenants/{}/stop", z.name), Some(&body))? {
        (200, _) => Ok(()),
        (code, v) => Err(refused(&z.name, code, &v)),
    }
}

fn tenants(gw: &dyn Gateway) -> Result<Vec<Value>, String> {
    let (code, v) = gw.call("GET", "/v1/tenants", None)?;
    match v["tenants"].as_array() {
        Some(t) if code == 200 => Ok(t.clone()),
        _ => Err(refused("the gateway's tenants", code, &v)),
    }
}

/// What the gateway says is in force in one zone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InForce {
    /// Nothing passes.
    Closed,
    /// Rules nobody approved here: the gateway's own file, which the image has.
    OwnFile { entries: u64 },
    Approved {
        project: String,
        /// The whole hash, as the approval has it.
        version: String,
        /// Signed by the key given.
        ours: bool,
        entries: u64,
        /// The fingerprint of the key that git there can sign with.
        signing: Option<String>,
        /// The hosts at private addresses that the zone reaches.
        private: Vec<String>,
        /// Those of them that open nothing: the gateway or a zone is in all of the range itself.
        private_closed: Vec<String>,
    },
}

impl InForce {
    pub fn signing(&self) -> Option<&str> {
        match self {
            InForce::Approved { signing, .. } => signing.as_deref(),
            _ => None,
        }
    }

    /// The hosts at private addresses, and those of them that open nothing.
    pub fn private(&self) -> (&[String], &[String]) {
        match self {
            InForce::Approved {
                private,
                private_closed,
                ..
            } => (private, private_closed),
            _ => (&[], &[]),
        }
    }
}

/// What is in force, zone by zone, in the order of `zones`.
pub fn in_force(gw: &dyn Gateway, zones: &[Zone], key: &str) -> Result<Vec<InForce>, String> {
    let rows = tenants(gw)?;
    Ok(zones
        .iter()
        .map(|z| {
            let Some(r) = rows.iter().find(|r| r["name"] == z.name.as_str()) else {
                return InForce::Closed;
            };
            let entries = ["allow_domains", "allow_tcp"]
                .iter()
                .filter_map(|k| r[*k].as_u64())
                .sum::<u64>();
            // a gateway from before them has none
            let list = |k: &str| -> Vec<String> {
                let l = r[k].as_array().into_iter().flatten();
                l.filter_map(|e| e.as_str().map(review::safe)).collect()
            };
            let private = list("allow_private");
            let entries = entries + private.len() as u64;
            let a = &r["applied"];
            if let (Some(p), Some(id)) = (a["project"].as_str(), a["approval_id"].as_str()) {
                InForce::Approved {
                    project: review::safe(p),
                    version: review::safe(id),
                    ours: a["key"] == key && a["trusted"] == z.trusted,
                    entries,
                    signing: r["git_signing"].as_str().map(review::safe),
                    private,
                    private_closed: list("allow_private_closed"),
                }
            } else if r["state"] != "stopped" && r["state"] != "failed" && entries > 0 {
                InForce::OwnFile { entries }
            } else {
                InForce::Closed
            }
        })
        .collect())
}

#[cfg(test)]
mod tests;
