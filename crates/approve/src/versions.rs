//! When each kept version of a project's rules was approved, and what it changes in a zone against
//! the version before it. Worked out here from the approved copies and the project's file with the
//! gateway's own reader, never asked of the gateway: what it says is not what the person approved.
//!
//! What a zone reaches is a set of host and port: a domain entry is its pattern at 80 and 443, an
//! entry of `allow_tcp` its host and port, a host at a private address each of its ports with its
//! range. A name `trusted.remove` takes out of a wildcard that stays is kept as a cut: it closes
//! when it comes and opens when it goes. The person's settings do not count, nor forges' repositories,
//! secrets or signing: what is counted is the hosts the project's file opens.

use std::collections::{BTreeMap, BTreeSet};

use sekimore_gw_config::rules::{effective, Added, Project, Settings};
use sekimore_gw_core::{AllowList, Pattern};
use serde::Serialize;

use crate::store::{Approval, Store};

/// Earlier versions shown, newest first.
pub const EARLIER_MAX: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Reach {
    host: String,
    port: u16,
    /// Of a host at a private address.
    range: Option<String>,
    /// Taken out of a wildcard that stays: `trusted.remove: [a.x.example]` under `.x.example`.
    cut: bool,
}

type Reaches = BTreeSet<Reach>;

/// One host at one port that a version opens (`+`) or closes (`-`) in a zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub op: &'static str,
    pub host: String,
    pub port: u16,
    pub zone: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<String>,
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Waiting {
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closes: Option<usize>,
    /// Ordered by host, port, range and op. None: the file or the approved copy does not read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<Item>>,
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

/// What `config` lets a zone reach.
fn reach(config: &[u8], caller_keys: &[String], trusted: bool) -> Option<Reaches> {
    let p = Project::read(config, caller_keys).ok()?;
    let set = effective(&p, &Settings::default(), "", trusted).ok()?;
    let names = |v: &[&String]| -> Option<AllowList> {
        let v: Vec<&String> = v.iter().copied().filter(|e| !e.contains(':')).collect();
        AllowList::parse(&v).ok()
    };
    let base = names(&p.allow_domains.iter().collect::<Vec<_>>())?;
    let mut web: Vec<Pattern> = base.patterns().to_vec();
    let mut cuts: Vec<Pattern> = Vec::new();
    if trusted {
        let remove = names(&p.trusted.remove.iter().collect::<Vec<_>>())?;
        web.retain(|w| !remove.patterns().iter().any(|r| r.covers(w)));
        cuts = remove.patterns().to_vec();
        cuts.retain(|r| web.iter().any(|w| w.meets(r)));
        let added: Vec<&String> = p
            .trusted
            .add
            .iter()
            .filter_map(|a| match a {
                Added::Text(t) => Some(t),
                Added::Private(_) => None,
            })
            .collect();
        let added = names(&added)?;
        cuts.retain(|r| !added.patterns().iter().any(|a| a.covers(r)));
        web.extend(added.patterns().iter().cloned());
    }
    // a name the rules close after all, as a forge's other host was cut away
    web.retain(|w| !matches!(w, Pattern::Exact(n) if !set.allows_public_name(n)));
    let mut out = Reaches::new();
    let both = web
        .iter()
        .map(|w| (w, false))
        .chain(cuts.iter().map(|c| (c, true)));
    for (w, cut) in both {
        for port in [80, 443] {
            out.insert(Reach {
                host: w.to_string(),
                port,
                range: None,
                cut,
            });
        }
    }
    for (host, port) in set.tcp() {
        out.insert(Reach {
            host: host.clone(),
            port: *port,
            range: None,
            cut: false,
        });
    }
    for e in set.private() {
        let (net, prefix) = e.range();
        for port in e.ports() {
            out.insert(Reach {
                host: e.host().into(),
                port: *port,
                range: Some(format!("{net}/{prefix}")),
                cut: false,
            });
        }
    }
    Some(out)
}

/// What `new` changes against `old`; with no `old`, all of it opens. A cut that comes closes, and
/// one that goes opens, where the other side opens the names around it.
fn diff(old: Option<&Reaches>, new: &Reaches, zone: &str) -> Vec<Item> {
    let empty = Reaches::new();
    let old = old.unwrap_or(&empty);
    let around = |side: &Reaches, cut: &Reach| {
        let Ok(c) = Pattern::parse(&cut.host) else {
            return false;
        };
        let web = side.iter().filter(|r| !r.cut && r.range.is_none());
        web.filter_map(|r| Pattern::parse(&r.host).ok())
            .any(|w| w.meets(&c))
    };
    let item = |op: &'static str, r: &Reach| Item {
        op,
        host: r.host.clone(),
        port: r.port,
        zone: zone.into(),
        range: r.range.clone(),
    };
    let came = new.difference(old).filter_map(|r| match r.cut {
        false => Some(item("+", r)),
        true => around(old, r).then(|| item("-", r)),
    });
    let went = old.difference(new).filter_map(|r| match r.cut {
        false => Some(item("-", r)),
        true => around(new, r).then(|| item("+", r)),
    });
    let mut out: Vec<Item> = came.chain(went).collect();
    out.sort_by(|a, b| (&a.host, a.port, &a.range, a.op).cmp(&(&b.host, b.port, &b.range, b.op)));
    out
}

