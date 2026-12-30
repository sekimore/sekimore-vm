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
//! ```

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    ceiling: Ceiling,
    #[serde(default)]
    projects: std::collections::BTreeMap<String, Project>,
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

/// The document for the gateway. No file is no settings; a file with a mistake is an error, so a
/// ceiling is never left out unseen.
pub fn load(file: &Path) -> Result<Vec<u8>, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    document(&text).map_err(|e| format!("{}: {}", file.display(), e.trim_end()))
}

fn document(text: &str) -> Result<Vec<u8>, String> {
    let f: File = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut v = serde_json::to_value(&f).map_err(|e| e.to_string())?;
    v["schema"] = 1.into();
    // JSON is YAML, which is what the gateway reads
    serde_json::to_vec(&v).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ceiling_and_the_projects_reach_the_gateway() {
        let d = document(
            "[ceiling]\ndeny_domains = [\"gist.example\"]\n[projects.shop]\ntrusted.add = [\"a.example\"]\n",
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&d).unwrap();
        assert_eq!(v["schema"], 1);
        assert_eq!(v["ceiling"]["deny_domains"][0], "gist.example");
        assert_eq!(v["projects"]["shop"]["trusted"]["add"][0], "a.example");
    }

    #[test]
    fn a_misspelled_ceiling_is_an_error_with_its_line() {
        for bad in [
            "\n[celing]\ndeny_domains = []\n",
            "\n[ceiling]\ndeny_domain = []\n",
        ] {
            let e = document(bad).unwrap_err();
            assert!(e.contains("line 2") || e.contains("line 3"), "{e}");
        }
    }

    #[test]
    fn no_file_is_no_settings() {
        let d = load(Path::new("/nonexistent/config.toml")).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&d).unwrap();
        assert_eq!(v["ceiling"]["deny_domains"], serde_json::json!([]));
    }
}
