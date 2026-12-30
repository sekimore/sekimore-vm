//! The person's own part of the rules, from the settings file on the host (`config.toml`): the
//! ceiling, and what a project's trusted zone gets or loses on this computer only. It needs no
//! approval. The gateway judges the content; here it only changes its format.
//!
//! ```toml
//! [ceiling]
//! deny_domains = ["gist.example"]        # no project opens these
//!
//! [projects.shop]
//! trusted.add = ["status.example"]
//! trusted.remove = ["pypi.org"]
//!
//! [forges."ghes.example"]                # not for the gateway: who signs in there (`login`)
//! oauth_client_id = "..."
//! scopes = ["repo", "project", "security_events"]
//! ```

use std::io;
use std::path::Path;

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
}

/// How the person signs in to a forge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forge {
    pub oauth_client_id: Option<String>,
    pub scopes: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Ceiling {
    #[serde(default)]
    deny_domains: Vec<String>,
}

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Project {
    #[serde(default)]
    trusted: Trusted,
}

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct Trusted {
    #[serde(default)]
    add: Vec<String>,
    #[serde(default)]
    remove: Vec<String>,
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
    /// There is a file.
    pub there: bool,
}

impl Settings {
    /// The ceiling in a few words; that there is none is said, too.
    pub fn describe(&self, file: &Path) -> String {
        let f = crate::review::safe(&file.display().to_string());
        match (self.ceiling.len(), self.there) {
            (0, true) => format!("no ceiling in {f}"),
            (0, false) => format!("no ceiling: {f} is not there"),
            (n, _) => format!("ceiling: {n} entries of {f}"),
        }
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
    let f: File = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut v = serde_json::to_value(&f).map_err(|e| e.to_string())?;
    v["schema"] = 1.into();
    Ok(Settings {
        // JSON is YAML, which is what the gateway reads
        document: serde_json::to_vec(&v).map_err(|e| e.to_string())?,
        ceiling: f.ceiling.deny_domains,
        removed: f
            .projects
            .into_iter()
            .map(|(n, p)| (n, p.trusted.remove))
            .collect(),
        forges: f.forges,
        there,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ceiling_and_the_projects_reach_the_gateway() {
        let s = parse(
            "[ceiling]\ndeny_domains = [\"gist.example\"]\n[projects.shop]\ntrusted.add = [\"a.example\"]\n[forges.\"ghes.example\"]\noauth_client_id = \"x\"\n",
            true,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&s.document).unwrap();
        assert_eq!(v["schema"], 1);
        // the gateway does not know this section and would refuse it
        assert!(v.get("forges").is_none());
        assert_eq!(
            s.forges["ghes.example"].oauth_client_id.as_deref(),
            Some("x")
        );
        assert_eq!(s.ceiling, ["gist.example"]);
        assert_eq!(v["ceiling"]["deny_domains"][0], "gist.example");
        assert_eq!(v["projects"]["shop"]["trusted"]["add"][0], "a.example");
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
}
