//! `up --daemon`: the real binary starts the real daemon, and no VM. What a client can do with it
//! before anything else is started, and what it cannot: `approve` needs the gateway in the gw VM.
//! Linux only: elsewhere the real daemon would open the system's key store.
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::Value;

struct Home {
    dir: PathBuf,
}

const CONFIG: &str = "name: shop\nallow_domains:\n  - pypi.org\n";

impl Home {
    /// Short: the daemon's sockets are in it.
    fn new(name: &str) -> Home {
        let dir = PathBuf::from(format!("/tmp/svd-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("shop/.sekimore")).unwrap();
        std::fs::write(dir.join("shop/.sekimore/config.yml"), CONFIG).unwrap();
        Home { dir }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"));
        c.args(args)
            .env("SEKIMORE_VM_HOME", &self.dir)
            // nobody's agent, keys or programs
            .env_remove("SEKIMORE_VM_APPROVALS")
            .env_remove("SSH_AUTH_SOCK")
            .env("SEKIMORE_VM_OPENVMM", self.dir.join("no-openvmm"))
            .env("SEKIMORE_VM_VFKIT", self.dir.join("no-vfkit"))
            .env("SEKIMORE_VM_GVPROXY", self.dir.join("no-gvproxy"))
            .stdin(Stdio::null());
        c
    }

    /// The exit code, stdout and stderr.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let o = self.command(args).output().unwrap();
        let t = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (o.status.code().unwrap(), t(&o.stdout), t(&o.stderr))
    }

    fn file(&self) -> String {
        self.dir
            .join("shop/.sekimore/config.yml")
            .display()
            .to_string()
    }

    fn json(&self, args: &[&str]) -> Value {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(out.lines().count(), 1, "one object on one line: {out}");
        serde_json::from_str(&out).unwrap()
    }

    /// No file of the VMs' disks, nothing fetched.
    fn no_disks(&self) {
        let left: Vec<_> = walk(&self.dir)
            .into_iter()
            .filter(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.ends_with(".raw") || n.ends_with(".qcow2") || n.ends_with(".img")
            })
            .collect();
        assert!(left.is_empty(), "{left:?}");
        assert!(!self.dir.join("images").exists());
    }
}

fn walk(d: &std::path::Path) -> Vec<PathBuf> {
    let mut all = vec![];
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            all.extend(walk(&p));
        } else {
            all.push(p);
        }
    }
    all
}

impl Drop for Home {
    fn drop(&mut self) {
        // the daemon this test started, by its own API: nothing else is stopped
        let _ = self.command(&["down"]).output();
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_dir_all(format!("{}-work", self.dir.display()));
    }
}

