//! What the person's own ssh configuration changes in ours.
//!
//! ssh takes the first value of most options, but it adds up forwardings, variables and keys, so a
//! `Host *` of the person acts on our hosts wherever our Include is: with a `RemoteForward` the zone
//! reaches a port of the host. ssh itself says what it would use (`ssh -G`). Each difference from
//! our file alone counts, unless it is known to do no harm: an option we do not know is refused.

use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// Options that open nothing to the zone, whatever their value is.
const HARMLESS: &[&str] = &[
    "addressfamily",
    "batchmode",
    "canonicalizefallbacklocal",
    "canonicalizemaxdots",
    "casignaturealgorithms",
    "channeltimeout",
    "ciphers",
    "compression",
    "connectionattempts",
    "connecttimeout",
    "controlpersist",
    "enableescapecommandline",
    "escapechar",
    "exitonforwardfailure",
    "fingerprinthash",
    "forwardx11timeout",
    // Debian's own configuration sets it; no method but our key is tried
    "gssapiauthentication",
    "hashknownhosts",
    "hostbasedacceptedalgorithms",
    "ipqos",
    "kexalgorithms",
    "loglevel",
    "logverbose",
    "macs",
    "numberofpasswordprompts",
    "obscurekeystroketiming",
    "rekeylimit",
    "requesttty",
    "requiredrsasize",
    "serveralivecountmax",
    "serveraliveinterval",
    "streamlocalbindmask",
    "streamlocalbindunlink",
    "syslogfacility",
    "tcpkeepalive",
    "usekeychain",
    "visualhostkey",
    "warnweakcrypto",
    "xauthlocation",
];

/// The configurations of macOS and Debian send these to every host: language and colours.
fn everywhere(line: &str) -> bool {
    line.strip_prefix("sendenv ")
        .is_some_and(|v| ["LANG", "COLORTERM", "NO_COLOR"].contains(&v) || v.starts_with("LC_"))
}

/// The option and its value; of a variable its name only.
fn shown(line: &str) -> &str {
    match line.starts_with("setenv ") {
        true => line.split('=').next().unwrap_or(line),
        false => line,
    }
}

/// What `all` has that `ours` has not. `None` when our host is not in `all` at all.
fn differences(ours: &str, all: &str) -> Option<Vec<String>> {
    let ours: Vec<&str> = ours.lines().map(str::trim_end).collect();
    let proxy = ours.iter().find(|l| l.starts_with("proxycommand "))?;
    let mut d: Vec<String> = Vec::new();
    let mut ours_is_there = false;
    for l in all.lines().map(str::trim_end) {
        ours_is_there |= l == *proxy;
        let key = l.split(' ').next().unwrap_or_default();
        if !ours.contains(&l) && !HARMLESS.contains(&key) && !everywhere(l) {
            d.push(shown(l).to_string());
        }
    }
    ours_is_there.then_some(d)
}

fn ask(file: Option<&Path>, host: &str) -> Result<Child, String> {
    let mut c = Command::new("ssh");
    c.arg("-G");
    if let Some(f) = file {
        c.arg("-F").arg(f);
    }
    c.arg(host)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ssh -G: {e}"))
}

fn answer(c: Child) -> Result<String, String> {
    let o = c.wait_with_output().map_err(|e| format!("ssh -G: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "ssh -G: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The person's file as messages have it.
pub fn name(file: Option<&Path>) -> String {
    file.map_or("~/.ssh/config".into(), |f| f.display().to_string())
}

/// Is our host in the person's configuration (`None`: the one ssh reads by itself), and as we wrote
/// it? `Ok(false)`: it is not there.
pub fn check(ours: &Path, person: Option<&Path>, host: &str) -> Result<bool, String> {
    // both at once: this runs at the start of each connection
    let (a, b) = (ask(Some(ours), host)?, ask(person, host)?);
    let (a, b) = (answer(a)?, answer(b)?);
    let Some(d) = differences(&a, &b) else {
        return Ok(false);
    };
    if d.is_empty() {
        return Ok(true);
    }
    Err(format!(
        "{} changes the connection to {host}:\n  {}\n\
         Put the Include line first in it, and write \"Host * !sekimore-vm.*\" for each \"Host *\".",
        name(person),
        d.join("\n  ")
    ))
}

/// The same before the person has added the Include line: as if it were the first one.
pub fn check_before(
    ours: &Path,
    include: &str,
    person: Option<&Path>,
    host: &str,
) -> Result<(), String> {
    let system = match std::env::var_os("ProgramData") {
        Some(d) if cfg!(windows) => Path::new(&d).join("ssh").join("ssh_config"),
        _ => "/etc/ssh/ssh_config".into(),
    };
    let quoted = |p: &Path| format!("\"{}\"", p.display()).replace('\\', "/");
    let mut text = format!("{include}\n");
    match person {
        Some(p) => text += &format!("Include {}\n", quoted(p)),
        None => text += &format!("Include ~/.ssh/config\nInclude {}\n", quoted(&system)),
    }
    let tmp = ours.with_extension(OsStr::new(&format!("{}.try", std::process::id())));
    std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    let r = check(ours, Some(&tmp), host);
    let _ = std::fs::remove_file(&tmp);
    match r {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!("ssh does not read {}", ours.display())),
        Err(e) => Err(e.replace(&tmp.display().to_string(), &name(person))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OURS: &str = "user dev\nproxycommand p ssh-proxy sandbox\nforwardagent no\nidentityfile /k\nserveraliveinterval 15\n";

    #[test]
    fn what_a_person_adds_is_a_difference_unless_harmless() {
        let d = |more: &str| differences(OURS, &format!("{OURS}{more}"));
        let none: Vec<String> = vec![];
        assert_eq!(d(""), Some(none.clone()));
        assert_eq!(
            d("sendenv LANG\nsendenv LC_*\nsendenv COLORTERM\nsendenv NO_COLOR\nloglevel DEBUG\ncompression yes\n"),
            Some(none)
        );
        for bad in [
            "remoteforward 8080 [127.0.0.1]:80",
            "sendenv LANGUAGE_KEY",
            "sendenv *",
            "sendenv LC",
            "identityfile ~/.ssh/id_ed25519",
            "certificatefile /c",
            "anoptionofnextyear yes",
        ] {
            assert_eq!(d(&format!("{bad}\n")), Some(vec![bad.to_string()]));
        }
        assert_eq!(d("setenv A=secret\n"), Some(vec!["setenv A".to_string()]));
    }

    #[test]
    fn a_value_that_came_before_ours_is_a_difference() {
        let all = OURS.replace("forwardagent no", "forwardagent yes");
        assert_eq!(
            differences(OURS, &all),
            Some(vec!["forwardagent yes".into()])
        );
        // not our host at all: another ProxyCommand, or none
        assert_eq!(differences(OURS, "user me\n"), None);
    }
}
