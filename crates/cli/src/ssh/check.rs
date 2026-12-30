//! What the person's own ssh configuration changes in ours.
//!
//! ssh takes the first value of most options, but it adds up forwardings, variables and keys, so a
//! `Host *` of the person acts on our hosts wherever our Include is: with a `RemoteForward` the zone
//! reaches a port of the host. ssh itself says what it would use (`ssh -G`). Each difference from
//! our file alone counts, unless it is known to do no harm: an option we do not know is refused.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use base64::Engine;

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
    "ignoreunknown",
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

/// Criteria of a `Match` that come out otherwise with another command line or a moment later:
/// `ssh -G` asks for a shell, an editor starts a command.
const VARYING: &[&str] = &["command", "exec", "sessiontype", "tagged", "user"];

/// In our own file, and never true (each ssh knows both words): ssh has to tell of it, or it would
/// not tell of the others.
pub const CANARY: &str = "host sekimore-vm.none user canary";

/// The option and its value; of a variable its name only.
fn shown(line: &str) -> &str {
    match line.starts_with("setenv ") {
        true => line.split('=').next().unwrap_or(line),
        false => line,
    }
}

/// A key of the person is not offered: ssh passes over kinds that `PubkeyAcceptedKeyTypes` does not
/// name, and ours is of a rare one. `false` for a key of that kind, and when the kind is not known.
fn other_kind_of_key(line: &str) -> bool {
    let Some(f) = line.strip_prefix("identityfile ") else {
        return false;
    };
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let f = match (f.strip_prefix("~/").or(f.strip_prefix("%d/")), home) {
        (Some(rest), Some(h)) => Path::new(&h).join(rest),
        _ => f.into(),
    };
    // what only ssh replaces: another %, ~name, ${NAME}
    if !f.is_absolute() || f.to_string_lossy().contains(['%', '$']) {
        return false;
    }
    let mut public = f.clone().into_os_string();
    public.push(".pub");
    [Path::new(&public), &f]
        .iter()
        .all(|f| match std::fs::metadata(f) {
            // not a pipe: opening one waits
            Ok(m) => m.is_file() && is_other_kind(f).unwrap_or(false),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        })
}

/// Of a public key or a private one; one of OpenSSH's has its kind in the clear, with a passphrase
/// too. No more is read than that takes: what follows in a key without a passphrase is the secret.
fn is_other_kind(file: &Path) -> std::io::Result<bool> {
    // the first line, and 66 to 69 bytes in base64: without a cipher the kind ends at byte 66 at the
    // latest, and the secret of the shortest key begins after byte 98
    const CLEAR: u64 = 132;
    // with a cipher its name and salt come before the kind
    const SEALED: u64 = 512;
    let mut f = std::fs::File::open(file)?;
    let mut b = Vec::new();
    f.by_ref().take(CLEAR).read_to_end(&mut b)?;
    let others = ["ssh-", "sk-", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384"];
    if b.starts_with(b"-----BEGIN RSA PRIVATE KEY") || b.starts_with(b"-----BEGIN DSA PRIVATE KEY")
    {
        return Ok(true);
    }
    if !b.starts_with(b"-----BEGIN OPENSSH PRIVATE KEY-----") {
        let t = String::from_utf8_lossy(&b);
        return Ok(others.iter().any(|k| t.trim_start().starts_with(k)));
    }
    const MAGIC: &[u8] = b"openssh-key-v1\0";
    // after the magic, which has an "ssh-" too
    let decoded = |b: &[u8]| {
        let t = String::from_utf8_lossy(b);
        let lines = t.lines().skip(1).take_while(|l| !l.starts_with('-'));
        let t: String = lines.map(str::trim).collect();
        let whole = t.get(..t.len() / 4 * 4).unwrap_or_default();
        let b = base64::engine::general_purpose::STANDARD.decode(whole);
        let b = b.unwrap_or_default();
        b.strip_prefix(MAGIC).unwrap_or_default().to_vec()
    };
    let mut inside = decoded(&b);
    if !inside.starts_with(b"\0\0\0\x04none") {
        f.take(SEALED - CLEAR).read_to_end(&mut b)?;
        inside = decoded(&b);
    }
    let has = |kind: &str| inside.windows(kind.len()).any(|w| w == kind.as_bytes());
    Ok(!has(super::KEY_TYPE) && others.iter().any(|k| has(k)))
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
        let fine = HARMLESS.contains(&key) || everywhere(l) || other_kind_of_key(l);
        if !ours.contains(&l) && !fine {
            d.push(shown(l).to_string());
        }
    }
    ours_is_there.then_some(d)
}

