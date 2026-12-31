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

use sekimore_gw_config::request::{changes, Change, Effect, Request};
/// The person's settings as sekimore-gw reads them.
pub use sekimore_gw_config::rules::Settings;
use sekimore_gw_config::rules::{effective, forges_of, Project};
use sekimore_gw_core::{parse_cidr, Pattern, RuleSet};
use serde::Serialize;

use crate::store::{sha256_hex, Approval, Store};

/// Earlier versions shown, newest first.
pub const EARLIER_MAX: usize = 10;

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
    /// Of `secrets`, `repos` and `git_signing`, those that differ.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waiting {
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closes: Option<usize>,
    /// Each once, ordered by host, port, range and op. None: the file or the approved copy does
    /// not read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<Item>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<&'static str>,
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
}

/// What `of_zones` needs besides the store: as `approve` has it.
pub struct Context<'a> {
    pub settings: &'a Settings,
    /// (name, trusted), in their order.
    pub zones: &'a [(String, bool)],
}

/// A copy read as `approve` reads it: with the keys named at the approval, and those of the file
/// that sekimore-gw does not have yet (`crate::NOT_YET`).
fn read(bytes: &[u8], caller_keys: &[String]) -> Option<Project> {
    let first = Request::read(bytes, caller_keys);
    let more: Vec<String> = first
        .others_keys
        .iter()
        .flatten()
        .filter(|k| crate::NOT_YET.iter().any(|(n, _)| *n == k.key))
        .filter(|k| !caller_keys.contains(&k.key))
        .map(|k| k.key.clone())
        .collect();
    if more.is_empty() {
        return first.project.ok();
    }
    Project::read(bytes, &[caller_keys, &more].concat()).ok()
}

/// What `new` changes against `old`, in every zone.
#[derive(Debug, Default)]
struct Compared {
    items: BTreeSet<Item>,
    changed: BTreeSet<&'static str>,
}

impl Compared {
    fn of(&self, zone: &str) -> Vec<Item> {
        self.items
            .iter()
            .filter(|i| i.zone == zone)
            .cloned()
            .collect()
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
            for z in sides
                .iter()
                .filter(|z| entry.contains(&format!(" in the {} zone", z.zone)))
            {
                put(z, &a.host, &[80, 443], None);
            }
        }
        ("forges", _) => out.changed.extend(mark),
        (key, _) => {
            let Some((host, ports, range)) = target(entry) else {
                return;
            };
            let range = range.map(|r| r.0);
            let of_zone = |z: &&Sides| z.trusted || !key.starts_with("trusted.");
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

/// For each zone: the approved version `a`, the ones approved before it that the history names,
/// and `waiting`, the project's file when it is another version. Reads only.
pub fn of_zones(
    store: &Store,
    a: &Approval,
    waiting: Option<&[u8]>,
    c: &Context,
) -> Vec<ZoneVersions> {
    // one entry for each approval, the same version again in a row being one
    let mut chain: Vec<(u64, String)> = Vec::new();
    for (at, sha) in store.approvals(&a.project) {
        if chain.last().is_none_or(|(_, s)| *s != sha) {
            chain.push((at, sha));
        }
    }
    match chain.last_mut() {
        Some(last) if last.1 == a.sha256 => last.0 = a.at_unix,
        _ => chain.push((a.at_unix, a.sha256.clone())),
    }
    // those shown, and the one before the oldest of them, which it is counted against
    let chain = chain.split_off(chain.len().saturating_sub(EARLIER_MAX + 2));
    let read_copy = |s: &str| store.copy_of(s).ok().and_then(|b| read(&b, &a.caller_keys));
    let projects: BTreeMap<&str, Option<Project>> = chain
        .iter()
        .map(|(_, s)| (s.as_str(), read_copy(s)))
        .collect();
    let of = |i: usize| projects.get(chain[i].1.as_str()).and_then(Option::as_ref);
    // what each one changes against the one before it
    let compared: Vec<Option<Compared>> = (0..chain.len())
        .map(|i| match (i.checked_sub(1).map(of), of(i)) {
            (Some(None), _) | (_, None) => None,
            (old, Some(new)) => compare(old.flatten(), new, &a.project, c),
        })
        .collect();
    let last = chain.len() - 1;
    let waiting = waiting.map(|b| {
        let new = read(b, &a.caller_keys);
        let found = match (of(last), &new) {
            (Some(old), Some(new)) => compare(Some(old), new, &a.project, c),
            _ => None,
        };
        (sha256_hex(b), found)
    });
    c.zones
        .iter()
        .map(|(zone, _)| {
            let version = |i: usize| {
                let x = compared[i].as_ref();
                let counts = x.map(|x| x.count(zone));
                Version {
                    version: chain[i].1.clone(),
                    approved_at: rfc3339(chain[i].0),
                    opens: counts.map(|c| c.0),
                    closes: counts.map(|c| c.1),
                    changed: x.map(Compared::changed).unwrap_or_default(),
                }
            };
            ZoneVersions {
                zone: zone.clone(),
                approved: version(last),
                earlier: (0..last).rev().take(EARLIER_MAX).map(version).collect(),
                waiting: waiting.as_ref().map(|(sha, found)| {
                    let counts = found.as_ref().map(|x| x.count(zone));
                    Waiting {
                        version: sha.clone(),
                        opens: counts.map(|c| c.0),
                        closes: counts.map(|c| c.1),
                        changes: found.as_ref().map(|x| x.of(zone)),
                        changed: found.as_ref().map(Compared::changed).unwrap_or_default(),
                    }
                }),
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
            "+ *.cloud.example 80",
            "+ *.cloud.example 443",
            "- .old.example 80",
            "- .old.example 443",
            "+ db.example 22 10.20.0.0/16",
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
            .approve("shop", path, &req(new), vec![], vec![])
            .unwrap();
        let s = Settings::default();
        let zones = [("sandbox".to_string(), false)];
        let c = Context {
            settings: &s,
            zones: &zones,
        };
        let z = &of_zones(&store, &a, None, &c)[0];
        assert_eq!((z.approved.opens, z.approved.closes), (Some(1), Some(0)));
        assert_eq!(z.earlier.len(), 1);
        assert_eq!(
            (z.earlier[0].opens, z.earlier[0].closes),
            (Some(1), Some(0))
        );
        std::fs::remove_file(d.join("approved").join(&old.sha256).join("config.yml")).unwrap();
        let z = &of_zones(&store, &a, None, &c)[0];
        assert_eq!((z.approved.opens, z.approved.closes), (None, None));
        assert_eq!(z.earlier[0].version, old.sha256);
        assert_eq!(z.earlier[0].opens, None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
