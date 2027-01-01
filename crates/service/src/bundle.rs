//! What a zone's container gets from the gateway (`GET /v1/tenants/<zone>/bundle`): from the gw VM
//! to the agent in the zone VM. The gateway wrote it, so nothing of it is believed: it is read
//! within bounds here, and the agent looks again before it writes ([`sekimore_vm_proto::files`]).

use std::io::Write;
use std::net::Shutdown;
use std::time::{Duration, Instant};

use base64::prelude::{Engine, BASE64_STANDARD};
use sekimore_vm_proto::enter::{ToHost, Zone, GATEWAY_VARS, MODEL_VARS};
use sekimore_vm_proto::files::{File, Set, BYTES_MAX};
use serde::Deserialize;

use crate::host::Deadline;
use crate::sock::Stream;
use crate::term::one_line;

/// The longest answer of the gateway: the most bytes of files as base64, and their frame.
pub const ANSWER_MAX: usize = BYTES_MAX / 3 * 4 + (64 << 10);
/// Where the bundle's own settings say its files are.
const FOLDER: &str = "/opt/sekimore/gateway";
/// To send it, and for the container to take it in: more than the agent gives that.
const TIME: Duration = Duration::from_secs(120);

#[derive(Deserialize)]
struct Bundle {
    format: u32,
    name: String,
    folder: String,
    files: Vec<BundleFile>,
    #[serde(default)]
    env: Vec<Var>,
    program: Option<Program>,
}

#[derive(Deserialize)]
struct BundleFile {
    path: String,
    mode: String,
    content_base64: String,
}

#[derive(Deserialize)]
struct Var {
    name: String,
    value: String,
}

#[derive(Deserialize)]
struct Program {
    arch: String,
}

/// The gateway's answer for `zone` as the set to hand over.
pub fn read(zone: Zone, answer: &[u8]) -> Result<Set, String> {
    let b: Bundle = serde_json::from_slice(answer)
        .map_err(|e| format!("not a bundle this version knows: {e}"))?;
    if b.format != 1 {
        return Err(format!("format {}, and this version knows 1", b.format));
    }
    if b.name != zone.as_str() {
        return Err("it is for another zone".into());
    }
    if b.folder != FOLDER {
        return Err(format!("its files are not for {FOLDER}"));
    }
    let arch = match b.program.as_ref().map(|p| p.arch.as_str()) {
        None => "",
        Some("amd64") => "x86_64",
        Some("arm64") => "aarch64",
        Some(_) => return Err("its program is for an unknown processor".into()),
    };
    let mut files = Vec::new();
    for f in b.files {
        files.push(File {
            program: match f.mode.as_str() {
                "0444" => false,
                "0555" => true,
                _ => return Err("a file's mode is neither 0444 nor 0555".into()),
            },
            bytes: BASE64_STANDARD
                .decode(&f.content_base64)
                .map_err(|_| "a file is not base64".to_string())?,
            name: f.path,
        });
    }
    // by its name here: the gateway and this version do not fit, and the person has to know why
    // those of the models are the host's to add ([`crate::credentials`])
    let theirs = |n: &str| GATEWAY_VARS.contains(&n) && !MODEL_VARS.contains(&n);
    if let Some(v) = b.env.iter().find(|v| !theirs(&v.name)) {
        return Err(format!("it may not set the variable {}", one_line(&v.name)));
    }
    let set = Set {
        zone,
        arch: arch.into(),
        files,
        env: b.env.into_iter().map(|v| (v.name, v.value)).collect(),
    };
    set.check()?;
    Ok(set)
}

/// A zone without rules has nothing.
pub fn none(zone: Zone) -> Set {
    Set {
        zone,
        arch: String::new(),
        files: vec![],
        env: vec![],
    }
}

