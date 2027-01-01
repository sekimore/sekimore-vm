//! AWS credentials from a named profile on the host, by the AWS CLI: `aws configure
//! export-credentials`, which resolves the profile the way the person's own shell does (SSO with
//! its cached token, a role to assume, a `credential_process`, access keys). Access keys are
//! long-lived: for those a session is asked of STS, and only that goes to the gateway.
//!
//! What the program prints is a credential: it is read into memory that is wiped, and it is in no
//! error and no log.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use zeroize::Zeroizing;

use crate::term::one_line;

/// For the AWS CLI to answer; it may ask the network.
const TIME: Duration = Duration::from_secs(60);
/// The most it prints.
const OUTPUT_MAX: u64 = 64 << 10;
/// What STS gives a session of access keys: 12 hours.
const SESSION_SECS: u64 = 12 * 3600;

/// Short-lived AWS credentials.
pub struct Keys {
    pub access_key_id: Zeroizing<String>,
    pub secret_access_key: Zeroizing<String>,
    pub session_token: Zeroizing<String>,
    pub expires_unix: u64,
}

/// A profile's name as `--profile` takes it, and nothing else.
pub fn valid_profile(p: &str) -> bool {
    (1..=64).contains(&p.len())
        && !p.starts_with('-')
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// `aws configure export-credentials --format process`.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Process {
    version: u32,
    access_key_id: Zeroizing<String>,
    secret_access_key: Zeroizing<String>,
    #[serde(default)]
    session_token: Option<Zeroizing<String>>,
    #[serde(default)]
    expiration: Option<String>,
}

/// `aws sts get-session-token --output json`.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Session {
    credentials: SessionKeys,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SessionKeys {
    access_key_id: Zeroizing<String>,
    secret_access_key: Zeroizing<String>,
    session_token: Zeroizing<String>,
    expiration: String,
}

/// The profile's short-lived credentials, by `program` (the AWS CLI).
pub fn fetch(program: &str, profile: &str, now: u64) -> Result<Keys, String> {
    if !valid_profile(profile) {
        return Err("not the name of an AWS profile".into());
    }
    let out = run(
        program,
        &[
            "configure",
            "export-credentials",
            "--profile",
            profile,
            "--format",
            "process",
        ],
    )?;
    let p: Process = serde_json::from_slice(&out)
        .map_err(|_| "the AWS CLI printed no credentials this program knows".to_string())?;
    if p.version != 1 {
        return Err(format!(
            "the AWS CLI printed credentials of version {}, and this program knows 1",
            p.version
        ));
    }
    let keys = match (p.session_token, p.expiration) {
        (Some(token), Some(exp)) if !token.is_empty() => Keys {
            access_key_id: p.access_key_id,
            secret_access_key: p.secret_access_key,
            session_token: token,
            expires_unix: unix_of(&exp)?,
        },
        // access keys, which do not end: a session of them
        _ => {
            drop((p.access_key_id, p.secret_access_key));
            let secs = SESSION_SECS.to_string();
            let out = run(
                program,
                &[
                    "sts",
                    "get-session-token",
                    "--profile",
                    profile,
                    "--duration-seconds",
                    &secs,
                    "--output",
                    "json",
                ],
            )?;
            let s: Session = serde_json::from_slice(&out)
                .map_err(|_| "STS answered with no session this program knows".to_string())?;
            let c = s.credentials;
            Keys {
                expires_unix: unix_of(&c.expiration)?,
                access_key_id: c.access_key_id,
                secret_access_key: c.secret_access_key,
                session_token: c.session_token,
            }
        }
    };
    let fine = |s: &str| (1..=4096).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic());
    if !fine(&keys.access_key_id) || !fine(&keys.secret_access_key) || !fine(&keys.session_token) {
        return Err("the AWS CLI printed credentials that are not text".into());
    }
    if keys.expires_unix <= now {
        return Err(format!(
            "the credentials of profile {profile} have ended already: aws sso login --profile {profile}"
        ));
    }
    Ok(keys)
}