/// The `Match` lines that may come out otherwise when ssh connects, from what `ssh -G -vvv` says of
/// each: `checking match for '<criteria>'`, then `<file> line <n>: [not ]matched '<one of them>'`.
/// One that another criterion keeps from our host is none.
fn varying(log: &str, host: &str) -> Result<Vec<String>, String> {
    // ssh cuts what it says at 1,024 bytes: without this end there may be more criteria
    let end = format!("' host {host} originally {host}");
    let mut found: Vec<String> = Vec::new();
    let mut canary = false;
    let mut lines = log.lines().map(str::trim_end).peekable();
    while let Some(l) = lines.next() {
        let Some((_, l)) = l.split_once("checking match for '") else {
            continue;
        };
        let (criteria, cut) = match l.strip_suffix(&end) {
            Some(c) => (c, false),
            None => (l, true),
        };
        let (mut place, mut kept, mut ran) = (None, false, false);
        while let Some(l) = lines.next_if(|l| !l.contains("checking match for '")) {
            // from here on a command of the person's may write into what we read
            ran |= l.contains("Executing command");
            let Some((at, what)) = l.split_once("matched '") else {
                continue;
            };
            let at = at.split_once(": ").map_or(at, |(_, a)| a);
            let (at, not) = match at.strip_suffix("not ") {
                Some(a) => (a, true),
                None => (at, false),
            };
            place.get_or_insert(at.trim_end_matches([':', ' ']));
            let name = what.trim_start_matches('!');
            let name = name.split([' ', '=', '\'']).next().unwrap_or_default();
            kept |= not && !VARYING.contains(&name.to_lowercase().as_str());
        }
        canary |= criteria == CANARY && kept;
        // as ssh takes a word apart, and as it puts comm"and" together
        let names_one = |c: &str| {
            c.split(|c: char| c.is_whitespace() || "=\"'!".contains(c))
                .any(|w| VARYING.contains(&w.to_lowercase().as_str()))
        };
        let varies =
            cut || names_one(criteria) || names_one(&criteria.replace(['"', '\'', '\\'], ""));
        if ran || (varies && !kept) {
            let what: String = criteria.chars().take(200).collect();
            let more = if what.len() < criteria.len() {
                "..."
            } else {
                ""
            };
            let place = place.unwrap_or("place unknown");
            let s = format!("Match {what}{more}   ({place})");
            if !found.contains(&s) {
                found.push(s);
            }
        }
    }
    match canary {
        true => Ok(found),
        false => Err("this ssh does not say which Match lines it reads".into()),
    }
}

