//! Direct kernel boot: the VMM loads the kernel and the initrd itself, without UEFI and GRUB.
//!
//! The two files belong to the VM's image. They are taken once, when the image is built, before
//! anything untrusted runs in the VM, and lie next to the disk on the host, where no guest can
//! write:
//!
//! ```text
//! <vm>/boot/vmlinuz      the kernel (x86_64: a bzImage; aarch64: the uncompressed Image)
//! <vm>/boot/initrd.img   its initrd
//! <vm>/boot/boot.json    their sha256 and size, the kernel's release, the root partition
//! ```
//!
//! - No `boot.json`: the VM boots with UEFI from its disk, as before. The status says which.
//! - A `boot.json` whose files are missing or differ: the VM does not start. There is no silent
//!   way back to UEFI.
//! - The files are hashed at every start, and what was hashed is what the VMM loads: on Windows
//!   they stay open without write or delete sharing while the VM runs, on Unix the VMM gets a
//!   copy made while hashing, in a folder open to the user only, removed when the VM ends.
//! - A restart does this before the running VM is stopped ([`crate::Vmm::prepare_boot`]): what
//!   goes wrong here (a changed file, a full disk) leaves that VM running.
//! - Nothing is read from the disk or from a running guest at a boot. The file names are fixed
//!   and the command line is built here; `boot.json` gives only the root partition's UUID.
//! - A kernel installed inside the VM is not what boots: the kernel changes with the image
//!   (disk, kernel and initrd together).

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};

use crate::{pin, VmmError};

pub const KERNEL: &str = "vmlinuz";
pub const INITRD: &str = "initrd.img";
pub const MANIFEST: &str = "boot.json";
const FORMAT: u32 = 1;
/// Far above any real kernel or initrd.
const FILE_MAX: u64 = 512 << 20;

/// On the command line of a direct boot, and of no other: the image's initrd then checks that
/// the disk has the kernel's modules.
pub const MARK: &str = "sekivm.boot=direct";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pinned {
    sha256: String,
    size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: u32,
    /// `uname -r` of the kernel, for the messages and the status.
    release: String,
    /// The root partition's GPT UUID.
    root_partuuid: String,
    kernel: Pinned,
    initrd: Pinned,
}

/// How a VM boots.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Boot {
    /// The disk's own boot loader, with UEFI.
    #[default]
    Uefi,
    /// The image's kernel, loaded by the VMM.
    Direct { release: String },
}

/// The checked files of one direct boot. Hold it while the VM runs: dropping it lets go of the
/// files (Windows) or removes the copies (Unix).
#[derive(Debug)]
pub struct Direct {
    kernel: Checked,
    initrd: Checked,
    pub release: String,
    root_partuuid: String,
}

/// One checked file: held open, or a private copy of it that ends with this.
#[derive(Debug)]
struct Checked {
    path: PathBuf,
    is_copy: bool,
    _file: File,
}

impl Drop for Checked {
    fn drop(&mut self) {
        if self.is_copy {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn err(msg: String) -> VmmError {
    VmmError::Spec(msg)
}

fn valid_release(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-_~".contains(&b))
}

/// The version numbers of a release and what kind of kernel it is:
/// `6.12.122+deb13-cloud-arm64` is 6, 12, 122, 13 and `cloud-arm64`. Before the kind only numbers
/// may stand, joined by `.`, `-`, `+` or `+deb`: no text of a guest's own gets through.
fn numbers(release: &str) -> Option<(Vec<u32>, &str)> {
    if !valid_release(release) {
        return None;
    }
    let mut n = Vec::new();
    let mut rest = release;
    loop {
        let len = rest.bytes().take_while(u8::is_ascii_digit).count();
        n.push(rest[..len].parse().ok()?);
        rest = &rest[len..];
        let after = ["+deb", "+", ".", "-"]
            .iter()
            .find_map(|j| rest.strip_prefix(j))?;
        if after.starts_with(|c: char| c.is_ascii_digit()) {
            rest = after;
        } else if rest.starts_with('-') {
            return Some((n, after));
        } else {
            return None;
        }
    }
}

/// Whether `claimed` is the release of a newer kernel of the same kind than `running`. The claim
/// comes from a guest: anything that is not such a release is not.
pub fn is_newer(claimed: &str, running: &str) -> bool {
    match (numbers(claimed), numbers(running)) {
        (Some((c, ck)), Some((r, rk))) => ck == rk && c > r,
        _ => false,
    }
}

fn valid_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// Why these bytes, a file's first ones, are not a kernel the VMM can load on `arch`.
fn not_a_kernel(head: &[u8], arch: &str) -> Option<&'static str> {
    if arch == "aarch64" {
        if head.get(0x38..0x3c) == Some(b"ARM\x64") {
            return None;
        }
        return Some("not an uncompressed arm64 Image (a gzip vmlinuz must be unpacked first)");
    }
    if head.get(0x202..0x206) == Some(b"HdrS") {
        None
    } else {
        Some("not an x86 bzImage")
    }
}

impl Manifest {
    fn check(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!("format {}, want {FORMAT}", self.format));
        }
        if !valid_release(&self.release) {
            return Err(format!("not a kernel release: {:?}", self.release));
        }
        if !valid_uuid(&self.root_partuuid) {
            return Err(format!("not a partition UUID: {:?}", self.root_partuuid));
        }
        for (n, p) in [(KERNEL, &self.kernel), (INITRD, &self.initrd)] {
            if !pin::is_sha256(&p.sha256) {
                return Err(format!("{n}: not a sha256: {:?}", p.sha256));
            }
            if p.size == 0 || p.size > FILE_MAX {
                return Err(format!("{n}: size {}", p.size));
            }
        }
        Ok(())
    }
}

