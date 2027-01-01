//! When each kept version of a project's rules was approved, and what it changes in a zone against
//! the version before it. The change is the one `approve` shows: sekimore-gw's own
//! `request::changes`, run here on the approved copies and the project's file with the person's
//! settings. The gateway is not asked: what it says is not what the person approved.
//!
//! A changed line that opens or closes hosts becomes items of host and port, in the zones where it
//! does so: a domain at 80 and 443, `host:port`, a host at a private address at its ports with its
//! range, a forge's `log_hosts` at 443, a forge's host that its ceiling no longer closes at 80 and
//! 443. Secrets, a forge's repositories and permissions, and `git_signing` are only marked as
//! changed: what they hold is not shown.

use std::collections::{BTreeMap, BTreeSet};

use sekimore_gw_config::request::{changes, held_back, over_ceiling, Change, Effect, Request};
/// The person's settings as sekimore-gw reads them.
pub use sekimore_gw_config::rules::Settings;
use sekimore_gw_config::rules::{effective, forges_of, Added, Project};
use sekimore_gw_core::{parse_cidr, Pattern, RuleSet};
use serde::Serialize;

use crate::review::{self, review, TrustedImage, Warning};
use crate::store::{sha256_hex, Approval, Approved, Store};
use crate::Checked;

/// Earlier versions shown, newest first.
pub const EARLIER_MAX: usize = 10;

/// Items of `changes` given for one version in one zone; the rest are counted.
pub const CHANGES_MAX: usize = 100;

/// Entries of `rules` given for the approved version in one zone; the rest are counted.
pub const RULES_MAX: usize = 200;

/// One host at one port that a version opens (`+`) or closes (`-`) in a zone.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Item {
    pub zone: String,
    pub host: String,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
    pub op: &'static str,
}

/// What a version allows in a zone: a domain entry (at 80 and 443, no port given; a forge's
/// `log_hosts` at 443), a `host:port`, or a host at a private address at one of its ports.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Rule {
    pub kind: &'static str,
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
    /// Of a domain entry, the entries of `trusted.remove` and of the ceiling that take names out
    /// of it here, and a forge's host closed with its forge.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub except: Vec<String>,
}

