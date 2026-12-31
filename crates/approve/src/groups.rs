//! The rules for forges, shorter than one line for each permission of each repository: what is
//! equal for several of them is said once, with all of them named.

use std::collections::BTreeMap;
use std::fmt::Write;

use serde::Deserialize;

use crate::review::safe;

/// Where a list goes on in the next line.
const WIDTH: usize = 100;

/// What the gateway says of forges.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Forges {
    /// Repositories and boards
    pub names: Vec<String>,
    pub lines: Vec<OfMany>,
}

/// One text, and all it is said of.
#[derive(Debug, Clone, Deserialize)]
pub struct OfMany {
    pub host: String,
    pub subject: Subject,
    /// Places in `names`
    pub of: Vec<usize>,
    pub text: String,
    /// The permission or setting: the same as `text` where that is all there is to say
    pub what: String,
    pub added: bool,
    /// `opens`, `closes` or `none`
    pub effect: String,
    /// `harm` or `ordinary`
    #[serde(default)]
    pub weight: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Subject {
    Forge,
    Repository,
    Board,
}

impl OfMany {
    pub(crate) fn opens(&self) -> bool {
        self.effect != "closes" && self.effect != "none"
    }

    /// Opens, and can do harm. An effect or a weight this program does not know is one to look at.
    pub(crate) fn harm(&self) -> bool {
        self.opens() && (self.effect != "opens" || self.weight != "ordinary")
    }

    /// More than one branch or tag by one rule.
    pub(crate) fn wildcard(&self) -> bool {
        self.text != self.what && self.text.contains(['*', '?'])
    }

    /// How many lines of the gateway's this one stands for.
    pub(crate) fn count(&self) -> usize {
        self.of.len().max(1)
    }
}

/// `items` with commas, in lines of at most [`WIDTH`] where they fit.
fn list(out: &mut String, indent: &str, items: &[String]) {
    let mut line = indent.to_string();
    for (i, item) in items.iter().enumerate() {
        let comma = if i + 1 == items.len() { "" } else { "," };
        if line.len() > indent.len() {
            if line.len() + 1 + item.len() + comma.len() > WIDTH {
                let _ = writeln!(out, "{line}");
                line = indent.to_string();
            } else {
                line.push(' ');
            }
        }
        line += item;
        line += comma;
    }
    let _ = writeln!(out, "{line}");
}

impl Forges {
    /// Whether each line is about something that is there: one that is not could not be shown.
    pub(crate) fn whole(&self) -> bool {
        self.lines.iter().all(|l| {
            l.of.iter().all(|i| *i < self.names.len())
                && l.of.is_empty() == (l.subject == Subject::Forge)
        })
    }

    pub(crate) fn count(&self, is: impl Fn(&OfMany) -> bool) -> usize {
        let lines = self.lines.iter().filter(|l| is(l));
        lines.map(OfMany::count).sum()
    }

    fn name(&self, i: usize) -> String {
        safe(self.names.get(i).map_or("?", |n| n))
    }

    /// Each line by itself.
    fn write_each(&self, out: &mut String, lines: &[&OfMany]) {
        for l in lines {
            let at = if l.added {
                "new"
            } else {
                "no longer in the file"
            };
            let (host, text) = (safe(&l.host), safe(&l.text));
            if l.of.is_empty() {
                let _ = writeln!(out, "  {host} {text}  ({at})");
            }
            for i in &l.of {
                let _ = writeln!(out, "  {host} {} {text}  ({at})", self.name(*i));
            }
        }
    }

