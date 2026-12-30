//! Who works in a container that was built from a person's Dockerfile: the zone VM's `ct-make.sh`
//! looks the image's `USER` up and keeps it as `user.sekivm.login`. The zone's own image has none;
//! there it is `dev`.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const KEY: &str = "user.sekivm.login";

#[derive(Debug, PartialEq, Clone)]
pub struct Login {
    pub uid: u32,
    pub gid: u32,
    pub name: String,
    pub home: String,
    pub shell: String,
    /// The image's own LANG.
    pub lang: Option<String>,
}

/// `uid:gid:name:home:shell`. What is in it came from the image.
fn parse(s: &str) -> Option<Login> {
    if s.chars().any(char::is_control) {
        return None;
    }
    let f: Vec<&str> = s.split(':').collect();
    let &[uid, gid, name, home, shell] = f.as_slice() else {
        return None;
    };
    let id = |s: &str| {
        let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| s.parse::<u32>().ok()).flatten()
    };
    if name.is_empty() || !home.starts_with('/') || !shell.starts_with('/') {
        return None;
    }
    Some(Login {
        uid: id(uid)?,
        gid: id(gid)?,
        name: name.into(),
        home: home.into(),
        shell: shell.into(),
        lang: None,
    })
}

/// Longer than this and Incus does not answer: said, instead of a session that never begins.
const ANSWER: Duration = Duration::from_secs(20);

fn get(incus: &Path, zone: &str, key: &str) -> Result<String, String> {
    let bad = |e: String| format!("incus config: {e}");
    let mut c = Command::new(incus)
        .args(["config", "get", zone, key])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| bad(e.to_string()))?;
    let end = Instant::now() + ANSWER;
    while c.try_wait().map_err(|e| bad(e.to_string()))?.is_none() {
        if Instant::now() > end {
            let _ = c.kill();
            let _ = c.wait();
            return Err(bad(format!("no answer in {} s", ANSWER.as_secs())));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let o = c.wait_with_output().map_err(|e| bad(e.to_string()))?;
    if !o.status.success() {
        let e = String::from_utf8_lossy(&o.stderr);
        let e = e.lines().next().unwrap_or_default();
        return Err(bad(e.chars().take(200).collect()));
    }
    let s = String::from_utf8(o.stdout).map_err(|_| format!("{key} is not text"))?;
    Ok(s.strip_suffix('\n').unwrap_or(&s).to_owned())
}

/// `None`: the zone's own image. A value that is no good is an error: nobody else is taken instead.
pub fn of(incus: &Path, zone: &str) -> Result<Option<Login>, String> {
    let s = get(incus, zone, KEY)?;
    if s.is_empty() {
        return Ok(None);
    }
    let mut l = parse(&s).ok_or(format!("{KEY} of {zone} does not say who works there"))?;
    l.lang = Some(get(incus, zone, "environment.LANG")?).filter(|s| !s.is_empty());
    Ok(Some(l))
}

impl Login {
    /// The shell's arguments: as a login shell, where it is known to take that.
    pub fn shell_args(shell: &str) -> Vec<String> {
        let name = shell.rsplit('/').next().unwrap_or_default();
        let mut a = vec![shell.to_owned()];
        if ["sh", "bash", "dash", "ash", "ksh", "zsh", "fish"].contains(&name) {
            a.push("-l".into());
        }
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_is_read_or_refused() {
        let l = parse("1000:999:vscode:/home/vscode:/usr/bin/zsh").unwrap();
        assert_eq!((l.uid, l.gid, l.name.as_str()), (1000, 999, "vscode"));
        assert_eq!(
            (l.home.as_str(), l.shell.as_str()),
            ("/home/vscode", "/usr/bin/zsh")
        );
        for bad in [
            "",
            "1000",
            "1000:1000:a:/h",
            "1000:1000:a:/h:/bin/sh:x",
            "-1:0:a:/h:/bin/sh",
            "+1:0:a:/h:/bin/sh",
            ":0:a:/h:/bin/sh",
            "4294967296:0:a:/h:/bin/sh",
            "1:x:a:/h:/bin/sh",
            "1:1::/h:/bin/sh",
            "1:1:a:h:/bin/sh",
            "1:1:a:/h:sh",
            "1:1:a:/h:/bin/sh\n",
            "1:1:a\u{1b}[2J:/h:/bin/sh",
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_shell_nobody_knows_gets_no_option() {
        assert_eq!(Login::shell_args("/bin/zsh"), ["/bin/zsh", "-l"]);
        assert_eq!(Login::shell_args("/usr/bin/nu"), ["/usr/bin/nu"]);
    }
}
