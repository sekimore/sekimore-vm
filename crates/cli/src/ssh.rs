//! SSH into the zones' containers, for editors (VS Code Remote-SSH) and plain `ssh`.
//!
//! `ssh-config` writes a client configuration of its own, with a key for this alone. The person
//! includes it with one line; what the rest of that file changes in it is refused ([`check`]). Its ProxyCommand is `ssh-proxy`: `sshd -i` in the container over the
//! stream of `exec`, so no port listens on the host, in the VM or in the container.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use sekimore_vm_api::enter::{ExecRequest, Raw};
use sekimore_vm_proto::enter::Zone;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::sys::private_dir;

use crate::enter;

mod check;

pub const USAGE: &str =
    "       sekimore-vm ssh-config [--sandbox] [--file <ssh configuration>] | --check | --remove";

/// Behind the last dot as the design has it, `<project>.<zone>`; there is one project so far.
fn host(zone: Zone) -> String {
    format!("sekimore-vm.{}", zone.as_str())
}

/// Runs in the container as its root, with our public key as `$1`. The first line it prints is the
/// host key, made once; the rest is the SSH connection. What sshd allows: sessions, sftp, and
/// connections from the client's side to the container. sshd starts programs without its own
/// variables: `SetEnv` gives them those that `exec` has. A sandbox can change all of this for
/// itself; what protects the host is the client's configuration.
const SSHD: &str = r#"set -eu
[ -x /usr/sbin/sshd ] || { echo "no sshd in this container: build the zone VM's image again" >&2; exit 1; }
d=/var/lib/sekivm-ssh
umask 022
mkdir -p "$d" /run/sshd
exec 9> "$d/lock"
flock 9
[ -s "$d/host.pub" ] || { rm -f "$d/host"; ssh-keygen -q -t ed25519 -N '' -C '' -f "$d/host" < /dev/null >&2; }
printf '%s\n' "$1" > "$d/client.new"
mv "$d/client.new" "$d/client.pub"
(umask 077; awk 'BEGIN {
  s = "SetEnv \"LANG=C.UTF-8\""
  for (k in ENVIRON) {
    v = ENVIRON[k]
    if (k ~ /^(HOME|LANG|LOGNAME|OLDPWD|PATH|PWD|SHELL|SHLVL|TERM|USER|_)$/) continue
    if (k !~ /^[A-Za-z_][A-Za-z0-9_]*$/ || v ~ /[[:cntrl:]]/) continue
    gsub(/[\\"]/, "\\\\&", v)
    s = s " \"" k "=" v "\""
  }
  print s
}' > "$d/sshd.new")
mv "$d/sshd.new" "$d/sshd.conf"
exec 9>&-
cut -d' ' -f1,2 "$d/host.pub"
exec /usr/sbin/sshd -i -f "$d/sshd.conf" -o HostKey="$d/host" -o AuthorizedKeysFile="$d/client.pub" \
  -o AllowUsers=dev -o AuthenticationMethods=publickey -o UsePAM=yes -o PrintMotd=no \
  -o AllowTcpForwarding=local -o AllowStreamLocalForwarding=local -o PermitListen=none \
  -o AllowAgentForwarding=no -o X11Forwarding=no -o PermitTunnel=no \
  -o Subsystem="sftp internal-sftp"
"#;

struct Files {
    dir: PathBuf,
}

impl Files {
    fn new(paths: &Paths) -> Files {
        Files {
            dir: paths.home.join("ssh"),
        }
    }
    fn config(&self) -> PathBuf {
        self.dir.join("config")
    }
    fn key(&self) -> PathBuf {
        self.dir.join("id_ecdsa")
    }
    fn public_key(&self) -> PathBuf {
        self.dir.join("id_ecdsa.pub")
    }
    fn known_hosts(&self, zone: Zone) -> PathBuf {
        self.dir.join(format!("known_hosts.{}", zone.as_str()))
    }
}

/// Of our own key. A rare one, and the only one that our configuration lets ssh offer: keys that a
/// person has for every host are of other kinds, so the zone does not see them.
const KEY_TYPE: &str = "ecdsa-sha2-nistp521";
const HOST_KEY_TYPE: &str = "ssh-ed25519";

/// `<kind> <base64>` and nothing else: the form of a public key line. A comment is cut off.
fn public_key(kind: &str, line: &str) -> Option<String> {
    // the name's length and the name, and what else each key of the kind begins with
    let (begin, len) = match kind {
        KEY_TYPE => ("AAAAE2VjZHNhLXNoYTItbmlzdHA1MjEAAAAIbmlzdHA1MjEAAACF", 232),
        _ => ("AAAAC3NzaC1lZDI1NTE5AAAAI", 68),
    };
    let mut w = line.split(' ');
    let (k, key) = (w.next()?, w.next()?);
    let body = key.trim_end_matches('=');
    let b64 = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    let ok = k == kind && key.len() == len && key.starts_with(begin) && body.bytes().all(b64);
    ok.then(|| format!("{kind} {key}"))
}

/// A path as ssh_config takes it: quoted, with `/` also on Windows, and `%` doubled. `None` for
/// one that cannot be written there.
fn quoted(p: &Path) -> Option<String> {
    Some(plain(p)?.replace('%', "%%"))
}

/// The same for `Include`, which has no way to write a `%` and takes some characters as a pattern.
fn included(p: &Path) -> Option<String> {
    plain(p).filter(|s| !s.contains(['%', '*', '?', '[', ']']))
}

fn plain(p: &Path) -> Option<String> {
    let s = p.to_str()?;
    let s = if cfg!(windows) {
        s.trim_start_matches(r"\\?\").replace('\\', "/")
    } else {
        s.to_string()
    };
    let bad = |c: char| c.is_control() || matches!(c, '"' | '\\' | '$' | '`');
    (!s.contains(bad)).then(|| format!("\"{s}\""))
}

/// What the configuration is written from.
struct Written {
    zones: Vec<Zone>,
    exe: PathBuf,
    home: PathBuf,
    /// The person's configuration, when it is not the one ssh reads by itself.
    file: Option<PathBuf>,
}

/// Our configuration. The first value ssh finds for an option counts, so each one that a
/// `Host *` of the person could turn on is here.
fn config(files: &Files, a: &Written) -> Option<String> {
    let mut s = String::from("# written by sekimore-vm ssh-config; changes here are lost\n");
    for &z in &a.zones {
        let (name, exe, home) = (host(z), quoted(&a.exe)?, quoted(&a.home)?);
        // both as they are now: an editor starts ssh with other variables
        let file = match &a.file {
            Some(f) => format!(" --file {}", quoted(f)?),
            None => String::new(),
        };
        let (key, known) = (quoted(&files.key())?, quoted(&files.known_hosts(z))?);
        s.push_str(&format!(
            "
Host {name}
  HostName {name}
  HostKeyAlias {name}
  User dev
  ProxyCommand {exe} ssh-proxy {zone} --home {home}{file}
  IdentityFile {key}
  IdentitiesOnly yes
  IdentityAgent none
  AddKeysToAgent no
  PreferredAuthentications publickey
  PasswordAuthentication no
  HostbasedAuthentication no
  PubkeyAcceptedKeyTypes {KEY_TYPE}
  HostKeyAlgorithms ssh-ed25519
  UserKnownHostsFile {known}
  GlobalKnownHostsFile none
  StrictHostKeyChecking yes
  UpdateHostKeys no
  VerifyHostKeyDNS no
  CanonicalizeHostname no
  CheckHostIP no
  ForwardAgent no
  ForwardX11 no
  ForwardX11Trusted no
  GatewayPorts no
  ClearAllForwardings no
  SetEnv LANG=C.UTF-8
  RemoteCommand none
  Tunnel no
  PermitLocalCommand no
  ControlMaster no
  ControlPath none
  ServerAliveInterval 15
  ServerAliveCountMax 4
",
            zone = z.as_str()
        ));
    }
    // closes nothing and opens nothing: see `check::CANARY`
    s.push_str(&format!("\nMatch {}\n", check::CANARY));
    Some(s)
}

/// Written whole or not at all; not touched when it says that already.
fn replace(path: &Path, text: &str) -> io::Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(());
    }
    let new = path.with_extension(format!("{}.new", std::process::id()));
    std::fs::write(&new, text)?;
    std::fs::rename(&new, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&new);
    })
}

