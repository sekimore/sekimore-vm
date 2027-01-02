//! The first clone of a project: which URLs it takes, and the temporary rule that opens their host
//! for the trusted zone while git fetches. Nothing is approved yet then, and the repository is read
//! in the zone VM, never by the host's git.
//!
//! The rule is a `config.yml` of one `trusted.add` entry, the URL's host. It goes to the gateway as
//! any approved copy does, signed by the approval key, but is never kept in the approval store: a
//! person typed the URL, and nothing else is open by it.

use sekimore_gw_core::normalize_host;
use serde_json::{json, Value};

/// Longer than any sensible URL of a repository.
pub const URL_MAX: usize = 2048;

/// A URL that can be cloned: https, to a DNS name, on port 443.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Https {
    /// Lower case, as the gateway's rules have it.
    pub host: String,
    /// The URL git is given: `https://<host><path>`, without the port.
    pub url: String,
}

/// Why a URL is not taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// `url`, or `ssh` for an ssh URL of a name that could be cloned over https.
    pub reason: &'static str,
    pub error: String,
    /// For `ssh`: the same repository over https, if the path reads as one.
    pub https: Option<String>,
}

fn url_err(error: impl Into<String>) -> Refused {
    Refused {
        reason: "url",
        error: error.into(),
        https: None,
    }
}

/// A DNS name with a dot, as the gateway reads it; no address, no single label (a host of the
/// person's own network needs `allow_private`, which a clone does not open).
fn name(host: &str) -> Option<String> {
    normalize_host(host).filter(|h| h.contains('.') && !host.ends_with('.') && !ends_in_number(h))
}

/// A last label that is a number, in decimal or `0x` hex: an address as a URL reader (and git's
/// resolver) takes it, `0x7f.0x1` or `127.1`. No top-level domain is one.
fn ends_in_number(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or(host);
    let hex = last.strip_prefix("0x").or_else(|| last.strip_prefix("0X"));
    match hex {
        Some(h) => h.bytes().all(|b| b.is_ascii_hexdigit()),
        None => !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()),
    }
}

/// The path of a URL: from its `/`, at least one name, no `..`, `\`, `?` or `#`.
fn path_ok(path: &str) -> Result<(), Refused> {
    if !path.starts_with('/') || path.trim_matches('/').is_empty() {
        return Err(url_err("no repository in the URL: https://<host>/<path>"));
    }
    if path.contains(['?', '#']) {
        return Err(url_err("a query or fragment in the URL: leave it out"));
    }
    if path.contains('\\') || path.split('/').any(|s| s == "." || s == "..") {
        return Err(url_err("\\, . or .. in the path"));
    }
    Ok(())
}

/// Reads a URL as a person typed it. Only what [`Https`] describes is taken.
pub fn parse(url: &str) -> Result<Https, Refused> {
    if url.is_empty() || url.len() > URL_MAX {
        return Err(url_err(format!("a URL of 1 to {URL_MAX} characters")));
    }
    if url.starts_with('-') {
        return Err(url_err("a URL does not start with -"));
    }
    if !url.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(url_err(
            "spaces, control or non-ASCII characters in the URL",
        ));
    }
    if url.contains("::") {
        return Err(url_err("only https URLs: no <transport>:: forms"));
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return scp_like(url);
    };
    let scheme = scheme.to_ascii_lowercase();
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    match scheme.as_str() {
        "https" => {}
        "ssh" | "git+ssh" | "ssh+git" => {
            let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            let host = host.split_once(':').map_or(host, |(h, _)| h);
            return Err(ssh(host, path));
        }
        "http" => return Err(url_err("http is not encrypted: use https")),
        _ => return Err(url_err("only https URLs")),
    }
    if authority.contains('@') {
        return Err(url_err("a user or password in the URL: leave it out"));
    }
    let host = match authority.rsplit_once(':') {
        Some((h, "443")) => h,
        Some(_) => {
            return Err(url_err(
                "only port 443: the rule opens nothing else for https",
            ))
        }
        None => authority,
    };
    if host.starts_with('[') {
        return Err(url_err("an address in place of a name"));
    }
    let Some(host) = name(host) else {
        return Err(url_err(
            "not a host name with a dot (an address or a name of your own network is not opened)",
        ));
    };
    path_ok(path)?;
    Ok(Https {
        url: format!("https://{host}{path}"),
        host,
    })
}

