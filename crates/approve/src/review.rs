//! What a person reads before saying yes. Text from the file is made safe: nothing in it can
//! move the cursor, hide a line or pass for another letter.

use std::fmt::Write;

use serde::Serialize;

use sekimore_gw_config::rules::{effective, Project, Settings};

use crate::groups::OfMany;
use crate::{Change, Checked, Cut, NOT_YET};

/// Printable ASCII as it is, anything else by its number. A name that looks like another one
/// with a letter of another alphabet shows as such.
pub fn safe(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c == ' ' || c.is_ascii_graphic() {
            out.push(c);
        } else {
            let _ = write!(out, "\\u{{{:x}}}", c as u32);
        }
    }
    out
}

/// The line of the file an entry is in, in the section its key belongs to.
struct Lines<'a>(Vec<(usize, &'a str)>);

impl<'a> Lines<'a> {
    fn of(text: &'a str) -> Lines<'a> {
        Lines(
            text.lines()
                .enumerate()
                .map(|(i, l)| (i + 1, l.split(" #").next().unwrap_or(l)))
                .filter(|(_, l)| !l.trim_start().starts_with('#'))
                .collect(),
        )
    }

    /// A word of its own: `pypi.org` is not in `x.pypi.org`, `.pypi.org` or `pypi.org:22`.
    fn has(line: &str, word: &str) -> bool {
        let part = |c: char| c.is_ascii_alphanumeric() || "-._:*".contains(c);
        let line = line.to_ascii_lowercase();
        line.match_indices(word).any(|(i, w)| {
            !line[..i].ends_with(part) && {
                // a colon ends a key; with more after it it is a port's
                let after = &line[i + w.len()..];
                match after.strip_prefix(':') {
                    Some(port) => !port.starts_with(part),
                    None => !after.starts_with(part),
                }
            }
        })
    }

    fn find(&self, key: &str, entry: &str) -> Option<usize> {
        let (top, sub) = key
            .split_once('.')
            .map_or((key, None), |(t, s)| (t, Some(s)));
        // from the top-level key to the next one, then from the key below it
        let is_top = |l: &str| !l.starts_with([' ', '\t', '-']) && l.contains(':');
        let start = self
            .0
            .iter()
            .position(|(_, l)| is_top(l) && Self::has(l, top))?;
        let len = self.0[start + 1..]
            .iter()
            .position(|(_, l)| is_top(l))
            .map_or(self.0.len() - start, |n| n + 1);
        let mut part = &self.0[start..start + len];
        if let Some(s) = sub {
            let from = part.iter().position(|(_, l)| Self::has(l, s))?;
            part = &part[from..];
        }
        if let Some((host, rest)) = entry.split_once(" in ") {
            return Self::find_private(part, host, rest.split(' ').next()?);
        }
        let word = entry.to_ascii_lowercase();
        part.iter()
            .find(|(_, l)| Self::has(l, &word) || Self::has(l, &format!("*{word}")))
            .map(|(n, _)| *n)
    }

    /// The host's line, in the one of its entries that has the range: they can be in lines of
    /// their own, in any order.
    fn find_private(part: &[(usize, &str)], host: &str, range: &str) -> Option<usize> {
        let one = range.strip_suffix("/32").unwrap_or(range);
        let begins = |l: &str| l.trim_start().starts_with('-');
        // without its /32 it is also the beginning of a wider one
        let wider = format!("{one}/");
        let is_range = |l: &str| {
            Self::has(l, range) || range != one && Self::has(&l.replace(&wider, "+"), one)
        };
        let hosts = part
            .iter()
            .enumerate()
            .filter(|(_, l)| Self::has(l.1, host));
        let mut found = hosts.filter(|(i, _)| {
            let from = part[..=*i].iter().rposition(|l| begins(l.1)).unwrap_or(*i);
            let rest = part[i + 1..].iter().position(|l| begins(l.1));
            let to = rest.map_or(part.len(), |n| i + 1 + n);
            part[from..to].iter().any(|l| is_range(l.1))
        });
        found.next().map(|(_, l)| l.0)
    }
}

/// The gateway's message with the line of the entry it quotes, if it has none itself.
fn error_line(text: &str, e: &str) -> String {
    let safe_e = safe(e);
    if e.contains("at line ") {
        return safe_e;
    }
    let mut parts = e.split('"');
    let (before, Some(entry)) = (parts.next().unwrap_or(""), parts.next()) else {
        return safe_e;
    };
    let key = [
        "trusted.add",
        "trusted.remove",
        "allow_domains",
        "allow_tcp",
        "allow_private",
    ]
    .into_iter()
    .find(|k| before.contains(k));
    let lines = Lines::of(text);
    match key.and_then(|k| lines.find(k, entry)) {
        Some(n) => format!("line {n}: {safe_e}"),
        None => safe_e,
    }
}

/// Not a rule about names: git in the sandbox can sign.
const SIGNING: &str = "git_signing";

/// The zones a line is for. A secret's and a model credential's line ends with its zone.
fn zones(key: &str, entry: &str) -> &'static str {
    let bound = matches!(key, "secrets" | "model_credentials");
    if key.starts_with("trusted.") || (bound && entry.ends_with("(trusted)")) {
        "trusted"
    } else if key == SIGNING || (bound && entry.ends_with("(sandbox)")) {
        "sandbox"
    } else {
        "both zones"
    }
}

