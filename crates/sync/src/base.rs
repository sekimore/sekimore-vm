//! What both sides last agreed on, and what is about to be written on either side. The second is
//! noted before a byte is sent: after a crash the side that has it was given it, and has not
//! been edited.
//!
//! `base`: a first line that says what it is, then one JSON line per change, appended. It is
//! rewritten when it has grown to a few times its contents. A line cut by a crash is dropped.

use std::collections::{BTreeMap, HashMap, HashSet};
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
    #[serde(default)]
    fresh: bool,
    #[serde(default)]
    lost: bool,
    #[serde(default)]
    moved: bool,
    /// The host's folder it was made with.
    host: String,
    /// Where that was.
    at: String,
}

/// What a line says about its path and key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Note {
    /// Both sides have it; the host's side wrote it.
    Host,
    /// Both sides have it; the VM's side wrote it.
    Vm,
    /// Both sides have it; the VM's side wrote it over one that the host's side had.
    VmOver,
    /// The VM's side made it, before its folder was another one than now; whether it is still
    /// there is not known.
    Made,
    /// It is about to be written there.
    ToHost,
    ToVm,
    /// It is whole on the host, under this temporary name next to its own.
    Staged(String),
    /// Nothing is about to be written any more.
    Not,
}

type Line = (String, Option<Key>, Note);

/// The host's version, on its way to the VM, or the VM's on its way to the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coming {
    pub key: Option<Key>,
    pub by: By,
    pub staged: Option<String>,
}

