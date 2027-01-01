//! `sekimore-vm fetch` as a person runs it, against a mock registry on 127.0.0.1 (Issue #240).
//! The mock follows the OCI distribution spec and ghcr as far as known from memory: see its
//! header.

use std::path::PathBuf;
use std::process::Command;

use sekimore_vm_sync::testdir::TestDir;

#[allow(dead_code)]
#[path = "../../service/src/images/mock.rs"]
mod mock;

fn target() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

struct Home {
    d: TestDir,
}

impl Home {
    fn new(pin: &str) -> Home {
        let d = TestDir::new();
        std::fs::create_dir_all(d.join("u")).unwrap();
        std::fs::write(d.join("pin.json"), pin).unwrap();
        Home { d }
    }

    fn disks(&self) -> PathBuf {
        self.d.join("u/state/vm")
    }

    /// Exit code, stdout, stderr.
    fn cli(&self, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
            .args(args)
            .env("HOME", self.d.join("u"))
            .env("SEKIMORE_VM_HOME", self.d.join("u/state"))
            .env("SEKIMORE_VM_CONFIG", self.d.join("none.toml"))
            .env("SEKIMORE_VM_IMAGES_PIN", self.d.join("pin.json"))
            .env_remove("SEKIMORE_VM_DISKS")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("https_proxy")
            .env_remove("HTTPS_PROXY")
            .env_remove("http_proxy")
            .env_remove("ALL_PROXY")
            .current_dir(self.d.join("u"))
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (o.status.code().unwrap(), text(o.stdout), text(o.stderr))
    }
}

#[test]
fn fetch_places_the_disks_then_finds_them_there() {
    let i = mock::images();
    let s = i.serve(mock::Opts::default());
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, out, err) = h.cli(&["fetch"]);
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert_eq!(
        out,
        format!("images 0.0.1 ({}): placed 3 of 3 disks\n", target())
    );
    for f in [
        "gw/disk.raw",
        "gw/boot/vmlinuz",
        "gw/boot/initrd.img",
        "zone/disk.raw",
        "image/zone/disk.raw",
    ] {
        assert!(h.disks().join(f).is_file(), "{f}");
    }
    let (code, out, err) = h.cli(&["fetch", "-v"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        format!("images 0.0.1 ({}): the disks are there\n", target())
    );
    assert_eq!(
        err.lines().filter(|l| l.starts_with("had ")).count(),
        6,
        "{err}"
    );
    assert_eq!(
        err.lines().filter(|l| l.starts_with("kept ")).count(),
        3,
        "{err}"
    );
}

#[test]
fn no_pinned_images_for_this_computer() {
    let i = mock::images();
    // a pin with no target at all, and one with another computer's
    let empty = r#"{"registry":"ghcr.io","repository":"sekimore/vm-images","version":"","made_from":"","targets":[]}"#;
    for pin in [empty.to_string(), i.pin("ghcr.io", "other-os")] {
        let h = Home::new(&pin);
        let (code, out, err) = h.cli(&["fetch"]);
        assert_eq!(code, 1, "{out}");
        assert_eq!(
            err,
            format!("sekimore-vm: fetch: this build pins no images for {}: the acceptance kit builds them (test/accept)\n", target())
        );
        assert!(!h.disks().exists());
    }
}

#[test]
fn a_blob_with_another_digest_is_one_line_and_nothing_is_placed() {
    let i = mock::images();
    let s = i.serve(mock::Opts {
        corrupt: true,
        ..Default::default()
    });
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, out, err) = h.cli(&["fetch"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(
        err.starts_with("sekimore-vm: fetch: ") && err.contains("not the pinned sha256:"),
        "{err}"
    );
    assert!(!h.disks().join("gw/disk.raw").exists());
}

#[test]
fn a_fetch_cut_short_is_taken_up_by_the_next() {
    let i = mock::images();
    let s = i.serve(mock::Opts {
        cut_each: Some(1000),
        ..Default::default()
    });
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, _, err) = h.cli(&["fetch"]);
    assert_eq!(code, 1);
    assert!(err.contains("cut short at 3000 of"), "{err}");
    let mut n = 0;
    let out = loop {
        n += 1;
        let (code, out, err) = h.cli(&["fetch"]);
        if code == 0 {
            break out;
        }
        assert!(err.contains("cut short"), "{err}");
        assert!(n < 40, "{err}");
    };
    assert!(out.ends_with("placed 3 of 3 disks\n"), "{out}");
    assert!(s.lines().iter().any(|l| l.ends_with("range=bytes=3000-")));
}

#[test]
fn through_the_upstream_proxy_of_the_host_config() {
    let i = mock::images();
    let s = i.serve(mock::Opts::default());
    let px = mock::proxy_at(&mock::outside_ip(), None);
    let h = Home::new(&i.pin(&s.url, &target()));
    let (code, _, err) = h.cli(&["config", "proxy.url", &px.url]);
    assert_eq!(code, 0, "{err}");
    let (code, out, err) = h.cli(&["fetch"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.ends_with("placed 3 of 3 disks\n"), "{out}");
    let log = px.lines();
    assert!(
        log.iter().any(|l| l.contains("/manifests/sha256:")),
        "{log:?}"
    );
    assert_eq!(
        log.iter().filter(|l| l.contains("/blob/")).count(),
        6,
        "{log:?}"
    );
}