/// Hosts opened and hosts closed.
fn count(items: &[Item]) -> (usize, usize) {
    let hosts = |op| {
        let of = items.iter().filter(|i| i.op == op).map(|i| &i.host);
        of.collect::<BTreeSet<_>>().len()
    };
    (hosts("+"), hosts("-"))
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

/// For each zone (name, trusted): the approved version `a`, the ones approved before it that the
/// history names, and `waiting`, the project's file when it is another version. Reads only.
pub fn of_zones(
    store: &Store,
    a: &Approval,
    waiting: Option<&[u8]>,
    zones: &[(String, bool)],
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
    let copies: BTreeMap<&str, Option<Vec<u8>>> = chain
        .iter()
        .map(|(_, s)| (s.as_str(), store.copy_of(s).ok()))
        .collect();
    let keys = &a.caller_keys;
    zones
        .iter()
        .map(|(zone, trusted)| {
            let reaches: BTreeMap<&str, Option<Reaches>> = copies
                .iter()
                .map(|(s, b)| (*s, b.as_ref().and_then(|b| reach(b, keys, *trusted))))
                .collect();
            let of = |i: usize| reaches.get(chain[i].1.as_str()).and_then(Option::as_ref);
            let version = |i: usize| {
                let counts = match (i.checked_sub(1).map(of), of(i)) {
                    (Some(None), _) | (_, None) => None,
                    (Some(Some(old)), Some(new)) => Some(count(&diff(Some(old), new, zone))),
                    (None, Some(new)) => Some(count(&diff(None, new, zone))),
                };
                Version {
                    version: chain[i].1.clone(),
                    approved_at: rfc3339(chain[i].0),
                    opens: counts.map(|c| c.0),
                    closes: counts.map(|c| c.1),
                }
            };
            let last = chain.len() - 1;
            let waiting = waiting.map(|b| {
                let changes = match (of(last), reach(b, keys, *trusted)) {
                    (Some(old), Some(new)) => Some(diff(Some(old), &new, zone)),
                    _ => None,
                };
                let counts = changes.as_deref().map(count);
                Waiting {
                    version: crate::store::sha256_hex(b),
                    opens: counts.map(|c| c.0),
                    closes: counts.map(|c| c.1),
                    changes,
                }
            });
            ZoneVersions {
                zone: zone.clone(),
                approved: version(last),
                earlier: (0..last).rev().take(EARLIER_MAX).map(version).collect(),
                waiting,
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

    fn items(old: &str, new: &str, trusted: bool) -> Vec<String> {
        let r = |c: &str| reach(c.as_bytes(), &[], trusted).unwrap();
        let old = r(old);
        diff(Some(&old), &r(new), "z")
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
        assert_eq!(
            items(old, new, false),
            [
                "+ *.cloud.example 80",
                "+ *.cloud.example 443",
                "- .old.example 80",
                "- .old.example 443",
                "+ db.example 22 10.20.0.0/16",
                "- git.example 22",
            ]
        );
        assert!(items(old, old, false).is_empty());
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
        std::io::Write::write_all(&mut f, b"{\"at_unix\": 1, \"event\": \"appr\n").unwrap();
        let new = "allow_domains: [a.example, b.example]\n";
        let a = store
            .approve("shop", path, &req(new), vec![], vec![])
            .unwrap();
        let zones = [("sandbox".to_string(), false)];
        let z = &of_zones(&store, &a, None, &zones)[0];
        assert_eq!((z.approved.opens, z.approved.closes), (Some(1), Some(0)));
        assert_eq!(z.earlier.len(), 1);
        assert_eq!(
            (z.earlier[0].opens, z.earlier[0].closes),
            (Some(1), Some(0))
        );
        std::fs::remove_file(d.join("approved").join(&old.sha256).join("config.yml")).unwrap();
        let z = &of_zones(&store, &a, None, &zones)[0];
        assert_eq!((z.approved.opens, z.approved.closes), (None, None));
        assert_eq!(z.earlier[0].version, old.sha256);
        assert_eq!(z.earlier[0].opens, None);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_trusted_zone_has_its_difference() {
        let c = "allow_domains: [pypi.org, .x.example]\ntrusted:\n  add: [deploy.example, \"ssh.example:22\"]\n  remove: [pypi.org, a.x.example]\n";
        let none = "allow_domains: []\n";
        assert_eq!(
            items(none, c, true),
            [
                "+ .x.example 80",
                "+ .x.example 443",
                "+ deploy.example 80",
                "+ deploy.example 443",
                "+ ssh.example 22",
            ]
        );
        assert_eq!(items(none, c, false).len(), 4);
    }

    #[test]
    fn a_name_taken_out_of_a_wildcard_opens_when_it_goes_and_closes_when_it_comes() {
        let cut =
            "allow_domains: [.x.example]\ntrusted:\n  remove: [a.x.example, \"*.y.x.example\"]\n";
        let whole = "allow_domains: [.x.example]\n";
        let ports = |op: &str, h: &str| [format!("{op} {h} 80"), format!("{op} {h} 443")];
        let opened = [ports("+", "*.y.x.example"), ports("+", "a.x.example")].concat();
        assert_eq!(items(cut, whole, true), opened);
        let closed = [ports("-", "*.y.x.example"), ports("-", "a.x.example")].concat();
        assert_eq!(items(whole, cut, true), closed);
        assert!(items(cut, whole, false).is_empty());
        // added back in the same difference: nothing is taken out
        let back = "allow_domains: [.x.example]\ntrusted:\n  add: [.a.x.example]\n  remove: [a.x.example]\n";
        assert_eq!(items(whole, back, true), ports("+", ".a.x.example"));
        // the first version cuts nothing out of what was before it
        let first = reach(cut.as_bytes(), &[], true).unwrap();
        assert!(diff(None, &first, "z").iter().all(|i| i.op == "+"));
    }
}
