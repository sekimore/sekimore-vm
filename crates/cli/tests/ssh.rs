//! `ssh-config` and `ssh-proxy` on each system, with a zone that answers as it likes. The SSH
//! connection itself is in the acceptance (`live.rs`): it needs a container with sshd.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use sekimore_vm_api::enter::exec_zone;
use sekimore_vm_api::Status;
use sekimore_vm_proto::enter::{Start, ToHost, MAGIC};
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
    /// A home whose zone sends `says` and ends with 0; it checks what it was asked to run.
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
                let s = Start::read_after_magic(&mut c).unwrap();
                assert!(s.root && s.tty.is_none() && s.argv[2].contains("sshd -i"));
                assert!(s.argv[4].starts_with("ssh-ed25519 ") && s.argv[4].len() == 80);
                ToHost::Started.write(&mut c).unwrap();
                for b in &says {
                    let _ = ToHost::Stdout(b.clone()).write(&mut c);
                }
                let _ = ToHost::Exit(0).write(&mut c);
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
        Home(d)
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

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

#[test]
fn the_configuration_is_the_zones_asked_for_and_ssh_reads_it() {
    let h = Home::new("config", vec![]);
    let o = h.run(&["ssh-config"]);
    assert!(o.status.success(), "{}", text(&o.stderr));
    let c = read(&h.ssh("config"));
    assert!(c.contains("Host sekimore-vm.trusted") && !c.contains("sandbox"));
    assert!(text(&o.stdout).contains("  Include \""));
    assert!(!text(&o.stdout).contains("issues/44"));
    let key = read(&h.ssh("id_ed25519"));

    let o = h.run(&["ssh-config", "--sandbox"]);
    assert!(
        text(&o.stdout).contains("can act on this computer")
            && text(&o.stdout).contains("issues/44")
    );
    assert_eq!(read(&h.ssh("id_ed25519")), key, "the key stays");
    // what ssh makes of it, with a person's own settings after it
    let own = h.0.join("own");
    let include = text(&o.stdout);
    let include = include.lines().find(|l| l.contains("Include")).unwrap();
    std::fs::write(
        &own,
        format!("{include}\nHost *\n  ForwardAgent yes\n  User me\n  IdentityFile ~/.ssh/mine\n"),
    )
    .unwrap();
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
        let o = h.run(&["ssh-proxy", "sandbox"]);
        assert!(text(&o.stderr).contains("run sekimore-vm ssh-config"));
        assert!(h.run(&["ssh-config", "--sandbox"]).status.success());
        // one of before the image was built again
        std::fs::write(
            h.ssh("known_hosts.sandbox"),
            "sekimore-vm.sandbox ssh-ed25519 old\n",
        )
        .unwrap();
        let o = h.run(&["ssh-proxy", "sandbox"]);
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
        h.run(&["ssh-config", "--sandbox"]);
        let o = h.run(&["ssh-proxy", "sandbox"]);
        let e = text(&o.stderr);
        assert_eq!(o.status.code(), Some(125), "{e}");
        assert!(e.contains("no host key"), "{e}");
        assert!(o.stdout.is_empty() && !h.ssh("known_hosts.sandbox").exists());
    }
    // the wrong uses
    let h = Home::new("uses", vec![]);
    for a in [
        &["ssh-proxy"][..],
        &["ssh-proxy", "gw"],
        &["ssh-config", "--all"],
    ] {
        assert_eq!(h.run(a).status.code(), Some(2), "{a:?}");
    }
}
