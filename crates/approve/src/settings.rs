//! The person's own part of the rules, from the settings file on the host (`config.toml`): the
//! ceiling, and what a project's trusted zone gets or loses on this computer only. It needs no
//! approval. The gateway judges the content; here it only changes its format.
//!
//! ```toml
//! [ceiling]
//! deny_domains = ["gist.example"]        # no project opens these
//! deny_private = true                    # nor any host at a private address
//!
//! [projects.shop]
//! trusted.add = ["status.example"]
//! trusted.remove = ["pypi.org"]
//!
//! [git_signing]
//! key = "SHA256:..."                     # git in the sandbox can sign with this key of your agent
//!
//! [forges."ghes.example"]                # not for the gateway: who signs in there (`login`)
//! oauth_client_id = "..."
//! scopes = ["repo", "project", "security_events"]
//!
//! [proxy]                                # not for the gateway here: the daemon tells it
//! url = "http://proxy.example:8080"
//! ```
//!
//! What else is in it is passed over here: `[projects.<name>.folders]`.

use std::io;
use std::path::Path;

use sekimore_gw_signing::Fingerprint;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    ceiling: Ceiling,
    /// The VMs' sizes: the runtime's, not for the gateway.
    #[serde(default, skip_serializing)]
    #[allow(dead_code)]
    vm: serde::de::IgnoredAny,
    #[serde(default)]
    projects: std::collections::BTreeMap<String, Project>,
    #[serde(default, skip_serializing)]
    forges: std::collections::BTreeMap<String, Forge>,
    /// The daemon reads and checks it.
    #[serde(default, skip_serializing)]
    proxy: Option<serde::de::IgnoredAny>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    git_signing: Option<GitSigning>,
}

/// How the person signs in to a forge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forge {
    pub oauth_client_id: Option<String>,
    pub scopes: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GitSigning {
    key: Key,
}

/// Read here, so that a mistake is reported with its line.
#[derive(Deserialize, Serialize)]
#[serde(try_from = "String")]
struct Key(String);