/// The manifest in `dir`; `None` when there is none.
fn manifest(dir: &Path) -> Result<Option<Manifest>, VmmError> {
    let p = dir.join(MANIFEST);
    let f = match File::open(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(VmmError::Io(p, e)),
    };
    let mut b = Vec::new();
    f.take(1 << 16)
        .read_to_end(&mut b)
        .map_err(|e| VmmError::Io(p.clone(), e))?;
    let m: Manifest =
        serde_json::from_slice(&b).map_err(|e| err(format!("{}: {e}", p.display())))?;
    m.check()
        .map_err(|e| err(format!("{}: {e}", p.display())))?;
    Ok(Some(m))
}

/// A file that is copied: whether an error was one of reading it, and not of writing the copy.
struct Source<R> {
    file: R,
    failed: bool,
}

impl<R: Read> Read for Source<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let r = self.file.read(buf);
        self.failed = r.is_err();
        r
    }
}

/// Opens the file `name` of `dir` and checks it against `want`: held (Windows), or copied to
/// `copy` while hashing (Unix). An error leaves no copy.
fn open_checked(
    dir: &Path,
    name: &str,
    want: &Pinned,
    copy: Option<&Path>,
) -> Result<Checked, VmmError> {
    let p = dir.join(name);
    let bad = |what: String| {
        err(format!(
            "{}: {what}. Direct boot takes only the files the image was built with: build the image again",
            p.display()
        ))
    };
    let mut f = match pin::open_exclusive(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(bad("no such file".into())),
        Err(e) => return Err(VmmError::Io(p, e)),
    };
    let io = |e| VmmError::Io(p.clone(), e);
    let size = f.metadata().map_err(io)?.len();
    if size != want.size {
        return Err(bad(format!("{size} bytes, want {}", want.size)));
    }
    // no more than the size is read, whatever the file does meanwhile
    let mut src = Source {
        file: (&mut f).take(want.size),
        failed: false,
    };
    let Some(copy) = copy else {
        let got = pin::sha256_hex(&mut src).map_err(io)?;
        if got != want.sha256 {
            return Err(bad(format!("sha256 {got}, want {}", want.sha256)));
        }
        return Ok(Checked {
            path: p,
            is_copy: false,
            _file: f,
        });
    };
    let cio = |e| VmmError::Io(copy.to_path_buf(), e);
    match std::fs::remove_file(copy) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(cio(e)),
        _ => {}
    }
    let mut out = Checked {
        _file: pin::create_private(copy).map_err(cio)?,
        path: copy.to_path_buf(),
        is_copy: true,
    };
    let got = pin::copy_hashing(&mut src, &mut out._file);
    let got = got.map_err(|e| if src.failed { io(e) } else { cio(e) })?;
    if got != want.sha256 {
        return Err(bad(format!("sha256 {got}, want {}", want.sha256)));
    }
    Ok(out)
}

/// The name of a copy: one of its own each time, since a VM that runs still has its copies while
/// those for its next start are made.
fn copy_name(vm: &str, file: &str) -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!("{vm}-{}-{file}", N.fetch_add(1, Ordering::Relaxed))
}

/// Whether `name`, in the folder of the copies, is one: a daemon that was killed leaves its
/// `<vm>-<n>-<file>` there. Any `<name>-<file>` counts, as nothing else of that form is put there.
pub fn is_copy(name: &str) -> bool {
    [KERNEL, INITRD].iter().any(|f| {
        name.strip_suffix(f)
            .and_then(|n| n.strip_suffix('-'))
            .is_some_and(|vm| !vm.is_empty())
    })
}