/// `[user@]host:path`, as git reads a URL without `://` and with a colon before any slash.
fn scp_like(url: &str) -> Result<Https, Refused> {
    let colon = url.find(':');
    let slash = url.find('/');
    match (colon, slash) {
        (Some(c), s) if s.is_none_or(|s| c < s) => {
            let (who, path) = url.split_at(c);
            let host = who.rsplit_once('@').map_or(who, |(_, h)| h);
            match name(host) {
                Some(_) => Err(ssh(
                    host,
                    &format!("/{}", path[1..].trim_start_matches('/')),
                )),
                None => Err(url_err("only https URLs")),
            }
        }
        _ => Err(url_err("not a URL: a local path is not cloned")),
    }
}

/// No key may be in a zone, so ssh cannot sign in: the https form of the same repository, if there
/// is one.
fn ssh(host: &str, path: &str) -> Refused {
    let https = name(host).and_then(|h| {
        let p = path.trim_start_matches('/');
        // a path of a user's home (`~me/r`) is no path of the web server
        (!p.starts_with('~')).then(|| format!("https://{h}/{p}"))
    });
    let https = https.filter(|u| parse(u).is_ok());
    Refused {
        reason: "ssh",
        error: match &https {
            Some(u) => format!("ssh needs a key, and no key may be in a zone: clone {u}"),
            None => "ssh needs a key, and no key may be in a zone: use the https URL".into(),
        },
        https,
    }
}

/// The temporary rule: the host, for the trusted zone only.
pub fn rule(host: &str) -> Vec<u8> {
    format!("trusted:\n  add: [\"{host}\"]\n").into_bytes()
}