/// What a person says yes to with `git_signing: true`.
const CAN_SIGN: &str =
    "can sign any commit or tag, for any repository and with any author's name, unseen, with";

/// `.example` is every name under it, and it.
fn is_wildcard(entry: &str) -> bool {
    entry.starts_with(['.', '*'])
}

fn change(
    out: &mut String,
    lines: &Lines<'_>,
    c: &Change,
    added: bool,
    key: Option<&str>,
    private: &[String],
) {
    let at = match (added, lines.find(&c.key, &c.entry)) {
        (true, Some(n)) => format!("line {n}"),
        (true, None) => "new".into(),
        (false, _) => "no longer in the file".into(),
    };
    let _ = writeln!(
        out,
        "  {:<10}  {:<14} {}{}{}  ({at})",
        zones(&c.key, &c.entry),
        safe(&c.key),
        safe(&c.entry),
        if is_wildcard(&c.entry) {
            " and everything under it"
        } else {
            ""
        },
        if c.key == SIGNING {
            format!(
                ": it {CAN_SIGN} your key {}",
                safe(key.unwrap_or("(none in your settings)"))
            )
        } else if c.harm() {
            format!(": {}", in_own_network(c, private))
        } else {
            String::new()
        }
    );
}

/// What a person says yes to with a host at a private address.
fn in_own_network(c: &Change, private: &[String]) -> String {
    match c.key.as_str() {
        "trusted.add" => "what runs in trusted reaches this host in your own network".into(),
        // it takes something away from the trusted zone, and ends: which hosts that are
        "trusted.remove" => {
            let of = |e: &&String| {
                let host = e.split(' ').next().unwrap_or(e);
                let name = c.entry.trim_start_matches('*');
                let name = name.split(':').next().unwrap_or(name);
                match name.strip_prefix('.') {
                    Some(top) => host == top || host.ends_with(name),
                    None => host == name,
                }
            };
            let hosts: Vec<String> = private.iter().filter(of).map(|e| safe(e)).collect();
            let hosts = if hosts.is_empty() {
                "it".into()
            } else {
                hosts.join(", ")
            };
            format!("what runs in trusted reaches {hosts} in your own network again")
        }
        _ => "the AI in sandbox, and trusted, reach this host in your own network".into(),
    }
}

/// The hosts at private addresses that these rules open for trusted, as `host in range`.
fn private_of_trusted(config: &[u8], others: &[String]) -> Vec<String> {
    let set =
        Project::read(config, others).and_then(|p| effective(&p, &Settings::default(), "", true));
    set.map(|s| s.private().iter().map(ToString::to_string).collect())
        .unwrap_or_default()
}