fn ask(file: Option<&Path>, host: &str) -> Result<Child, String> {
    let mut c = Command::new("ssh");
    c.args(["-G", "-vvv"]);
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

/// What ssh would use, and what it says on the way there.
fn answer(c: Child) -> Result<(String, String), String> {
    let o = c.wait_with_output().map_err(|e| format!("ssh -G: {e}"))?;
    let log = String::from_utf8_lossy(&o.stderr).into_owned();
    if !o.status.success() {
        let e: Vec<&str> = log.lines().filter(|l| !l.starts_with("debug")).collect();
        return Err(format!("ssh -G: {}", e.join("\n")));
    }
    Ok((String::from_utf8_lossy(&o.stdout).into_owned(), log))
}

/// The person's file as messages have it.
pub fn name(file: Option<&Path>) -> String {
    file.map_or("~/.ssh/config".into(), |f| f.display().to_string())
}

/// What `file` changes for `host`; `None` when our host is not in it.
fn problems(ours: &Path, file: Option<&Path>, host: &str) -> Result<Option<Vec<String>>, String> {
    // both at once: this runs at the start of each connection
    let (a, b) = (ask(Some(ours), host)?, ask(file, host)?);
    let ((a, _), (b, log)) = (answer(a)?, answer(b)?);
    let Some(mut d) = differences(&a, &b) else {
        return Ok(None);
    };
    d.extend(varying(&log, host)?);
    Ok(Some(d))
}

/// The configuration for all users of this computer, which ssh reads after the person's.
fn system() -> PathBuf {
    match std::env::var_os("ProgramData") {
        Some(d) if cfg!(windows) => Path::new(&d).join("ssh").join("ssh_config"),
        _ => "/etc/ssh/ssh_config".into(),
    }
}

/// `Include` lines for our file and then `others`, as a configuration of its own for one question.
fn with_ours(ours: &Path, others: &[&str], host: &str) -> Result<Option<Vec<String>>, String> {
    let quoted = |p: &str| format!("Include \"{}\"\n", p.replace('\\', "/"));
    let mut text = quoted(&ours.display().to_string());
    others.iter().for_each(|o| text += &quoted(o));
    let tmp = ours.with_extension(format!("{}.try", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let r = problems(ours, Some(&tmp), host);
    let _ = std::fs::remove_file(&tmp);
    r
}

fn refusal(ours: &Path, person: Option<&Path>, host: &str, found: &[String]) -> String {
    let system = system();
    let of_system = match person {
        None => with_ours(ours, &[&system.display().to_string()], host),
        Some(_) => Ok(None),
    };
    let of_system = of_system.ok().flatten().unwrap_or_default();
    let mut s = format!("the ssh configuration changes the connection to {host}:");
    for f in found {
        s += &format!("\n  {f}");
        if of_system.contains(f) && !f.starts_with("Match ") {
            s += &format!("   ({})", system.display());
        }
    }
    s + &format!(
        "\nPut the Include line first in {}, and keep what changes it from the zones:\n  \
         Host * !sekimore-vm.*                for: Host *\n  \
         Match host !sekimore-vm.*,* ...      for: Match ...",
        name(person)
    )
}

/// Is our host in the person's configuration (`None`: the one ssh reads by itself), and as we wrote
/// it? `Ok(false)`: it is not there.
pub fn check(ours: &Path, person: Option<&Path>, host: &str) -> Result<bool, String> {
    match problems(ours, person, host)? {
        None => Ok(false),
        Some(d) if d.is_empty() => Ok(true),
        Some(d) => Err(refusal(ours, person, host, &d)),
    }
}

/// The same before the person has added the Include line: as if it were the first one.
pub fn check_before(ours: &Path, person: Option<&Path>, host: &str) -> Result<(), String> {
    let system = system().display().to_string();
    let found = match person {
        Some(p) => with_ours(ours, &[&p.display().to_string()], host),
        None => with_ours(ours, &["~/.ssh/config", &system], host),
    }?;
    match found {
        Some(d) if d.is_empty() => Ok(()),
        Some(d) => Err(refusal(ours, person, host, &d)),
        None => Err(format!("ssh does not read {}", ours.display())),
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

    #[test]
    fn what_opens_something_is_never_harmless() {
        for key in [
            "addkeystoagent",
            "canonicalizehostname",
            "certificatefile",
            "clearallforwardings",
            "controlmaster",
            "controlpath",
            "dynamicforward",
            "forwardagent",
            "forwardx11",
            "forwardx11trusted",
            "gatewayports",
            "globalknownhostsfile",
            "gssapidelegatecredentials",
            "hostkeyalgorithms",
            "hostname",
            "identitiesonly",
            "identityagent",
            "knownhostscommand",
            "localcommand",
            "localforward",
            "passwordauthentication",
            "permitlocalcommand",
            "pkcs11provider",
            "preferredauthentications",
            "proxycommand",
            "proxyjump",
            "pubkeyacceptedalgorithms",
            "pubkeyacceptedkeytypes",
            "remotecommand",
            "remoteforward",
            "securitykeyprovider",
            "stricthostkeychecking",
            "tunnel",
            "updatehostkeys",
            "user",
            "userknownhostsfile",
            "verifyhostkeydns",
        ] {
            let all = format!("{OURS}{key} x\n");
            assert_eq!(differences(OURS, &all), Some(vec![format!("{key} x")]));
        }
    }

    #[test]
    fn a_key_of_the_person_counts_only_when_it_is_of_our_kind() {
        let d = std::env::temp_dir().join(format!("svm-kind-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let line = |n: &str| format!("identityfile {}", d.join(n).display());
        std::fs::write(d.join("a.pub"), "ssh-ed25519 AAAA me").unwrap();
        std::fs::write(d.join("b.pub"), "ecdsa-sha2-nistp521 AAAA me").unwrap();
        let of = |n: &str| differences(OURS, &format!("{OURS}{}\n", line(n)));
        assert_eq!(of("a"), Some(vec![]));
        assert_eq!(of("not-there"), Some(vec![]));
        assert_eq!(of("b"), Some(vec![line("b")]));
        assert_eq!(of("b.pub"), Some(vec![line("b.pub")]));
        // without a .pub file
        let private = |kind: &str| {
            let b = [b"openssh-key-v1\0\0\0\0\x04none\0\0\0\x04none\0\0\0\0\0\0\0\x01\0\0\0\x33\0\0\0\x0b", kind.as_bytes()].concat();
            let b = base64::engine::general_purpose::STANDARD.encode(b);
            let (x, y) = b.split_at(30);
            format!("-----BEGIN OPENSSH PRIVATE KEY-----\n{x}\n{y}\n-----END OPENSSH PRIVATE KEY-----\n")
        };
        std::fs::write(d.join("c"), private("ssh-ed25519")).unwrap();
        std::fs::write(d.join("d"), private("ecdsa-sha2-nistp521")).unwrap();
        std::fs::write(d.join("e"), "-----BEGIN EC PRIVATE KEY-----\n").unwrap();
        std::fs::write(d.join("f"), "-----BEGIN RSA PRIVATE KEY-----\n").unwrap();
        assert_eq!(of("c"), Some(vec![]));
        assert_eq!(of("f"), Some(vec![]));
        // keys as ssh-keygen writes them
        for (n, args) in [
            ("g", ["-t", "ed25519", "-N", ""]),
            ("h", ["-t", "ed25519", "-N", "secret"]),
            ("i", ["-t", "ecdsa", "-N", "secret"]),
            ("j", ["-t", "rsa", "-N", ""]),
        ] {
            let mut c = Command::new("ssh-keygen");
            c.args(["-q", "-C", "", "-f"]).arg(d.join(n)).args(args);
            assert!(c.stdin(Stdio::null()).status().unwrap().success());
            std::fs::remove_file(d.join(format!("{n}.pub"))).unwrap();
            assert_eq!(of(n), Some(vec![]), "{n}");
        }
        for (n, pass) in [("k", ""), ("l", "secret")] {
            let mut c = Command::new("ssh-keygen");
            c.args(["-q", "-C", "", "-t", "ecdsa", "-b", "521", "-N", pass, "-f"]);
            assert!(c
                .arg(d.join(n))
                .stdin(Stdio::null())
                .status()
                .unwrap()
                .success());
            std::fs::remove_file(d.join(format!("{n}.pub"))).unwrap();
            assert_eq!(of(n), Some(vec![line(n)]), "{n}");
        }
        // not a file
        std::fs::create_dir(d.join("m")).unwrap();
        assert_eq!(of("m"), Some(vec![line("m")]));
        #[cfg(unix)]
        {
            let made = Command::new("mkfifo").arg(d.join("n")).status().unwrap();
            assert!(made.success());
            assert_eq!(of("n"), Some(vec![line("n")]));
        }
        for unknown in ["d", "e", "%u", "${USER}"] {
            assert_eq!(of(unknown), Some(vec![line(unknown)]));
        }
        for unknown in ["~root/.ssh/id", "id", "%h/id"] {
            assert!(!other_kind_of_key(&format!("identityfile {unknown}")));
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    // as OpenSSH 9.2 and 10.0 print it
    fn log(criteria: &str, each: &str) -> String {
        let canary = format!(
            "debug2: checking match for '{CANARY}' host h originally h\r\n\
             debug3: /o line 3: not matched 'host \"h\"' \r\n\
             debug3: /o line 3: not matched 'command \"\"' \r\n"
        );
        format!("{canary}debug2: checking match for '{criteria}' host h originally h\r\n{each}debug2: match not found\r\n")
    }

    #[test]
    fn a_match_that_may_come_out_otherwise_is_found_with_its_place() {
        let v = |c: &str, each: &str| varying(&log(c, each), "h").unwrap();
        assert_eq!(
            v(
                "sessiontype exec",
                "debug3: /c d line 1: not matched 'sessiontype \"shell\"' \r\n"
            ),
            ["Match sessiontype exec   (/c d line 1)"]
        );
        for (c, each) in [
            (
                "exec \"true\"",
                "debug3: /c line 5: matched 'exec \"true\"' \r\n",
            ),
            (
                "host * Command=sh",
                "debug3: /c line 5: matched 'host \"h\"' \r\n",
            ),
            (
                "!user dev",
                "debug3: /c line 5: not matched 'user \"dev\"' \r\n",
            ),
        ] {
            assert_eq!(v(c, each).len(), 1, "{c}");
        }
        // put together from pieces; cut by ssh; and a command that says it is kept from our host
        assert_eq!(v("comm\"and\" *", "").len(), 1);
        let long = format!("debug2: checking match for 'host {}\n", "a,".repeat(500));
        let found = varying(&(log("all", "") + &long), "h").unwrap();
        assert!(found.len() == 1 && found[0].len() < 300, "{found:?}");
        let kept = "debug3: /c line 3: not matched 'host \"h\"' \n";
        assert!(varying(&(log("all", "") + &long + kept), "h")
            .unwrap()
            .is_empty());
        let ran = format!("debug1: Executing command: 'x'\n{kept}");
        assert_eq!(v("exec \"x\"", &ran).len(), 1);
        // kept from our host, or the same each time
        for (c, each) in [
            ("host !sekimore-vm.*,* exec \"x\"", "debug3: /c line 3: not matched 'host \"h\"' \r\ndebug3: /c line 3: skipped exec \"x\"\r\n"),
            ("host foo", "debug3: /c line 3: not matched 'host \"h\"' \r\n"),
            ("all", "debug3: /c line 3: matched 'all \"\"' \r\n"),
        ] {
            assert!(v(c, each).is_empty(), "{c}");
        }
    }

    #[test]
    fn an_ssh_that_does_not_tell_is_refused() {
        assert!(varying("", "h").is_err());
        assert!(varying("debug1: Reading configuration data /c\n", "h").is_err());
    }
}
