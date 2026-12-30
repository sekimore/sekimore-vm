//! What both sides last agreed on, kept so that a crash at any moment loses at most the memory
//! of the last step: then both sides are the same, and that is seen in the next round.
//!
//! `base`: a first line that says what it is, then one JSON line per change, appended. It is
//! rewritten when it has grown to a few times its contents. A line cut by a crash is dropped.

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::history::By;
use crate::model::Key;

const FORMAT: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Head {
    format: u32,
    /// The VM's folder it was made with.
    tree: String,
}

/// A path, what it is, and whether the VM's side made it so.
type Line = (String, Option<Key>, bool);

pub struct Base {
    path: PathBuf,
    pub tree: String,
    map: BTreeMap<String, Key>,
    /// Whose version is the VM's.
    vm: HashSet<String>,
    pending: Vec<Line>,
    file: Option<File>,
    lines: usize,
}

/// Writes a file whole or not at all.
pub fn write_new(path: &Path, b: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("new");
    let mut f = File::create(&tmp)?;
    f.write_all(b)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    if let Some(d) = path.parent() {
        File::open(d)?.sync_all()?;
    }
    Ok(())
}

impl Base {
    /// The second value: why the one that was there is not used. It is kept next to the new one.
    pub fn open(path: &Path) -> io::Result<(Base, Option<String>)> {
        let mut b = Base {
            path: path.to_owned(),
            tree: String::new(),
            map: BTreeMap::new(),
            vm: HashSet::new(),
            pending: Vec::new(),
            file: None,
            lines: 0,
        };
        let text = match std::fs::read(path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((b, None)),
            Err(e) => return Err(e),
        };
        match b.parse(&text) {
            Ok(()) => Ok((b, None)),
            Err(why) => {
                std::fs::rename(path, path.with_extension("unreadable"))?;
                b.map.clear();
                b.vm.clear();
                b.tree.clear();
                Ok((b, Some(why)))
            }
        }
    }

    fn parse(&mut self, text: &[u8]) -> Result<(), String> {
        // what follows the last newline was cut
        let end = text.iter().rposition(|c| *c == b'\n').map_or(0, |i| i + 1);
        let mut lines = text[..end].split(|c| *c == b'\n').filter(|l| !l.is_empty());
        let head: Head = lines
            .next()
            .and_then(|l| serde_json::from_slice(l).ok())
            .ok_or("it does not begin as one")?;
        if head.format != FORMAT {
            return Err(format!("its format is {}, not {FORMAT}", head.format));
        }
        self.tree = head.tree;
        for l in lines {
            let (p, k, vm): Line =
                serde_json::from_slice(l).map_err(|e| format!("a bad line: {e}"))?;
            self.apply(p, k, vm);
        }
        Ok(())
    }

    fn apply(&mut self, p: String, k: Option<Key>, vm: bool) {
        if vm {
            self.vm.insert(p.clone());
        } else {
            self.vm.remove(&p);
        }
        match k {
            Some(k) => drop(self.map.insert(p, k)),
            None => drop(self.map.remove(&p)),
        }
    }

    pub fn get(&self, p: &str) -> Option<Key> {
        self.map.get(p).copied()
    }

    pub fn map(&self) -> &BTreeMap<String, Key> {
        &self.map
    }

    /// Whose version it is.
    pub fn by(&self, p: &str) -> By {
        if self.vm.contains(p) {
            By::Vm
        } else {
            By::Host
        }
    }

    pub fn set(&mut self, p: &str, k: Option<Key>, by: By) {
        let vm = by == By::Vm && k.is_some();
        self.pending.push((p.to_owned(), k, vm));
        self.apply(p.to_owned(), k, vm);
    }

    /// Forgets everything: the VM's folder is another one now.
    pub fn restart(&mut self, tree: &str) -> io::Result<()> {
        self.map.clear();
        self.vm.clear();
        self.tree = tree.to_owned();
        self.rewrite()
    }