/// `zone`: the one that does not get it.
fn cut(out: &mut String, c: &Cut, zone: &str) {
    let mut by = c.by.iter().map(|b| safe(b)).collect::<Vec<_>>().join(", ");
    if c.by_count > c.by.len() {
        let _ = write!(by, " and {} more", c.by_count - c.by.len());
    }
    let how = if c.whole { "stays closed" } else { "in part" };
    let _ = write!(
        out,
        "  {zone:<10}  {} {}: {how}, by {by}",
        safe(&c.key),
        safe(&c.entry)
    );
    if c.key == SIGNING {
        // the yes now is the only one there will be
        let _ = write!(
            out,
            ". Once your settings name a key, the next up opens it without a question: git there {CAN_SIGN} that key"
        );
    }
    out.push('\n');
}

/// The kinds of [`Warning`], stable words for a client.
pub mod warning {
    /// What the person's settings kept closed at the approval and do not any more.
    pub const LIMITS_GONE: &str = "limits_gone";
    /// The gateway says that something opens, and not by which line: nothing else can be told.
    pub const UNKNOWN: &str = "unknown";
    /// Hosts in the person's own network that the version opens.
    pub const PRIVATE_HARM: &str = "private_harm";
    /// Rules for a forge that can do harm (merge, delete, push to the default branch, ...).
    pub const FORGE_HARM: &str = "forge_harm";
    /// `git_signing` is held back by the settings and opens later, without a question.
    pub const GIT_SIGNING_LATER: &str = "git_signing_later";
    /// An upstream proxy and a wildcard: the wildcard may reach hosts behind the proxy.
    pub const PROXY_WILDCARD: &str = "proxy_wildcard";
    /// The trusted container gets another Dockerfile, or goes back to the image's own.
    pub const TRUSTED_IMAGE: &str = "trusted_image";
}

/// What an approval changes of the Dockerfile the trusted container is built from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustedImage {
    /// One where there was none.
    New,
    Changed,
    /// None where there was one: trusted goes back to the image's own container.
    Removed,
}

impl TrustedImage {
    /// From the hash approved and the hash of the file now (None: none).
    pub fn of(approved: Option<&str>, now: Option<&str>) -> Option<TrustedImage> {
        match (approved, now) {
            (a, b) if a == b => None,
            (None, Some(_)) => Some(TrustedImage::New),
            (Some(_), None) => Some(TrustedImage::Removed),
            _ => Some(TrustedImage::Changed),
        }
    }

    pub fn warning(self) -> Warning {
        let text = match self {
            TrustedImage::New => "trusted gets a Dockerfile: after sekimore-vm build trusted, what it installs runs in trusted, with trusted's network and secrets",
            TrustedImage::Changed => "trusted's Dockerfile changes: after sekimore-vm build trusted, what it installs runs in trusted, with trusted's network and secrets",
            TrustedImage::Removed => "trusted's Dockerfile goes: trusted is the image's own container again after the next down and up",
        };
        Warning {
            kind: warning::TRUSTED_IMAGE,
            text: text.into(),
            lines: Vec::new(),
        }
    }
}

/// What `approve` says directly before its question, a line or a part of its line each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    /// One of [`warning`].
    pub kind: &'static str,
    /// As the terminal has it.
    pub text: String,
    /// The lines of the review it stands for, as the terminal has them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
}

/// What a file is reviewed against: the approved copy while it is in force; nothing (all of the
/// file is new) when it is approved and not in force, as all of it opens then. `approved`: the
/// copy, when it reads. The one rule for the terminal and for `status --json`.
pub fn against<T>(approved: Option<T>, in_force: bool) -> Option<T> {
    approved.filter(|_| in_force)
}

const OPENS_UNSAID: &str = "opens something, and the gateway did not say by which line";

const PROXY_WILDCARD: &str = "behind a wildcard: where only your upstream proxy knows a name, its address is not checked, and it can be a host inside that network";

/// What a person is shown.
#[derive(Debug)]
pub struct Review {
    pub text: String,
    /// What opens in numbers, to stand directly before the question: the text may be longer than
    /// the screen, and one line in it may be the one that matters.
    pub count: String,
    /// Rules for a forge are put together, and can be shown one by one.
    pub together: bool,
    /// Something opens by a wildcard.
    pub wildcards: bool,
    /// Those of `count` that warn, in its order.
    harm: Vec<Warning>,
}

