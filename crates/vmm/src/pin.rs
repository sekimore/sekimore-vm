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
    /// The binaries per target. None yet: nothing built is pinned (vfkit until its signed
    /// release build is).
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
        let mut f = open_exclusive(path).map_err(|e| PinError::Io(path.to_path_buf(), e))?;
        let got = sha256_hex(&mut f).map_err(|e| PinError::Io(path.to_path_buf(), e))?;
        if got != want {
            return Err(PinError::Mismatch {
                pinned: format!("{} build ({})", self.what, self.version()),
                path: path.to_path_buf(),
                got,
                want: want.to_string(),
            });
        }
        Ok(Verified {
            path: path.to_path_buf(),
            sha256: got,
            _file: f,
            helpers: Vec::new(),
        })
    }
}

/// The pin of the OpenVMM fork this build starts.
pub fn openvmm() -> Pin {
    Pin::parse("openvmm", OPENVMM_PIN)
        .expect("third_party/openvmm/pin.json is checked by the tests")
}

/// The pin of vfkit (macOS). Its source is pinned; no binary is yet (see [`crate::vfkit`]).
pub fn vfkit() -> Pin {
    Pin::parse("vfkit", VFKIT_PIN).expect("third_party/vfkit/pin.json is checked by the tests")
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
fn open_exclusive(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    // read sharing only: other processes may read (and execute) it, not write, rename or delete it
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

#[cfg(not(windows))]
fn open_exclusive(path: &Path) -> io::Result<File> {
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
        assert!(matches!(
            pin_for(&"a".repeat(64)).verify("t", Path::new("/nonexistent/openvmm.exe")),
            Err(PinError::Io(..))
        ));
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
    fn the_vfkit_pin_names_its_source_and_no_binary_yet() {
        let p = vfkit();
        assert_eq!(p.what, "vfkit");
        assert!(p.repository.ends_with("crc-org/vfkit"), "{}", p.repository);
        assert_eq!(p.commit.len(), 40);
        assert!(matches!(
            p.artifact("aarch64-macos"),
            Err(PinError::NoPin { .. })
        ));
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
