//! The pinned builds of what the runtime starts: OpenVMM (`third_party/openvmm/pin.json`: the
//! fork's commit and the sha256 of its binary per target), vfkit (`third_party/vfkit/pin.json`)
//! and gvproxy (`third_party/gvproxy/pin.json`). The runtime starts nothing else.

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::Verified;

const OPENVMM_PIN: &str = include_str!("../../../third_party/openvmm/pin.json");
const VFKIT_PIN: &str = include_str!("../../../third_party/vfkit/pin.json");
const GVPROXY_PIN: &str = include_str!("../../../third_party/gvproxy/pin.json");

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Pin {
    /// What the pin is for (`openvmm`, `vfkit`, `gvproxy`), for the messages.
    #[serde(skip)]
    pub what: String,
    pub repository: String,
    /// The source commit; empty when the pin names a release by its tag only.
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub tag: String,
    /// The binaries per target. Empty while nothing built is pinned (vfkit before its first signed
    /// release).
    #[serde(default)]
    pub artifacts: Vec<Artifact>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Artifact {
    /// `<arch>-<os>` as Rust names them, e.g. `x86_64-windows`.
    pub target: String,
    #[serde(default)]
    pub ci_artifact: String,
    pub file: String,
    pub sha256: String,
}

#[derive(Debug)]
pub enum PinError {
    /// No pinned build for this target.
    NoPin {
        what: String,
        target: String,
        version: String,
    },
    Mismatch {
        /// What was pinned, e.g. `vfkit build (v0.6.4 f02465693)`.
        pinned: String,
        path: PathBuf,
        got: String,
        want: String,
    },
    /// No file at the path; the message says what belongs there.
    Missing {
        pinned: String,
        path: PathBuf,
        want: String,
    },
    Io(PathBuf, io::Error),
}

impl fmt::Display for PinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PinError::NoPin {
                what,
                target,
                version,
            } => {
                write!(f, "no pinned {what} build for {target} ({version})")
            }
            PinError::Mismatch {
                pinned,
                path,
                got,
                want,
            } => write!(
                f,
                "{} is not the pinned {pinned}: sha256 {got}, want {want}",
                path.display(),
            ),
            PinError::Missing { pinned, path, want } => write!(
                f,
                "{}: no such file, want the pinned {pinned}: sha256 {want}",
                path.display(),
            ),
            PinError::Io(p, e) => write!(f, "{}: {e}", p.display()),
        }
    }
}

impl std::error::Error for PinError {}