pub struct Base {
    path: PathBuf,
    pub tree: String,
    host: String,
    at: String,
    /// What both sides had is not known, though they were synced once: the VM's folder is another
    /// one than before, or the host's is, or this record could not be read. Until the two were the
    /// same again.
    pub fresh: bool,
    /// It is the record.
    pub lost: bool,
    /// It is the host's folder.
    pub moved: bool,
    map: BTreeMap<String, Key>,
    /// Whose version is the VM's.
    vm: HashSet<String>,
    /// Those of them that the host's side had before.
    over: HashSet<String>,
    /// The versions that the VM's side had made when all else was forgotten: they do not become the
    /// person's by that.
    made: HashMap<String, Key>,
    coming: BTreeMap<String, Coming>,
    pending: Vec<Line>,
    file: Option<File>,
    lines: usize,
    /// Nothing can be saved.
    #[cfg(test)]
    pub broken: std::sync::Arc<std::sync::atomic::AtomicBool>,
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

/// Whatever the executable bit is: some hosts have none, and the zone can change it.
fn same_contents(a: Option<&Key>, b: Option<&Key>) -> bool {
    match (a, b) {
        (Some(Key::File(a, _)), Some(Key::File(b, _))) => a == b,
        _ => a.is_some() && a == b,
    }
}

impl Base {
    /// The second value: why the one that was there is not used. It is kept next to the new one.
    pub fn open(path: &Path) -> io::Result<(Base, Option<String>)> {
        let mut b = Base {
            path: path.to_owned(),
            tree: String::new(),
            host: String::new(),
            at: String::new(),
            fresh: false,
            lost: false,
            moved: false,
            map: BTreeMap::new(),
            vm: HashSet::new(),
            over: HashSet::new(),
            made: HashMap::new(),
            coming: BTreeMap::new(),
            pending: Vec::new(),
            file: None,
            lines: 0,
            #[cfg(test)]
            broken: Default::default(),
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
                b.over.clear();
                b.made.clear();
                b.coming.clear();
                (b.fresh, b.lost, b.moved) = (true, true, false);
                b.tree.clear();
                b.host.clear();
                b.at.clear();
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
        (self.host, self.at) = (head.host, head.at);
        (self.fresh, self.lost, self.moved) = (head.fresh, head.lost, head.moved);
        for l in lines {
            let (p, k, note): Line =
                serde_json::from_slice(l).map_err(|e| format!("a bad line: {e}"))?;
            self.apply(p, k, note);
        }
        Ok(())
    }

    fn apply(&mut self, p: String, k: Option<Key>, note: Note) {
        if note == Note::Made {
            self.made.extend(k.map(|k| (p, k)));
            return;
        }
        let (by, staged) = match &note {
            Note::ToHost => (Some(By::Vm), None),
            Note::Staged(tmp) => (Some(By::Vm), Some(tmp.clone())),
            Note::ToVm => (Some(By::Host), None),
            Note::Host | Note::Vm | Note::VmOver | Note::Made | Note::Not => (None, None),
        };
        if let Some(by) = by {
            self.coming.insert(p, Coming { key: k, by, staged });
            return;
        }
        self.coming.remove(&p);
        if note == Note::Not {
            return;
        }
        self.made.remove(&p);
        let over = note == Note::VmOver || self.map.contains_key(&p) && self.persons(&p);
        self.vm.remove(&p);
        self.over.remove(&p);
        if note != Note::Host && k.is_some() {
            self.vm.insert(p.clone());
            if over {
                self.over.insert(p.clone());
            }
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

    /// Whether the host's side ever had it, whoever wrote the version of now.
    pub fn persons(&self, p: &str) -> bool {
        !self.vm.contains(p) || self.over.contains(p)
    }

    /// Both sides have it now. A version that the VM's side made stays the VM's when it is only
    /// written there again, or found the same: the zone could make its files the person's otherwise.
    pub fn set(&mut self, p: &str, k: Option<Key>, by: By) {
        let vms = match self.vm.contains(p) {
            true => self.map.get(p),
            false => self.made.get(p),
        };
        let note = match by {
            By::Host if !same_contents(vms, k.as_ref()) => Note::Host,
            _ => Note::Vm,
        };
        self.note(p, k, note);
    }

    fn note(&mut self, p: &str, k: Option<Key>, note: Note) {
        self.pending.push((p.to_owned(), k, note.clone()));
        self.apply(p.to_owned(), k, note);
    }

    /// `k`, whose version is `by`'s, is about to be written on the other side. To be saved before
    /// it is; ends with `set` or `not_coming`.
    pub fn coming(&mut self, p: &str, k: Option<Key>, by: By) {
        let note = match by {
            By::Host => Note::ToVm,
            By::Vm => Note::ToHost,
        };
        self.note(p, k, note);
    }

    /// What is coming to the host is whole there, and about to get its name.
    pub fn staged(&mut self, p: &str, tmp: &str) {
        if let Some(c) = self.coming.get(p) {
            self.note(p, c.key, Note::Staged(tmp.to_owned()));
        }
    }

    pub fn not_coming(&mut self, p: &str) {
        if self.coming.contains_key(p) {
            self.note(p, None, Note::Not);
        }
    }

    /// What was to be written when the last link or process ended.
    pub fn all_coming(&self) -> &BTreeMap<String, Coming> {
        &self.coming
    }

    /// Forgets everything: the VM's folder is another one now.
    pub fn restart(&mut self, tree: &str) -> io::Result<()> {
        self.forget(false);
        self.tree = tree.to_owned();
        self.rewrite()
    }

    /// `host` is the host's folder. If it was another one: what that one had says nothing about
    /// this one, and its files are not to be deleted in the VM as if they had been deleted here.
    pub fn of_host(&mut self, host: &str, at: &str) -> io::Result<()> {
        if self.host == host && self.at == at {
            return Ok(());
        }
        if self.host != host {
            self.forget(true);
        }
        (self.host, self.at) = (host.to_owned(), at.to_owned());
        self.rewrite()
    }

    /// `host` has taken the place of the folder that this is of, which had files.
    pub fn is_replaced_by(&self, host: &str, at: &str) -> bool {
        // fresh: they are not compared yet, as while a question waits. No `at`: nobody knows where
        // it was, as of a record that could not be read
        let had = !self.map.is_empty() || self.fresh;
        self.host != host && (self.at == at || self.at.is_empty()) && had
    }

    fn forget(&mut self, moved: bool) {
        if !self.map.is_empty() || !self.coming.is_empty() {
            (self.fresh, self.lost, self.moved) = (true, false, moved);
        }
        let made = self.vm.difference(&self.over);
        let made = made.filter_map(|p| Some((p.clone(), *self.map.get(p)?)));
        self.made.extend(made);
        self.map.clear();
        self.coming.clear();
        self.vm.clear();
        self.over.clear();
    }

    /// Both sides are the same: from here on it is known what each had.
    /// `there`: whether the host has it, though it is not the same on both.
    pub fn settled(&mut self, there: impl Fn(&str) -> bool) {
        if self.fresh {
            (self.fresh, self.lost, self.moved) = (false, false, false);
            self.made.retain(|p, _| there(p));
            self.file = None;
        }
    }

    /// Makes every note durable. After an error the next call writes everything anew.
    pub fn save(&mut self) -> io::Result<()> {
        #[cfg(test)]
        if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
            self.file = None;
            return Err(io::Error::other("broken by the test"));
        }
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
            fresh: self.fresh,
            lost: self.lost,
            moved: self.moved,
            host: self.host.clone(),
            at: self.at.clone(),
        })?;
        b.push(b'\n');
        for (p, k) in &self.map {
            let note = match self.by(p) {
                By::Host => Note::Host,
                By::Vm if self.persons(p) => Note::VmOver,
                By::Vm => Note::Vm,
            };
            serde_json::to_writer(&mut b, &(p, Some(k), note))?;
            b.push(b'\n');
        }
        for (p, k) in &self.made {
            serde_json::to_writer(&mut b, &(p, Some(k), Note::Made))?;
            b.push(b'\n');
        }
        for (p, c) in &self.coming {
            let note = match (c.by, &c.staged) {
                (By::Host, _) => Note::ToVm,
                (By::Vm, None) => Note::ToHost,
                (By::Vm, Some(tmp)) => Note::Staged(tmp.clone()),
            };
            serde_json::to_writer(&mut b, &(p, c.key, note))?;
            b.push(b'\n');
        }
        write_new(&self.path, &b)?;
        self.file = Some(OpenOptions::new().append(true).open(&self.path)?);
        self.lines = self.map.len() + self.made.len() + self.coming.len();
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
    fn what_was_coming_and_a_new_folder_are_known_after_a_crash() {
        let d = TestDir::new();
        let f = d.join("base");
        let (mut b, _) = Base::open(&f).unwrap();
        b.restart("t").unwrap();
        assert!(!b.fresh, "the first folder is not another one");
        for (p, by) in [
            ("sent", By::Host),
            ("got", By::Vm),
            ("refused", By::Host),
            ("done", By::Vm),
        ] {
            b.coming(p, k(p), by);
        }
        b.staged("got", "tmp-1");
        b.staged("unknown", "tmp-2");
        b.save().unwrap();
        b.not_coming("refused");
        b.set("done", k("done"), By::Vm);
        b.save().unwrap();
        for rewritten in [false, true] {
            if rewritten {
                b.rewrite().unwrap();
            }
            let (b, _) = Base::open(&f).unwrap();
            let c: Vec<_> = b
                .all_coming()
                .iter()
                .map(|(p, c)| (p.as_str(), c.key, c.by, c.staged.as_deref()))
                .collect();
            assert_eq!(
                c,
                [
                    ("got", k("got"), By::Vm, Some("tmp-1")),
                    ("sent", k("sent"), By::Host, None)
                ]
            );
            assert_eq!((b.get("done"), b.get("sent")), (k("done"), None));
        }
        b.restart("u").unwrap();
        b.restart("v").unwrap();
        let (mut b, _) = Base::open(&f).unwrap();
        assert!(b.fresh && b.map().is_empty() && b.all_coming().is_empty());
        b.settled(|_| false);
        b.save().unwrap();
        assert!(!Base::open(&f).unwrap().0.fresh);
    }

    #[test]
    fn what_the_person_had_is_known_when_the_vm_wrote_over_it() {
        let d = TestDir::new();
        let f = d.join("base");
        let (mut b, _) = Base::open(&f).unwrap();
        b.restart("t").unwrap();
        for p in ["theirs", "again"] {
            b.set(p, k("1"), By::Host);
            b.set(p, k("2"), By::Vm);
            b.set(p, k("3"), By::Vm);
        }
        b.set("again", None, By::Vm);
        b.set("again", k("4"), By::Vm);
        b.set("the-vms", k("1"), By::Vm);
        b.set("the-vms", k("2"), By::Vm);
        b.save().unwrap();
        for rewritten in [false, true] {
            if rewritten {
                b.rewrite().unwrap();
            }
            let (b, _) = Base::open(&f).unwrap();
            for (p, persons) in [("theirs", true), ("again", false), ("the-vms", false)] {
                assert_eq!(
                    (b.by(p), b.persons(p)),
                    (By::Vm, persons),
                    "{p} {rewritten}"
                );
            }
        }
    }

    /// The zone can say at any time that its folder is another one.
    #[test]
    fn the_vms_files_stay_the_vms_in_another_folder() {
        let d = TestDir::new();
        let f = d.join("base");
        let (mut b, _) = Base::open(&f).unwrap();
        b.restart("t").unwrap();
        b.set("mine", k("1"), By::Host);
        b.set("over", k("1"), By::Host);
        b.set("over", k("2"), By::Vm);
        b.set("junk", k("1"), By::Vm);
        b.set("edited", k("1"), By::Vm);
        b.set("sent", k("1"), By::Vm);
        b.set("refused", k("1"), By::Vm);
        b.set("nowhere", k("1"), By::Vm);
        // the zone lost it and got it again
        b.set("sent", k("1"), By::Host);
        b.restart("u").unwrap();
        b.restart("v").unwrap();
        // over a restart of the process as well
        let (mut b, _) = Base::open(&f).unwrap();
        b.set("edited", k("2"), By::Host);
        for (p, v) in [("mine", "1"), ("over", "2"), ("new", "1"), ("junk", "1")] {
            b.set(p, k(v), By::Host);
        }
        // as a host without an executable bit has it
        b.set("sent", Some(Key::File(Sha::of(b"1"), false)), By::Host);
        let persons = |b: &Base| {
            ["mine", "over", "edited", "new", "junk", "sent", "refused"].map(|p| b.persons(p))
        };
        b.settled(|p| p == "refused");
        assert_eq!(b.made.len(), 1);
        b.save().unwrap();
        let (mut b, _) = Base::open(&f).unwrap();
        b.set("refused", k("1"), By::Host);
        assert_eq!(persons(&b), [true, true, true, true, false, false, false]);
        b.save().unwrap();
        assert_eq!(persons(&Base::open(&f).unwrap().0), persons(&b));
    }

    #[test]
    fn a_record_that_names_no_folder_of_the_host_is_not_used() {
        let d = TestDir::new();
        let f = d.join("base");
        let line = serde_json::to_string(&("a", k("1"), Note::Host)).unwrap();
        std::fs::write(&f, format!("{{\"format\":1,\"tree\":\"t\"}}\n{line}\n")).unwrap();
        let (mut b, why) = Base::open(&f).unwrap();
        assert!(why.is_some() && f.with_extension("unreadable").exists());
        assert!(b.map().is_empty() && b.fresh && b.lost);
        // nobody knows where it was: an empty folder is not taken for the one before
        assert!(b.is_replaced_by("h", "/w"));
        b.of_host("h", "/w").unwrap();
        assert!(b.is_replaced_by("i", "/w"));
        b.fresh = false;
        // and one that names it goes on
        b.set("a", k("1"), By::Host);
        b.save().unwrap();
        let (mut b, _) = Base::open(&f).unwrap();
        assert!(b.is_replaced_by("i", "/w") && !b.is_replaced_by("i", "/x"));
        assert!(!b.is_replaced_by("h", "/w"));
        b.of_host("h", "/x").unwrap();
        assert_eq!(b.map().len(), 1);
        let (b, _) = Base::open(&f).unwrap();
        assert!(b.is_replaced_by("i", "/x") && !b.is_replaced_by("i", "/w"));
    }

    #[test]
    fn another_format_is_kept_and_not_used() {
        let d = TestDir::new();
        let f = d.join("base");
        for text in [
            "{\"format\":2,\"tree\":\"t\"}\n",
            "garbage\n",
            "",
            "{\"format\":1,\"tree\":\"t\"}\nx\n[\"a\",null,\"vm\"]\n",
        ] {
            std::fs::write(&f, text).unwrap();
            let (b, why) = Base::open(&f).unwrap();
            assert!(why.is_some(), "{text:?}");
            assert!(b.map().is_empty() && b.tree.is_empty() && b.fresh && b.lost);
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
