//! `sekimore-vm credentials`: the values of the credentials for model providers that the approved
//! rules name (`model_credentials:`). The daemon keeps them in memory only and gives them to the
//! gateway; the zones have placeholders. A value is never an argument: it comes from stdin or is
//! typed, or it is read from an AWS profile on this host.

use std::io::IsTerminal;
use std::process::ExitCode;

use base64::prelude::{Engine, BASE64_STANDARD};
use sekimore_vm_api::{
    ClearCredential, CredentialStatus, ErrorBody, SetCredential, PATH_CREDENTIALS,
    PATH_CREDENTIALS_CLEAR, PATH_CREDENTIALS_SET,
};
use sekimore_vm_approve::review::safe;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::credentials::{REFUSED, VALUE_MAX};
use sekimore_vm_service::daemon;
use zeroize::Zeroizing;

use crate::approve::Rest;
use crate::proxy::{line, typed};
use crate::{fail, render};

pub const USAGE: &str =
    "       sekimore-vm credentials set <name> [--profile <AWS profile>] [--expires <n>m|h|d]
       sekimore-vm credentials clear <name>
       sekimore-vm credentials ls [--json]";

fn usage() -> ExitCode {
    eprintln!("usage:\n{USAGE}");
    ExitCode::from(2)
}

pub fn main(paths: &Paths, args: &[String]) -> ExitCode {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match args[..] {
        ["ls"] => ls(paths, false),
        ["ls", "--json"] => ls(paths, true),
        ["clear", name] if !name.starts_with('-') => clear(paths, name),
        ["set", name, ref rest @ ..] if !name.starts_with('-') => match flags(rest) {
            Some((profile, expires)) => set(paths, name, profile, expires),
            // a value among the arguments, too: it would be in the shell's history
            None => return usage(),
        },
        _ => return usage(),
    };
    match r {
        Ok(code) => code,
        Err(e) => fail("credentials", e),
    }
}