/// The person's settings for the gateway, with only what keeps something closed: the ceiling, and
/// what the host config takes out of this project's trusted zone. What it adds to trusted and the
/// signing key do not count while a clone runs.
pub fn settings(document: &[u8], project: &str) -> Result<Vec<u8>, String> {
    let v: Value = serde_json::from_slice(document).map_err(|e| e.to_string())?;
    let mut out = json!({"schema": 1});
    if let Some(c) = v.get("ceiling").filter(|c| !c.is_null()) {
        out["ceiling"] = c.clone();
    }
    let remove = &v["projects"][project]["trusted"]["remove"];
    if remove.as_array().is_some_and(|r| !r.is_empty()) {
        out["projects"] = json!({ project: {"trusted": {"add": [], "remove": remove}} });
    }
    serde_json::to_vec(&out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(u: &str) -> Https {
        parse(u).unwrap_or_else(|e| panic!("{u}: {e:?}"))
    }

    #[test]
    fn https_urls_of_a_name() {
        let h = ok("https://github.com/org/app.git");
        assert_eq!(
            (h.host.as_str(), h.url.as_str()),
            ("github.com", "https://github.com/org/app.git")
        );
        let h = ok("HTTPS://Git.Example.COM:443/group/sub/app");
        assert_eq!(h.host, "git.example.com");
        assert_eq!(h.url, "https://git.example.com/group/sub/app");
        assert_eq!(ok("https://git.example/a/").url, "https://git.example/a/");
        // numbers are names below a top-level domain
        assert_eq!(ok("https://123.0x1.example/a").host, "123.0x1.example");
    }

    #[test]
    fn everything_else_is_refused_before_anything_opens() {
        for u in [
            "",
            "-uhttps://git.example/a",
            "--upload-pack=touch /tmp/x",
            "https://git.example/a b",
            "https://git.example/a\n",
            "https://gít.example/a",
            "ext::sh -c touch% /tmp/x",
            "fd::3",
            "https::git.example/a",
            "file:///etc",
            "/srv/repo",
            "./repo",
            "repo",
            "http://git.example/a",
            "git://git.example/a",
            "ftp://git.example/a",
            "https://me@git.example/a",
            "https://me:pw@git.example/a",
            "https://git.example:8443/a",
            "https://git.example:/a",
            "https://10.0.0.1/a",
            "https://[::1]/a",
            "https://localhost/a",
            "https://git.example./a",
            "https://git.example",
            "https://git.example/",
            "https://git.example//",
            "https://git.example/a?x=1",
            "https://git.example/a#b",
            "https://git.example/a/../b",
            "https://git.example/a\\b",
            "https://-x.example/a",
            "https://1.2.3/a",
            "https://0x7f.0x1/a",
            "https://0X7F.0X1/a",
            "https://127.1/a",
            "https://git.example.0x/a",
            "https://a.b.017/a",
        ] {
            let e = parse(u).expect_err(u);
            assert_eq!(e.reason, "url", "{u}: {e:?}");
            assert!(!e.error.is_empty());
        }
        assert!(parse(&format!("https://git.example/{}", "a".repeat(URL_MAX))).is_err());
    }

    #[test]
    fn ssh_urls_are_told_their_https_form() {
        for (u, https) in [
            (
                "git@github.com:org/app.git",
                Some("https://github.com/org/app.git"),
            ),
            (
                "ssh://git@git.example:2222/org/app",
                Some("https://git.example/org/app"),
            ),
            (
                "git+ssh://git.example/org/app",
                Some("https://git.example/org/app"),
            ),
            ("git.example:/srv/app", Some("https://git.example/srv/app")),
            ("ssh://git.example/~me/app", None),
            ("ssh://10.0.0.1/app", None),
            ("git@github.com:", None),
        ] {
            let e = parse(u).expect_err(u);
            assert_eq!((e.reason, e.https.as_deref()), ("ssh", https), "{u}");
        }
        // a colon after a slash is a local path, and a single label is no host of the internet
        assert_eq!(parse("a/b:c").unwrap_err().reason, "url");
        assert_eq!(parse("me@box:app").unwrap_err().reason, "url");
    }

    #[test]
    fn the_rule_opens_the_host_for_trusted_alone_within_the_ceiling() {
        let s = br#"{"schema":1,"ceiling":{"deny_domains":["gist.example"],"deny_private":false},
            "projects":{"shop":{"trusted":{"add":["more.example"],"remove":["pypi.org"]}},
                        "other":{"trusted":{"add":["x.example"],"remove":[]}}},
            "git_signing":{"key":"SHA256:abc"}}"#;
        let mine = settings(s, "shop").unwrap();
        let v: Value = serde_json::from_slice(&mine).unwrap();
        assert_eq!(
            v,
            json!({"schema": 1, "ceiling": {"deny_domains": ["gist.example"], "deny_private": false},
                   "projects": {"shop": {"trusted": {"add": [], "remove": ["pypi.org"]}}}})
        );
        // as the gateway reads them
        let v = crate::versions::check_here(&rule("github.com"), None, &mine, "shop", &[]).unwrap();
        assert_eq!(v["ok"], true, "{v}");
        let added = v["changes"]["added"].as_array().unwrap();
        assert_eq!(added.len(), 1, "{v}");
        assert_eq!(
            (&added[0]["key"], &added[0]["entry"], &added[0]["effect"]),
            (&json!("trusted.add"), &json!("github.com"), &json!("opens"))
        );
        assert_eq!(v["over_ceiling"], json!([]), "{v}");
        // the ceiling still holds
        let v =
            crate::versions::check_here(&rule("gist.example"), None, &mine, "shop", &[]).unwrap();
        assert_eq!(v["over_ceiling"][0]["entry"], "gist.example", "{v}");
        // nothing set: nothing but the rule
        let none = settings(br#"{"schema":1}"#, "shop").unwrap();
        assert_eq!(none, br#"{"schema":1}"#);
        let v = crate::versions::check_here(&rule("git.example"), None, &none, "x", &[]).unwrap();
        assert_eq!(v["ok"], true, "{v}");
    }
}