/// Why what a version changes is not known.
pub mod unknown {
    /// The copy approved before it is gone.
    pub const PREVIOUS_MISSING: &str = "previous_missing";
    /// It is there, and is not what was approved.
    pub const PREVIOUS_ALTERED: &str = "previous_altered";
    /// It is what was approved, and does not read as a project's file (any more).
    pub const PREVIOUS_UNREADABLE: &str = "previous_unreadable";
    /// A line of the history before it does not read: which version came before it is not known.
    pub const PREVIOUS_NOT_IN_HISTORY: &str = "previous_not_in_history";
    pub const MISSING: &str = "missing";
    pub const ALTERED: &str = "altered";
    pub const UNREADABLE: &str = "unreadable";
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Version {
    pub version: String,
    /// UTC, RFC 3339.
    pub approved_at: String,
    /// Hosts it opens and closes against the version before it; the first one opens all of its
    /// own. None: one of the two copies does not read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closes: Option<usize>,
    /// What it opens and closes, as `Waiting::changes`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<Item>>,
    /// Items not in `changes` for the cap.
    #[serde(skip_serializing_if = "is_zero")]
    pub changes_left_out: usize,
    /// Changed lines that open or close something here whose hosts are not known: they are in
    /// neither `changes` nor the counts.
    #[serde(skip_serializing_if = "is_zero")]
    pub changes_unlisted: usize,
    /// Of `secrets`, `repos` and `git_signing`, those that differ.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<&'static str>,
    /// Why the counts and `changes` are not there: one of [`unknown`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown: Option<&'static str>,
    /// Only for the approved version: what it allows in the zone, worked out here with the
    /// person's settings of now. A gateway that still has the settings of before (until the next
    /// `up`) may allow otherwise. Hosts at private addresses first, then `host:port`, then
    /// domains; each by host, port and range. None: its copy does not read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<Rule>>,
    #[serde(skip_serializing_if = "is_zero")]
    pub rules_left_out: usize,
    /// Only for the approved version, in the trusted zone: the sha256 of the trusted Dockerfile
    /// approved with it, which `build trusted` builds from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trusted_dockerfile: Option<String>,
}

/// The project's trusted Dockerfile, when it is not the one approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrustedDockerfile {
    /// Of the file now; none when it is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Always: it differs from the approved one.
    pub changed: bool,
    /// There is none now, and one was approved.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

impl TrustedDockerfile {
    /// The file now (its hash, None: no file) against the one approved; None when they are the same.
    pub fn of(approved: Option<&str>, now: Option<&str>) -> Option<TrustedDockerfile> {
        TrustedImage::of(approved, now).map(|t| TrustedDockerfile {
            sha256: now.map(String::from),
            changed: true,
            removed: t == TrustedImage::Removed,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waiting {
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closes: Option<usize>,
    /// Each once: hosts at private addresses first, then what opens, then what closes, each by
    /// host, port and range; at most [`CHANGES_MAX`]. None: the file or the approved copy does not read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<Item>>,
    #[serde(skip_serializing_if = "is_zero")]
    pub changes_left_out: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub changes_unlisted: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unknown: Option<&'static str>,
    /// What `approve` says of this version directly before its question, in its order, for both
    /// zones (the same in each), from the same code and against what it reviews the file against
    /// ([`Context::in_force`]): empty when there is nothing to say. None when the file does not
    /// read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<Warning>>,
    /// Only in the trusted zone: the project's trusted Dockerfile differs from the approved one.
    /// The version of the rules may then be the approved one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trusted_dockerfile: Option<TrustedDockerfile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ZoneVersions {
    pub zone: String,
    /// The version that is to be in force.
    pub approved: Version,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<Version>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
    /// Lines of the history that were passed over: an approval may be among them.
    #[serde(skip_serializing_if = "is_zero")]
    pub history_unreadable: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// What `of_zones` needs besides the store: as `approve` has it.
pub struct Context<'a> {
    pub settings: &'a Settings,
    /// (name, trusted), in their order.
    pub zones: &'a [(String, bool)],
    /// The key for git's signatures that the settings name.
    pub signing_key: Option<&'a str>,
    /// The settings have an upstream proxy.
    pub proxy: bool,
    /// What the settings kept closed at the approval and do not any more, made safe.
    pub limits_gone: &'a [String],
    /// The approved version is in force in every zone: the waiting one's warnings are against
    /// it then, and against nothing otherwise, as `approve` reviews it ([`review::against`]).
    pub in_force: bool,
    /// The project's trusted Dockerfile, when it differs from the approved one: something waits
    /// then also when the rules are the approved ones.
    pub trusted_dockerfile: Option<&'a TrustedDockerfile>,
}

/// A copy read as `approve` reads it: with the keys named at the approval, and those of the file
/// that sekimore-gw does not have yet (`crate::NOT_YET`).
fn read(bytes: &[u8], caller_keys: &[String]) -> Option<Project> {
    read_with_keys(bytes, caller_keys).map(|(p, _)| p)
}

/// The same, and the keys of `crate::NOT_YET` in the file, as `crate::check` gives them.
fn read_with_keys(bytes: &[u8], caller_keys: &[String]) -> Option<(Project, Vec<String>)> {
    let first = Request::read(bytes, caller_keys);
    let keys: Vec<String> = first
        .others_keys
        .iter()
        .flatten()
        .filter(|k| crate::NOT_YET.iter().any(|(n, _)| *n == k.key))
        .map(|k| k.key.clone())
        .collect();
    let more: Vec<String> = keys
        .iter()
        .filter(|k| !caller_keys.contains(k))
        .cloned()
        .collect();
    if more.is_empty() {
        return Some((first.project.ok()?, keys));
    }
    let p = Project::read(bytes, &[caller_keys, &more].concat()).ok()?;
    Some((p, keys))
}

/// What the gateway's `requests:check` answers for `new` against `old`, worked out here with
/// sekimore-gw's own code as the gateway does it, with the forges put together.
fn check_value(
    old: Option<&Project>,
    new: &Project,
    s: &Settings,
    project: &str,
) -> Option<serde_json::Value> {
    let mut ch = changes(old, new, s, project).ok()?;
    ch.put_forges_together();
    Some(serde_json::json!({
        "ok": true,
        "errors": [],
        "changes": ch,
        "over_ceiling": over_ceiling(new, s).ok()?,
        "held_back": held_back(new, s, project).ok()?,
    }))
}

fn checked(old: Option<&Project>, new: &Project, s: &Settings, project: &str) -> Option<Checked> {
    serde_json::from_value(check_value(old, new, s, project)?).ok()
}

/// The same for a file, the approved copy and the person's settings document, as the gateway
/// answers a check: what a stand-in for it answers in a test. An approved copy that does not read
/// is left out (the gateway says why; this does not).
#[cfg(any(test, feature = "test-support"))]
pub fn check_here(
    config: &[u8],
    approved: Option<&[u8]>,
    settings: &[u8],
    project: &str,
    caller_keys: &[String],
) -> Option<serde_json::Value> {
    let s = Settings::read(settings).ok()?;
    let r = Request::read(config, caller_keys);
    let mut v = match &r.project {
        Ok(new) => {
            let old = approved.map(|a| Project::read(a, caller_keys));
            let old = old.as_ref().and_then(|o| o.as_ref().ok());
            check_value(old, new, &s, project)?
        }
        Err(e) => serde_json::json!({"ok": false, "errors": [format!("config: {e}")]}),
    };
    v["others_keys"] = serde_json::to_value(r.others_keys).ok()?;
    Some(v)
}

/// What `approve` says of `bytes` before its question, against the approved `old`, as it shows
/// it without `--all`.
fn warnings(
    bytes: &[u8],
    approved: Option<&Project>,
    approved_dockerfile: Option<&str>,
    caller_keys: &[String],
    c: &Context,
    project: &str,
) -> Option<Vec<Warning>> {
    let (new, keys) = read_with_keys(bytes, caller_keys)?;
    let old = review::against(approved, c.in_force);
    let ch = checked(old, &new, c.settings, project)?;
    let r = review(bytes, &ch, &keys, c.signing_key, false).ok()?;
    let trusted = c
        .trusted_dockerfile
        .map(|t| match (t.removed, approved_dockerfile) {
            (true, _) => TrustedImage::Removed,
            (false, None) => TrustedImage::New,
            (false, Some(_)) => TrustedImage::Changed,
        });
    Some(r.warnings(c.limits_gone, c.proxy, trusted))
}

/// What `new` changes against `old`, in every zone.
#[derive(Debug, Default)]
struct Compared {
    items: BTreeSet<Item>,
    changed: BTreeSet<&'static str>,
    /// For each zone, the changed lines that work there whose hosts are not known.
    unlisted: BTreeMap<String, usize>,
}

impl Compared {
    /// Those of `zone`, the riskiest first so that a cap leaves them in: hosts at private
    /// addresses, then what opens, then what closes; each by host, port and range.
    fn of(&self, zone: &str) -> Vec<Item> {
        let mut v: Vec<Item> = self
            .items
            .iter()
            .filter(|i| i.zone == zone)
            .cloned()
            .collect();
        v.sort_by(|a, b| {
            let key = |i: &Item| (i.range.is_none(), i.op != "+");
            key(a).cmp(&key(b)).then_with(|| a.cmp(b))
        });
        v
    }

    /// Hosts opened and hosts closed in `zone`.
    fn count(&self, zone: &str) -> (usize, usize) {
        let hosts = |op| {
            let of = self.items.iter().filter(|i| i.zone == zone && i.op == op);
            of.map(|i| &i.host).collect::<BTreeSet<_>>().len()
        };
        (hosts("+"), hosts("-"))
    }

    fn changed(&self) -> Vec<&'static str> {
        self.changed.iter().copied().collect()
    }

    fn unlisted(&self, zone: &str) -> usize {
        self.unlisted.get(zone).copied().unwrap_or(0)
    }
}

/// The rules of one zone before and after.
struct Sides<'a> {
    zone: &'a str,
    trusted: bool,
    before: RuleSet,
    after: RuleSet,
}

/// A private range as it is written, and as a network.
type Range = (String, (std::net::Ipv4Addr, u8));

/// Where an entry of the hosts' lists points: (host, ports, range).
fn target(entry: &str) -> Option<(String, Vec<u16>, Option<Range>)> {
    if let Some((host, rest)) = entry.split_once(" in ") {
        let (range, ports) = rest.split_once(" on port").unwrap_or((rest, ""));
        let ports: Vec<u16> = ports
            .trim_start_matches('s')
            .split(',')
            .filter_map(|p| p.trim().parse().ok())
            .collect();
        let ports = if ports.is_empty() {
            vec![80, 443]
        } else {
            ports
        };
        let net = parse_cidr(range)?;
        return Some((host.into(), ports, Some((range.into(), net))));
    }
    match entry.rsplit_once(':') {
        Some((host, port)) => Some((host.into(), vec![port.parse().ok()?], None)),
        None => Some((entry.into(), vec![80, 443], None)),
    }
}

/// Whether the entry opens (`+`) or closes in this zone.
fn works(entry: &str, op: &str, z: &Sides) -> bool {
    let (with, without) = match op {
        "+" => (&z.after, &z.before),
        _ => (&z.before, &z.after),
    };
    let Some((host, ports, range)) = target(entry) else {
        return false;
    };
    if let Some((_, net)) = range {
        let open = |s: &RuleSet, p: &u16| s.opens_range(&host, *p, net);
        return ports.iter().any(|p| open(with, p) && !open(without, p));
    }
    if !entry.contains(':') {
        let Ok(p) = Pattern::parse(&host) else {
            return false;
        };
        // a name of the entry and one under it stand for all, as sekimore-gw judges it
        let names = [p.base().to_string(), format!("?.{}", p.base())];
        let mut names = names.iter().filter(|n| p.matches(n));
        return names.any(|n| with.allows_public_name(n) && !without.allows_public_name(n));
    }
    ports
        .iter()
        .any(|p| with.allows_public_tcp(&host, *p) && !without.allows_public_tcp(&host, *p))
}

fn compare(old: Option<&Project>, new: &Project, project: &str, c: &Context) -> Option<Compared> {
    let s = c.settings;
    let found = changes(old, new, s, project).ok()?;
    let mut sides = Vec::new();
    for (zone, trusted) in c.zones {
        sides.push(Sides {
            zone,
            trusted: *trusted,
            before: match old {
                Some(p) => effective(p, s, project, *trusted).ok()?,
                None => RuleSet::default(),
            },
            after: effective(new, s, project, *trusted).ok()?,
        });
    }
    let mut out = Compared::default();
    for ch in found.added.iter().chain(&found.removed) {
        one(ch, old, new, &sides, &mut out);
    }
    Some(out)
}

fn one(ch: &Change, old: Option<&Project>, new: &Project, sides: &[Sides], out: &mut Compared) {
    let mark = match ch.line.key {
        "secrets" => Some("secrets"),
        "git_signing" => Some("git_signing"),
        "forges" => Some("repos"),
        _ => None,
    };
    let op = match ch.effect {
        Effect::Opens => "+",
        Effect::Closes => "-",
        Effect::None => {
            out.changed.extend(mark);
            return;
        }
    };
    let entry = ch.line.entry.as_str();
    let mut put = |z: &Sides, host: &str, ports: &[u16], range: Option<String>| {
        for port in ports {
            out.items.insert(Item {
                zone: z.zone.into(),
                host: host.into(),
                port: *port,
                range: range.clone(),
                op,
            });
        }
    };
    match (ch.line.key, &ch.forge) {
        ("secrets" | "git_signing", _) => out.changed.extend(mark),
        ("forges", Some(a)) if a.what == "log_hosts" => {
            let Some((_, host)) = entry.split_once(" log_hosts ") else {
                unlisted(&mut out.unlisted, sides.iter());
                return;
            };
            let project = if op == "+" { Some(new) } else { old };
            for z in sides {
                let set = if op == "+" { &z.after } else { &z.before };
                let reached = project
                    .and_then(|p| forges_of(p, set).ok())
                    .is_some_and(|f| f.iter().any(|f| f.host == a.host));
                if reached {
                    put(z, host, &[443], None);
                }
            }
        }
        ("forges", Some(a)) if a.what == "closed_in" => {
            let of = |z: &&Sides| entry.contains(&format!(" in the {} zone", z.zone));
            let zones: Vec<&Sides> = sides.iter().filter(of).collect();
            if zones.is_empty() {
                unlisted(&mut out.unlisted, sides.iter());
            }
            for z in zones {
                put(z, &a.host, &[80, 443], None);
            }
        }
        ("forges", _) => out.changed.extend(mark),
        (key, _) => {
            let of_zone = |z: &&Sides| z.trusted || !key.starts_with("trusted.");
            let Some((host, ports, range)) = target(entry) else {
                // not left out silently: where it can work
                unlisted(&mut out.unlisted, sides.iter().filter(of_zone));
                return;
            };
            // as the rules list has it, whatever way it was written
            let range = range.map(|(_, (net, len))| format!("{net}/{len}"));
            let zones: Vec<&Sides> = sides.iter().filter(of_zone).collect();
            let working: Vec<&&Sides> = zones.iter().filter(|z| works(entry, op, z)).collect();
            // it works by a way not looked at here (a name removed also for TCP): where it can
            let zones: Vec<&Sides> = match working.is_empty() {
                true => zones,
                false => working.into_iter().copied().collect(),
            };
            for z in zones {
                put(z, &host, &ports, range.clone());
            }
        }
    }
}

/// A changed line that opens or closes in `zones`, whose hosts are not known here.
fn unlisted<'a>(out: &mut BTreeMap<String, usize>, zones: impl Iterator<Item = &'a Sides<'a>>) {
    for z in zones {
        *out.entry(z.zone.to_string()).or_default() += 1;
    }
}

/// Unix seconds as UTC in RFC 3339.
pub fn rfc3339(unix: u64) -> String {
    let (days, secs) = (unix / 86_400, unix % 86_400);
    // days to a civil date, after H. Hinnant's `civil_from_days`
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// A name of the pattern and one under it, which stand for all, as sekimore-gw judges it.
fn names_of(p: &Pattern) -> Vec<String> {
    let names = [p.base().to_string(), format!("?.{}", p.base())];
    names.into_iter().filter(|n| p.matches(n)).collect()
}

/// What `p` allows in a zone with the settings `s`: the entries of `allow_domains` and of the
/// `trusted` diffs that still open a name there after the removals and the ceiling, each with the
/// entries that take names out of it (also a forge's host that the ceiling closed with the forge);
/// the `log_hosts` of the forges it reaches, at 443; and the `host:port` pairs and hosts at
/// private addresses in effect.
fn rules_of(p: &Project, s: &Settings, project: &str, trusted: bool) -> Option<Vec<Rule>> {
    let set = effective(p, s, project, trusted).ok()?;
    let mut out = BTreeSet::new();
    let mut entries: Vec<&str> = p.allow_domains.iter().map(String::as_str).collect();
    let mut taken: Vec<&str> = s.ceiling.deny_domains.iter().map(String::as_str).collect();
    // a forge's hosts, which a ceiling that closes one of them closes together
    let forges = p.relays().ok()?;
    taken.extend(
        forges
            .iter()
            .flat_map(|f| [f.host.as_str(), f.api.as_str()]),
    );
    if trusted {
        let own = s.projects.get(project).map(|o| &o.trusted);
        for d in std::iter::once(&p.trusted).chain(own) {
            entries.extend(d.add.iter().filter_map(|a| match a {
                Added::Text(t) => Some(t.as_str()),
                Added::Private(_) => None,
            }));
            taken.extend(d.remove.iter().map(String::as_str));
        }
    }
    let domains = |v: Vec<&str>| -> Vec<Pattern> {
        let v = v.into_iter().filter(|e| !e.contains(':'));
        v.filter_map(|e| Pattern::parse(e).ok()).collect()
    };
    let taken = domains(taken);
    for pat in domains(entries) {
        if !names_of(&pat).iter().any(|n| set.allows_public_name(n)) {
            continue;
        }
        let mut except: Vec<String> = taken
            .iter()
            .filter(|t| {
                let names = names_of(t);
                names
                    .iter()
                    .any(|n| pat.matches(n) && !set.allows_public_name(n))
            })
            .map(ToString::to_string)
            .collect();
        except.sort();
        except.dedup();
        out.insert(Rule {
            kind: "domain",
            host: pat.to_string(),
            port: None,
            range: None,
            except,
        });
    }
    for f in forges_of(p, &set).ok()? {
        for pat in f.log_hosts.patterns() {
            out.insert(Rule {
                kind: "domain",
                host: pat.to_string(),
                port: Some(443),
                range: None,
                except: Vec::new(),
            });
        }
    }
    for (host, port) in set.tcp() {
        out.insert(Rule {
            kind: "tcp",
            host: host.clone(),
            port: Some(*port),
            range: None,
            except: Vec::new(),
        });
    }
    for e in set.private() {
        let (net, len) = e.range();
        for port in e.ports() {
            out.insert(Rule {
                kind: "private",
                host: e.host().into(),
                port: Some(*port),
                range: Some(format!("{net}/{len}")),
                except: Vec::new(),
            });
        }
    }
    let rank = |r: &Rule| match r.kind {
        "private" => 0,
        "tcp" => 1,
        _ => 2,
    };
    let mut out: Vec<Rule> = out.into_iter().collect();
    out.sort_by_key(rank);
    Some(out)
}

/// The first `max` of `all`, and how many are left out.
fn capped<T: Clone>(all: &[T], max: usize) -> (Vec<T>, usize) {
    let n = all.len().min(max);
    (all[..n].to_vec(), all.len() - n)
}

/// A kept copy, read as `approve` reads it, or which of [`unknown`] it is.
fn copy(store: &Store, sha: &str, caller_keys: &[String]) -> Result<Project, &'static str> {
    let b = store.copy_of(sha).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => unknown::MISSING,
        std::io::ErrorKind::InvalidData => unknown::ALTERED,
        _ => unknown::UNREADABLE,
    })?;
    read(&b, caller_keys).ok_or(unknown::UNREADABLE)
}