/// `--profile <p>` and `--expires <d>`, each at most once, and nothing else.
fn flags<'a>(rest: &[&'a str]) -> Option<(Option<&'a str>, Option<&'a str>)> {
    let (mut profile, mut expires) = (None, None);
    let mut it = rest.iter();
    while let Some(f) = it.next() {
        let slot = match *f {
            "--profile" => &mut profile,
            "--expires" => &mut expires,
            _ => return None,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(*it.next()?);
    }
    Some((profile, expires))
}

/// `30m`, `8h`, `7d`: seconds.
fn duration(s: &str) -> Option<u64> {
    let (n, unit) = s.split_at(s.len().checked_sub(1)?);
    let n: u64 = n.parse().ok().filter(|n| *n > 0)?;
    n.checked_mul(match unit {
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => return None,
    })
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn running(paths: &Paths) -> Result<(), String> {
    match daemon::running(paths) {
        true => Ok(()),
        false => Err("no daemon runs, and the values are kept only while it does: run up".into()),
    }
}

fn set(
    paths: &Paths,
    name: &str,
    profile: Option<&str>,
    expires: Option<&str>,
) -> Result<ExitCode, String> {
    let expires_unix = match expires {
        None => None,
        Some(e) => Some(
            now_unix() + duration(e).ok_or("--expires: a number with m, h or d, as in 8h or 7d")?,
        ),
    };
    running(paths)?;
    // before a value is typed for nothing
    let row = rows(paths)?
        .into_iter()
        .find(|r| r.name == name && !r.zones.is_empty());
    match (row, profile) {
        (None, _) => {
            return Err(format!(
                "the approved rules have no model credential {}: approve rules that name it first",
                safe(name)
            ))
        }
        (Some(r), None) if r.kind == "aws-sigv4" => {
            return Err(format!(
                "{} is an AWS credential: --profile <name of an AWS profile on this host>",
                safe(name)
            ))
        }
        _ => {}
    }
    let value_base64 = match profile {
        Some(_) => None,
        None => {
            // a crash while the value is in memory writes no file with it
            sekimore_vm_service::sys::no_core_dumps().map_err(|e| format!("no core dumps: {e}"))?;
            let v = match std::io::stdin().is_terminal() {
                true => {
                    let v = typed(&format!("value of {name}: "), VALUE_MAX + 2);
                    println!();
                    v?
                }
                false => line(&mut std::io::stdin().lock(), VALUE_MAX + 2)?,
            };
            if v.is_empty() {
                return Err("no value, nothing changed".into());
            }
            Some(Zeroizing::new(BASE64_STANDARD.encode(&*v)))
        }
    };
    let set = SetCredential {
        name: name.into(),
        value_base64,
        profile: profile.map(str::to_string),
        expires_unix,
    };
    // in memory that is wiped: with room from the start, so it does not move
    let mut body = Zeroizing::new(Vec::with_capacity(2 * VALUE_MAX + 1024));
    serde_json::to_writer(&mut *body, &set).map_err(|e| e.to_string())?;
    drop(set);
    // the daemon reads a profile (up to a minute, twice for access keys) and asks the gateway
    let r = daemon::request(
        paths,
        "POST",
        PATH_CREDENTIALS_SET,
        &body,
        std::time::Duration::from_secs(300),
    );
    drop(body);
    let r: CredentialStatus = answer(r)?;
    println!("{}", render::credential_line(&r, now_unix()));
    let refused = r.why.as_ref().is_some_and(|w| w.contains(REFUSED));
    Ok(match r.state.as_str() {
        "set" | "expiring" if !refused => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    })
}

fn clear(paths: &Paths, name: &str) -> Result<ExitCode, String> {
    running(paths)?;
    let r: CredentialStatus = Rest(paths).post(
        PATH_CREDENTIALS_CLEAR,
        &ClearCredential { name: name.into() },
    )?;
    match r.why.filter(|w| w.contains("restart gw")) {
        Some(w) => Err(format!("{name} cleared here, but {}", safe(&w))),
        None => {
            println!("{name} cleared");
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn rows(paths: &Paths) -> Result<Vec<CredentialStatus>, String> {
    answer(daemon::request(
        paths,
        "GET",
        PATH_CREDENTIALS,
        b"",
        std::time::Duration::from_secs(30),
    ))
}

/// The daemon's answer, or its error.
fn answer<T: serde::de::DeserializeOwned>(r: std::io::Result<(u16, Vec<u8>)>) -> Result<T, String> {
    let (code, b) = r.map_err(|e| e.to_string())?;
    if code != 200 {
        let e = serde_json::from_slice::<ErrorBody>(&b)
            .map(|b| safe(&b.error))
            .unwrap_or_else(|_| format!("the daemon answered {code}"));
        return Err(match code {
            404 => "the daemon is an older one: down, then up, brings the new daemon".into(),
            _ => e,
        });
    }
    serde_json::from_slice(&b).map_err(|e| format!("bad answer from the daemon: {e}"))
}

fn ls(paths: &Paths, json: bool) -> Result<ExitCode, String> {
    running(paths)?;
    let rows = rows(paths)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).unwrap_or_default()
        );
    } else {
        let now = now_unix();
        for r in &rows {
            println!("{}", render::credential_line(r, now));
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_flags() {
        assert_eq!(duration("30m"), Some(1800));
        assert_eq!(duration("8h"), Some(28_800));
        assert_eq!(duration("7d"), Some(604_800));
        for bad in ["", "h", "0h", "8", "8s", "-1h", "1.5h"] {
            assert_eq!(duration(bad), None, "{bad}");
        }
        assert_eq!(flags(&[]), Some((None, None)));
        assert_eq!(
            flags(&["--expires", "8h", "--profile", "dev"]),
            Some((Some("dev"), Some("8h")))
        );
        for bad in [
            &["sk-value"][..],
            &["--profile"],
            &["--profile", "a", "--profile", "b"],
            &["--value", "x"],
        ] {
            assert_eq!(flags(bad), None, "{bad:?}");
        }
    }
}