pub fn ssh_config(args: &[String]) -> ExitCode {
    let usage = || {
        eprintln!("usage:\n{USAGE}");
        ExitCode::from(2)
    };
    let (mut sandbox, mut verb, mut file) = (false, None, None);
    let mut args = args.iter().map(String::as_str);
    while let Some(a) = args.next() {
        match a {
            "--sandbox" if !sandbox => sandbox = true,
            "--check" | "--remove" if verb.is_none() => verb = Some(a),
            "--file" if file.is_none() => match args.next() {
                Some(f) if !f.is_empty() => file = Some(PathBuf::from(f)),
                _ => return usage(),
            },
            _ => return usage(),
        }
    }
    if verb.is_some() && sandbox || verb == Some("--remove") && file.is_some() {
        return usage();
    }
    let r = Paths::from_env()
        .ok_or_else(|| "no home folder: set SEKIMORE_VM_HOME".to_string())
        .and_then(|mut p| {
            let full = |f: &Path| std::path::absolute(f).map_err(|e| e.to_string());
            p.home = full(&p.home)?;
            let file = file.as_deref().map(full).transpose()?;
            match verb {
                Some("--remove") => remove(&p),
                Some(_) => check_all(&p, file.as_deref()),
                None => {
                    let zones: &[Zone] = match sandbox {
                        true => &[Zone::Sandbox, Zone::Trusted],
                        false => &[Zone::Trusted],
                    };
                    write_config(&p, zones, file)
                }
            }
        });
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sekimore-vm: ssh-config: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The hosts that are in our configuration now.
fn written(files: &Files) -> Vec<Zone> {
    let text = std::fs::read_to_string(files.config()).unwrap_or_default();
    [Zone::Sandbox, Zone::Trusted]
        .into_iter()
        .filter(|&z| text.lines().any(|l| l == format!("Host {}", host(z))))
        .collect()
}

fn check_all(paths: &Paths, file: Option<&Path>) -> Result<(), String> {
    let files = Files::new(paths);
    let zones = written(&files);
    if zones.is_empty() {
        return Err("nothing is set up: run sekimore-vm ssh-config".into());
    }
    for z in zones {
        if !check::check(&files.config(), file, &host(z))? {
            return Err(not_included(file, z));
        }
        println!("{}: ok", host(z));
    }
    Ok(())
}

fn not_included(file: Option<&Path>, z: Zone) -> String {
    format!(
        "{} is not in {} as sekimore-vm ssh-config wrote it. Run that again, with --file when ssh \
         reads another file",
        host(z),
        check::name(file)
    )
}

fn write_config(paths: &Paths, zones: &[Zone], file: Option<PathBuf>) -> Result<(), String> {
    let files = Files::new(paths);
    private_dir(&paths.home)
        .and_then(|_| private_dir(&files.dir))
        .map_err(|e| format!("{}: {e}", files.dir.display()))?;
    if !(files.key().exists() && files.public_key().exists()) {
        let _ = std::fs::remove_file(files.key());
        let o = Command::new("ssh-keygen")
            .args([
                "-q",
                "-t",
                "ecdsa",
                "-b",
                "521",
                "-N",
                "",
                "-C",
                "sekimore-vm",
                "-f",
            ])
            .arg(files.key())
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("ssh-keygen: {e}; it comes with the OpenSSH client"))?;
        if !o.status.success() {
            return Err(format!(
                "ssh-keygen: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ));
        }
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let odd = || format!("a path with \" \\ $ or ` in it: {}", files.dir.display());
    let include = included(&files.config()).ok_or_else(|| {
        format!(
            "ssh cannot include a file with % * ? [ or ] in its path: {}",
            files.config().display()
        )
    })?;
    let include = format!("Include {include}");
    let w = Written {
        zones: zones.to_vec(),
        exe,
        home: paths.home.clone(),
        file,
    };
    let text = config(&files, &w).ok_or_else(odd)?;
    replace(&files.config(), &text).map_err(|e| format!("{}: {e}", files.config().display()))?;
    println!(
        "hosts: {}",
        zones
            .iter()
            .map(|&z| host(z))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if zones.contains(&Zone::Sandbox) {
        println!(
            "VS Code in sandbox: the AI there can read and change your files and run programs on this \
             computer. No setting prevents it. https://github.com/sekimore/sekimore-vm/issues/44\n\
             \"sekimore-vm shell sandbox\" does not have this risk."
        );
    }
    let file = w.file.as_deref();
    let mut there = true;
    for &z in zones {
        // wrong in it already, or going to be: said now, and again by each connection
        if !check::check(&files.config(), file, &host(z))? {
            there = false;
            check::check_before(&files.config(), file, &host(z))?;
        }
    }
    if !there {
        println!("as the first line of {}, once:", check::name(file));
        println!("  {include}");
        println!("then: sekimore-vm ssh-config --check");
    }
    Ok(())
}

/// The Include may stay: ssh passes over a file that is not there.
fn remove(paths: &Paths) -> Result<(), String> {
    let files = Files::new(paths);
    let zones = [Zone::Sandbox, Zone::Trusted].map(|z| files.known_hosts(z));
    let own = [files.config(), files.key(), files.public_key()];
    for f in own.iter().chain(&zones) {
        match std::fs::remove_file(f) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", f.display()))
            }
            _ => {}
        }
    }
    println!("removed; the Include line in ~/.ssh/config does nothing now");
    Ok(())
}

/// The container's output: first its host key, then the bytes for ssh.
struct HostKey {
    known_hosts: PathBuf,
    name: String,
    /// The line so far; `None` once the key is taken.
    line: Option<Vec<u8>>,
}

impl HostKey {
    /// ssh reads known_hosts after it has the server's first line, which waits here until the file
    /// is written. The key comes over the VM's own channel, so it needs no question, also after the
    /// image was built again; ssh then takes no other key for this connection.
    fn write(&mut self, b: &[u8], to: &mut impl Write) -> io::Result<()> {
        let Some(line) = &mut self.line else {
            to.write_all(b)?;
            return to.flush();
        };
        line.extend_from_slice(b);
        let odd = || io::Error::other("the container sent no host key");
        let Some(n) = line.iter().position(|&b| b == b'\n') else {
            return if line.len() > 200 { Err(odd()) } else { Ok(()) };
        };
        let rest = line.split_off(n + 1);
        let key = std::str::from_utf8(&line[..n])
            .ok()
            .and_then(|l| public_key(HOST_KEY_TYPE, l));
        let key = key.ok_or_else(odd)?;
        replace(&self.known_hosts, &format!("{} {key}\n", self.name))?;
        self.line = None;
        to.write_all(&rest)?;
        to.flush()
    }
}

/// `ssh-proxy <zone> --home <folder> [--file <ssh configuration>]`, for ssh: its stdin and stdout
/// are the connection.
pub fn ssh_proxy(args: &[String]) -> ExitCode {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let (zone, home, file) = match a[..] {
        [z, "--home", h] => (Zone::from_name(z), h, None),
        [z, "--home", h, "--file", f] => (Zone::from_name(z), h, Some(Path::new(f))),
        _ => (None, "", None),
    };
    let Some(zone) = zone else {
        eprintln!(
            "usage: sekimore-vm ssh-proxy <zone> --home <folder> [--file <file>] (ssh runs it)"
        );
        return ExitCode::from(2);
    };
    match proxy(zone, Path::new(home), file) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("sekimore-vm: ssh: {e}");
            ExitCode::from(enter::FAILED)
        }
    }
}