/// The same reason for the copy before.
fn previous(why: &'static str) -> &'static str {
    match why {
        unknown::MISSING => unknown::PREVIOUS_MISSING,
        unknown::ALTERED => unknown::PREVIOUS_ALTERED,
        _ => unknown::PREVIOUS_UNREADABLE,
    }
}

/// For each zone: the approved version `a`, the ones approved before it that the history names,
/// and `waiting`, the project's file when it is another version. Each gets what it changes
/// against the version approved before it, from the kept copies, or why that is not known; the
/// first version ever approved opens all it has. Reads only.
pub fn of_zones(
    store: &Store,
    a: &Approval,
    waiting: Option<&[u8]>,
    c: &Context,
) -> Vec<ZoneVersions> {
    let history = store.approvals(&a.project);
    let mut chain = history.approvals;
    match chain.last_mut() {
        // what current.json names is the last approval, whatever line after it does not read
        Some(last) if last.sha256 == a.sha256 => last.at_unix = a.at_unix,
        _ => chain.push(Approved {
            at_unix: a.at_unix,
            sha256: a.sha256.clone(),
            after_unreadable: history.unreadable_at_end,
        }),
    }
    // those shown, and the one before the oldest of them, which it is compared with
    let chain = chain.split_off(chain.len().saturating_sub(EARLIER_MAX + 2));
    let projects: BTreeMap<&str, Result<Project, &'static str>> = chain
        .iter()
        .map(|x| (x.sha256.as_str(), copy(store, &x.sha256, &a.caller_keys)))
        .collect();
    let of = |i: usize| &projects[chain[i].sha256.as_str()];
    // what each one changes against the one before it
    let compared: Vec<Result<Compared, &'static str>> = (0..chain.len())
        .map(|i| {
            let new = of(i).as_ref().map_err(|w| *w)?;
            // not the first approval for certain: a line before it may have been one
            if chain[i].after_unreadable {
                return Err(unknown::PREVIOUS_NOT_IN_HISTORY);
            }
            let old = match i.checked_sub(1).map(of) {
                Some(Err(w)) => return Err(previous(w)),
                Some(Ok(p)) => Some(p),
                None => None,
            };
            compare(old, new, &a.project, c).ok_or(unknown::UNREADABLE)
        })
        .collect();
    let last = chain.len() - 1;
    // only the Dockerfile differs: the rules wait as they are approved
    let same = match (waiting, c.trusted_dockerfile) {
        (None, Some(_)) => store.copy_of(&a.sha256).ok(),
        _ => None,
    };
    let waiting = waiting.or(same.as_deref());
    let waiting = waiting.map(|b| {
        let found = match (of(last), read(b, &a.caller_keys)) {
            (_, None) => Err(unknown::UNREADABLE),
            (Err(w), _) => Err(previous(w)),
            (Ok(old), Some(new)) => {
                compare(Some(old), &new, &a.project, c).ok_or(unknown::UNREADABLE)
            }
        };
        // a copy before it that does not read is nothing to compare with, as for `approve`
        let warned = warnings(
            b,
            of(last).as_ref().ok(),
            a.trusted_dockerfile.as_deref(),
            &a.caller_keys,
            c,
            &a.project,
        );
        (sha256_hex(b), found, warned)
    });
    let changes = |x: &Compared, zone: &str| {
        let (changes, left_out) = capped(&x.of(zone), CHANGES_MAX);
        let (opens, closes) = x.count(zone);
        (
            Some(opens),
            Some(closes),
            Some(changes),
            (left_out, x.unlisted(zone)),
            x.changed(),
        )
    };
    type Of = (
        Option<usize>,
        Option<usize>,
        Option<Vec<Item>>,
        (usize, usize),
        Vec<&'static str>,
    );
    let of_result =
        |x: &Result<Compared, &'static str>, zone: &str| -> (Of, Option<&'static str>) {
            match x {
                Ok(x) => (changes(x, zone), None),
                Err(w) => ((None, None, None, (0, 0), Vec::new()), Some(*w)),
            }
        };
    c.zones
        .iter()
        .map(|(zone, trusted)| {
            let version = |i: usize| {
                let (
                    (opens, closes, changes, (changes_left_out, changes_unlisted), changed),
                    unknown,
                ) = of_result(&compared[i], zone);
                Version {
                    version: chain[i].sha256.clone(),
                    approved_at: rfc3339(chain[i].at_unix),
                    opens,
                    closes,
                    changes,
                    changes_left_out,
                    changes_unlisted,
                    changed,
                    unknown,
                    rules: None,
                    rules_left_out: 0,
                    trusted_dockerfile: None,
                }
            };
            let mut approved = version(last);
            let rules = of(last)
                .as_ref()
                .ok()
                .and_then(|p| rules_of(p, c.settings, &a.project, *trusted));
            if let Some(r) = rules {
                let (r, left_out) = capped(&r, RULES_MAX);
                approved.rules = Some(r);
                approved.rules_left_out = left_out;
            }
            if *trusted {
                approved.trusted_dockerfile = a.trusted_dockerfile.clone();
            }
            ZoneVersions {
                zone: zone.clone(),
                approved,
                earlier: (0..last).rev().take(EARLIER_MAX).map(version).collect(),
                waiting: waiting.as_ref().map(|(sha, found, warned)| {
                    let (
                        (opens, closes, changes, (changes_left_out, changes_unlisted), changed),
                        unknown,
                    ) = of_result(found, zone);
                    Waiting {
                        version: sha.clone(),
                        opens,
                        closes,
                        changes,
                        changes_left_out,
                        changes_unlisted,
                        changed,
                        unknown,
                        warnings: warned.clone(),
                        trusted_dockerfile: c.trusted_dockerfile.filter(|_| *trusted).cloned(),
                    }
                }),
                history_unreadable: history.unreadable,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_utc_in_rfc_3339() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_798_761_599), "2026-12-31T23:59:59Z");
        assert_eq!(rfc3339(4_107_542_400), "2100-03-01T00:00:00Z");
    }

    const ZONES: [(&str, bool); 2] = [("sandbox", false), ("trusted", true)];

    fn compared(old: &str, new: &str, settings: &str) -> Compared {
        let s = match settings {
            "" => Settings::default(),
            t => Settings::read(t.as_bytes()).unwrap(),
        };
        let zones: Vec<(String, bool)> = ZONES.iter().map(|(z, t)| (z.to_string(), *t)).collect();
        let c = Context {
            settings: &s,
            zones: &zones,
            signing_key: None,
            proxy: false,
            limits_gone: &[],
            in_force: true,
            trusted_dockerfile: None,
        };
        let old = read(old.as_bytes(), &[]).unwrap();
        compare(Some(&old), &read(new.as_bytes(), &[]).unwrap(), "shop", &c).unwrap()
    }

    fn items(old: &str, new: &str, settings: &str, zone: &str) -> Vec<String> {
        compared(old, new, settings)
            .of(zone)
            .iter()
            .map(|i| match &i.range {
                Some(n) => format!("{} {} {} {n}", i.op, i.host, i.port),
                None => format!("{} {} {}", i.op, i.host, i.port),
            })
            .collect()
    }

    #[test]
    fn a_change_is_host_and_port_in_a_stable_order() {
        let old = "allow_domains: [pypi.org, .old.example]\nallow_tcp: [\"git.example:22\"]\n";
        let new = "allow_domains: [\"*.cloud.example\", pypi.org]\nallow_private:\n  - { host: db.example, range: 10.20.0.0/16, ports: [22] }\n";
        let want = [
            "+ db.example 22 10.20.0.0/16",
            "+ *.cloud.example 80",
            "+ *.cloud.example 443",
            "- .old.example 80",
            "- .old.example 443",
            "- git.example 22",
        ];
        assert_eq!(items(old, new, "", "sandbox"), want);
        assert_eq!(items(old, new, "", "trusted"), want);
        assert!(items(old, old, "", "sandbox").is_empty());
    }

    #[test]
    fn the_same_host_from_two_lines_is_one_item() {
        let old = "allow_domains: []\n";
        let new = "allow_domains: [pypi.org]\ntrusted:\n  add: [pypi.org]\n";
        assert_eq!(
            items(old, new, "", "trusted"),
            ["+ pypi.org 80", "+ pypi.org 443"]
        );
        // both lines open it there
        let (o, n) = (
            read(old.as_bytes(), &[]),
            read(new.as_bytes(), &[]).unwrap(),
        );
        let found = changes(o.as_ref(), &n, &Settings::default(), "shop").unwrap();
        let opening = found.added.iter().filter(|c| c.effect == Effect::Opens);
        assert_eq!(opening.count(), 2);
    }

    #[test]
    fn a_name_taken_out_of_a_wildcard_opens_when_it_goes_and_closes_when_it_comes() {
        let cut = "allow_domains: [.x.example]\ntrusted:\n  remove: [a.x.example]\n";
        let whole = "allow_domains: [.x.example]\n";
        assert_eq!(
            items(cut, whole, "", "trusted"),
            ["+ a.x.example 80", "+ a.x.example 443"]
        );
        assert_eq!(
            items(whole, cut, "", "trusted"),
            ["- a.x.example 80", "- a.x.example 443"]
        );
        assert!(items(cut, whole, "", "sandbox").is_empty());
    }

    #[test]
    fn log_hosts_of_a_forge_open() {
        let old = "allow_domains: [github.com, api.github.com]\nforges: [{host: github.com, repos: [{name: o/r}]}]\n";
        let new = "allow_domains: [github.com, api.github.com]\nforges: [{host: github.com, log_hosts: [.logs.example], repos: [{name: o/r}]}]\n";
        for zone in ["sandbox", "trusted"] {
            assert_eq!(items(old, new, "", zone), ["+ .logs.example 443"]);
        }
        assert!(compared(old, new, "").changed.is_empty());
    }

    #[test]
    fn a_forge_dropped_under_a_ceiling_opens_its_host() {
        let old = "allow_domains: [github.com, api.github.com]\nforges: [{host: github.com, repos: [{name: o/r}]}]\n";
        let new = "allow_domains: [github.com, api.github.com]\n";
        let ceiling = "ceiling: {deny_domains: [api.github.com]}\n";
        for zone in ["sandbox", "trusted"] {
            let got = items(old, new, ceiling, zone);
            assert_eq!(got, ["+ github.com 80", "+ github.com 443"], "{zone}");
            // without the ceiling the host was open before as well
            assert!(items(old, new, "", zone).is_empty(), "{zone}");
        }
    }

    #[test]
    fn secrets_repositories_and_signing_are_marked_not_shown() {
        let old = "allow_domains: [github.com, api.github.com]\nforges: [{host: github.com, repos: [{name: o/r}]}]\n";
        let new = "allow_domains: [github.com, api.github.com]\nforges: [{host: github.com, repos: [{name: o/r, mode: read-write}]}]\ngit_signing: true\n";
        let c = compared(old, new, "");
        assert_eq!(c.changed(), ["git_signing", "repos"]);
        assert!(c.items.is_empty());
    }

    #[test]
    fn a_change_whose_hosts_are_not_known_is_counted_where_it_can_work() {
        // no file makes sekimore-gw write such an entry today: made here
        let p = read(b"allow_domains: []\n", &[]).unwrap();
        let side = |zone, trusted| Sides {
            zone,
            trusted,
            before: RuleSet::default(),
            after: RuleSet::default(),
        };
        let sides = [side("sandbox", false), side("trusted", true)];
        let mut out = Compared::default();
        for (key, entry) in [
            ("allow_tcp", "git.example:ssh"),
            ("trusted.add", "db.example in 10.20.0.0/99"),
        ] {
            let ch = Change {
                line: sekimore_gw_config::request::Line {
                    key,
                    entry: entry.into(),
                },
                effect: Effect::Opens,
                weight: None,
                forge: None,
            };
            one(&ch, Some(&p), &p, &sides, &mut out);
        }
        assert!(out.items.is_empty());
        assert_eq!((out.unlisted("sandbox"), out.unlisted("trusted")), (1, 2));
        let v = serde_json::to_value(Waiting {
            version: "v".into(),
            opens: Some(0),
            closes: Some(0),
            changes: Some(vec![]),
            changes_left_out: 0,
            changes_unlisted: out.unlisted("trusted"),
            changed: vec![],
            unknown: None,
            warnings: Some(vec![]),
            trusted_dockerfile: None,
        })
        .unwrap();
        assert_eq!(v["changes_unlisted"], 2);
        assert_eq!(v["warnings"], serde_json::json!([]));
    }

    #[test]
    fn a_key_sekimore_gw_does_not_have_yet_is_read_past() {
        let p = read(b"name: shop\nallow_domains: [pypi.org]\n", &[]).unwrap();
        assert_eq!(p.allow_domains, ["pypi.org"]);
        assert!(read(b"unknown_key: 1\n", &[]).is_none());
    }

    #[test]
    fn a_copy_that_is_gone_leaves_its_counts_out_and_a_torn_line_is_passed_over() {
        let d = std::env::temp_dir().join(format!("sva-versions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let store = Store::new(d.clone());
        let req = |t: &str| crate::store::Request { bytes: t.into() };
        let path = std::path::Path::new("config.yml");
        let old = store
            .approve(
                "shop",
                path,
                &req("allow_domains: [a.example]\n"),
                None,
                vec![],
                vec![],
            )
            .unwrap();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(d.join("history.jsonl"))
            .unwrap();
        std::io::Write::write_all(&mut f, b"{\"at_unix\": 1, \"event\": \"appr\n\xff\xfe\n")
            .unwrap();
        let new = "allow_domains: [a.example, b.example]\n";
        let a = store
            .approve("shop", path, &req(new), None, vec![], vec![])
            .unwrap();
        let s = Settings::default();
        let zones = [("sandbox".to_string(), false)];
        let c = Context {
            settings: &s,
            zones: &zones,
            signing_key: None,
            proxy: false,
            limits_gone: &[],
            in_force: true,
            trusted_dockerfile: None,
        };
        let z = &of_zones(&store, &a, None, &c)[0];
        // the torn line may have been an approval between the two
        assert_eq!((z.approved.opens, z.approved.closes), (None, None));
        assert_eq!(z.approved.unknown, Some(unknown::PREVIOUS_NOT_IN_HISTORY));
        assert_eq!(z.history_unreadable, 2);
        assert_eq!(z.earlier.len(), 1);
        assert_eq!(
            (z.earlier[0].opens, z.earlier[0].closes),
            (Some(1), Some(0))
        );
        std::fs::remove_file(d.join("approved").join(&old.sha256).join("config.yml")).unwrap();
        let z = &of_zones(&store, &a, None, &c)[0];
        assert_eq!(z.earlier[0].version, old.sha256);
        assert_eq!(z.earlier[0].opens, None);
        assert_eq!(z.earlier[0].unknown, Some(unknown::MISSING));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
