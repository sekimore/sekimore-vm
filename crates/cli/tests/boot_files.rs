//! `sekimore-vm boot-files`: what an image's build calls to pin the kernel and the initrd.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ROOT: &str = "fa6159d0-1def-4585-9286-ac4187b0fdcd";
/// sha256 of [`kernel`] and of "initrd".
const KERNEL_SHA: &str = "d8c9e9e3094d9e9f4c22263bbfa68199fb50283cd5e06f0dabc4c5c31453a631";
const INITRD_SHA: &str = "09e6c018d2c8c4903308613dd1b72484d57eadf12ec50ddc8f52e5accce470f2";

/// Has the marks of an x86 bzImage and of an arm64 Image: a kernel on any host.
fn kernel() -> Vec<u8> {
    let mut k = vec![0u8; 1024];
    k[0x202..0x206].copy_from_slice(b"HdrS");
    k[0x38..0x3c].copy_from_slice(b"ARM\x64");
    k
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("svm-boot-files-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("vmlinuz"), kernel()).unwrap();
    std::fs::write(d.join("initrd.img"), b"initrd").unwrap();
    d
}

fn run(d: &Path, root: &str, initrd_sha: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
        .arg("boot-files")
        .arg(d)
        .args(["--release", "6.12.1", "--root", root])
        .args(["--kernel-sha256", KERNEL_SHA, "--initrd-sha256", initrd_sha])
        .output()
        .unwrap()
}

#[test]
fn it_pins_the_two_files() {
    let d = dir("ok");
    let o = run(&d, ROOT, INITRD_SHA);
    assert!(o.status.success(), "{o:?}");
    let j = std::fs::read_to_string(d.join("boot.json")).unwrap();
    for want in ["6.12.1", ROOT, KERNEL_SHA, INITRD_SHA] {
        assert!(j.contains(want), "{want}: {j}");
    }
}

#[test]
fn a_file_cut_short_or_a_bad_partition_is_refused_and_nothing_is_written() {
    let d = dir("bad");
    let o = run(&d, ROOT, KERNEL_SHA);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("initrd.img: sha256"));
    let o = run(&d, "x init=/bin/sh", INITRD_SHA);
    assert_eq!(o.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&o.stderr).contains("not a partition UUID"));
    assert!(!d.join("boot.json").exists());
}

#[test]
fn a_missing_option_prints_the_usage() {
    let o = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
        .args(["boot-files", "x", "--release", "6.1"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2));
}
