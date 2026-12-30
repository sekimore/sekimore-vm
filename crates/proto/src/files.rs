//! The files and variables a zone's container gets from the gateway, handed to the agent in the
//! zone VM on the same port as [`crate::enter`].
//!
//! ```text
//! host to guest:  MAGIC | u32 PROTOCOL | u8 KIND_FILES | u32 len | body
//! body:           u8 zone | text processor
//!                 u8 n | n of: text name | u8 (1: a program) | u32 len | bytes
//!                 u8 n | n of: text name | text value        text: u16 len | UTF-8
//! guest to host:  the records of a session: 'x' 0 when all is in place, or 'f' and why not
//! ```
//!
//! A set with nothing in it takes away what the zone has. The bounds and the names are checked by
//! whoever makes a [`Set`] and again by the agent: the gateway wrote what is in it.

use std::io::Read;

use crate::enter::{EnterError, Zone, MAGIC, PROTOCOL};

/// The kind of stream, beside [`crate::enter::KIND_EXEC`] and [`crate::signing::KIND_SIGNING`].
pub const KIND_FILES: u8 = 4;
/// The variables too are a file in the folder, for what the container starts itself.
pub const ENV_FILE: &str = "env";
/// Most files, and most bytes of all of them.
pub const FILES_MAX: usize = 16;
pub const BYTES_MAX: usize = 16 << 20;
/// Most variables, the longest value, and the most of all of them.
pub const VARS_MAX: usize = 32;
pub const VALUE_MAX: usize = 4 << 10;
pub const ENV_MAX: usize = 16 << 10;
const BODY_MAX: usize = BYTES_MAX + (64 << 10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub name: String,
    /// 0555 and not 0444.
    pub program: bool,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    pub zone: Zone,
    /// The processor its programs are for, as [`std::env::consts::ARCH`] has it; empty: it has none.
    pub arch: String,
    pub files: Vec<File>,
    pub env: Vec<(String, String)>,
}