fn proxy(zone: Zone, home: &Path, file: Option<&Path>) -> Result<u8, String> {
    let paths = Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => Some(home.into()),
        _ => std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    })
    .ok_or("no home folder")?;
    let files = Files::new(&paths);
    let key = std::fs::read_to_string(files.public_key())
        .ok()
        .and_then(|k| public_key(KEY_TYPE, k.trim_end()))
        .ok_or("no key: run sekimore-vm ssh-config")?;
    // before the zone gets a byte: ssh has nothing to talk to yet
    if !check::check(&files.config(), file, &host(zone))? {
        return Err(not_included(file, zone));
    }
    let req = ExecRequest {
        command: ["sh", "-c", SSHD, "sh", &key].map(String::from).to_vec(),
        root: true,
        raw: Raw {
            stdout: true,
            stderr: false,
        },
        tty: None,
    };
    let conn = enter::connect(&paths, zone.as_str(), &req)?;
    let mut first = HostKey {
        known_hosts: files.known_hosts(zone),
        name: host(zone),
        line: Some(Vec::new()),
    };
    enter::session(conn, false, None, |b| first.write(b, &mut io::stdout()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGl2bm1hY2hpbmVzYW5kYm94dHJ1c3RlZHpvbmVrZXkw";

    #[test]
    fn a_public_key_is_one_of_ours_and_nothing_more() {
        assert_eq!(public_key(HOST_KEY_TYPE, KEY).as_deref(), Some(KEY));
        assert_eq!(
            public_key(HOST_KEY_TYPE, &format!("{KEY} a comment")).as_deref(),
            Some(KEY)
        );
        for bad in [
            "",
            "ssh-ed25519",
            &KEY[..KEY.len() - 1],
            &format!("{KEY}A"),
            &format!(" {KEY}"),
            &format!("* {KEY}"),
            &format!("{KEY}\nother {KEY}"),
            &format!("{}\r", &KEY[..KEY.len() - 1]),
            &KEY.replace("ssh-ed25519", "ssh-rsa"),
            &KEY.replace("AAAAC3", "BBBBC3"),
            &format!("@cert-authority * {KEY}"),
        ] {
            assert_eq!(public_key(HOST_KEY_TYPE, bad), None, "{bad:?}");
        }
    }

    #[test]
    fn paths_that_ssh_would_read_otherwise_are_refused() {
        let q = |s: &str| quoted(Path::new(s));
        assert_eq!(q("/a b/100%/c").as_deref(), Some("\"/a b/100%%/c\""));
        for bad in ["/a\"b", "/a$(b)", "/a`b`", "/a\nb"] {
            assert_eq!(q(bad), None, "{bad:?}");
        }
        #[cfg(windows)]
        assert_eq!(q(r"\\?\C:\a b\c.exe").as_deref(), Some("\"C:/a b/c.exe\""));
    }
}