/// The checked files in `dir`, or `None` when it has no [`MANIFEST`] (UEFI). `copy`: a folder
/// open to the user only and the VM's name, for the copies (Unix).
pub fn resolve(dir: &Path, copy: Option<(&Path, &str)>) -> Result<Option<Direct>, VmmError> {
    let Some(m) = manifest(dir)? else {
        return Ok(None);
    };
    let to = |name: &str| copy.map(|(d, vm)| d.join(copy_name(vm, name)));
    Ok(Some(Direct {
        kernel: open_checked(dir, KERNEL, &m.kernel, to(KERNEL).as_deref())?,
        initrd: open_checked(dir, INITRD, &m.initrd, to(INITRD).as_deref())?,
        release: m.release,
        root_partuuid: m.root_partuuid,
    }))
}

impl Direct {
    /// The kernel for the VMM to load.
    pub fn kernel(&self) -> &Path {
        &self.kernel.path
    }

    /// The initrd for the VMM to load.
    pub fn initrd(&self) -> &Path {
        &self.initrd.path
    }

    /// The kernel command line, without what the VMM's backend adds (the console).
    ///
    /// `loglevel` and `systemd.log_level` come after OpenVMM's own `debug`, which would make both
    /// log at debug level. A panic resets the VM. That ends OpenVMM, so the daemon notices;
    /// vfkit boots the VM again by itself.
    pub fn cmdline(&self) -> String {
        format!(
            "root=PARTUUID={} ro panic=-1 loglevel=7 systemd.log_level=info {MARK}",
            self.root_partuuid
        )
    }

    pub fn boot(&self) -> Boot {
        Boot::Direct {
            release: self.release.clone(),
        }
    }
}

/// What the image's builder knows about the two files it took from the VM.
pub struct Taken<'a> {
    pub release: &'a str,
    pub root_partuuid: &'a str,
    /// The sha256 the VM computed of its own files: the transfer is checked against them.
    pub kernel_sha256: &'a str,
    pub initrd_sha256: &'a str,
}

/// Writes `dir`'s [`MANIFEST`] for the kernel and the initrd that lie there, last and at once,
/// so a first build
/// that stops half-way leaves UEFI. An older manifest stays as it was, and with other files next
/// to it the VM does not start: an image's builder removes the folder first. `arch`: the guest's, as `std::env::consts::ARCH`.
pub fn pin_files(dir: &Path, t: &Taken, arch: &str) -> Result<(), VmmError> {
    let measure = |name: &str, want: &str| -> Result<(Pinned, Vec<u8>), VmmError> {
        let p = dir.join(name);
        let io = |e| VmmError::Io(p.clone(), e);
        let mut f = File::open(&p).map_err(io)?;
        let mut head = Vec::new();
        (&mut f).take(4096).read_to_end(&mut head).map_err(io)?;
        f.seek(SeekFrom::Start(0)).map_err(io)?;
        let size = f.metadata().map_err(io)?.len();
        let sha256 = pin::sha256_hex(&mut f).map_err(io)?;
        if sha256 != want {
            return Err(err(format!(
                "{}: sha256 {sha256}, the VM's file has {want}",
                p.display()
            )));
        }
        Ok((Pinned { sha256, size }, head))
    };
    let (kernel, head) = measure(KERNEL, t.kernel_sha256)?;
    if let Some(why) = not_a_kernel(&head, arch) {
        return Err(err(format!("{}: {why}", dir.join(KERNEL).display())));
    }
    let (initrd, _) = measure(INITRD, t.initrd_sha256)?;
    let m = Manifest {
        format: FORMAT,
        release: t.release.into(),
        root_partuuid: t.root_partuuid.into(),
        kernel,
        initrd,
    };
    m.check().map_err(err)?;
    let part = dir.join(format!("{MANIFEST}.part"));
    let io = |e| VmmError::Io(part.clone(), e);
    let mut f = File::create(&part).map_err(io)?;
    let json = serde_json::to_string_pretty(&m).map_err(|e| err(e.to_string()))?;
    f.write_all(json.as_bytes())
        .and_then(|_| f.write_all(b"\n"))
        .and_then(|_| f.sync_all())
        .map_err(io)?;
    drop(f);
    std::fs::rename(&part, dir.join(MANIFEST)).map_err(io)
}