impl Review {
    /// What is said directly before the question, in its order: what the settings no longer keep
    /// closed (`limits_gone`, made safe), the parts of `count` that warn, then what a wildcard can
    /// reach when the settings have an upstream proxy. The one source of these lines for the
    /// terminal and for `status --json`. Last, what changes of trusted's Dockerfile.
    pub fn warnings(
        &self,
        limits_gone: &[String],
        proxy: bool,
        trusted: Option<TrustedImage>,
    ) -> Vec<Warning> {
        let mut v = Vec::new();
        if !limits_gone.is_empty() {
            v.push(Warning {
                kind: warning::LIMITS_GONE,
                text: format!(
                    "your settings no longer keep closed, as they did when you approved: {}",
                    limits_gone.join(", ")
                ),
                lines: Vec::new(),
            });
        }
        v.extend(self.harm.iter().cloned());
        if proxy && self.wildcards {
            v.push(Warning {
                kind: warning::PROXY_WILDCARD,
                text: PROXY_WILDCARD.into(),
                lines: Vec::new(),
            });
        }
        v.extend(trusted.map(TrustedImage::warning));
        v
    }
}

fn lines_of(text: &str) -> Vec<String> {
    text.lines().map(String::from).collect()
}

/// The review: every line that opens or closes something, what is cut off, and the keys that do
/// nothing. `Err` when the gateway refuses the file: why, line by line. `key` is the fingerprint the
/// settings name for git's signatures. `each`: every rule for a forge by itself, not put together.
pub fn review(
    config: &[u8],
    c: &Checked,
    others: &[String],
    key: Option<&str>,
    each: bool,
) -> Result<Review, String> {
    let text = String::from_utf8_lossy(config);
    if !c.ok {
        let mut e: Vec<String> = c.errors.iter().map(|e| error_line(&text, e)).collect();
        if e.is_empty() {
            e.push("refused without a reason".into());
        }
        return Err(e.join("\n"));
    }
    let Some(ch) = &c.changes else {
        return Err("the gateway did not say what changes".into());
    };
    let Some(forges) = ch.forges.as_ref().filter(|f| f.whole()) else {
        return Err("the gateway did not say what changes on forges".into());
    };
    let lines = Lines::of(&text);
    let mut out = String::new();
    if let Some(e) = &c.approved_error {
        let _ = writeln!(
            out,
            "the version approved before does not read any more, so all of it is new: {}",
            safe(e)
        );
    }
    let hosts = private_of_trusted(config, others);
    let private = |v: &[Change]| v.iter().filter(|c| c.harm()).count();
    let private = private(&ch.added) + private(&ch.removed);
    let mut harm = Vec::new();
    if private > 0 {
        out.push_str("opens in your own network, and can do harm:\n");
        let mut section = String::new();
        for (v, added) in [(&ch.added, true), (&ch.removed, false)] {
            let harm = v.iter().filter(|c| c.harm());
            harm.for_each(|c| change(&mut section, &lines, c, added, key, &hosts));
        }
        out.push_str(&section);
        harm.push(Warning {
            kind: warning::PRIVATE_HARM,
            text: format!("{private} in your own network can do harm"),
            lines: lines_of(&section),
        });
    }
    let harmful = forges.count(OfMany::harm);
    if harmful > 0 {
        out.push_str("opens on a forge, and can do harm:\n");
        let mut section = String::new();
        forges.write(&mut section, each, OfMany::harm);
        out.push_str(&section);
        harm.push(Warning {
            kind: warning::FORGE_HARM,
            text: format!("{harmful} on a forge can do harm"),
            lines: lines_of(&section),
        });
    }
    for (title, effect) in [("opens", "opens"), ("closes", "closes")] {
        let here = |l: &OfMany| l.effect == effect && !l.harm();
        let of = |v: &[Change]| -> Vec<Change> {
            let here = |c: &&Change| c.effect == effect && !c.harm();
            v.iter().filter(here).cloned().collect()
        };
        let (added, removed) = (of(&ch.added), of(&ch.removed));
        if added.is_empty() && removed.is_empty() && forges.count(here) == 0 {
            continue;
        }
        let _ = writeln!(out, "{title}:");
        added
            .iter()
            .for_each(|c| change(&mut out, &lines, c, true, key, &hosts));
        removed
            .iter()
            .for_each(|c| change(&mut out, &lines, c, false, key, &hosts));
        forges.write(&mut out, each, here);
    }
    let opening = |v: &[Change]| v.iter().filter(|c| c.effect == "opens").count();
    let on_forges = |added: bool| forges.count(|l| l.opens() && l.added == added);
    let new = opening(&ch.added) + on_forges(true);
    let gone = opening(&ch.removed) + on_forges(false);
    let wild = ch
        .added
        .iter()
        .chain(&ch.removed)
        .filter(|c| c.effect == "opens" && is_wildcard(&c.entry))
        .count()
        + forges.count(|l| l.opens() && l.wildcard());
    let mut count = format!("opens {} (wildcards {wild})", new + gone);
    if gone > 0 {
        let _ = write!(count, ": {new} by new lines, {gone} by lines taken out");
    }
    if ch.opens && new + gone == 0 {
        count = OPENS_UNSAID.into();
        // nothing else is said before the question then
        harm = vec![Warning {
            kind: warning::UNKNOWN,
            text: OPENS_UNSAID.into(),
            lines: Vec::new(),
        }];
    } else {
        for w in &harm {
            let _ = write!(count, "; {}", w.text);
        }
    }
    let rest: Vec<&Change> = ch
        .added
        .iter()
        .chain(&ch.removed)
        .filter(|c| c.effect != "opens" && c.effect != "closes")
        .collect();
    let neither = |l: &OfMany| l.effect == "none";
    if !rest.is_empty() || forges.count(neither) > 0 {
        out.push_str("changes nothing now:\n");
        for c in rest {
            let how = if ch.added.iter().any(|a| std::ptr::eq(a, c)) {
                "added"
            } else {
                "removed"
            };
            let _ = writeln!(out, "  {} {}  ({how})", safe(&c.key), safe(&c.entry));
        }
        forges.write(&mut out, each, neither);
    }
    // before the question, as nothing asks again when it opens
    let signing = |c: &Cut| c.key == SIGNING;
    if let Some(s) = c.held_back.iter().flatten().find(|c| signing(c)) {
        let w = Warning {
            kind: warning::GIT_SIGNING_LATER,
            text: "git_signing opens later, without a question: see above".into(),
            lines: {
                let mut l = String::new();
                cut(&mut l, s, zones(&s.key, &s.entry));
                lines_of(&l)
            },
        };
        let _ = write!(count, "; {}", w.text);
        harm.push(w);
    }
    for (title, v, held) in [
        ("cut off by your ceiling:", &c.over_ceiling, false),
        (
            "held back by your settings (opens when you change them):",
            &c.held_back,
            true,
        ),
    ] {
        if let Some(v) = v.as_ref().filter(|v| !v.is_empty()) {
            let _ = writeln!(out, "{title}");
            for c in v {
                // `remove` in the settings is for trusted alone, whichever key the entry is of
                let trusted = held && !signing(c);
                cut(
                    &mut out,
                    c,
                    if trusted {
                        "trusted"
                    } else {
                        zones(&c.key, &c.entry)
                    },
                );
            }
        }
    }
    if ch.added.is_empty() && ch.removed.is_empty() && forges.lines.is_empty() {
        out.push_str("no rule changes against what was approved\n");
    }
    if !others.is_empty() {
        out.push_str("not supported yet, has no effect:\n");
        for k in others {
            let what = NOT_YET.iter().find(|(n, _)| n == k).map_or("", |(_, w)| *w);
            let _ = writeln!(
                out,
                "  {}{}{what}",
                safe(k),
                if what.is_empty() { "" } else { ": " }
            );
        }
    }
    Ok(Review {
        text: out,
        count,
        wildcards: wild > 0,
        harm,
        together: !each && forges.lines.iter().any(|l| l.of.len() > 1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::Forges;

    #[test]
    fn nothing_in_the_file_reaches_the_terminal_as_it_is() {
        assert_eq!(
            safe("a\u{1b}[2K\rb\u{202e}\u{430}\n"),
            "a\\u{1b}[2K\\u{d}b\\u{202e}\\u{430}\\u{a}"
        );
    }

    #[test]
    fn a_secret_and_a_model_credential_are_for_the_zone_their_line_names() {
        let line = "bedrock -> bedrock-runtime.us-east-1.amazonaws.com as aws-sigv4, model calls only, signed with the AWS credential the host gives";
        for key in ["model_credentials", "secrets"] {
            assert_eq!(zones(key, &format!("{line} (sandbox)")), "sandbox");
            assert_eq!(zones(key, &format!("{line} (trusted)")), "trusted");
        }
        assert_eq!(zones("allow_domains", "a.example (trusted)"), "both zones");
        assert_eq!(zones("trusted.add", "a.example"), "trusted");
        assert_eq!(zones(SIGNING, "true"), "sandbox");
    }

    const FILE: &str = "# pypi.org is a comment\nallow_domains:\n  - x.pypi.org\n  - pypi.org  # here\n  - \"*.git.example\"\nallow_tcp: [\"git.example:22\"]\ntrusted:\n  add:\n    - deploy.example\n  remove: [pypi.org]\n";

    #[test]
    fn an_entry_is_found_in_the_section_of_its_key() {
        let l = Lines::of(FILE);
        for (k, e, n) in [
            ("allow_domains", "pypi.org", Some(4)),
            ("allow_domains", ".git.example", Some(5)),
            ("allow_tcp", "git.example:22", Some(6)),
            ("trusted.add", "deploy.example", Some(9)),
            ("trusted.remove", "pypi.org", Some(10)),
            ("trusted.add", "git.example", None),
        ] {
            assert_eq!(l.find(k, e), n, "{k} {e}");
        }
    }

    #[test]
    fn what_opens_by_no_line_is_the_one_warning_of_the_count() {
        let held = Cut {
            key: SIGNING.into(),
            entry: "true".into(),
            whole: true,
            by: vec!["no git_signing.key in the settings".into()],
            by_count: 1,
        };
        let r = review(
            b"allow_domains: [pypi.org]\n",
            &Checked {
                ok: true,
                errors: vec![],
                others_keys: None,
                changes: Some(crate::Changes {
                    opens: true,
                    added: vec![],
                    removed: vec![],
                    forges: Some(Forges::default()),
                }),
                over_ceiling: None,
                held_back: Some(vec![held]),
                approved_error: None,
            },
            &[],
            None,
            false,
        )
        .unwrap();
        let w = r.warnings(&["hosts at private addresses".into()], true, None);
        let kinds: Vec<&str> = w.iter().map(|w| w.kind).collect();
        assert_eq!(
            kinds,
            [
                warning::LIMITS_GONE,
                warning::UNKNOWN,
                warning::GIT_SIGNING_LATER
            ]
        );
        assert_eq!(w[1].text, OPENS_UNSAID);
        assert_eq!(
            r.count,
            format!("{OPENS_UNSAID}; git_signing opens later, without a question: see above")
        );
    }

    #[test]
    fn what_opens_is_counted_and_a_wildcard_says_what_it_is() {
        let c = |key: &str, entry: &str, effect: &str| Change {
            key: key.into(),
            entry: entry.into(),
            effect: effect.into(),
            weight: None,
        };
        let r = review(
            FILE.as_bytes(),
            &Checked {
                ok: true,
                errors: vec![],
                others_keys: None,
                changes: Some(crate::Changes {
                    opens: true,
                    added: vec![
                        c("allow_domains", ".git.example", "opens"),
                        c("allow_domains", "pypi.org", "opens"),
                        c("trusted.add", ".x.example", "none"),
                    ],
                    removed: vec![c("trusted.remove", "a.example", "opens")],
                    forges: Some(Forges::default()),
                }),
                over_ceiling: None,
                held_back: None,
                approved_error: None,
            },
            &[],
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            r.count,
            "opens 3 (wildcards 1): 2 by new lines, 1 by lines taken out"
        );
        assert!(
            r.text
                .contains(" .git.example and everything under it  (line 5)\n"),
            "{}",
            r.text
        );
        assert!(r.text.contains("pypi.org  (line 4)\n"), "{}", r.text);
    }

    #[test]
    fn what_opens_again_in_the_own_network_is_named_and_its_line_is_the_right_one() {
        let file = "allow_private:\n  - { host: a.corp.example, range: 10.20.7.0/24 }\n  - { host: a.corp.example, range: 10.20.7.0 }\n  - { host: xcorp.example, range: 10.20.8.0/24 }\n";
        let c = |key: &str, entry: &str, weight: Option<&str>| Change {
            key: key.into(),
            entry: entry.into(),
            effect: "opens".into(),
            weight: weight.map(Into::into),
        };
        let checked = Checked {
            ok: true,
            errors: vec![],
            others_keys: None,
            changes: Some(crate::Changes {
                opens: true,
                // a gateway that says nothing of the harm
                added: vec![
                    c("allow_private", "a.corp.example in 10.20.7.0/24", None),
                    c("allow_private", "a.corp.example in 10.20.7.0/32", None),
                ],
                removed: vec![c("trusted.remove", ".corp.example", Some("harm"))],
                forges: Some(crate::groups::Forges::default()),
            }),
            over_ceiling: None,
            held_back: None,
            approved_error: None,
        };
        let r = review(file.as_bytes(), &checked, &[], None, false).unwrap();
        let who = "the AI in sandbox, and trusted, reach this host in your own network";
        assert_eq!(
            r.text,
            format!(
                "opens in your own network, and can do harm:\n\
                 \x20 both zones  allow_private  a.corp.example in 10.20.7.0/24: {who}  (line 2)\n\
                 \x20 both zones  allow_private  a.corp.example in 10.20.7.0/32: {who}  (line 3)\n\
                 \x20 trusted     trusted.remove .corp.example and everything under it: what runs in trusted reaches a.corp.example in 10.20.7.0/24, a.corp.example in 10.20.7.0/32 in your own network again  (no longer in the file)\n"
            )
        );
        assert_eq!(
            r.count,
            "opens 3 (wildcards 1): 2 by new lines, 1 by lines taken out; 3 in your own network can do harm"
        );
    }

    #[test]
    fn a_host_in_the_own_network_comes_first_and_says_who_reaches_it() {
        let file = "allow_domains: [git.example]\nallow_private:\n  - { host: git.example, range: 10.30.0.0/24 }\n  - range: 10.20.0.0/16\n    ports: [22]\n    host: git.example\n  - host: one.example\n    range: 10.20.7.12\ntrusted:\n  add:\n    - a.example\n    - { host: db.example, range: 10.9.0.0/16 }\n";
        let c = |key: &str, entry: &str, effect: &str, weight: Option<&str>| Change {
            key: key.into(),
            entry: entry.into(),
            effect: effect.into(),
            weight: weight.map(Into::into),
        };
        let harm = Some("harm");
        let checked = Checked {
            ok: true,
            errors: vec![],
            others_keys: None,
            changes: Some(crate::Changes {
                opens: true,
                added: vec![
                    c("allow_domains", "git.example", "opens", None),
                    c(
                        "allow_private",
                        "git.example in 10.20.0.0/16 on port 22",
                        "opens",
                        harm,
                    ),
                    c("allow_private", "git.example in 10.30.0.0/24", "none", None),
                    c(
                        "allow_private",
                        "one.example in 10.20.7.12/32",
                        "opens",
                        Some("new"),
                    ),
                    c("trusted.add", "db.example in 10.9.0.0/16", "opens", harm),
                ],
                removed: vec![c("trusted.remove", "git.example", "opens", harm)],
                forges: Some(Forges::default()),
            }),
            over_ceiling: None,
            held_back: None,
            approved_error: None,
        };
        let r = review(file.as_bytes(), &checked, &[], None, false).unwrap();
        assert_eq!(
            r.text,
            "opens in your own network, and can do harm:\n\
             \x20 both zones  allow_private  git.example in 10.20.0.0/16 on port 22: the AI in sandbox, and trusted, reach this host in your own network  (line 6)\n\
             \x20 both zones  allow_private  one.example in 10.20.7.12/32: the AI in sandbox, and trusted, reach this host in your own network  (line 7)\n\
             \x20 trusted     trusted.add    db.example in 10.9.0.0/16: what runs in trusted reaches this host in your own network  (line 12)\n\
             \x20 trusted     trusted.remove git.example: what runs in trusted reaches git.example in 10.30.0.0/24, git.example in 10.20.0.0/16 on port 22 in your own network again  (no longer in the file)\n\
             opens:\n\
             \x20 both zones  allow_domains  git.example  (line 1)\n\
             changes nothing now:\n\
             \x20 allow_private git.example in 10.30.0.0/24  (added)\n"
        );
        assert_eq!(
            r.count,
            "opens 5 (wildcards 0): 4 by new lines, 1 by lines taken out; 4 in your own network can do harm"
        );
    }

    #[test]
    fn a_refusal_names_the_line() {
        let c = Checked {
            ok: false,
            errors: vec!["config: allow_domains: \"pypi.org\": why\u{1b}".into()],
            others_keys: None,
            changes: None,
            over_ceiling: None,
            held_back: None,
            approved_error: None,
        };
        assert_eq!(
            review(FILE.as_bytes(), &c, &[], None, false).unwrap_err(),
            "line 4: config: allow_domains: \"pypi.org\": why\\u{1b}"
        );
    }

    #[test]
    fn signing_says_what_it_gives_or_what_is_missing() {
        let checked = |effect: &str, held: Vec<Cut>| Checked {
            ok: true,
            errors: vec![],
            others_keys: None,
            changes: Some(crate::Changes {
                opens: effect == "opens",
                added: vec![Change {
                    key: "git_signing".into(),
                    entry: "true".into(),
                    effect: effect.into(),
                    weight: None,
                }],
                removed: vec![],
                forges: Some(Forges::default()),
            }),
            over_ceiling: None,
            held_back: Some(held),
            approved_error: None,
        };
        let file = b"allow_domains: [pypi.org]\ngit_signing: true\n";
        let r = review(
            file,
            &checked("opens", vec![]),
            &[],
            Some("SHA256:abc"),
            false,
        )
        .unwrap();
        let line = r.text.lines().find(|l| l.contains("git_signing")).unwrap();
        assert!(line.trim_start().starts_with("sandbox "), "{line}");
        assert!(
            line.contains("for any repository and with any author's name"),
            "{line}"
        );
        assert!(line.contains("your key SHA256:abc"), "{line}");
        assert!(!r.text.contains("both zones  git_signing"), "{}", r.text);
        assert!(line.ends_with("(line 2)"), "{line}");
        let held = Cut {
            key: "git_signing".into(),
            entry: "true".into(),
            whole: true,
            by: vec!["no git_signing.key in the settings".into()],
            by_count: 1,
        };
        let r = review(file, &checked("none", vec![held]), &[], None, false).unwrap();
        let line = r
            .text
            .lines()
            .find(|l| l.contains("git_signing true: "))
            .unwrap();
        for want in [
            "  sandbox     git_signing true: stays closed, by no git_signing.key in the settings. ",
            "the next up opens it without a question",
            "any commit or tag, for any repository and with any author's name, unseen",
        ] {
            assert!(line.contains(want), "{want}: {line}");
        }
        assert!(r.text.contains("held back by your settings"));
        assert!(r.count.contains("git_signing opens later"), "{}", r.count);
    }

    #[test]
    fn what_stays_closed_names_its_zone() {
        let cut = |by: &str| Cut {
            key: "allow_domains".into(),
            entry: "pypi.org".into(),
            whole: true,
            by: vec![by.into()],
            by_count: 1,
        };
        let c = Checked {
            ok: true,
            errors: vec![],
            others_keys: None,
            changes: Some(crate::Changes {
                forges: Some(Forges::default()),
                ..Default::default()
            }),
            over_ceiling: Some(vec![cut(".org")]),
            held_back: Some(vec![cut("pypi.org")]),
            approved_error: None,
        };
        let r = review(b"allow_domains: [pypi.org]\n", &c, &[], None, false).unwrap();
        for want in [
            "\n  both zones  allow_domains pypi.org: stays closed, by .org\n",
            "\n  trusted     allow_domains pypi.org: stays closed, by pypi.org\n",
        ] {
            assert!(r.text.contains(want), "{want}: {}", r.text);
        }
        assert!(!r.count.contains("git_signing"));
    }
}