/// Sends it over a new connection to the zone VM's control port; returns once the container has it.
pub fn hand_over(mut guest: Stream, set: &Set) -> Result<(), String> {
    let silent = |e: String| format!("the zone VM does not answer: {e}");
    let bytes = set.encode().map_err(|e| e.to_string())?;
    let mut d = Deadline {
        s: &mut guest,
        end: Instant::now() + TIME,
    };
    // an agent that refuses it early closes: its answer says more than the write's error
    let sent = d.write_all(&bytes);
    let said = match (ToHost::read(&mut d), sent) {
        (Ok(Some(ToHost::Exit(0))), _) => Ok(()),
        (Ok(Some(ToHost::Failed(m))), _) => Err(one_line(&m)),
        (Ok(Some(_)), _) => Err("the zone VM's agent did not say whether it took them".into()),
        (_, Err(e)) => Err(silent(e.to_string())),
        (Ok(None), _) => Err(silent("it closed the connection".into())),
        (Err(e), _) => Err(silent(e.to_string())),
    };
    let _ = guest.shutdown(Shutdown::Both);
    said
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn good() -> Value {
        json!({
            "format": 1, "name": "sandbox", "instance": "x", "folder": FOLDER, "later": {},
            "files": [
                {"path": "ca.crt", "mode": "0444", "content_base64": "UEVN"},
                {"path": "sekimore", "mode": "0555", "content_base64": "AAH/"},
            ],
            "env": [{"name": "GIT_CONFIG_PARAMETERS", "value": "'a.b=c'"}],
            "program": {"path": "sekimore", "arch": "arm64", "version": "0.5.0"},
        })
    }

    fn of(v: &Value) -> Result<Set, String> {
        read(Zone::Sandbox, v.to_string().as_bytes())
    }

    #[test]
    fn a_bundle_becomes_a_set() {
        let s = of(&good()).unwrap();
        assert_eq!((s.arch.as_str(), s.env.len()), ("aarch64", 1));
        let f: Vec<_> = s
            .files
            .iter()
            .map(|f| (f.name.as_str(), f.program, f.bytes.as_slice()))
            .collect();
        assert_eq!(
            f,
            [
                ("ca.crt", false, &b"PEM"[..]),
                ("sekimore", true, &[0, 1, 255])
            ]
        );
        // of a gateway before the program was in it
        let mut old = good();
        old.as_object_mut().unwrap().remove("program");
        old["files"].as_array_mut().unwrap().pop();
        assert_eq!(of(&old).unwrap().arch, "");
    }

    #[test]
    fn what_a_hostile_gateway_sends_is_refused_with_a_reason() {
        let with = |at: &str, to: Value| {
            let mut v = good();
            *v.pointer_mut(at).unwrap() = to;
            v
        };
        for (v, why) in [
            (json!({}), "not a bundle"),
            (with("/format", json!(2)), "format 2"),
            (with("/name", json!("trusted")), "another zone"),
            (with("/folder", json!("/etc")), "not for /opt"),
            (
                with("/program/arch", json!("\u{1b}[2J")),
                "unknown processor",
            ),
            (with("/program", Value::Null), "without its processor"),
            (with("/files/0/path", json!("../ca.crt")), "not allowed"),
            (with("/files/0/path", json!("sekimore")), "twice"),
            (with("/files/0/mode", json!("4755")), "neither"),
            (with("/files/0/content_base64", json!("*")), "not base64"),
            (
                with("/env/0/name", json!("LD_PRELOAD")),
                "not set the variable LD_PRELOAD",
            ),
            // the host's to give, for the credentials it approved
            (
                with("/env/0/name", json!("ANTHROPIC_API_KEY")),
                "not set the variable ANTHROPIC_API_KEY",
            ),
            (with("/env/0/value", json!("a\nB=1")), "not allowed"),
            (
                with("/files", json!(vec![good()["files"][0].clone(); 17])),
                "too many",
            ),
        ] {
            let e = of(&v).unwrap_err();
            assert!(e.contains(why), "{why}: {e}");
            assert!(!e.contains(char::is_control), "{e:?}");
        }
        assert!(read(Zone::Sandbox, b"<html>").is_err());
    }
}