impl TryFrom<String> for Key {
    type Error = String;
    fn try_from(s: String) -> Result<Key, String> {
        match Fingerprint::parse(&s) {
            Ok(_) => Ok(Key(s)),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Ceiling {
    #[serde(default)]
    deny_domains: Vec<String>,
    /// Said only when set: a gateway that does not know it would refuse the document.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    deny_private: bool,
}

/// How the ceiling on every private address is named among its entries.
const PRIVATE: &str = "hosts at private addresses";

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Project {
    #[serde(default)]
    trusted: Trusted,
    /// The person's, too, and nothing the gateway knows of: the daemon reads and checks them.
    #[serde(default, rename = "folders", skip_serializing)]
    _folders: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Trusted {
    #[serde(default)]
    add: Vec<Added>,
    #[serde(default)]
    remove: Vec<String>,
}

/// A name, or a host at a private address.
#[derive(Deserialize, Serialize)]
#[serde(
    untagged,
    expecting = "a name, or { host = \"...\", range = \"...\" } and perhaps ports = [22, 443]"
)]
enum Added {
    Name(String),
    Private(Private),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Private {
    host: String,
    range: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ports: Option<Vec<u16>>,
}

/// The person's settings, read once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// For the gateway.
    pub document: Vec<u8>,
    /// What no project opens.
    pub ceiling: Vec<String>,
    /// What a project's trusted zone does not get on this computer.
    removed: std::collections::BTreeMap<String, Vec<String>>,
    /// By the forge's host.
    pub forges: std::collections::BTreeMap<String, Forge>,
    /// The fingerprint of the key that git in a sandbox can sign with.
    pub signing_key: Option<String>,
    /// All goes out through an upstream proxy.
    pub proxy: bool,
    /// There is a file.
    pub there: bool,
}

impl Settings {
    /// The ceiling and the key for signatures in a few words; that there is no ceiling is said, too.
    pub fn describe(&self, file: &Path) -> String {
        let f = crate::review::safe(&file.display().to_string());
        let mut s = match (self.ceiling.len(), self.there) {
            (0, true) => format!("no ceiling in {f}"),
            (0, false) => format!("no ceiling: {f} is not there"),
            (n, _) => format!("ceiling: {n} entries of {f}"),
        };
        if let Some(k) = &self.signing_key {
            s += &format!("; git_signing: key {k}");
        }
        s
    }

    /// Everything here that keeps something of `project` closed.
    pub fn limits(&self, project: &str) -> Vec<String> {
        let trusted = self.removed.get(project).into_iter().flatten();
        self.ceiling
            .iter()
            .cloned()
            .chain(trusted.map(|e| format!("{e} (trusted)")))
            .collect()
    }
}

/// No file is no settings; a file with a mistake is an error, so a ceiling is never left out
/// unseen.
pub fn load(file: &Path) -> Result<Settings, String> {
    let (text, there) = match std::fs::read_to_string(file) {
        Ok(t) => (t, true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (String::new(), false),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    parse(&text, there).map_err(|e| format!("{}: {}", file.display(), e.trim_end()))
}

fn parse(text: &str, there: bool) -> Result<Settings, String> {
    let f: File = toml::from_str(text).map_err(|e| {
        // without the line itself, which toml would show: there can be a password in it
        let at = e.span().map_or(0, |s| s.start);
        let line = text.bytes().take(at).filter(|b| *b == b'\n').count() + 1;
        format!("line {line}: {}", e.message())
    })?;
    let mut v = serde_json::to_value(&f).map_err(|e| e.to_string())?;
    v["schema"] = 1.into();
    let mut ceiling = f.ceiling.deny_domains;
    if f.ceiling.deny_private {
        ceiling.push(PRIVATE.into());
    }
    Ok(Settings {
        // JSON is YAML, which is what the gateway reads
        document: serde_json::to_vec(&v).map_err(|e| e.to_string())?,
        ceiling,
        removed: f
            .projects
            .into_iter()
            .map(|(n, p)| (n, p.trusted.remove))
            .collect(),
        forges: f.forges,
        signing_key: f.git_signing.map(|g| g.key.0),
        proxy: f.proxy.is_some(),
        there,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ceiling_and_the_projects_reach_the_gateway() {
        let s = parse(
            "[ceiling]\ndeny_domains = [\"gist.example\"]\n[projects.shop]\ntrusted.add = [\"a.example\"]\n\
             [projects.shop.folders.work]\nhost = \"~/shop\"\n\
             [forges.\"ghes.example\"]\noauth_client_id = \"x\"\n\
             [proxy]\nurl = \"http://proxy.example:8080\"\n",
            true,
        )
        .unwrap();
        assert!(s.proxy);
        let v: serde_json::Value = serde_json::from_slice(&s.document).unwrap();
        assert_eq!(v["schema"], 1);
        // the gateway does not know this section and would refuse it
        assert!(v.get("forges").is_none() && v.get("proxy").is_none(), "{v}");
        assert_eq!(
            s.forges["ghes.example"].oauth_client_id.as_deref(),
            Some("x")
        );
        assert_eq!(s.ceiling, ["gist.example"]);
        assert_eq!(v["ceiling"]["deny_domains"][0], "gist.example");
        assert_eq!(v["projects"]["shop"]["trusted"]["add"][0], "a.example");
        assert!(v["projects"]["shop"].get("folders").is_none(), "{v}");
    }

    #[test]
    fn private_addresses_under_the_ceiling_and_for_the_trusted_zone() {
        let of = |t: &str| {
            let s = parse(t, true).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&s.document).unwrap();
            (s, v)
        };
        let (s, v) = of("[ceiling]\ndeny_private = true\n[projects.shop]\ntrusted.add = [\"a.example\", { host = \"db.example\", range = \"10.20.0.0/16\" }]\n");
        assert_eq!(v["ceiling"]["deny_private"], true);
        // so that its going away closes, as with a name
        assert_eq!(s.limits("shop"), [PRIVATE]);
        assert_eq!(
            v["projects"]["shop"]["trusted"]["add"],
            serde_json::json!(["a.example", {"host": "db.example", "range": "10.20.0.0/16"}])
        );
        let (s, v) = of("[ceiling]\ndeny_private = false\n");
        assert!(s.ceiling.is_empty() && v["ceiling"].get("deny_private").is_none());
        for bad in [
            "{ host = \"db.example\" }",
            "{ host = \"a.example\", range = \"10.2.0.0/16\", port = 22 }",
            "1",
        ] {
            let e = parse(&format!("\n[projects.shop]\ntrusted.add = [{bad}]\n"), true);
            let e = e.err().unwrap();
            assert!(e.contains("line 3") && e.contains("range = "), "{bad}: {e}");
        }
    }

    #[test]
    fn folders_and_forges_in_one_file_let_no_misspelled_key_through() {
        const BOTH: &str = "[projects.shop.folders.work]\nhost = \"~/shop\"\n\
                            [forges.\"ghes.example\"]\noauth_client_id = \"x\"\n";
        assert!(parse(BOTH, true).is_ok());
        for bad in [
            "client_id = \"y\"\n",
            "[projects.shop.folder.work]\n",
            "[folders.work]\n",
            "[forge.\"ghes.example\"]\n",
        ] {
            let e = parse(&format!("{BOTH}{bad}"), true).unwrap_err();
            assert!(e.contains("unknown field"), "{bad}: {e}");
        }
    }

    #[test]
    fn a_misspelled_ceiling_is_an_error_with_its_line() {
        for bad in [
            "\n[celing]\ndeny_domains = []\n",
            "\n[ceiling]\ndeny_domain = []\n",
        ] {
            let e = parse(bad, true).unwrap_err();
            assert!(e.contains("line 2") || e.contains("line 3"), "{e}");
        }
    }

    #[test]
    fn a_mistake_does_not_show_what_is_in_the_file() {
        for bad in [
            "[proxy]\nurl = \"http://gw:hunter2@proxy.example:8080\n",
            "\nproxy = http://gw:hunter2@proxy.example:8080\n",
            "[proxy]\nurl = \"http://gw:hunter2@proxy.example:8080\" x\n",
        ] {
            let e = parse(bad, true).unwrap_err();
            assert!(e.contains("line 2") && !e.contains("hunter2"), "{e}");
        }
    }

    #[test]
    fn no_file_is_no_settings() {
        let f = Path::new("/nonexistent/config.toml");
        let s = load(f).unwrap();
        assert_eq!(
            s.describe(f),
            "no ceiling: /nonexistent/config.toml is not there"
        );
        let v: serde_json::Value = serde_json::from_slice(&s.document).unwrap();
        assert_eq!(v["ceiling"]["deny_domains"], serde_json::json!([]));
    }

    #[test]
    fn the_signing_key_reaches_the_gateway_only_if_there_is_one() {
        const KEY: &str = "SHA256:eomEJOdcUphRs8qyRec1VM8LWI4HNJSgtt4BzZOoi1k";
        let of = |t: &str| -> serde_json::Value {
            serde_json::from_slice(&parse(t, true).unwrap().document).unwrap()
        };
        let v = of(&format!("[git_signing]\nkey = \"{KEY}\"\n"));
        assert_eq!(v["git_signing"], serde_json::json!({ "key": KEY }));
        // a gateway that does not know it would refuse the document
        assert!(of("[ceiling]\n").get("git_signing").is_none());
        for bad in ["key = \"SHA256:x\"", "key = 1", "keys = \"x\""] {
            let e = parse(&format!("\n[git_signing]\n{bad}\n"), true).unwrap_err();
            assert!(e.contains("line 3"), "{bad}: {e}");
        }
    }
}
