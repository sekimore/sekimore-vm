//! SSH into the zones' containers, for editors (VS Code Remote-SSH) and plain `ssh`.
//!
//! `ssh-config` writes a client configuration of its own, with a key for this alone. The person
//! includes it with one line. Its ProxyCommand is `ssh-proxy`: `sshd -i` in the container over the
//! stream of `exec`, so no port listens on the host, in the VM or in the container.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use sekimore_vm_api::enter::{ExecRequest, Raw};
use sekimore_vm_proto::enter::Zone;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::sys::private_dir;

use crate::enter;

pub const USAGE: &str = "       sekimore-vm ssh-config [--sandbox] | --remove";

/// Behind the last dot as the design has it, `<project>.<zone>`; there is one project so far.
fn host(zone: Zone) -> String {
    format!("sekimore-vm.{}", zone.as_str())
}

/// Runs in the container as its root, with our public key as `$1`. The first line it prints is the
/// host key, made once; the rest is the SSH connection. What sshd allows: sessions, sftp, and
/// connections from the client's side to the container. A sandbox can change all of this for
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
exec 9>&-
# just started, the container lets nobody but root in yet
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -e /run/nologin ] || break; sleep 1; done
cut -d' ' -f1,2 "$d/host.pub"
exec /usr/sbin/sshd -i -f /dev/null -o HostKey="$d/host" -o AuthorizedKeysFile="$d/client.pub" \
  -o AllowUsers=dev -o AuthenticationMethods=publickey -o UsePAM=yes -o PrintMotd=no \
  -o AllowTcpForwarding=local -o AllowStreamLocalForwarding=local -o PermitListen=none \
  -o AllowAgentForwarding=no -o X11Forwarding=no -o PermitTunnel=no \
  -o SetEnv=LANG=C.UTF-8 -o Subsystem="sftp internal-sftp"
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
        self.dir.join("id_ed25519")
    }
    fn public_key(&self) -> PathBuf {
        self.dir.join("id_ed25519.pub")
    }
    fn known_hosts(&self, zone: Zone) -> PathBuf {
        self.dir.join(format!("known_hosts.{}", zone.as_str()))
    }
}

/// `ssh-ed25519 <base64>` and nothing else: the form of a public key line. A comment is cut off.
fn public_key(line: &str) -> Option<String> {
    let mut w = line.split(' ');
    let (kind, key) = (w.next()?, w.next()?);
    let b64 = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    // 51 bytes: the name's length and the name, the key's length and the key
    let ok = kind == "ssh-ed25519"
        && key.len() == 68
        && key.starts_with("AAAAC3NzaC1lZDI1NTE5AAAAI")
        && key.bytes().all(b64);
    ok.then(|| format!("{kind} {key}"))
}

