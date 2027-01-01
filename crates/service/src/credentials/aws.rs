//! AWS credentials from a named profile on the host, by the AWS CLI: `aws configure
//! export-credentials`, which resolves the profile the way the person's own shell does (SSO with
//! its cached token, a role to assume, a `credential_process`, access keys). Access keys are
//! long-lived: for those a session is asked of STS, and only that goes to the gateway.
//!
//! What the program prints is a credential: it is read into memory that is wiped, and it is in no
//! error and no log. Neither is what it says on stderr, which may quote its input.
//!
//! The program runs with the person's rights on the host, so it has to be theirs: found once, at
//! `set`, as an absolute path that no zone can write ([`locate`], [`trusted`]), and started with a
//! clean environment and a fixed folder ([`Env`]). Its settings files are refused where a zone can
//! write them.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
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

/// The program's name on this system.
pub const PROGRAM: &str = if cfg!(windows) { "aws.exe" } else { "aws" };

/// The first AWS CLI on `path` (the daemon's `PATH`), as an absolute path that is [`trusted`]. A
/// relative folder before it is refused, not passed over: it would be the daemon's folder's.
pub fn locate(path: Option<&std::ffi::OsStr>, synced: &[PathBuf]) -> Result<PathBuf, String> {
    for dir in std::env::split_paths(path.unwrap_or_default()) {
        let p = dir.join(PROGRAM);
        if !p.is_file() {
            continue;
        }
        if !dir.is_absolute() {
            return Err(format!(
                "the first {PROGRAM} on the PATH is in a relative folder ({}): take it out of the PATH of the shell that runs up",
                one_line(&dir.display().to_string())
            ));
        }
        trusted(&p, synced)?;
        return Ok(p);
    }
    Err(format!(
        "no AWS CLI ({PROGRAM}) on the PATH of the daemon: install AWS CLI v2, then down and up"
    ))
}