/// Whether `s` is a sha256 as the pins write it: 64 lowercase hex digits.
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Pin {
    pub fn parse(what: &str, json: &str) -> Result<Pin, String> {
        let mut p: Pin = serde_json::from_str(json).map_err(|e| e.to_string())?;
        p.what = what.to_string();
        let full = p.commit.len() == 40 && p.commit.bytes().all(|b| b.is_ascii_hexdigit());
        if !(full || p.commit.is_empty() && !p.tag.is_empty()) {
            return Err(format!(
                "{what}: commit {:?} is not a full commit id (and no tag)",
                p.commit
            ));
        }
        for a in &p.artifacts {
            if !is_sha256(&a.sha256) {
                return Err(format!(
                    "{what} {}: sha256 {:?} is not lowercase hex",
                    a.target, a.sha256
                ));
            }
        }
        Ok(p)
    }

    /// As [`Pin::parse`], for vfkit's pin, where a pin without a build lets the environment name
    /// the binary: a misspelt or empty `artifacts` must not read as "none yet". Not for the other
    /// pins, which have nothing to fall back to.
    fn parse_vfkit(json: &str) -> Result<Pin, String> {
        const TOP: &[&str] = &[
            "repository",
            "tag",
            "commit",
            "source_url",
            "source_sha256",
            "go_toolchain",
            "patches",
            "go_env",
            "go_build_flags",
            "codesign",
            "artifacts",
        ];
        const ARTIFACT: &[&str] = &["target", "file", "sha256", "zip_url", "zip_sha256"];
        let known = |v: &serde_json::Value, keys: &[&str]| match v.as_object() {
            None => Err("vfkit: not a JSON object".to_string()),
            Some(o) => match o.keys().find(|k| !keys.contains(&k.as_str())) {
                Some(k) => Err(format!("vfkit: unknown key {k:?}")),
                None => Ok(()),
            },
        };
        let v: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        known(&v, TOP)?;
        if let Some(a) = v.get("artifacts") {
            let a = a.as_array().filter(|a| !a.is_empty());
            for x in
                a.ok_or("vfkit: artifacts has no build; leave the key out until one is pinned")?
            {
                known(x, ARTIFACT)?;
            }
        }
        Pin::parse("vfkit", json)
    }

    /// The pinned version for messages: the tag and the short commit, whichever there are.
    pub fn version(&self) -> String {
        let c = &self.commit[..self.commit.len().min(9)];
        match (self.tag.is_empty(), c.is_empty()) {
            (false, false) => format!("{} {c}", self.tag),
            (false, true) => self.tag.clone(),
            _ => format!("commit {c}"),
        }
    }

    pub fn artifact(&self, target: &str) -> Result<&Artifact, PinError> {
        self.artifacts
            .iter()
            .find(|a| a.target == target)
            .ok_or_else(|| PinError::NoPin {
                what: self.what.clone(),
                target: target.to_string(),
                version: self.version(),
            })
    }

    /// Opens `path`, hashes it and compares with the pin for `target`. On a match the file stays
    /// open in the returned [`Verified`]; on Windows without write or delete sharing, so nothing
    /// replaces it while it is held.
    pub fn verify(&self, target: &str, path: &Path) -> Result<Verified, PinError> {
        let want = self.artifact(target)?.sha256.clone();
        self.verify_sha256(&want, path)
    }

    /// As [`Pin::verify`] against `want` instead of the pin's own hash for the target.
    pub fn verify_sha256(&self, want: &str, path: &Path) -> Result<Verified, PinError> {
        absolute(path)?;
        let mut f = open_exclusive(path).map_err(|e| self.open_error(want, path, e))?;
        let got = sha256_hex(&mut f).map_err(|e| PinError::Io(path.to_path_buf(), e))?;
        self.check(want, path, got)?;
        Ok(Verified {
            path: path.to_path_buf(),
            sha256: want.to_string(),
            pinned_by: String::new(),
            _file: f,
            helpers: Vec::new(),
        })
    }

    fn check(&self, want: &str, path: &Path, got: String) -> Result<(), PinError> {
        if got != want {
            return Err(PinError::Mismatch {
                pinned: self.build(),
                path: path.to_path_buf(),
                got,
                want: want.to_string(),
            });
        }
        Ok(())
    }

    fn open_error(&self, want: &str, path: &Path, e: io::Error) -> PinError {
        if e.kind() != io::ErrorKind::NotFound {
            return PinError::Io(path.to_path_buf(), e);
        }
        PinError::Missing {
            pinned: self.build(),
            path: path.to_path_buf(),
            want: want.to_string(),
        }
    }

    /// `vfkit build (v0.6.4 f02465693)`, for the messages.
    fn build(&self) -> String {
        format!("{} build ({})", self.what, self.version())
    }

    /// As [`Pin::verify_sha256`], for Unix, where a file cannot be held against replacement:
    /// copies `path` into `dir` (a folder open to the user only) while hashing the bytes it
    /// reads, and on a match returns the copy, which is what then runs. The file at `path` may
    /// change after the check without effect. A Mach-O's signature and entitlements are inside
    /// the file, so the copy keeps them.
    pub fn verify_sha256_copy(
        &self,
        want: &str,
        path: &Path,
        dir: &Path,
    ) -> Result<Verified, PinError> {
        self.verify_any_copy(&[want], path, dir)
    }

    /// As [`Pin::verify_sha256_copy`], accepting any of `wants` (the pin's, and one a packager
    /// gave: [`crate::packaged`]). The returned [`Verified`] names the one that matched.
    pub fn verify_any_copy(
        &self,
        wants: &[&str],
        path: &Path,
        dir: &Path,
    ) -> Result<Verified, PinError> {
        let want = wants.join(" or ");
        let want = want.as_str();
        absolute(path)?;
        let io = |p: &Path| {
            let p = p.to_path_buf();
            move |e| PinError::Io(p, e)
        };
        let mut src = File::open(path).map_err(|e| self.open_error(want, path, e))?;
        let dst = dir.join(&self.what);
        let part = dir.join(format!("{}.part-{}", self.what, std::process::id()));
        let _ = std::fs::remove_file(&part);
        let mut out = create_private(&part).map_err(io(&part))?;
        let got = copy_hashing(&mut src, &mut out).map_err(io(path));
        let got = match got.and_then(|g| match wants.iter().find(|w| **w == g) {
            Some(w) => Ok(w.to_string()),
            None => self.check(want, path, g).map(|()| want.to_string()),
        }) {
            Ok(w) => w,
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(&part);
                return Err(e);
            }
        };
        out.sync_all().map_err(io(&part))?;
        drop(out);
        make_executable(&part).map_err(io(&part))?;
        std::fs::rename(&part, &dst).map_err(io(&dst))?;
        let f = File::open(&dst).map_err(io(&dst))?;
        Ok(Verified {
            path: dst,
            sha256: got,
            pinned_by: String::new(),
            _file: f,
            helpers: Vec::new(),
        })
    }
}