/// Files for tests here and of the backends: a folder with a stand-in kernel and initrd, pinned.
#[cfg(test)]
pub(crate) fn pinned_for_tests(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let mut k = vec![0u8; 1024];
    k[0x202..0x206].copy_from_slice(b"HdrS");
    std::fs::write(dir.join(KERNEL), &k).unwrap();
    std::fs::write(dir.join(INITRD), b"initrd").unwrap();
    let sha = |b: &[u8]| pin::sha256_hex(&mut &b[..]).unwrap();
    pin_files(
        dir,
        &Taken {
            release: "6.12.1+deb13-cloud-amd64",
            root_partuuid: "fa6159d0-1def-4585-9286-ac4187b0fdcd",
            kernel_sha256: &sha(&k),
            initrd_sha256: &sha(b"initrd"),
        },
        "x86_64",
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("svm-boot-{}-{name}", std::process::id()));
        pinned_for_tests(&d);
        d
    }

    fn message(r: Result<Option<Direct>, VmmError>) -> String {
        r.unwrap_err().to_string()
    }

    #[test]
    fn without_a_manifest_it_is_uefi_whatever_else_lies_there() {
        let d = dir("none");
        std::fs::remove_file(d.join(MANIFEST)).unwrap();
        assert!(resolve(&d, None).unwrap().is_none());
        assert!(resolve(&d.join("gone"), None).unwrap().is_none());
    }

    #[test]
    fn the_pinned_files_boot_with_a_command_line_built_here() {
        let d = dir("ok");
        let b = resolve(&d, None).unwrap().unwrap();
        assert_eq!(b.kernel(), d.join(KERNEL));
        assert_eq!(b.initrd(), d.join(INITRD));
        drop(b);
        assert!(d.join(KERNEL).exists() && d.join(INITRD).exists());
        let b = resolve(&d, None).unwrap().unwrap();
        assert_eq!(
            b.cmdline(),
            "root=PARTUUID=fa6159d0-1def-4585-9286-ac4187b0fdcd ro panic=-1 loglevel=7 systemd.log_level=info sekivm.boot=direct"
        );
        assert_eq!(
            b.boot(),
            Boot::Direct {
                release: "6.12.1+deb13-cloud-amd64".into()
            }
        );
    }

    #[test]
    fn a_changed_a_grown_or_a_missing_file_is_refused_not_booted_with_uefi() {
        let d = dir("changed");
        std::fs::write(d.join(INITRD), b"inotrd").unwrap();
        let e = message(resolve(&d, None));
        assert!(
            e.contains(INITRD) && e.contains("sha256") && e.contains("build the image again"),
            "{e}"
        );
        std::fs::write(d.join(INITRD), b"initrd and more").unwrap();
        assert!(message(resolve(&d, None)).contains("15 bytes, want 6"));
        std::fs::remove_file(d.join(INITRD)).unwrap();
        assert!(message(resolve(&d, None)).contains("no such file"));
    }

    fn names(d: &Path) -> Vec<String> {
        std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn the_copies_are_what_was_hashed_and_end_with_their_vm() {
        let d = dir("copy");
        let exe = d.join("exe");
        std::fs::create_dir_all(&exe).unwrap();
        let running = resolve(&d, Some((&exe, "gw"))).unwrap().unwrap();
        assert_eq!(std::fs::read(running.initrd()).unwrap(), b"initrd");
        assert_eq!(names(&exe).len(), 2);
        // the next start's, while that VM still runs: its own stay, and go with it
        let next = resolve(&d, Some((&exe, "gw"))).unwrap().unwrap();
        assert_eq!(names(&exe).len(), 4);
        assert!(names(&exe).iter().all(|n| is_copy(n)), "{:?}", names(&exe));
        drop(running);
        assert_eq!(std::fs::read(next.initrd()).unwrap(), b"initrd");
        assert!(next.kernel().exists());
        assert_eq!(names(&exe).len(), 2);
        // a changed initrd: the kernel's copy, made first, goes too
        std::fs::write(d.join(INITRD), b"inotrd").unwrap();
        assert!(resolve(&d, Some((&exe, "gw"))).is_err());
        assert_eq!(names(&exe).len(), 2);
        drop(next);
        assert_eq!(names(&exe), Vec::<String>::new());
    }

    #[test]
    fn only_the_copies_count_as_copies() {
        for n in ["gw-0-vmlinuz", "gw-12-initrd.img", "gw-vmlinuz"] {
            assert!(is_copy(n), "{n}");
        }
        for n in [
            "vfkit",
            "gvproxy",
            "vmlinuz",
            "-vmlinuz",
            "gw-1-vmlinuz.part",
        ] {
            assert!(!is_copy(n), "{n}");
        }
    }

    #[test]
    fn only_a_newer_release_of_the_same_kind_is_newer() {
        let have = "6.12.99+deb13-cloud-arm64";
        for r in [
            "6.12.122+deb13-cloud-arm64",
            "6.13.1+deb13-cloud-arm64",
            "6.12.99+deb13+1-cloud-arm64",
            "6.12.99+deb13.1-cloud-arm64",
            "7.0.0+deb14-cloud-arm64",
        ] {
            assert!(is_newer(r, have), "{r}");
        }
        assert!(is_newer("6.1.0-31-cloud-amd64", "6.1.0-30-cloud-amd64"));
        for r in [
            have,
            "6.12.98+deb13-cloud-arm64",
            "6.12.122+deb13-cloud-amd64",
            "6.12.122+deb13-rt-arm64",
            "",
            "-",
            "99",
            "99999999999999999999999.1-cloud-arm64",
            "7.0.0 -cloud-arm64",
            "99+visit_evil.example.com_now-cloud-arm64",
            "99.now-cloud-arm64",
            "99+debian-cloud-arm64",
            "99-now-cloud-arm64",
            "7.0~rc7-cloud-arm64",
            "7.0.0\u{1b}[2J-cloud-arm64",
        ] {
            assert!(!is_newer(r, have), "{r:?}");
        }
    }

    /// The file cannot be replaced between the check and the VMM's load.
    #[cfg(windows)]
    #[test]
    fn the_files_are_held_while_the_vm_runs() {
        let d = dir("held");
        let b = resolve(&d, None).unwrap().unwrap();
        assert!(std::fs::write(d.join(KERNEL), b"x").is_err());
        assert!(std::fs::remove_file(d.join(INITRD)).is_err());
        assert!(
            std::fs::read(d.join(KERNEL)).is_ok(),
            "the VMM can still read it"
        );
        drop(b);
        assert!(std::fs::remove_file(d.join(INITRD)).is_ok());
    }

    #[test]
    fn a_manifest_that_is_not_ours_is_refused() {
        let d = dir("manifest");
        let good = std::fs::read_to_string(d.join(MANIFEST)).unwrap();
        for (from, to) in [
            ("\"format\": 1", "\"format\": 2"),
            // nothing on the command line but the partition
            (
                "fa6159d0-1def-4585-9286-ac4187b0fdcd",
                "x init=/bin/sh -4585-9286-ac4187b0fd",
            ),
            ("6.12.1+deb13", "6.12.1 deb13"),
            // no file names in it
            ("\"release\"", "\"path\": \"/etc/passwd\", \"release\""),
            ("\"size\": 6", "\"size\": 0"),
            ("{", "["),
        ] {
            assert!(good.contains(from), "{from}");
            std::fs::write(d.join(MANIFEST), good.replacen(from, to, 1)).unwrap();
            let e = message(resolve(&d, None));
            assert!(e.contains(MANIFEST), "{to}: {e}");
        }
        std::fs::write(d.join(MANIFEST), b"").unwrap();
        assert!(resolve(&d, None).is_err());
    }

    #[test]
    fn only_a_complete_transfer_of_a_loadable_kernel_is_pinned() {
        let d = dir("pin");
        std::fs::remove_file(d.join(MANIFEST)).unwrap();
        let k = std::fs::read(d.join(KERNEL)).unwrap();
        let ks = pin::sha256_hex(&mut &k[..]).unwrap();
        let rs = pin::sha256_hex(&mut &b"initrd"[..]).unwrap();
        let t = |kernel_sha256, initrd_sha256, release| Taken {
            release,
            root_partuuid: "fa6159d0-1def-4585-9286-ac4187b0fdcd",
            kernel_sha256,
            initrd_sha256,
        };
        let e = pin_files(&d, &t(&ks, &ks, "6.1"), "x86_64").unwrap_err();
        assert!(e.to_string().contains("the VM's file has"), "{e}");
        let e = pin_files(&d, &t(&ks, &rs, "6.1"), "aarch64").unwrap_err();
        assert!(e.to_string().contains("uncompressed arm64 Image"), "{e}");
        assert!(pin_files(&d, &t(&ks, &rs, "6.1 init=/x"), "x86_64").is_err());
        assert!(!d.join(MANIFEST).exists());
        pin_files(&d, &t(&ks, &rs, "6.1"), "x86_64").unwrap();
        assert!(resolve(&d, None).unwrap().is_some());
        let mut arm = vec![0u8; 64];
        arm[0x38..0x3c].copy_from_slice(b"ARM\x64");
        assert_eq!(not_a_kernel(&arm, "aarch64"), None);
        assert!(not_a_kernel(&arm, "x86_64").is_some());
        assert!(not_a_kernel(b"", "x86_64").is_some());
    }
}
