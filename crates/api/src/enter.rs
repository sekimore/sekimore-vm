//! A command or a shell in a zone's container: `POST /v1/zones/{zone}/exec` with an
//! [`ExecRequest`]. When it runs, the answer is `101 Switching Protocols`, and the connection then
//! carries the records of `sekimore_vm_proto::enter`: the client's `ToGuest`, the daemon's `ToHost`.
//! When it does not, a 4xx or 5xx status and an [`crate::ErrorBody`].

use serde::{Deserialize, Serialize};

/// The protocol named in the `Upgrade` headers.
pub const UPGRADE: &str = "sekimore-vm-session";

pub fn exec_path(zone: &str) -> String {
    format!("/v1/zones/{zone}/exec")
}

/// The zone of an exec path; whether there is such a zone is not judged here.
pub fn exec_zone(path: &str) -> Option<&str> {
    path.strip_prefix("/v1/zones/")?
        .strip_suffix("/exec")
        .filter(|z| !z.contains('/'))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecRequest {
    /// The program and its arguments, run without a shell. Empty: the login shell.
    pub command: Vec<String>,
    /// As the container's root; without it as its ordinary user.
    #[serde(default)]
    pub root: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tty: Option<TtyRequest>,
    /// Outputs passed on byte for byte. The others are cleaned: what a terminal could be harmed or
    /// fooled with is taken out.
    #[serde(default)]
    pub raw: Raw,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TtyRequest {
    pub rows: u16,
    pub cols: u16,
    /// `TERM`
    pub term: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Raw {
    #[serde(default)]
    pub stdout: bool,
    #[serde(default)]
    pub stderr: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_names_one_zone() {
        assert_eq!(exec_zone(&exec_path("sandbox")), Some("sandbox"));
        for p in [
            "/v1/zones/exec",
            "/v1/zones/a/b/exec",
            "/v1/zones/a",
            "/v1/status",
        ] {
            assert_eq!(exec_zone(p), None, "{p}");
        }
    }

    #[test]
    fn output_is_cleaned_unless_asked_otherwise_and_a_misspelt_field_is_refused() {
        let r: ExecRequest = serde_json::from_str(r#"{"command":["id"]}"#).unwrap();
        assert!(!r.raw.stdout && !r.raw.stderr && !r.root && r.tty.is_none());
        assert!(serde_json::from_str::<ExecRequest>(r#"{"command":[],"rot":true}"#).is_err());
    }
}