/// A relative path would be hashed from the current folder and could be run from elsewhere
/// (a bare name from PATH): refuse it.
fn absolute(path: &Path) -> Result<(), PinError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(PinError::Io(
            path.to_path_buf(),
            io::Error::new(io::ErrorKind::InvalidInput, "not an absolute path"),
        ))
    }
}

/// Copies `src` to `dst` and returns the sha256 of the bytes copied.
pub(crate) fn copy_hashing<R: Read, W: io::Write>(src: &mut R, dst: &mut W) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(unix)]
pub(crate) fn create_private(p: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p)
}

#[cfg(not(unix))]
pub(crate) fn create_private(p: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(p)
}

#[cfg(unix)]
fn make_executable(p: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o500))
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> io::Result<()> {
    Ok(())
}

/// The pin of the OpenVMM fork this build starts.
pub fn openvmm() -> Pin {
    Pin::parse("openvmm", OPENVMM_PIN)
        .expect("third_party/openvmm/pin.json is checked by the tests")
}

/// The pin of vfkit (macOS): its source and, once one is released, our signed build.
pub fn vfkit() -> Pin {
    Pin::parse_vfkit(VFKIT_PIN).expect("third_party/vfkit/pin.json is checked by the tests")
}

/// The pin of gvproxy (macOS: the gw VM's user-mode NAT).
pub fn gvproxy() -> Pin {
    Pin::parse("gvproxy", GVPROXY_PIN)
        .expect("third_party/gvproxy/pin.json is checked by the tests")
}

/// This build's target as the pin names it.
pub fn host_target() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