    /// Writes the lines that are so. What can do harm, or has a value, has a line of its own; only
    /// names of permissions and settings share one.
    pub(crate) fn write(&self, out: &mut String, each: bool, is: impl Fn(&OfMany) -> bool) {
        let lines: Vec<&OfMany> = self.lines.iter().filter(|l| is(l)).collect();
        if each {
            return self.write_each(out, &lines);
        }
        // what is said of the same ones is one block
        let mut blocks: BTreeMap<_, Vec<&OfMany>> = BTreeMap::new();
        for l in lines {
            let mut of = l.of.clone();
            of.sort_unstable();
            let what = (!l.added, l.host.as_str(), l.subject, of);
            blocks.entry(what).or_default().push(l);
        }
        let mut blocks: Vec<_> = blocks.into_iter().collect();
        // what is about the most comes first
        blocks.sort_by_key(|((gone, host, s, of), _)| (*gone, *host, *s, usize::MAX - of.len()));
        for ((gone, host, subject, of), lines) in blocks {
            let gone = if gone { ", no longer in the file" } else { "" };
            let host = safe(host);
            let names: Vec<String> = of.iter().map(|i| self.name(*i)).collect();
            let _ = match names.as_slice() {
                [] => writeln!(out, "  {host}{gone}:"),
                [name] => writeln!(out, "  {host} {name}{gone}:"),
                all => {
                    let kind = match subject {
                        Subject::Board => "boards",
                        _ => "repositories",
                    };
                    let n = all.len();
                    let r = writeln!(
                        out,
                        "  {host}, {n} {kind}, {} rules{gone}:",
                        n * lines.len()
                    );
                    list(out, "    ", all);
                    r
                }
            };
            let short = |l: &&&OfMany| !l.harm() && l.text == l.what;
            for l in lines.iter().filter(|l| !short(l)) {
                let _ = writeln!(out, "      - {}", safe(&l.text));
            }
            let short: Vec<String> = lines.iter().filter(short).map(|l| safe(&l.text)).collect();
            if !short.is_empty() {
                list(out, "      ", &short);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::{review, Review};
    use crate::{Changes, Checked};

    /// Made by sekimore-gw's own code: 12 repositories, 3 boards and changes of them.
    fn case(name: &str) -> Forges {
        let all: serde_json::Value =
            serde_json::from_str(include_str!("forges-check.json")).unwrap();
        serde_json::from_value(all[name].clone()).unwrap()
    }

    fn checked(f: Option<Forges>) -> Checked {
        Checked {
            ok: true,
            errors: vec![],
            others_keys: None,
            changes: Some(Changes {
                opens: true,
                forges: f,
                ..Default::default()
            }),
            over_ceiling: None,
            held_back: None,
            approved_error: None,
        }
    }

    fn screen(f: Forges, each: bool) -> Review {
        review(b"", &checked(Some(f)), &[], None, each).unwrap()
    }

    /// The gateway's code at the pinned commit still gives what these tests are made of.
    #[test]
    fn the_test_data_is_what_the_gateway_says() {
        use sekimore_gw_config::request::changes;
        use sekimore_gw_config::rules::{Project, Settings};
        let names = [
            "app", "web", "api", "docs", "infra", "tools", "mobile", "billing", "search", "images",
            "mail", "site",
        ];
        let repos =
            names.map(|n| format!("{{name: organization/{n}, mode: read-write, bases: [main]}}"));
        let boards = [1, 2, 3].map(|i| {
            let all = "project:read, project:update_item, project:add_item";
            format!("{{name: orgs/organization/projects/{i}, permissions: {{allow: [{all}]}}}}")
        });
        let mut allow: Vec<String> = case("twelve")
            .lines
            .iter()
            .map(|l| l.text.clone())
            .collect();
        allow.retain(|p| p.contains(':') && !p.contains(' ') && !p.starts_with("project:"));
        let yml = format!(
            "allow_domains: [github.com, api.github.com]\nforges: [{{host: github.com, permissions: {{allow: [{}]}}, repos: [{}], boards: [{}]}}]\n",
            allow.join(", "),
            repos.join(", "),
            boards.join(", ")
        );
        let p = Project::read(yml.as_bytes(), &[]).unwrap();
        let mut all = changes(None, &p, &Settings::read(b"schema: 1\n").unwrap(), "shop").unwrap();
        all.put_forges_together();
        let all = serde_json::to_value(&all).unwrap();
        let data: serde_json::Value =
            serde_json::from_str(include_str!("forges-check.json")).unwrap();
        assert_eq!(all["forges"], data["twelve"]);
    }

    /// Every line of the gateway's, read back from the groups on the screen.
    fn read_back(text: &str) -> Vec<String> {
        let (mut names, mut out, mut head) = (Vec::new(), Vec::new(), String::new());
        for l in text.lines() {
            let indent = l.len() - l.trim_start().len();
            let items = || l.trim().trim_end_matches(',').split(", ");
            match indent {
                2 => {
                    let l = l.trim().trim_end_matches(':');
                    let l = l.trim_end_matches(", no longer in the file");
                    let mut parts = l.splitn(2, [' ']);
                    head = parts.next().unwrap().trim_end_matches(',').to_string();
                    names.clear();
                    let one = parts.next().filter(|_| !l.contains(", "));
                    names.extend(one.map(|n| format!("{n} ")));
                }
                4 => names.extend(items().map(|n| format!("{n} "))),
                6 => {
                    let own = l.trim().strip_prefix("- ");
                    let says: Vec<&str> = own.map_or_else(|| items().collect(), |o| vec![o]);
                    let of = if names.is_empty() {
                        vec![String::new()]
                    } else {
                        names.clone()
                    };
                    for s in says {
                        out.extend(of.iter().map(|n| format!("{head} {n}{s}")));
                    }
                }
                _ => {}
            }
        }
        out.sort();
        out
    }

    fn one_by_one(f: &Forges) -> Vec<String> {
        let mut out = Vec::new();
        for l in &f.lines {
            let of: Vec<String> = l.of.iter().map(|i| format!("{} ", f.names[*i])).collect();
            let of = if of.is_empty() {
                vec![String::new()]
            } else {
                of
            };
            out.extend(of.iter().map(|n| format!("{} {n}{}", l.host, l.text)));
        }
        out.sort();
        out
    }

    #[test]
    fn a_workspace_of_twelve_fits_a_screen_and_nothing_is_lost() {
        for name in ["one", "twelve", "one of twelve differs"] {
            let f = case(name);
            let r = screen(f.clone(), false);
            assert_eq!(read_back(&r.text), one_by_one(&f), "{name}: {}", r.text);
            assert!(r.text.lines().count() <= 45, "{name}: {}", r.text);
            let all = screen(f.clone(), true);
            assert_eq!(all.count, r.count);
            let lines = all.text.lines().filter(|l| l.starts_with("  "));
            assert_eq!(lines.count(), one_by_one(&f).len(), "{name}");
        }
    }

    #[test]
    fn what_can_do_harm_comes_first_and_each_in_a_line() {
        let r = screen(case("twelve"), false);
        let (harm, rest) = r.text.split_once("\nopens:\n").unwrap();
        assert!(harm.starts_with("opens on a forge, and can do harm:\n"));
        for want in [
            "github.com, 12 repositories, ",
            "\n    organization/api, organization/app, ",
            "\n      - pr:merge",
            "\n      - ci:dispatch",
            "\n      - bases main",
            "\n      - signing: not required",
            "\n      - api api.github.com: the credential goes to github.com and api.github.com",
        ] {
            assert!(harm.contains(want), "{want}: {harm}");
        }
        assert!(
            !rest.contains("pr:merge") && rest.contains("pr:create"),
            "{rest}"
        );
        assert!(rest.contains("github.com, 3 boards, 9 rules:\n"), "{rest}");
        let n = case("twelve").count(OfMany::harm);
        let count = format!("; {n} on a forge can do harm");
        assert!(r.count.ends_with(&count), "{}", r.count);
    }

    #[test]
    fn who_differs_is_not_among_the_others() {
        let r = screen(case("one of twelve differs"), false);
        let merge = r.text.split("- pr:merge").next().unwrap();
        let block = merge.rsplit("github.com, ").next().unwrap();
        assert!(block.starts_with("11 repositories, "), "{}", r.text);
        assert!(!block.contains("organization/infra"), "{block}");
    }

    #[test]
    fn a_change_shows_only_what_is_new_or_gone() {
        for (name, want) in [
            (
                "one may merge now",
                "opens on a forge, and can do harm:\n  github.com organization/infra:\n      - pr:merge\n",
            ),
            (
                "one may not merge any more",
                "closes:\n  github.com organization/infra, no longer in the file:\n      pr:merge\n",
            ),
            (
                "one stops signing",
                "opens on a forge, and can do harm:\n  github.com organization/infra:\n      - signing: not required\n  github.com organization/infra, no longer in the file:\n      - signing required\n",
            ),
        ] {
            assert_eq!(screen(case(name), false).text, want, "{name}");
        }
        let r = screen(Forges::default(), false);
        assert_eq!(r.text, "no rule changes against what was approved\n");
    }

    fn line(weight: &str, text: &str, of: Vec<usize>) -> OfMany {
        let v = serde_json::json!({"host": "git.example", "subject": "repository", "of": of, "text": text,
            "what": "push", "added": true, "effect": "opens", "weight": weight});
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn an_unknown_weight_is_harm_and_no_text_looks_like_the_screen() {
        let f = Forges {
            names: vec!["o/a\n  evil:".into()],
            lines: vec![
                line("mild", "push me/a", vec![0]),
                line("ordinary", "push b\u{1b}[2J, pr:read", vec![0]),
            ],
        };
        let r = screen(f, false);
        assert_eq!(
            r.text,
            "opens on a forge, and can do harm:\n  git.example o/a\\u{a}  evil::\n      - push me/a\nopens:\n  git.example o/a\\u{a}  evil::\n      - push b\\u{1b}[2J, pr:read\n"
        );
    }

    #[test]
    fn a_letter_that_looks_like_another_one_shows_as_such() {
        // a Cyrillic a, and a letter that looks like a space
        for (text, name) in [
            ("m\u{430}in", "o/m\u{430}in"),
            ("main\u{3164}", "o/main\u{3164}"),
        ] {
            let f = Forges {
                names: vec!["o/main".into(), name.into()],
                lines: vec![
                    line("harm", &format!("push {text}"), vec![0, 1]),
                    line("ordinary", &format!("bases {text}"), vec![1]),
                ],
            };
            for each in [false, true] {
                let r = screen(f.clone(), each);
                assert!(r.text.is_ascii(), "{}", r.text);
                let (text, name) = (numbered(text), numbered(name));
                for want in [format!("push {text}"), format!("bases {text}"), name] {
                    assert!(r.text.contains(&want), "{want}: {}", r.text);
                }
            }
        }
    }

    fn numbered(s: &str) -> String {
        s.replace('\u{430}', "\\u{430}")
            .replace('\u{3164}', "\\u{3164}")
    }

    #[test]
    fn a_line_without_a_weight_is_harm() {
        let v = serde_json::json!({"names": ["o/a"], "lines": [{"host": "git.example", "subject": "repository",
            "of": [0], "text": "pr:read", "what": "pr:read", "added": true, "effect": "opens"}]});
        let r = screen(serde_json::from_value(v).unwrap(), false);
        assert!(
            r.text.starts_with("opens on a forge, and can do harm:\n"),
            "{}",
            r.text
        );
        assert!(r.text.ends_with("      - pr:read\n"), "{}", r.text);
        assert!(
            r.count.ends_with("; 1 on a forge can do harm"),
            "{}",
            r.count
        );
    }

    fn refused(f: Option<Forges>) -> String {
        review(b"", &checked(f), &[], None, false).unwrap_err()
    }

    #[test]
    fn an_answer_that_says_nothing_of_forges_is_refused() {
        assert_eq!(
            refused(None),
            "the gateway did not say what changes on forges"
        );
    }

    #[test]
    fn what_opens_by_a_line_that_goes_is_counted_as_such() {
        let r = screen(case("one stops signing"), false);
        assert_eq!(
            r.count,
            "opens 2 (wildcards 0): 1 by new lines, 1 by lines taken out; 2 on a forge can do harm"
        );
    }

    #[test]
    fn an_effect_it_does_not_know_opens_and_patterns_are_wildcards() {
        let v = serde_json::json!({"names": ["o/a", "o/b"], "lines": [{"host": "git.example", "subject": "repository",
            "of": [0, 1], "text": "push me/*", "what": "push", "added": true, "effect": "widens", "weight": "ordinary"}]});
        let r = screen(serde_json::from_value(v).unwrap(), false);
        let start = "opens on a forge, and can do harm:\n  git.example, 2 repositories";
        assert!(r.text.starts_with(start), "{}", r.text);
        assert!(!r.text.contains("changes nothing now"), "{}", r.text);
        assert_eq!(r.count, "opens 2 (wildcards 2); 2 on a forge can do harm");
    }

    #[test]
    fn a_line_about_nothing_refuses_the_answer() {
        for of in [vec![], vec![1]] {
            let f = Forges {
                names: vec!["o/a".into()],
                lines: vec![line("harm", "push x", of)],
            };
            assert!(!f.whole());
            assert_eq!(
                refused(Some(f)),
                "the gateway did not say what changes on forges"
            );
        }
    }

    #[test]
    fn the_most_there_can_be() {
        let names: Vec<String> = (0..1950).map(|i| format!("organization/r{i}")).collect();
        let lines = (0..45).map(|i| line("ordinary", &format!("push x{i}/*"), (0..1950).collect()));
        let f = Forges {
            names,
            lines: lines.collect(),
        };
        let r = screen(f.clone(), false);
        assert_eq!(read_back(&r.text), one_by_one(&f));
        assert!(r.text.lines().count() < 600, "{}", r.text.lines().count());
        assert!(r.text.lines().all(|l| l.len() <= WIDTH));
        assert!(r.count.starts_with("opens 87750 "), "{}", r.count);
    }
}
