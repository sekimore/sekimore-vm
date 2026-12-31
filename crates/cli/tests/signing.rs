//! Commits signed with a key that only a real ssh-agent has: git, a gateway that passes on whatever
//! it gets, the guest agent and the daemon's part. The gateway stands for a gw VM that was taken
//! over: what is refused here, the host refused. Needs git, ssh-agent, ssh-add and ssh-keygen; the
//! keys are thrown away and the agent of whoever runs this is not used.
#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use sekimore_vm_api::Status;
use sekimore_vm_guest_agent::Config;
use sekimore_vm_service::runtime::{Api, ApiError};
use sekimore_vm_service::signing::Signing;

/// A gw VM with the guest agent; the gateway waits on `gateway`.
struct Vm(PathBuf);

impl Api for Vm {
    fn ready(&self, _: sekimore_vm_api::Wait) -> Status {
        unimplemented!()
    }
    fn status(&self) -> Status {
        unimplemented!()
    }
    fn up(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn down(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn open_gw(&self) -> Result<UnixStream, ApiError> {
        let (host, vm) = UnixStream::pair().unwrap();
        let cfg = Config {
            incus: "incus".into(),
            control: "/nonexistent".into(),
            build: "/nonexistent".into(),
            signing: Some(self.0.clone()),
            sync: Vec::new(),
            files: "/nonexistent".into(),
            hook: "/nonexistent".into(),
            api: None,
        };
        std::thread::spawn(move || sekimore_vm_guest_agent::serve(vm, &cfg));
        Ok(host)
    }
}

struct Person {
    dir: PathBuf,
    agent: Child,
}

impl Drop for Person {
    fn drop(&mut self) {
        let _ = self.agent.kill();
        let _ = self.agent.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn frame(s: &mut UnixStream) -> Option<Vec<u8>> {
    let mut m = vec![0; 4];
    s.read_exact(&mut m).ok()?;
    let n = u32::from_be_bytes(m[..].try_into().unwrap()) as usize;
    m.resize(4 + n, 0);
    s.read_exact(&mut m[4..]).ok()?;
    Some(m)
}

fn ok(c: &mut Command) -> String {
    let o = c.output().unwrap_or_else(|e| panic!("{c:?}: {e}"));
    let e = String::from_utf8_lossy(&o.stderr).into_owned();
    assert!(o.status.success(), "{c:?}: {e}");
    String::from_utf8(o.stdout).unwrap()
}

impl Person {
    fn new() -> Person {
        let dir = std::env::temp_dir().join(format!("svm-sign-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let agent = Command::new("ssh-agent")
            .args(["-D", "-a"])
            .arg(dir.join("agent"))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let p = Person { dir, agent };
        let end = Instant::now() + Duration::from_secs(10);
        while !p.dir.join("agent").exists() {
            assert!(Instant::now() < end, "no ssh-agent");
            std::thread::sleep(Duration::from_millis(20));
        }
        for k in ["key", "other"] {
            ok(p.cmd("ssh-keygen", "agent").args([
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "me@laptop",
                "-f",
                k,
            ]));
            ok(p.cmd("ssh-add", "agent").args(["-q", k]));
            // from here on only the agent has it
            std::fs::remove_file(p.dir.join(k)).unwrap();
        }
        p
    }

    /// `program` with the agent at `socket` and nothing of the environment's git or ssh.
    fn cmd(&self, program: &str, socket: &str) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &self.dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("SSH_AUTH_SOCK", self.dir.join(socket))
            .current_dir(&self.dir);
        c
    }

    fn zone(&self, program: &str, args: &[&str]) -> Output {
        self.cmd(program, "zone").args(args).output().unwrap()
    }

    /// The gateway: takes the host's stream, and passes the bytes of the zone's clients on.
    fn gateway(&self) {
        let host = UnixListener::bind(self.dir.join("gateway")).unwrap();
        let zone = UnixListener::bind(self.dir.join("zone")).unwrap();
        std::thread::spawn(move || {
            let mut host = host.accept().unwrap().0;
            for c in zone.incoming() {
                let mut c = c.unwrap();
                while let Some(m) = frame(&mut c) {
                    host.write_all(&m).unwrap();
                    c.write_all(&frame(&mut host).unwrap()).unwrap();
                }
            }
        });
    }
}

#[test]
fn a_zone_gets_signatures_of_git_with_the_one_key_and_nothing_else() {
    let p = Person::new();
    p.gateway();
    let line = ok(p.cmd("ssh-keygen", "agent").args(["-lf", "key.pub"]));
    let key = line.split(' ').nth(1).unwrap();
    let settings = sekimore_vm_service::hostconfig::test_home(
        &p.dir.join("config"),
        &format!("[git_signing]\nkey = \"{key}\"\n"),
    );
    let (vm, agent) = (Vm(p.dir.join("gateway")), p.dir.join("agent"));
    std::thread::spawn(move || Signing::new(settings, Some(agent)).run(&vm));

    let public = std::fs::read_to_string(p.dir.join("key.pub")).unwrap();
    std::fs::write(p.dir.join("signers"), format!("me@example {public}")).unwrap();
    let git = |args: &[&str]| ok(p.cmd("git", "zone").arg("-C").arg("work").args(args));
    ok(p.cmd("git", "zone").args(["init", "-q", "work"]));
    let signers = p.dir.join("signers");
    let key_file = p.dir.join("key.pub");
    for (k, v) in [
        ("user.name", "Me"),
        ("user.email", "me@example"),
        ("gpg.format", "ssh"),
        ("user.signingkey", key_file.to_str().unwrap()),
        ("gpg.ssh.allowedSignersFile", signers.to_str().unwrap()),
    ] {
        git(&["config", k, v]);
    }
    git(&["commit", "-q", "-S", "--allow-empty", "-m", "one"]);
    git(&["verify-commit", "HEAD"]);
    git(&["tag", "-s", "v1", "-m", "a tag"]);
    git(&["verify-tag", "v1"]);

    // the other key and the comments stay unknown
    let l = String::from_utf8(p.zone("ssh-add", &["-l"]).stdout).unwrap();
    assert_eq!(l.lines().count(), 1, "{l}");
    assert!(!l.contains("laptop"), "{l}");

    std::fs::write(p.dir.join("text"), "x").unwrap();
    let sign = |socket: &str, key: &str, namespace: &str| {
        let _ = std::fs::remove_file(p.dir.join("text.sig"));
        let args = ["-Y", "sign", "-n", namespace, "-f", key, "text"];
        let o = p.cmd("ssh-keygen", socket).args(args).output().unwrap();
        o.status.success()
    };
    for (key, namespace) in [("key.pub", "file"), ("other.pub", "git")] {
        assert!(sign("agent", key, namespace), "control: {key} {namespace}");
        assert!(!sign("zone", key, namespace), "{key} {namespace}");
    }
    assert!(!p.zone("ssh-add", &["-D"]).status.success());
    let l = ok(p.cmd("ssh-add", "agent").arg("-l"));
    assert_eq!(l.lines().count(), 2, "the agent still has both: {l}");
    // after all the refusals an honest commit still works
    git(&["commit", "-q", "-S", "--allow-empty", "-m", "two"]);
}