    /// Makes every `set` durable. After an error the next call writes everything anew.
    pub fn save(&mut self) -> io::Result<()> {
        if self.pending.is_empty() && self.file.is_some() {
            return Ok(());
        }
        if self.file.is_none() || self.lines + self.pending.len() > 4 * self.map.len() + 10_000 {
            return self.rewrite();
        }
        let mut b = Vec::new();
        for l in &self.pending {
            serde_json::to_writer(&mut b, l)?;
            b.push(b'\n');
        }
        let r = match &mut self.file {
            Some(f) => f.write_all(&b).and_then(|()| f.sync_all()),
            None => Ok(()),
        };
        if r.is_err() {
            self.file = None;
            return r;
        }
        self.lines += self.pending.len();
        self.pending.clear();
        Ok(())
    }

    fn rewrite(&mut self) -> io::Result<()> {
        self.file = None;
        let mut b = serde_json::to_vec(&Head {
            format: FORMAT,
            tree: self.tree.clone(),
        })?;
        b.push(b'\n');
        for l in &self.map {
            serde_json::to_writer(&mut b, &(l.0, Some(l.1), self.vm.contains(l.0)))?;
            b.push(b'\n');
        }
        write_new(&self.path, &b)?;
        self.file = Some(OpenOptions::new().append(true).open(&self.path)?);
        self.lines = self.map.len();
        self.pending.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Sha;
    use crate::testdir::TestDir;

    fn k(s: &str) -> Option<Key> {
        Some(Key::File(Sha::of(s.as_bytes()), true))
    }

    #[test]
    fn survives_a_cut_at_every_byte() {
        let d = TestDir::new();
        let f = d.join("base");
        let (mut b, _) = Base::open(&f).unwrap();
        b.restart("t").unwrap();
        let start = std::fs::read(&f).unwrap().len();
        b.set("a", k("1"), By::Vm);
        b.save().unwrap();
        b.set("b/c", Some(Key::Dir), By::Host);
        b.set("a", None, By::Vm);
        b.save().unwrap();
        let whole = std::fs::read(&f).unwrap();
        for n in start..=whole.len() {
            std::fs::write(&f, &whole[..n]).unwrap();
            let (b, why) = Base::open(&f).unwrap();
            assert_eq!(why, None);
            assert_eq!(b.tree, "t");
            let lines = whole[start..n].iter().filter(|c| **c == b'\n').count();
            assert_eq!(b.by("a") == By::Vm, [1, 2].contains(&lines));
            let want = [vec![], vec!["a"], vec!["a", "b/c"], vec!["b/c"]];
            assert_eq!(b.map().keys().collect::<Vec<_>>(), want[lines]);
        }
    }

    #[test]
    fn another_format_is_kept_and_not_used() {
        let d = TestDir::new();
        let f = d.join("base");
        for text in [
            "{\"format\":2,\"tree\":\"t\"}\n",
            "garbage\n",
            "",
            "{\"format\":1,\"tree\":\"t\"}\nx\n[\"a\",null,false]\n",
        ] {
            std::fs::write(&f, text).unwrap();
            let (b, why) = Base::open(&f).unwrap();
            assert!(why.is_some(), "{text:?}");
            assert!(b.map().is_empty() && b.tree.is_empty());
            assert_eq!(
                std::fs::read_to_string(d.join("base.unreadable")).unwrap(),
                text
            );
        }
    }

    #[test]
    fn is_rewritten_before_it_grows_without_end() {
        let d = TestDir::new();
        let f = d.join("base");
        let (mut b, _) = Base::open(&f).unwrap();
        b.restart("t").unwrap();
        for i in 0..30 {
            for _ in 0..1000 {
                b.set("a", k(&i.to_string()), By::Vm);
            }
            b.save().unwrap();
        }
        assert!(std::fs::read(&f).unwrap().len() < 11_000 * 90);
        let (b, _) = Base::open(&f).unwrap();
        assert_eq!((b.get("a"), b.by("a")), (k("29"), By::Vm));
        assert_eq!(b.by("b"), By::Host);
    }
}