/// A name in one folder: no path, no hidden file, nothing that a shell reads as more.
pub fn valid_name(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && !s.starts_with(['.', '-'])
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

pub fn valid_var(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Set {
    /// Why it cannot be put into a zone, if so.
    pub fn check(&self) -> Result<(), &'static str> {
        let twice = |all: Vec<&str>| {
            let mut all = all;
            all.sort_unstable();
            all.windows(2).any(|w| w[0] == w[1])
        };
        if self.files.len() > FILES_MAX {
            return Err("too many files");
        }
        let allowed = |n: &str| valid_name(n) && n != ENV_FILE;
        if !self.files.iter().all(|f| allowed(&f.name)) {
            return Err("a file's name that is not allowed");
        }
        if twice(self.files.iter().map(|f| f.name.as_str()).collect()) {
            return Err("a file twice");
        }
        if self.files.iter().map(|f| f.bytes.len()).sum::<usize>() > BYTES_MAX {
            return Err("the files are too large");
        }
        if self.arch.is_empty() && self.files.iter().any(|f| f.program) {
            return Err("a program without its processor");
        }
        if self.env.len() > VARS_MAX {
            return Err("too many variables");
        }
        if !self.env.iter().all(|(n, _)| valid_var(n)) {
            return Err("a variable's name that is not allowed");
        }
        if twice(self.env.iter().map(|(n, _)| n.as_str()).collect()) {
            return Err("a variable twice");
        }
        if self
            .env
            .iter()
            .any(|(_, v)| v.len() > VALUE_MAX || v.chars().any(char::is_control))
        {
            return Err("a variable's value that is not allowed");
        }
        if self
            .env
            .iter()
            .map(|(n, v)| n.len() + v.len() + 2)
            .sum::<usize>()
            > ENV_MAX
        {
            return Err("the variables are too large");
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, EnterError> {
        self.check().map_err(EnterError::Malformed)?;
        // every text is within its bound now, and so within a u16; the numbers within a u8
        fn text(b: &mut Vec<u8>, s: &str) {
            b.extend_from_slice(&(s.len() as u16).to_be_bytes());
            b.extend_from_slice(s.as_bytes());
        }
        if self.arch.len() > 32 {
            return Err(EnterError::Malformed("not a processor"));
        }
        let mut b = vec![match self.zone {
            Zone::Sandbox => 0,
            Zone::Trusted => 1,
        }];
        text(&mut b, &self.arch);
        b.push(self.files.len() as u8);
        for f in &self.files {
            text(&mut b, &f.name);
            b.push(f.program.into());
            b.extend_from_slice(&(f.bytes.len() as u32).to_be_bytes());
            b.extend_from_slice(&f.bytes);
        }
        b.push(self.env.len() as u8);
        for (n, v) in &self.env {
            text(&mut b, n);
            text(&mut b, v);
        }
        let mut v = MAGIC.to_vec();
        v.extend_from_slice(&PROTOCOL.to_be_bytes());
        v.push(KIND_FILES);
        v.extend_from_slice(&(b.len() as u32).to_be_bytes());
        v.extend_from_slice(&b);
        Ok(v)
    }

    /// The guest's side, after it read the kind.
    pub(crate) fn read_after_kind<R: Read>(r: &mut R) -> Result<Set, EnterError> {
        let mut n = [0u8; 4];
        r.read_exact(&mut n)?;
        let n = u32::from_be_bytes(n) as usize;
        if n > BODY_MAX {
            return Err(EnterError::TooLong(n));
        }
        // as it comes in: a length alone takes no memory
        let mut b = Vec::new();
        if r.take(n as u64).read_to_end(&mut b)? != n {
            return Err(SHORT);
        }
        Self::decode(&b)
    }

    fn decode(mut b: &[u8]) -> Result<Set, EnterError> {
        let b = &mut b;
        let zone = match byte(b)? {
            0 => Zone::Sandbox,
            1 => Zone::Trusted,
            _ => return Err(EnterError::Malformed("unknown zone")),
        };
        let arch = text(b)?;
        let mut files = Vec::new();
        for _ in 0..byte(b)? {
            let name = text(b)?;
            let program = match byte(b)? {
                0 => false,
                1 => true,
                _ => return Err(EnterError::Malformed("unknown mode")),
            };
            let n = take(b, 4)?;
            let n = u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize;
            let bytes = take(b, n)?.to_vec();
            files.push(File {
                name,
                program,
                bytes,
            });
        }
        let mut env = Vec::new();
        for _ in 0..byte(b)? {
            env.push((text(b)?, text(b)?));
        }
        if !b.is_empty() {
            return Err(EnterError::Malformed("bytes after the end"));
        }
        let s = Set {
            zone,
            arch,
            files,
            env,
        };
        s.check().map_err(EnterError::Malformed)?;
        Ok(s)
    }
}

const SHORT: EnterError = EnterError::Malformed("the set is cut short");

fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8], EnterError> {
    let (a, rest) = b.split_at_checked(n).ok_or(SHORT)?;
    *b = rest;
    Ok(a)
}

fn byte(b: &mut &[u8]) -> Result<u8, EnterError> {
    Ok(take(b, 1)?[0])
}

fn text(b: &mut &[u8]) -> Result<String, EnterError> {
    let n = take(b, 2)?;
    let n = u16::from_be_bytes([n[0], n[1]]) as usize;
    String::from_utf8(take(b, n)?.to_vec()).map_err(|_| EnterError::Malformed("text not in UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enter::Ask;

    fn set() -> Set {
        let file = |name: &str, program, bytes: &[u8]| File {
            name: name.into(),
            program,
            bytes: bytes.into(),
        };
        Set {
            zone: Zone::Trusted,
            arch: "aarch64".into(),
            files: vec![
                file("ca.crt", false, b"PEM\0\xff"),
                file("sekimore", true, b""),
            ],
            env: vec![("A_1".into(), "x = y".into()), ("B".into(), String::new())],
        }
    }

    fn read(b: &[u8]) -> Result<Ask, EnterError> {
        assert_eq!(b[..4], MAGIC);
        Ask::read_after_magic(&mut &b[4..])
    }

    #[test]
    fn a_set_comes_out_as_it_went_in() {
        let none = Set {
            arch: String::new(),
            files: vec![],
            env: vec![],
            ..set()
        };
        for s in [set(), none] {
            assert!(matches!(read(&s.encode().unwrap()), Ok(Ask::Files(r)) if r == s));
        }
    }

    #[test]
    fn cut_short_anywhere_it_is_refused() {
        let b = set().encode().unwrap();
        for n in 4..b.len() {
            assert!(read(&b[..n]).is_err(), "{n}");
        }
        // the frame says so much, and the body ends before or after what is in it
        for (by, why) in [(-1i32, "cut short"), (1, "after the end")] {
            let mut b = b.clone();
            let n = (b.len() as i32 - 13 + by) as u32;
            b[9..13].copy_from_slice(&n.to_be_bytes());
            b.push(0);
            let e = read(&b).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
        let mut long = b;
        long[9..13].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(read(&long), Err(EnterError::TooLong(_))));
    }

    /// What a gateway that was taken over could send: refused by who sends and by who takes.
    #[test]
    fn a_hostile_set_is_refused_on_both_sides() {
        let named = |n: &str| {
            let mut s = set();
            s.files[0].name = n.into();
            s
        };
        let var = |n: &str, v: &str| {
            let mut s = set();
            s.env[0] = (n.into(), v.into());
            s
        };
        let mut all: Vec<Set> = [
            "",
            ".",
            "..",
            "../x",
            "/etc/passwd",
            "a/b",
            "env",
            ".now",
            "-rf",
            "a b",
            "a\nb",
            "a\0",
            "A",
            "é",
            "a\\b",
            "sekimore",
        ]
        .map(named)
        .into();
        all.push(named(&"a".repeat(65)));
        all.extend(["", "1A", "A-B", "A=B", "A\n", "B"].map(|n| var(n, "x")));
        all.extend(["a\nb", "a\0", "\u{1b}[2J", "a\r"].map(|v| var("A", v)));
        all.push(var("A", &"x".repeat(VALUE_MAX + 1)));
        let mut many = set();
        many.files = (0..=FILES_MAX)
            .map(|i| File {
                name: format!("f{i}"),
                program: false,
                bytes: vec![],
            })
            .collect();
        all.push(many);
        let mut many = set();
        many.env = (0..=VARS_MAX)
            .map(|i| (format!("V{i}"), String::new()))
            .collect();
        all.push(many);
        let mut large = set();
        large.env = (0..5)
            .map(|i| (format!("V{i}"), "x".repeat(VALUE_MAX)))
            .collect();
        all.push(large);
        let mut large = set();
        large.files[0].bytes = vec![0; BYTES_MAX + 1];
        all.push(large);
        let mut no_arch = set();
        no_arch.arch.clear();
        all.push(no_arch);
        for s in all {
            let what = format!(
                "{:?} {:?}",
                s.files.first().map(|f| &f.name),
                s.env.first().map(|e| &e.0)
            );
            assert!(s.encode().is_err(), "{what}");
            assert!(read(&unchecked(&s)).is_err(), "{what}");
        }
    }

    /// The bytes of a sender that checks nothing.
    fn unchecked(s: &Set) -> Vec<u8> {
        let text = |t: &str| [&(t.len() as u16).to_be_bytes()[..], t.as_bytes()].concat();
        let mut b = vec![1];
        b.extend(text(&s.arch));
        b.push(s.files.len() as u8);
        for f in &s.files {
            b.extend(text(&f.name));
            b.push(f.program.into());
            b.extend((f.bytes.len() as u32).to_be_bytes());
            b.extend(&f.bytes);
        }
        b.push(s.env.len() as u8);
        for (n, v) in &s.env {
            b.extend(text(n));
            b.extend(text(v));
        }
        [
            &MAGIC[..],
            &PROTOCOL.to_be_bytes(),
            &[KIND_FILES],
            &(b.len() as u32).to_be_bytes(),
            &b,
        ]
        .concat()
    }
}
