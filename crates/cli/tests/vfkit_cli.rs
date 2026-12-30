//! What a user sees when `up` checks vfkit: the message and the exit code, from the real binary
//! with the pin compiled into it. macOS only (elsewhere `up` starts OpenVMM).
//!
//! `third_party/vfkit/pin.json` decides which cases run. CI runs this twice: with the file as it
//! is, and with tests/fake/vfkit.py written into it as the pinned build
//! (`third_party/vfkit/test-with-pin.sh`).
#![cfg(target_os = "macos")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use sekimore_vm_vmm::pin;

const OVERRIDE: &str = "SEKIMORE_VM_VFKIT_SHA256";

fn fake() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake/vfkit.py")
}

fn sha(p: &Path) -> String {
    pin::sha256_hex(&mut std::fs::File::open(p).unwrap()).unwrap()
}

struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Home {
        // short: macOS allows 103 bytes in a socket path
        let d = PathBuf::from(format!("/tmp/svc-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("bin")).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        Home(d)
    }

    /// The stand-in as `<home>/bin/vfkit`, with `extra` appended.
    fn vfkit(&self, extra: &str) -> PathBuf {
        let p = self.0.join("bin/vfkit");
        let mut b = std::fs::read(fake()).unwrap();
        b.extend_from_slice(extra.as_bytes());
        std::fs::write(&p, b).unwrap();
        p
    }

    fn run(&self, cmd: &str, sha256: Option<&str>) -> (Option<i32>, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"));
        c.arg(cmd)
            .env("SEKIMORE_VM_HOME", &self.0)
            .env_remove("SEKIMORE_VM_DISKS")
            .env_remove("SEKIMORE_VM_VFKIT")
            .env_remove("SEKIMORE_VM_GVPROXY")
            .env_remove(OVERRIDE);
        if let Some(s) = sha256 {
            c.env(OVERRIDE, s);
        }
        let o = c.output().unwrap();
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }

    /// `up`, which must fail; its message.
    fn up_fails(&self, sha256: Option<&str>) -> String {
        let (code, err) = self.run("up", sha256);
        assert_eq!(code, Some(1), "{err}");
        assert!(err.starts_with("sekimore-vm: up: "), "{err}");
        err
    }

    /// `up` accepts vfkit and stops at the next check: there is no gvproxy in this home.
    fn up_accepts_vfkit(&self, sha256: Option<&str>) {
        let e = self.up_fails(sha256);
        assert!(
            e.contains("bin/gvproxy: no such file, want the pinned gvproxy build"),
            "{e}"
        );
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.run("down", None);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The sha256 the pin wants; `None` while it has no build.
fn pinned() -> Option<String> {
    let p = pin::vfkit();
    p.artifacts.first().map(|a| a.sha256.clone())
}

#[test]
fn no_pin_and_no_sha256_given() {
    if pinned().is_some() {
        return;
    }
    let h = Home::new("none");
    h.vfkit("");
    let e = h.up_fails(None);
    assert!(
        e.contains("no pinned vfkit build") && e.contains(OVERRIDE),
        "{e}"
    );
}

#[test]
fn no_pin_and_the_right_sha256_given() {
    if pinned().is_some() {
        return;
    }
    let h = Home::new("given");
    let vf = h.vfkit("");
    h.up_accepts_vfkit(Some(&sha(&vf)));
}

#[test]
fn no_pin_and_the_wrong_sha256_given() {
    if pinned().is_some() {
        return;
    }
    let h = Home::new("givenbad");
    let vf = h.vfkit("# changed\n");
    let (got, want) = (sha(&vf), sha(&fake()));
    let e = h.up_fails(Some(&want));
    assert!(e.contains(&format!("sha256 {got}, want {want}")), "{e}");
}

/// The cases below return early when their pin is not there: this fails when CI meant it to be.
#[test]
fn the_stand_in_is_pinned_when_the_run_says_so() {
    if std::env::var_os("VFKIT_TEST_EXPECT_PIN").is_some() {
        assert_eq!(pinned(), Some(sha(&fake())));
    }
}

/// Only when the stand-in is what is pinned: the released vfkit is not in the repository.
#[test]
fn pinned_and_the_right_binary() {
    if pinned() != Some(sha(&fake())) {
        return;
    }
    let h = Home::new("right");
    h.vfkit("");
    h.up_accepts_vfkit(None);
    let h = Home::new("rightset");
    h.vfkit("");
    // set to something else: it changes nothing
    h.up_accepts_vfkit(Some(&"0".repeat(64)));
}

#[test]
fn pinned_and_another_binary_with_and_without_its_sha256_given() {
    let Some(want) = pinned() else { return };
    let h = Home::new("wrong");
    let got = sha(&h.vfkit("# changed\n"));
    let e = h.up_fails(None);
    assert!(e.contains(&format!("sha256 {got}, want {want}")), "{e}");
    let h = Home::new("wrongset");
    let got = sha(&h.vfkit("# changed\n"));
    let e = h.up_fails(Some(&got));
    assert!(e.contains(&format!("sha256 {got}, want {want}")), "{e}");
    assert!(e.contains(&format!("{OVERRIDE} is ignored")), "{e}");
}

#[test]
fn a_missing_vfkit() {
    let h = Home::new("missing");
    let given = "a".repeat(64);
    let want = pinned().unwrap_or(given.clone());
    let e = h.up_fails(Some(&given));
    assert!(
        e.contains("bin/vfkit: no such file, want the pinned vfkit build")
            && e.contains(&format!("sha256 {want}")),
        "{e}"
    );
}