/// A path as ssh_config takes it: quoted, with `/` also on Windows, and `%` doubled. `None` for
/// one that cannot be written there.
fn quoted(p: &Path) -> Option<String> {
    let s = p.to_str()?;
    let s = if cfg!(windows) {
        s.trim_start_matches(r"\\?\").replace('\\', "/")
    } else {
        s.to_string()
    };
    let bad = |c: char| c.is_control() || matches!(c, '"' | '\\' | '$' | '`');
    (!s.contains(bad)).then(|| format!("\"{}\"", s.replace('%', "%%")))
}

/// Our configuration. The first value ssh finds for an option counts, so each one that a
/// `Host *` of the person could turn on is here.
fn config(files: &Files, exe: &Path, zones: &[Zone]) -> Option<String> {
    let mut s = String::from("# written by sekimore-vm ssh-config; changes here are lost\n");
    for &z in zones {
        let (name, exe) = (host(z), quoted(exe)?);
        let (key, known) = (quoted(&files.key())?, quoted(&files.known_hosts(z))?);
        s.push_str(&format!(
            "
Host {name}
  HostName {name}
  HostKeyAlias {name}
  User dev
  ProxyCommand {exe} ssh-proxy {zone}
  IdentityFile {key}
  IdentitiesOnly yes
  IdentityAgent none
  PreferredAuthentications publickey
  UserKnownHostsFile {known}
  GlobalKnownHostsFile none
  StrictHostKeyChecking yes
  UpdateHostKeys no
  CheckHostIP no
  ForwardAgent no
  ForwardX11 no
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
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match (Paths::from_env(), &args[..]) {
        (Some(p), []) => write_config(&p, &[Zone::Trusted]),
        (Some(p), ["--sandbox"]) => write_config(&p, &[Zone::Sandbox, Zone::Trusted]),
        (Some(p), ["--remove"]) => remove(&p),
        (None, _) => Err("no home folder: set SEKIMORE_VM_HOME".into()),
        _ => {
            eprintln!("usage:\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sekimore-vm: ssh-config: {e}");
            ExitCode::FAILURE
        }
    }
}

fn write_config(paths: &Paths, zones: &[Zone]) -> Result<(), String> {
    let files = Files::new(paths);
    private_dir(&paths.home)
        .and_then(|_| private_dir(&files.dir))
        .map_err(|e| format!("{}: {e}", files.dir.display()))?;
    if !(files.key().exists() && files.public_key().exists()) {
        let _ = std::fs::remove_file(files.key());
        let o = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "sekimore-vm", "-f"])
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
    let text = config(&files, &exe, zones).ok_or_else(odd)?;
    replace(&files.config(), &text).map_err(|e| format!("{}: {e}", files.config().display()))?;
    println!(
        "hosts: {}",
        zones
            .iter()
            .map(|&z| host(z))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!("as the first line of ~/.ssh/config, once:");
    println!("  Include {}", quoted(&files.config()).ok_or_else(odd)?);
    if zones.contains(&Zone::Sandbox) {
        println!(
            "VS Code in sandbox: what runs there, the AI too, can act on this computer through VS Code.\n\
             ssh, shell and exec in a terminal do not have this. https://github.com/sekimore/sekimore-vm/issues/44"
        );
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
        let key = std::str::from_utf8(&line[..n]).ok().and_then(public_key);
        let key = key.ok_or_else(odd)?;
        replace(&self.known_hosts, &format!("{} {key}\n", self.name))?;
        self.line = None;
        to.write_all(&rest)?;
        to.flush()
    }
}

/// `ssh-proxy <zone>`, for ssh: its stdin and stdout are the connection.
pub fn ssh_proxy(args: &[String]) -> ExitCode {
    let zone = match args {
        [z] => Zone::from_name(z),
        _ => None,
    };
    let Some(zone) = zone else {
        eprintln!("usage: sekimore-vm ssh-proxy sandbox|trusted (ssh runs it)");
        return ExitCode::from(2);
    };
    match proxy(zone) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("sekimore-vm: ssh: {e}");
            ExitCode::from(enter::FAILED)
        }
    }
}

fn proxy(zone: Zone) -> Result<u8, String> {
    let paths = Paths::from_env().ok_or("no home folder: set SEKIMORE_VM_HOME")?;
    let files = Files::new(&paths);
    let key = std::fs::read_to_string(files.public_key())
        .ok()
        .and_then(|k| public_key(k.trim_end()))
        .ok_or("no key: run sekimore-vm ssh-config")?;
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
    enter::session(conn, false, |b| first.write(b, &mut io::stdout()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGl2bm1hY2hpbmVzYW5kYm94dHJ1c3RlZHpvbmVrZXkw";

    #[test]
    fn a_public_key_is_one_of_ours_and_nothing_more() {
        assert_eq!(public_key(KEY).as_deref(), Some(KEY));
        assert_eq!(
            public_key(&format!("{KEY} a comment")).as_deref(),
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
            assert_eq!(public_key(bad), None, "{bad:?}");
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