pub fn sha256_hex<R: Read>(r: &mut R) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
pub(crate) fn open_exclusive(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    // read sharing only: other processes may read (and execute) it, not write, rename or delete it
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

#[cfg(not(windows))]
pub(crate) fn open_exclusive(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn pin_for(sha: &str) -> Pin {
        Pin {
            what: "openvmm".into(),
            repository: "r".into(),
            commit: "0".repeat(40),
            tag: String::new(),
            artifacts: vec![Artifact {
                target: "t".into(),
                ci_artifact: "a".into(),
                file: "openvmm.exe".into(),
                sha256: sha.into(),
            }],
        }
    }

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn temp_file(name: &str, content: &[u8]) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sekimore-vm-pin-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(name);
        std::fs::File::create(&p)
            .unwrap()
            .write_all(content)
            .unwrap();
        p
    }

    #[test]
    fn the_shipped_pin_parses_and_names_the_x64_windows_build() {
        let p = openvmm();
        assert_eq!(p.commit, "22d0ffd75a14adfd1141e7116cdb3273d0a41d6e");
        let a = p.artifact("x86_64-windows").unwrap();
        assert_eq!(
            a.sha256,
            "cfb9e4018fd4b84621a251f84d616cea58f070c7309807553e0c76178fbdfc30"
        );
        assert!(matches!(
            p.artifact("aarch64-windows"),
            Err(PinError::NoPin { .. })
        ));
    }

    #[test]
    fn sha256_of_a_known_input() {
        assert_eq!(
            sha256_hex(&mut &b"abc"[..]).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_matching_file_is_verified_and_held() {
        let p = temp_file("match.exe", b"abc");
        let v = pin_for("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
            .verify("t", &p)
            .unwrap();
        assert_eq!(v.path, p);
    }

    #[test]
    fn a_mismatch_is_refused_and_says_both_hashes() {
        let p = temp_file("mismatch.exe", b"abd");
        let want = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        match pin_for(want).verify("t", &p) {
            Err(e @ PinError::Mismatch { .. }) => {
                let s = e.to_string();
                assert!(s.contains(want) && s.contains("not the pinned"), "{s}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn no_pin_for_the_target_and_a_missing_file_are_refused() {
        let p = temp_file("any.exe", b"abc");
        assert!(matches!(
            pin_for(&"a".repeat(64)).verify("other", &p),
            Err(PinError::NoPin { .. })
        ));
        let gone = if cfg!(windows) {
            Path::new(r"C:\nonexistent\openvmm.exe")
        } else {
            Path::new("/nonexistent/openvmm.exe")
        };
        let want = "a".repeat(64);
        match pin_for(&want).verify("t", gone) {
            Err(e @ PinError::Missing { .. }) => {
                let s = e.to_string();
                assert!(s.contains("no such file") && s.contains(&want), "{s}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_verified_copy_is_what_runs_and_a_mismatch_leaves_nothing() {
        let src = temp_file("copy-src", b"abc");
        let dir = src.parent().unwrap().join("exec-copy");
        std::fs::create_dir_all(&dir).unwrap();
        let mut pin = pin_for("x");
        pin.what = "vfkit".into();
        let v = pin.verify_sha256_copy(ABC, &src, &dir).unwrap();
        assert_eq!(v.path, dir.join("vfkit"));
        assert_eq!(std::fs::read(&v.path).unwrap(), b"abc");
        // the original changes after the check: the copy does not
        std::fs::write(&src, b"evil").unwrap();
        assert_eq!(std::fs::read(&v.path).unwrap(), b"abc");
        drop(v);
        // a mismatch: refused, no copy left behind
        let e = pin.verify_sha256_copy(ABC, &src, &dir).unwrap_err();
        assert!(matches!(e, PinError::Mismatch { .. }), "{e}");
        assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".part")));
    }

    #[test]
    fn relative_paths_are_refused() {
        let e = pin_for(ABC)
            .verify_sha256(ABC, Path::new("vfkit"))
            .unwrap_err();
        assert!(e.to_string().contains("not an absolute path"), "{e}");
        let d = std::env::temp_dir();
        assert!(pin_for(ABC)
            .verify_sha256_copy(ABC, Path::new("bin/vfkit"), &d)
            .is_err());
    }

    #[test]
    fn malformed_pins_are_refused() {
        let ok = r#"{"repository":"r","commit":"0000000000000000000000000000000000000000","artifacts":[{"target":"t","ci_artifact":"a","file":"f","sha256":"SHA"}]}"#;
        let upper = ok.replace("SHA", &"A".repeat(64));
        let short_commit = ok
            .replace(&"0".repeat(40), "22d0ffd")
            .replace("SHA", &"a".repeat(64));
        assert!(Pin::parse("t", &upper).is_err());
        assert!(Pin::parse("t", &short_commit).is_err());
        assert!(Pin::parse("t", &ok.replace("SHA", &"a".repeat(64))).is_ok());
        // a tag alone will do, nothing at all will not
        let tag_only = r#"{"repository":"r","tag":"v1","artifacts":[]}"#;
        assert_eq!(Pin::parse("t", tag_only).unwrap().version(), "v1");
        assert!(Pin::parse("t", r#"{"repository":"r"}"#).is_err());
    }

    #[test]
    fn the_vfkit_pin_names_its_source_and_only_a_mac_build() {
        let p = vfkit();
        assert_eq!(p.what, "vfkit");
        assert!(p.repository.ends_with("crc-org/vfkit"), "{}", p.repository);
        assert_eq!(p.commit.len(), 40);
        // none before the first signed release, then that one (Apple silicon only)
        assert!(p.artifacts.len() <= 1);
        assert!(p.artifacts.iter().all(|a| a.target == "aarch64-macos"));
    }

    #[test]
    fn a_vfkit_pin_that_is_present_but_malformed_is_not_no_pin() {
        let with = |key: &str, value: &str| {
            let mut v: serde_json::Value = serde_json::from_str(VFKIT_PIN).unwrap();
            v.as_object_mut().unwrap().remove("artifacts");
            v[key] = serde_json::from_str(value).unwrap();
            v.to_string()
        };
        let good = format!(r#"[{{"target":"aarch64-macos","file":"vfkit","sha256":"{ABC}"}}]"#);
        let p = Pin::parse_vfkit(&with("artifacts", &good)).unwrap();
        assert_eq!(p.artifacts[0].sha256, ABC);
        for key in ["artifact", "Artifacts", "artefacts", "artifacts "] {
            let e = Pin::parse_vfkit(&with(key, &good)).unwrap_err();
            assert!(e.contains("unknown key") && e.contains(key), "{e}");
        }
        for (value, why) in [
            ("[]".to_string(), "no build"),
            ("null".to_string(), "no build"),
            ("{}".to_string(), "no build"),
            (good.replace("sha256", "sha265"), "unknown key"),
            (good.replace(r#","sha256""#, r#","zip_sha256""#), "sha256"),
            (good.replace(ABC, ""), "sha256"),
            (good.replace(ABC, &ABC.to_uppercase()), "sha256"),
        ] {
            let e = Pin::parse_vfkit(&with("artifacts", &value)).unwrap_err();
            assert!(e.contains(why), "{value}: {e}");
        }
    }

    #[test]
    fn the_gvproxy_pin_names_the_macos_release_binary() {
        let p = gvproxy();
        let a = p.artifact("aarch64-macos").unwrap();
        assert_eq!(
            a.sha256,
            "25d14c07b1aa04a99ceca014be7fb723be045a8884320b59e5b14dbe58e1eff3"
        );
        assert_eq!(p.tag, "v0.9.1");
    }

    #[test]
    fn a_mismatch_names_what_and_its_version() {
        let p = temp_file("named.exe", b"abd");
        let mut pin = pin_for(&"a".repeat(64));
        pin.what = "vfkit".into();
        pin.commit.clear();
        pin.tag = "v0.6.4".into();
        let e = pin.verify("t", &p).unwrap_err().to_string();
        assert!(e.contains("not the pinned vfkit build (v0.6.4)"), "{e}");
    }
}