#[test]
fn it_starts_the_daemon_alone_once_and_down_ends_it() {
    let h = Home::new("once");
    let (code, before, err) = h.run(&["fetch", "--check", "--json"]);
    assert_eq!(code, 0, "{err}");
    let first = h.json(&["up", "--daemon", "--json"]);
    assert_eq!(first["started"], true, "{first}");
    let pid = first["daemon"]["pid"].as_u64().unwrap();
    assert!(pid > 0);
    assert_eq!(first["daemon"]["version"], env!("CARGO_PKG_VERSION"));
    // again: the same daemon, and success
    let again = h.json(&["up", "--daemon", "--json"]);
    assert_eq!(again["started"], false, "{again}");
    assert_eq!(again["daemon"]["pid"].as_u64(), Some(pid));
    let (code, out, err) = h.run(&["up", "--daemon"]);
    assert_eq!(
        (code, out.as_str()),
        (0, format!("daemon running, pid {pid}\n").as_str()),
        "{err}"
    );

    // the daemon runs, no VM does
    let (code, out, err) = h.run(&["status", "--json"]);
    assert_eq!(code, 0, "{err}");
    let st: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(st["daemon"]["pid"].as_u64(), Some(pid));
    let states: Vec<&str> = st["vms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["stopped", "stopped"], "{out}");
    h.no_disks();
    // the images are as they were: a fetch or an up after it finds what it would have found
    let (code, after, err) = h.run(&["fetch", "--check", "--json"]);
    assert_eq!((code, after), (0, before), "{err}");

    let (code, _, err) = h.run(&["down"]);
    assert_eq!(code, 0, "{err}");
    let (code, out, _) = h.run(&["status", "--json"]);
    assert_eq!(code, 0);
    let st: Value = serde_json::from_str(&out).unwrap();
    assert!(st["daemon"].is_null(), "{out}");

    // and once more from nothing, in words
    let (code, out, err) = h.run(&["up", "--daemon"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("daemon started, pid "), "{out}");
}

#[test]
fn two_at_once_both_succeed_with_one_daemon() {
    let h = Home::new("race");
    let all: Vec<Value> = std::thread::scope(|s| {
        let runs: Vec<_> = (0..4)
            .map(|_| s.spawn(|| h.json(&["up", "--daemon", "--json"])))
            .collect();
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    });
    let started = all.iter().filter(|v| v["started"] == true).count();
    assert_eq!(started, 1, "{all:?}");
    let pids: std::collections::BTreeSet<_> =
        all.iter().map(|v| v["daemon"]["pid"].as_u64()).collect();
    assert_eq!(pids.len(), 1, "{all:?}");
}

#[test]
fn what_it_refuses_is_a_usage_error_and_starts_nothing() {
    let h = Home::new("usage");
    for args in [
        &["up", "--daemon", "--fresh"][..],
        &["up", "--daemon", "-v"],
        &["up", "--daemon", "shop"],
        &["up", "shop", "--daemon"],
        &["up", "--daemon", "--json", "--json2"],
    ] {
        let (code, out, err) = h.run(args);
        assert_eq!(code, 2, "{args:?}: {out}{err}");
        assert_eq!(out, "", "{args:?}");
        assert!(err.starts_with("usage: "), "{args:?}: {err}");
    }
    assert!(!h.dir.join("api/api.sock").exists());

    // no folder to keep anything in
    let o = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
        .args(["up", "--daemon", "--json"])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(o.stdout, b"");
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        "sekimore-vm: up: no home folder: set SEKIMORE_VM_HOME\n"
    );
}

/// The gateway reads the rules, for the look and for `--id`: with the daemon alone nothing is
/// shown and nothing is kept.
#[test]
fn approve_needs_the_gateway_and_keeps_nothing_without_it() {
    let h = Home::new("approve");
    h.json(&["up", "--daemon", "--json"]);
    let file = h.file();
    let said = "sekimore-vm: approve: the gw VM does not run: run up\n";
    let (code, out, err) = h.run(&["approve", "shop", "--file", &file, "--json"]);
    assert_eq!((code, out.as_str(), err.as_str()), (1, "", said));
    let id = "0".repeat(64);
    let (code, out, err) = h.run(&["approve", "shop", "--file", &file, "--id", &id, "--json"]);
    assert_eq!((code, out.as_str(), err.as_str()), (1, "", said));
    // no approval, no key
    let kept: Vec<_> = walk(&h.dir.join("approvals"));
    assert!(kept.is_empty(), "{kept:?}");
    h.no_disks();
}

#[test]
fn folders_and_the_list_of_credentials_work_with_the_daemon_alone() {
    let h = Home::new("creds");
    // without a daemon: the values are kept only while one runs
    let (code, _, err) = h.run(&["credentials", "ls", "--json"]);
    assert_eq!(code, 1);
    assert!(err.contains("no daemon runs"), "{err}");

    h.json(&["up", "--daemon", "--json"]);
    let (code, out, err) = h.run(&["credentials", "ls", "--json"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        Value::Array(vec![])
    );
    // the daemon learns what is approved from approve or up, neither of which runs without the gw
    // VM: every name is refused, before a value is read
    let (code, out, err) = h.run(&["credentials", "set", "anthropic"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(
        err,
        "sekimore-vm: credentials: the approved rules have no model credential anthropic: approve rules that name it first\n"
    );

    // the host config is written as without a daemon, and read back; a folder outside sekimore-vm's
    let work = PathBuf::from(format!("{}-work", h.dir.display()));
    std::fs::create_dir_all(&work).unwrap();
    let work = work.display().to_string();
    let (code, out, err) = h.run(&["config", "shop.folders.work", &work]);
    assert_eq!(code, 0, "{out}{err}");
    let (code, out, err) = h.run(&["config", "shop.folders.work"]);
    assert_eq!((code, out.trim()), (0, work.as_str()), "{err}");
    h.no_disks();
}
