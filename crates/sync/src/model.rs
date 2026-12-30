//! What the two sides compare, and what follows from it for one path.

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A SHA-256, in hex on the wire and on disk.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Sha([u8; 32]);

impl Sha {
    pub fn of(data: &[u8]) -> Sha {
        Sha(Sha256::digest(data).into())
    }

    pub fn finish(h: Sha256) -> Sha {
        Sha(h.finalize().into())
    }
}

impl fmt::Display for Sha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for Sha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl From<Sha> for String {
    fn from(s: Sha) -> String {
        s.to_string()
    }
}

impl TryFrom<String> for Sha {
    type Error = &'static str;

    fn try_from(s: String) -> Result<Sha, Self::Error> {
        let digit = |b: u8| match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            _ => Err("not a sha256"),
        };
        let b: &[u8; 64] = s.as_bytes().try_into().map_err(|_| "not a sha256")?;
        let mut out = [0; 32];
        for (o, p) in out.iter_mut().zip(b.chunks(2)) {
            *o = digit(p[0])? << 4 | digit(p[1])?;
        }
        Ok(Sha(out))
    }
}

/// What is at a path, as far as the sync cares: never a time, an owner or a mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Key {
    #[serde(rename = "d")]
    Dir,
    #[serde(rename = "f")]
    File(Sha, bool),
}

impl Key {
    pub fn is_file(&self) -> bool {
        matches!(self, Key::File(..))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecKind {
    #[serde(rename = "f")]
    File,
    #[serde(rename = "d")]
    Dir,
    #[serde(rename = "l")]
    Link,
    #[serde(rename = "o")]
    Other,
    /// Could not be read. Its files are not gone, so nothing under it is deleted.
    #[serde(rename = "u")]
    Unreadable,
}

/// One path of a scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rec {
    #[serde(rename = "k")]
    pub kind: RecKind,
    #[serde(rename = "s", default)]
    pub size: u64,
    #[serde(rename = "x", default)]
    pub exec: bool,
    /// None for a file: it changed while it was read, or is too large to read.
    #[serde(rename = "h", default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<Sha>,
    /// When it last changed, by the clock of its side.
    #[serde(rename = "c", default)]
    pub ctime: i64,
}

impl Rec {
    pub fn plain(kind: RecKind) -> Rec {
        Rec {
            kind,
            size: 0,
            exec: false,
            sha: None,
            ctime: 0,
        }
    }

    /// None: a file that is changing, or nothing that is synced.
    pub fn key(&self) -> Option<Key> {
        match self.kind {
            RecKind::Dir => Some(Key::Dir),
            RecKind::File => self.sha.map(|s| Key::File(s, self.exec)),
            _ => None,
        }
    }
}

/// What to do about one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Nothing,
    /// Both sides are the same already: remember it.
    Record,
    ToHost,
    ToVm,
    /// Two different files: the VM's keeps the name, the host's gets one of its own.
    Conflict,
    /// A file on one side, a directory on the other. Neither is touched.
    TypeConflict,
}

/// The two-way rule. `base` is what both sides had when they last agreed.
pub fn decide(vm: Option<Key>, host: Option<Key>, base: Option<Key>) -> Verdict {
    if vm == host {
        return if vm == base {
            Verdict::Nothing
        } else {
            Verdict::Record
        };
    }
    match (vm != base, host != base) {
        (true, false) => Verdict::ToHost,
        (false, true) => Verdict::ToVm,
        _ => match (vm, host) {
            // deleted on one side, changed on the other: the change is kept
            (None, _) => Verdict::ToVm,
            (_, None) => Verdict::ToHost,
            (Some(Key::File(..)), Some(Key::File(..))) => Verdict::Conflict,
            _ => Verdict::TypeConflict,
        },
    }
}

/// The key of a host file on a host without an executable bit: the bit of the version it is the
/// contents of. So writing the same bytes again there never clears the VM's bit.
pub fn adopt_exec(host: Option<Key>, base: Option<Key>, vm: Option<Key>) -> Option<Key> {
    let Some(Key::File(sha, _)) = host else {
        return host;
    };
    for k in [base, vm] {
        if let Some(Key::File(s, x)) = k {
            if s == sha {
                return Some(Key::File(sha, x));
            }
        }
    }
    Some(Key::File(sha, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(s: &str) -> Option<Key> {
        Some(Key::File(Sha::of(s.as_bytes()), false))
    }

    #[test]
    fn every_case_of_the_rule() {
        let d = Some(Key::Dir);
        use Verdict::*;
        for (vm, host, base, want) in [
            (None, None, None, Nothing),
            (f("a"), f("a"), f("a"), Nothing),
            (d, d, d, Nothing),
            (f("a"), f("a"), None, Record),
            (None, None, f("a"), Record),
            (f("b"), f("b"), f("a"), Record),
            (f("b"), f("a"), f("a"), ToHost),
            (f("a"), f("b"), f("a"), ToVm),
            (f("a"), None, None, ToHost),
            (None, f("a"), None, ToVm),
            (None, f("a"), f("a"), ToHost),
            (f("a"), None, f("a"), ToVm),
            (None, f("b"), f("a"), ToVm),
            (f("b"), None, f("a"), ToHost),
            (f("b"), f("c"), f("a"), Conflict),
            (f("b"), f("c"), None, Conflict),
            (d, f("b"), None, TypeConflict),
            (f("b"), d, f("a"), TypeConflict),
            (f("b"), d, f("b"), ToVm),
            (d, f("a"), f("a"), ToHost),
        ] {
            assert_eq!(decide(vm, host, base), want, "{vm:?} {host:?} {base:?}");
        }
    }

    #[test]
    fn a_sha_is_64_lower_hex_digits() {
        let s = Sha::of(b"x").to_string();
        assert_eq!(Sha::try_from(s.clone()).unwrap().to_string(), s);
        for bad in [
            &s[1..],
            &s.to_uppercase(),
            &format!("{s}0"),
            &s.replace(&s[..1], "g"),
        ] {
            assert!(Sha::try_from(bad.to_string()).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_exec_bit_a_host_does_not_have() {
        let sha = Sha::of(b"x");
        let (on, off) = (Some(Key::File(sha, true)), Some(Key::File(sha, false)));
        assert_eq!(adopt_exec(off, on, None), on);
        assert_eq!(adopt_exec(off, None, on), on);
        assert_eq!(adopt_exec(off, f("other"), None), off);
        assert_eq!(adopt_exec(None, on, on), None);
    }
}