/// Its output, or why there is none: its own words, as one line, never what it printed on stdout.
fn run(program: &str, args: &[&str]) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut c = Command::new(program);
    c.args(args)
        // nothing that waits for a person, in a daemon
        .env("AWS_PAGER", "")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            "no AWS CLI (aws) on the PATH of the daemon: install AWS CLI v2, then run up again"
                .to_string()
        }
        _ => format!("the AWS CLI: {e}"),
    })?;
    let out = child.stdout.take().map(|o| {
        std::thread::spawn(move || {
            let mut b = Zeroizing::new(Vec::with_capacity(OUTPUT_MAX as usize + 1));
            let _ = o.take(OUTPUT_MAX + 1).read_to_end(&mut b);
            b
        })
    });
    let err = child.stderr.take().map(|e| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = e.take(OUTPUT_MAX).read_to_end(&mut b);
            b
        })
    });
    let code = wait(&mut child)?;
    let out = out.and_then(|t| t.join().ok()).unwrap_or_default();
    let err = err.and_then(|t| t.join().ok()).unwrap_or_default();
    if code != Some(0) {
        let said = one_line(&String::from_utf8_lossy(&err));
        return Err(match said.is_empty() {
            true => format!("the AWS CLI ended with {code:?}"),
            false => format!("the AWS CLI: {said}"),
        });
    }
    if out.len() as u64 > OUTPUT_MAX {
        return Err("the AWS CLI printed too much".into());
    }
    Ok(out)
}

/// Its exit code, within [`TIME`]; after that it is ended.
fn wait(child: &mut Child) -> Result<Option<i32>, String> {
    let end = Instant::now() + TIME;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Ok(s.code()),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "the AWS CLI did not answer in {} s",
                    TIME.as_secs()
                ));
            }
            Err(e) => return Err(format!("the AWS CLI: {e}")),
        }
    }
}

/// `2027-01-01T12:00:00Z`, `2027-01-01T12:00:00+00:00`, with or without fractions of a second.
pub fn unix_of(t: &str) -> Result<u64, String> {
    let bad = || format!("not a time this program reads: {}", one_line(t));
    let t = t.trim();
    if t.len() < 20 || !t.is_ascii() {
        return Err(bad());
    }
    let num = |s: &str| s.parse::<i64>().map_err(|_| bad());
    let (date, rest) = (&t[..10], &t[10..]);
    if !rest.starts_with(['T', 't', ' ']) || &date[4..5] != "-" || &date[7..8] != "-" {
        return Err(bad());
    }
    let (y, mo, d) = (num(&date[..4])?, num(&date[5..7])?, num(&date[8..10])?);
    let time = &rest[1..];
    if time.len() < 8 || &time[2..3] != ":" || &time[5..6] != ":" {
        return Err(bad());
    }
    let (h, mi, s) = (num(&time[..2])?, num(&time[3..5])?, num(&time[6..8])?);
    let mut zone = &time[8..];
    if let Some(f) = zone.strip_prefix('.') {
        let digits = f.bytes().take_while(u8::is_ascii_digit).count();
        zone = &f[digits..];
    }
    let offset = match zone {
        "Z" | "z" | "" => 0,
        z if z.len() == 6 && z.starts_with(['+', '-']) && &z[3..4] == ":" => {
            let secs = num(&z[1..3])? * 3600 + num(&z[4..6])? * 60;
            if z.starts_with('-') {
                -secs
            } else {
                secs
            }
        }
        _ => return Err(bad()),
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return Err(bad());
    }
    // days from the civil date (H. Hinnant's algorithm)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let unix = days * 86_400 + h * 3600 + mi * 60 + s - offset;
    u64::try_from(unix).map_err(|_| bad())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_as_the_aws_cli_writes_them() {
        assert_eq!(unix_of("1970-01-01T00:00:00Z"), Ok(0));
        assert_eq!(unix_of("2027-01-01T00:00:00Z"), Ok(1_798_761_600));
        assert_eq!(unix_of("2027-01-01T09:00:00+09:00"), Ok(1_798_761_600));
        assert_eq!(unix_of("2026-12-31T19:00:00-05:00"), Ok(1_798_761_600));
        assert_eq!(
            unix_of("2027-01-01T00:00:00.123456+00:00"),
            Ok(1_798_761_600)
        );
        assert_eq!(unix_of("2024-02-29T12:00:00Z"), Ok(1_709_208_000));
        for bad in [
            "",
            "2027-01-01",
            "2027-13-01T00:00:00Z",
            "2027-01-01T00:00:00+0900",
            "2027-01-01T00:00:00 UTC",
            "1969-12-31T23:59:59Z",
            "2027-01-01T0a:00:00Z",
        ] {
            assert!(unix_of(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_profile_is_only_a_name() {
        assert!(valid_profile("dev-a.admin_1"));
        for bad in ["", "-x", "a b", "a/b", "a;b", &"p".repeat(65)] {
            assert!(!valid_profile(bad), "{bad}");
        }
    }
}
