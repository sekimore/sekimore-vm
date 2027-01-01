//! `ssh-config` and `ssh-proxy` on each system, with a zone that answers as it likes. The SSH
//! connection itself is in the acceptance (`live.rs`): it needs a container with sshd.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use sekimore_vm_api::enter::exec_zone;
use sekimore_vm_api::Status;
use sekimore_vm_proto::enter::{Ask, ToHost, MAGIC};
use sekimore_vm_service::enter;
use sekimore_vm_service::http::read_request;
use sekimore_vm_service::runtime::{Api, ApiError};
use sekimore_vm_service::sock::{Listener, Stream};

const KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGl2bm1hY2hpbmVzYW5kYm94dHJ1c3RlZHpvbmVrZXkw";

struct Vm(PathBuf);

impl Api for Vm {
    fn status(&self) -> Status {
        unimplemented!()
    }
    fn up(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn ready(&self, _: sekimore_vm_api::Wait) -> Status {
        unimplemented!()
    }
    fn down(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn open_zone(&self) -> Result<Stream, ApiError> {
        Stream::connect(&self.0).map_err(|e| ApiError::Failed(e.to_string()))
    }
}

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Home {
    /// A home whose zone sends `says` and ends with 0, or has no such program
    /// when that is nothing; it checks what it was asked to run.
    fn new(name: &str, says: Vec<Vec<u8>>) -> Home {
        let d = std::env::temp_dir().join(format!("svm-ssh-{name}-{}", std::process::id()));
        std::fs::create_dir_all(d.join("api")).unwrap();
        let vm: &'static Vm = Box::leak(Box::new(Vm(d.join("zone.sock"))));
        let l = Listener::bind(vm.0.clone()).unwrap();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                let mut m = [0u8; 4];
                c.read_exact(&mut m).unwrap();
                assert_eq!(m, MAGIC);
                let Ask::Exec(s) = Ask::read_after_magic(&mut c).unwrap() else {
                    panic!("not a session")
                };
                assert!(s.root && s.tty.is_none() && s.argv[3].contains("AuthorizedKeysFile="));
                assert!(!s.argv[3].contains('\r'), "the script has CR");
                assert!(s.argv[5].starts_with("ecdsa-sha2-nistp521 ") && s.argv[5].len() == 252);
                ToHost::Started.write(&mut c).unwrap();
                for b in &says {
                    let _ = ToHost::Stdout(b.clone()).write(&mut c);
                }
                let code = if says.is_empty() { 127 } else { 0 };
                let _ = ToHost::Exit(code).write(&mut c);
            }
        });
        let l = Listener::bind(d.join("api").join("api.sock")).unwrap();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                let r = read_request(&mut c).unwrap();
                enter::serve(vm, c, &r.method, exec_zone(&r.path).unwrap(), &r.body);
            }
        });
        std::fs::write(d.join("own"), "").unwrap();
        Home(d)
    }

    /// The person's ssh configuration, instead of the one of whoever runs this.
    fn own(&self) -> String {
        self.0.join("own").to_str().unwrap().into()
    }

    fn write_own(&self, text: &str) {
        std::fs::write(self.own(), text).unwrap();
    }

    fn set_up(&self, args: &[&str]) -> Output {
        self.run(&[&["ssh-config", "--file", &self.own()], args].concat())
    }

    /// Set up, with the Include line in the person's file and `more` around it.
    fn included(&self, before: &str, after: &str) -> Output {
        self.write_own("");
        let o = self.set_up(&["--sandbox"]);
        assert!(o.status.success(), "{}", text(&o.stderr));
        let next = format!("ssh-config --check --file \"{}\"\n", self.own());
        assert!(text(&o.stdout).ends_with(&next), "{}", text(&o.stdout));
        let line = include(&o);
        self.write_own(&format!("{before}\n{line}\n{after}\n"));
        o
    }

    /// `ssh-proxy` as the configuration has it, started without this program's variables.
    fn proxy(&self, zone: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
            .args(["ssh-proxy", zone, "--home", self.0.to_str().unwrap()])
            .args(["--file", &self.own()])
            .env_remove("SEKIMORE_VM_HOME")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
            .args(args)
            .env("SEKIMORE_VM_HOME", &self.0)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn ssh(&self, name: &str) -> PathBuf {
        self.0.join("ssh").join(name)
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn include(o: &Output) -> String {
    let t = text(&o.stdout);
    let l = t.lines().find(|l| l.starts_with("  Include "));
    l.unwrap_or_else(|| panic!("{t}")).trim().to_string()
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

#[test]
fn the_configuration_is_the_zones_asked_for_and_ssh_reads_it() {
    let h = Home::new("config", vec![]);
    let o = h.set_up(&[]);
    assert!(o.status.success(), "{}", text(&o.stderr));
    let c = read(&h.ssh("config"));
    assert!(c.contains("Host sekimore-vm.trusted") && !c.contains("sandbox"));
    assert!(text(&o.stdout).contains("  Include \""));
    assert!(!text(&o.stdout).contains("issues/44"));
    let key = read(&h.ssh("id_ecdsa"));

    let o = h.set_up(&["--sandbox"]);
    let t = text(&o.stdout);
    assert!(t.contains("can read and change your files and run programs on this computer"));
    assert!(t.contains("No setting prevents it") && t.contains("issues/44"));
    assert_eq!(read(&h.ssh("id_ecdsa")), key, "the key stays");
    // what ssh makes of it, with a person's own settings after it
    let own = h.0.join("own");
    h.write_own(&format!(
        "{}\nHost *\n  ForwardAgent yes\n  User me\n  IdentityFile ~/.ssh/mine\n",
        include(&o)
    ));
    let ssh = |host: &str| {
        let o = Command::new("ssh")
            .arg("-G")
            .arg("-F")
            .arg(&own)
            .arg(host)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", text(&o.stderr));
        text(&o.stdout).to_lowercase()
    };
    let g = ssh("sekimore-vm.sandbox");
    for want in [
        "user dev",
        "forwardagent no",
        "forwardx11 no",
        "identitiesonly yes",
        "identityagent none",
        "permitlocalcommand no",
    ] {
        assert!(g.lines().any(|l| l.trim() == want), "{want}: {g}");
    }
    assert!(g.contains("ssh-proxy sandbox") && g.contains("known_hosts.sandbox"));
    // others are as they were
    let g = ssh("example.com");
    assert!(g.contains("user me") && !g.contains("ssh-proxy"));

    let o = h.run(&["ssh-config", "--remove"]);
    assert!(o.status.success());
    assert_eq!(std::fs::read_dir(h.0.join("ssh")).unwrap().count(), 0);
    assert!(
        ssh("sekimore-vm.sandbox").contains("user me"),
        "a missing file is passed over"
    );
}

#[test]
fn the_host_key_goes_to_known_hosts_and_the_rest_to_ssh() {
    let rest = b"SSH-2.0-x\r\n\x00\xff\n\x1b]0;t\x07";
    let all = [format!("{KEY}\n").as_bytes(), rest].concat();
    for says in [vec![all.clone()], all.iter().map(|b| vec![*b]).collect()] {
        let h = Home::new("key", says);
        assert_eq!(h.proxy("sandbox").status.code(), Some(125));
        h.included("", "");
        // one of before the image was built again
        std::fs::write(
            h.ssh("known_hosts.sandbox"),
            "sekimore-vm.sandbox ssh-ed25519 old\n",
        )
        .unwrap();
        let o = h.proxy("sandbox");
        assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
        assert_eq!(o.stdout, rest);
        assert_eq!(
            read(&h.ssh("known_hosts.sandbox")),
            format!("sekimore-vm.sandbox {KEY}\n")
        );
        assert!(!h.ssh("known_hosts.trusted").exists());
    }
}

#[test]
fn a_container_cannot_write_anything_else_into_known_hosts() {
    let cases: [Vec<u8>; 5] = [
        format!("* {KEY}\nSSH-2.0-x\r\n").into_bytes(),
        format!("{}\r\nSSH", &KEY[..KEY.len() - 1]).into_bytes(),
        b"SSH-2.0-OpenSSH\r\n".to_vec(),
        vec![b'a'; 30_000],
        b"\n".to_vec(),
    ];
    for says in cases {
        let h = Home::new("bad", vec![says.clone()]);
        h.included("", "");
        let o = h.proxy("sandbox");
        let e = text(&o.stderr);
        assert_eq!(o.status.code(), Some(125), "{e}");
        assert!(e.contains("no host key"), "{e}");
        assert!(o.stdout.is_empty() && !h.ssh("known_hosts.sandbox").exists());
    }
    // a command that is not there: its exit code, and no guess at the image's age
    let h = Home::new("old-image", vec![]);
    h.included("", "");
    let o = h.proxy("sandbox");
    assert_eq!(o.status.code(), Some(127));
    assert!(
        !text(&o.stderr).contains("image again"),
        "{}",
        text(&o.stderr)
    );
    // the wrong uses
    let h = Home::new("uses", vec![]);
    for a in [
        &["ssh-proxy"][..],
        &["ssh-proxy", "sandbox"],
        &["ssh-proxy", "gw", "--home", "/x"],
        &["ssh-config", "--file"],
        &["ssh-config", "--check", "--sandbox"],
        &["ssh-config", "--all"],
    ] {
        assert_eq!(h.run(a).status.code(), Some(2), "{a:?}");
    }
}

/// ssh adds these up, or takes the first one: a `Host *` of the person would act on the zone.
#[test]
fn what_the_persons_configuration_changes_is_refused_and_named() {
    let agent = "Host *\n  ForwardAgent yes\n  IdentityAgent /tmp/agent";
    let cases = [
        (
            "",
            "Host *\n  RemoteForward 18272 127.0.0.1:80",
            "remoteforward 18272",
        ),
        ("", "Host *\n  SendEnv SECRET_*", "sendenv SECRET_*"),
        (
            "",
            "Host *\n  LocalForward 18273 127.0.0.1:80",
            "localforward 18273",
        ),
        (agent, "", "forwardagent yes"),
        (agent, "", "identityagent /tmp/agent"),
        ("SetEnv TOKEN=abc", "", "setenv TOKEN"),
        (
            "StrictHostKeyChecking no",
            "",
            "stricthostkeychecking false",
        ),
        ("ForwardX11 yes", "", "forwardx11 yes"),
    ];
    // `ssh -G` asks for a shell, these come true for a command
    let varying = [
        (
            "",
            "Match exec \"exit 0\"\n  SendEnv LANG",
            "Match exec \"exit 0\"",
        ),
        (
            "Match user dev\n  Compression yes\nMatch all",
            "",
            "Match user dev",
        ),
    ];
    let cases = cases.into_iter().chain(varying);
    let h = Home::new("person", vec![format!("{KEY}\nin").into_bytes()]);
    for (before, after, named) in cases {
        h.included(before, after);
        let (check, again) = (h.set_up(&["--check"]), h.set_up(&["--sandbox"]));
        let o = h.proxy("sandbox");
        for (o, code) in [(&check, 1), (&again, 1), (&o, 125)] {
            let e = text(&o.stderr);
            assert_eq!(o.status.code(), Some(code), "{named}: {e}");
            assert!(e.contains(&format!("  {named}")), "{named}: {e}");
            assert!(
                e.contains("Host * !sekimore-vm.*") && !e.contains("abc"),
                "{e}"
            );
        }
        assert!(o.stdout.is_empty(), "ssh got a byte: {named}");
    }
    // with the pattern that the message names, and with what does no harm
    h.included(
        "",
        "Host * !sekimore-vm.*\n  RemoteForward 18272 127.0.0.1:80\n  ForwardAgent yes\n\
         Match host !sekimore-vm.*,* exec \"exit 0\"\n  RemoteForward 18272 127.0.0.1:80\n\
         Host *\n  SendEnv LANG LC_*\n  Compression yes\n  ServerAliveInterval 60\n\
         \x20 IgnoreUnknown UseKeychain\n  UseKeychain yes\n  IdentityFile ~/.ssh/svm-not-there",
    );
    let o = h.set_up(&["--check"]);
    assert!(o.status.success(), "{}", text(&o.stderr));
    assert_eq!(
        text(&o.stdout),
        "sekimore-vm.sandbox: ok\nsekimore-vm.trusted: ok\n"
    );
    assert_eq!(h.proxy("sandbox").stdout, b"in");
}

#[test]
fn the_persons_configuration_is_looked_at_before_the_line_is_in_it() {
    let h = Home::new("before", vec![format!("{KEY}\nin").into_bytes()]);
    h.write_own("Host *\n  RemoteForward 18272 127.0.0.1:80\n");
    let o = h.set_up(&["--sandbox"]);
    let e = text(&o.stderr);
    assert!(
        !o.status.success() && e.contains("remoteforward 18272"),
        "{e}"
    );
    assert!(e.contains(&h.own()) && !e.contains(".try"), "{e}");
    // without the line nothing connects, whatever the caller does
    h.write_own("");
    assert!(h.set_up(&["--sandbox"]).status.success());
    for o in [h.set_up(&["--check"]), h.proxy("sandbox")] {
        assert!(!o.status.success() && text(&o.stderr).contains("is not in"));
    }
    assert!(std::fs::read_dir(h.0.join("ssh")).unwrap().all(|f| !f
        .unwrap()
        .file_name()
        .to_str()
        .unwrap()
        .contains(".try")));
}

/// OpenSSH 10 has criteria that `ssh -G` without a command answers otherwise than the connection.
#[test]
fn a_match_on_the_command_is_refused_where_ssh_has_it() {
    let h = Home::new("command", vec![]);
    for m in ["sessiontype exec", "command *", "command sh"] {
        h.included("", "");
        let line = read(Path::new(&h.own()));
        h.write_own(&format!(
            "{line}Match {m}\n  RemoteForward 18272 127.0.0.1:80\n"
        ));
        for o in [h.set_up(&["--check"]), h.proxy("sandbox")] {
            let e = text(&o.stderr);
            // an ssh that does not know the word stops with its own message
            let named = e.contains(&format!("Match {m}   (")) || e.contains("ssh -G: ");
            assert!(!o.status.success() && named, "{m}: {e}");
            assert!(o.stdout.is_empty());
        }
    }
}

/// ssh cuts the line that says which criteria it read.
#[test]
fn a_match_too_long_for_the_log_is_refused() {
    let h = Home::new("long", vec![]);
    h.included("", "");
    let line = read(Path::new(&h.own()));
    let hosts: Vec<String> = (0..60)
        .map(|n| format!("host-number-{n}.example.com"))
        .collect();
    let hosts = hosts.join(",");
    for (m, fine) in [
        (format!("host {hosts},* user nobody"), false),
        (format!("host {hosts} user nobody"), true),
    ] {
        h.write_own(&format!(
            "{line}Match {m}\n  RemoteForward 18272 127.0.0.1:80\n"
        ));
        let o = h.set_up(&["--check"]);
        assert_eq!(o.status.success(), fine, "{m}: {}", text(&o.stderr));
        assert!(fine || text(&o.stderr).contains("Match host host-number-0."));
    }
}