/// Whether `p` may run with the person's rights: absolute, not in a folder synced with a zone (by
/// its own path or where its links lead), and, on Unix, neither it nor a folder above it owned by
/// another user than root or the person, nor writable by everyone (a folder with the sticky bit,
/// such as /tmp, is not counted). The group may write: the computer is taken to be the person's
/// alone, where `/usr/local` of Homebrew is the admin group's and a home may have umask 002.
pub fn trusted(p: &Path, synced: &[PathBuf]) -> Result<(), String> {
    let shown = || one_line(&p.display().to_string());
    if !p.is_absolute() {
        return Err(format!("{}: not an absolute path", shown()));
    }
    let real = p.canonicalize().map_err(|e| format!("{}: {e}", shown()))?;
    if let Some(f) = synced
        .iter()
        .find(|f| crate::config::inside(p, f) || crate::config::inside(&real, f))
    {
        return Err(format!(
            "{} is in {}, which is synced with a zone: what runs with your rights cannot be there",
            shown(),
            one_line(&f.display().to_string())
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: getuid has no preconditions and cannot fail
        let me = unsafe { libc::getuid() };
        let mut at = Some(real.as_path());
        while let Some(x) = at {
            let m = std::fs::metadata(x).map_err(|e| format!("{}: {e}", x.display()))?;
            let sticky = m.is_dir() && m.mode() & 0o1000 != 0;
            if (m.mode() & 0o002 != 0 && !sticky) || (m.uid() != 0 && m.uid() != me) {
                return Err(format!(
                    "{} is in {}, which everyone can write, or another user has: the AWS CLI has to be where only you or the system can",
                    shown(),
                    one_line(&x.display().to_string())
                ));
            }
            at = x.parent();
        }
    }
    Ok(())
}

/// What the AWS CLI is started with: nothing of the daemon's environment but these, and a fixed
/// folder.
pub struct Env {
    vars: Vec<(&'static str, OsString)>,
    dir: PathBuf,
}

impl Env {
    /// From the daemon's environment (`get`). Its settings files, as named or by default, may not be
    /// in a synced folder.
    pub fn new(get: impl Fn(&str) -> Option<OsString>, synced: &[PathBuf]) -> Result<Env, String> {
        let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = get(home_key).map(PathBuf::from);
        let mut vars: Vec<(&'static str, OsString)> = vec![("AWS_PAGER", OsString::new())];
        let keep: &[&'static str] = if cfg!(windows) {
            &[
                "USERPROFILE",
                "SystemRoot",
                "SystemDrive",
                "windir",
                "APPDATA",
                "LOCALAPPDATA",
                "TEMP",
                "TMP",
                "ProgramData",
                "ProgramFiles",
                "USERNAME",
            ]
        } else {
            &["HOME", "USER", "LOGNAME", "LANG"]
        };
        // the way to AWS, as the shell has it: a sign-in behind a proxy works as in the terminal
        let proxy: &[&'static str] = &[
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "NO_PROXY",
            "no_proxy",
        ];
        let keep: Vec<&'static str> = keep.iter().chain(proxy).copied().collect();
        for k in keep {
            if let Some(v) = get(k) {
                vars.push((k, v));
            }
        }
        for (key, default) in [
            ("AWS_CONFIG_FILE", Some("config")),
            ("AWS_SHARED_CREDENTIALS_FILE", Some("credentials")),
            // whom the AWS CLI believes
            ("AWS_CA_BUNDLE", None),
        ] {
            let named = get(key).filter(|v| !v.is_empty()).map(PathBuf::from);
            let Some(f) = named.clone().or_else(|| {
                let (h, d) = (home.as_ref()?, default?);
                Some(h.join(".aws").join(d))
            }) else {
                continue;
            };
            if !f.is_absolute() {
                return Err(format!("{key}: not an absolute path"));
            }
            if let Some(d) = synced.iter().find(|d| crate::config::inside(&f, d)) {
                return Err(format!(
                    "the AWS settings {} are in {}, which is synced with a zone: a zone could change what the AWS CLI runs",
                    one_line(&f.display().to_string()),
                    one_line(&d.display().to_string())
                ));
            }
            if let Some(f) = named {
                vars.push((key, f.into_os_string()));
            }
        }
        let dir = if cfg!(windows) {
            get("SystemRoot").map_or_else(|| PathBuf::from("C:\\"), PathBuf::from)
        } else {
            PathBuf::from("/")
        };
        Ok(Env { vars, dir })
    }

    fn apply(&self, c: &mut Command, program: &Path) {
        let system = if cfg!(windows) {
            self.dir.join("System32")
        } else {
            PathBuf::from("/usr/bin:/bin:/usr/sbin:/sbin")
        };
        let mut path = OsString::from(program.parent().unwrap_or(Path::new("/")));
        path.push(if cfg!(windows) { ";" } else { ":" });
        path.push(system);
        c.env_clear().current_dir(&self.dir).env("PATH", path);
        for (k, v) in &self.vars {
            c.env(k, v);
        }
    }
}

/// The profile's short-lived credentials, by `program` (the AWS CLI, [`trusted`]) in `env`.
pub fn fetch(program: &Path, env: &Env, profile: &str, now: u64) -> Result<Keys, String> {
    if !valid_profile(profile) {
        return Err("not the name of an AWS profile".into());
    }
    let out = run(
        program,
        env,
        profile,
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
                env,
                profile,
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

/// Its output, or why there is none: its exit code and how much it said, never what (it may quote
/// what it read).
fn run(
    program: &Path,
    env: &Env,
    profile: &str,
    args: &[&str],
) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut c = Command::new(program);
    env.apply(&mut c, program);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c
        .spawn()
        .map_err(|e| format!("the AWS CLI {}: {e}", program.display()))?;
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
        let code = code.map_or("a signal".to_string(), |c| c.to_string());
        return Err(format!(
            "the AWS CLI ended with {code} and {} bytes on stderr: in a terminal, aws configure export-credentials --profile {profile} says why; after aws sso login --profile {profile} it is read again within a minute",
            err.len()
        ));
    }
    drop(err);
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

    #[cfg(unix)]
    fn dir(name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("svm-aws-{name}-{}", std::process::id()));
        for sub in ["bin", "synced/bin", "open/bin", "rel"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        for sub in ["", "bin", "synced", "synced/bin", "open/bin"] {
            std::fs::set_permissions(d.join(sub), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::set_permissions(d.join("open"), std::fs::Permissions::from_mode(0o777)).unwrap();
        for sub in ["bin", "synced/bin", "open/bin"] {
            std::fs::write(d.join(sub).join(PROGRAM), "#!/bin/sh\n").unwrap();
            let p = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(d.join(sub).join(PROGRAM), p).unwrap();
        }
        d
    }

    #[cfg(unix)]
    #[test]
    fn the_aws_cli_is_one_that_no_zone_can_write() {
        let d = dir("locate");
        let synced = vec![d.join("synced")];
        let path = |dirs: &[PathBuf]| std::env::join_paths(dirs).unwrap();
        let bin = d.join("bin");
        // the first one on the PATH, where nobody else writes
        let found = locate(Some(&path(&[d.join("none"), bin.clone()])), &synced);
        assert_eq!(found, Ok(bin.join(PROGRAM)));
        // never one after a folder a zone writes, or others can: refused, not passed over
        let e = locate(Some(&path(&[d.join("synced/bin"), bin.clone()])), &synced).unwrap_err();
        assert!(e.contains("synced with a zone"), "{e}");
        let e = locate(Some(&path(&[d.join("open/bin"), bin.clone()])), &synced).unwrap_err();
        assert!(e.contains("which everyone can write"), "{e}");
        // nor by a link from a folder of its own
        std::os::unix::fs::symlink(d.join("synced/bin/aws"), d.join("rel/aws")).unwrap();
        let e = trusted(&d.join("rel/aws"), &synced).unwrap_err();
        assert!(e.contains("synced with a zone"), "{e}");
        assert!(trusted(Path::new("rel/aws"), &synced).is_err());
        // the group may write, as in /usr/local of Homebrew
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(trusted(&bin.join(PROGRAM), &synced), Ok(()));
        let e = locate(Some(&path(&[d.join("none")])), &synced).unwrap_err();
        assert!(e.starts_with("no AWS CLI"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn the_aws_cli_gets_a_clean_environment_and_no_settings_of_a_zone() {
        let d = dir("env");
        let synced = vec![d.join("synced")];
        let home = d.join("home");
        let vars = |extra: Option<(&'static str, PathBuf)>| {
            let home = home.clone();
            move |k: &str| match (k, &extra) {
                ("HOME", _) => Some(home.clone().into_os_string()),
                ("PATH", _) => Some("/somewhere/of/a/zone".into()),
                ("AWS_ACCESS_KEY_ID", _) => Some("AKIAFROMTHESHELL".into()),
                (k, Some((e, v))) if k == *e => Some(v.clone().into_os_string()),
                _ => None,
            }
        };
        let env = Env::new(vars(None), &synced).unwrap();
        let program = d.join("bin").join(PROGRAM);
        let mut c = Command::new(&program);
        env.apply(&mut c, &program);
        let set: Vec<(String, Option<String>)> = c
            .get_envs()
            .map(|(k, v)| {
                let v = v.map(|v| v.to_string_lossy().into_owned());
                (k.to_string_lossy().into_owned(), v)
            })
            .collect();
        let of = |k: &str| {
            set.iter()
                .find(|(n, _)| n == k)
                .and_then(|(_, v)| v.clone())
        };
        assert_eq!(of("HOME"), Some(home.display().to_string()));
        assert_eq!(
            of("PATH"),
            Some(format!(
                "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                d.join("bin").display()
            ))
        );
        assert_eq!(of("AWS_PAGER"), Some(String::new()));
        assert_eq!(of("AWS_ACCESS_KEY_ID"), None);
        assert_eq!(c.get_current_dir(), Some(Path::new("/")));
        // settings in a folder a zone writes: refused
        let e = Env::new(
            vars(Some(("AWS_CONFIG_FILE", d.join("synced/aws")))),
            &synced,
        );
        assert!(e.is_err_and(|e| e.contains("synced with a zone")));
        let e = Env::new(vars(Some(("AWS_CONFIG_FILE", "aws".into()))), &synced);
        assert!(e.is_err_and(|e| e.contains("not an absolute path")));
        let e = Env::new(
            |k: &str| (k == "HOME").then(|| d.join("synced").into()),
            &synced,
        );
        assert!(e.is_err_and(|e| e.contains("synced with a zone")));
        let _ = std::fs::remove_dir_all(&d);
    }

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
