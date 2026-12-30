//! One side's folder: listed, read and changed only through its open top directory.
//!
//! A change is made only when what is there is still what the decision was made on, and what it
//! replaces or removes is moved into the history, never deleted. A file appears under its name
//! only once it is complete and on the disk.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::model::{Key, Rec, RecKind, Sha};
use crate::names::{fold, path_problem, split, Exclude, TMP_PREFIX};
use crate::os::{self, Dir, Kind, Meta};
use crate::watch::Watch;

/// Directories a walk keeps open; deeper ones are opened again from the top.
const OPEN_DIRS: usize = 32;
pub(crate) const CHUNK: usize = 256 * 1024;

#[derive(Debug)]
pub enum Fail {
    /// What is there is not what the decision was made on. Looked at again in the next round.
    Changed(&'static str),
    Io(io::Error),
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Fail {
        Fail::Io(e)
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Changed(s) => f.write_str(s),
            Fail::Io(e) => e.fmt(f),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub entries: usize,
    pub file: u64,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub entries: BTreeMap<String, Rec>,
    /// Names that cannot be on a host, as they may be shown, and why. Not looked into.
    pub odd: Vec<(String, String)>,
}

/// A complete file under a temporary name, next to where it will go.
pub struct Staged {
    dir: Arc<Dir>,
    tmp: String,
    file: Option<File>,
    path: String,
    key: Key,
    expect: Option<Key>,
}

impl Drop for Staged {
    fn drop(&mut self) {
        self.file = None;
        if !self.tmp.is_empty() {
            let _ = self.dir.remove_file(&self.tmp);
        }
    }
}

pub struct Tree {
    /// Files have an executable bit here. Without one any bit is the expected one.
    pub exec: bool,
    top: Dir,
    history: History,
    /// The sha256 of every file of the last scan, for as long as the file stays the same version.
    hashes: HashMap<String, (Meta, Sha)>,
    parent: Option<(String, Arc<Dir>)>,
    unsynced: HashMap<String, Arc<Dir>>,
}

fn unique() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    format!(
        "{:x}-{:x}-{:x}",
        std::process::id(),
        t,
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// Being received: worthless after a crash.
fn tmp_name() -> String {
    format!("{TMP_PREFIX}tmp-{}", unique())
}

/// On its way into the history: after a crash the next scan moves it there.
fn old_name() -> String {
    format!("{TMP_PREFIX}old-{}", unique())
}

impl Tree {
    pub fn open(folder: &Path, history: &Path) -> io::Result<Tree> {
        Ok(Tree {
            exec: os::HAS_EXEC,
            top: Dir::open_path(folder)?,
            history: History::open(history)?,
            hashes: HashMap::new(),
            parent: None,
            unsynced: HashMap::new(),
        })
    }

    /// Whether `folder` still names the directory that is open.
    pub fn is_at(&self, folder: &Path) -> bool {
        let same = || -> io::Result<bool> {
            let (a, b) = (Dir::open_path(folder)?.meta()?, self.top.meta()?);
            Ok((a.id, a.dev) == (b.id, b.dev))
        };
        same().unwrap_or(false)
    }

    pub fn free_space(&self) -> io::Result<u64> {
        self.top.free_space()
    }

    fn walk(&self, path: &str, create: bool) -> io::Result<Dir> {
        let mut d = self.top.try_clone()?;
        for c in path.split('/').filter(|c| !c.is_empty()) {
            d = match d.open_dir(c) {
                Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                    match d.create_dir(c) {
                        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                        _ => {}
                    }
                    d.open_dir(c)?
                }
                r => r?,
            };
        }
        Ok(d)
    }

    /// The directory a path is in. The last one is kept: a batch is mostly one directory's files.
    fn parent(&mut self, path: &str, create: bool) -> io::Result<Arc<Dir>> {
        let (p, _) = split(path);
        if let Some((q, d)) = &self.parent {
            if q == p {
                return Ok(d.clone());
            }
        }
        let d = Arc::new(self.walk(p, create)?);
        self.parent = Some((p.to_owned(), d.clone()));
        Ok(d)
    }

    /// Ends a batch: the names made since the last call are durable, and no directory stays open
    /// (it may be moved or removed before the next batch).
    pub fn flush_dirs(&mut self) -> io::Result<()> {
        self.parent = None;
        let mut r = Ok(());
        for (_, d) in self.unsynced.drain() {
            r = r.and(d.sync());
        }
        r
    }

    // ---- reading

    /// `tick` is called often; an error from it ends the scan.
    pub fn scan(
        &mut self,
        exclude: &Exclude,
        limits: Limits,
        watch: &mut Watch,
        tick: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Scan> {
        struct Level {
            path: String,
            dir: Option<Dir>,
            todo: Vec<String>,
        }
        self.parent = None;
        let mut out = Scan::default();
        let mut hashes = HashMap::with_capacity(self.hashes.len());
        let mut stack: Vec<Level> = Vec::new();
        let mut next = Some((String::new(), self.top.try_clone()?));
        loop {
            if let Some((path, dir)) = next.take() {
                watch.directory(&dir);
                match self.list(&path, &dir, exclude, limits, &mut out, &mut hashes, tick) {
                    Ok(todo) => stack.push(Level {
                        path,
                        dir: Some(dir),
                        todo,
                    }),
                    // not "empty": that would delete its files on the other side
                    Err(e)
                        if !path.is_empty()
                            && e.kind() != io::ErrorKind::QuotaExceeded
                            && tick().is_ok() =>
                    {
                        out.entries.insert(path, Rec::plain(RecKind::Unreadable));
                    }
                    Err(e) => return Err(e),
                }
                if stack.len() > OPEN_DIRS {
                    let i = stack.len() - 1 - OPEN_DIRS;
                    stack[i].dir = None;
                }
            }
            let Some(l) = stack.last_mut() else { break };
            let Some(name) = l.todo.pop() else {
                stack.pop();
                continue;
            };
            let path = if l.path.is_empty() {
                name.clone()
            } else {
                format!("{}/{name}", l.path)
            };
            let opened = match &l.dir {
                Some(d) => d.open_dir(&name),
                None => self.walk(&path, false),
            };
            match opened {
                Ok(d) => next = Some((path, d)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => drop(out.entries.remove(&path)),
                Err(_) => drop(out.entries.insert(path, Rec::plain(RecKind::Unreadable))),
            }
        }
        self.hashes = hashes;
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)] // the parts of one scan
    fn list(
        &self,
        at: &str,
        dir: &Dir,
        exclude: &Exclude,
        limits: Limits,
        out: &mut Scan,
        hashes: &mut HashMap<String, (Meta, Sha)>,
        tick: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Vec<String>> {
        let full = |name: &str| {
            if at.is_empty() {
                name.to_owned()
            } else {
                format!("{at}/{name}")
            }
        };
        let mut todo = Vec::new();
        for e in dir.list()? {
            tick()?;
            let name = match e.name {
                Ok(n) => n,
                Err(shown) => {
                    if out.odd.len() < limits.entries {
                        out.odd.push((full(&shown), "not-unicode".into()));
                    }
                    continue;
                }
            };
            let Some(m) = e.meta else { continue };
            if name.starts_with(TMP_PREFIX) {
                self.leftover(dir, &name, &full(&name), m);
                continue;
            }
            if exclude.name(&name) {
                continue;
            }
            let path = full(&name);
            if out.entries.len() + out.odd.len() >= limits.entries {
                return Err(io::Error::new(
                    io::ErrorKind::QuotaExceeded,
                    format!("more than {} files", limits.entries),
                ));
            }
            if let Some(why) = path_problem(&path) {
                out.odd.push((path, why.into()));
                continue;
            }
            let rec = match m.kind {
                Kind::Dir => {
                    todo.push(name);
                    Rec::plain(RecKind::Dir)
                }
                Kind::Link => Rec::plain(RecKind::Link),
                Kind::Other => Rec::plain(RecKind::Other),
                Kind::File => {
                    let known = self
                        .hashes
                        .get(&path)
                        .filter(|(v, _)| *v == m)
                        .map(|(_, s)| *s);
                    let sha = match known {
                        Some(s) => Ok(Some(s)),
                        None if m.size > limits.file => Ok(None),
                        None => hash(dir, &name, &m, tick),
                    };
                    match sha {
                        Ok(sha) => {
                            if let Some(s) = sha {
                                hashes.insert(path.clone(), (m, s));
                            }
                            Rec {
                                kind: RecKind::File,
                                size: m.size,
                                exec: m.mode & 0o100 != 0,
                                sha,
                                ctime: m.ctime,
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        Err(_) => {
                            tick()?;
                            Rec::plain(RecKind::Unreadable)
                        }
                    }
                }
            };
            out.entries.insert(path, rec);
        }
        Ok(todo)
    }

    /// Only a run that was cut leaves one: no write is under way during a scan.
    fn leftover(&self, dir: &Dir, name: &str, path: &str, m: Meta) {
        if m.kind != Kind::File || path_problem(path).is_some() {
            return;
        }
        if name[TMP_PREFIX.len()..].starts_with("old-") {
            let _ = self.history.keep(dir, name, path);
        } else {
            let _ = dir.remove_file(name);
        }
    }

    /// A regular file of the folder, for reading.
    pub fn read(&mut self, path: &str) -> io::Result<(File, u64)> {
        let (f, m) = self.parent(path, false)?.open_file(split(path).1)?;
        Ok((f, m.size))
    }

    /// What is at a name now.
    fn now(&self, dir: &Dir, path: &str) -> Result<Option<(Key, Meta)>, Fail> {
        let name = split(path).1;
        let Some(m) = dir.stat(name)? else {
            return Ok(None);
        };
        match m.kind {
            Kind::Dir => Ok(Some((Key::Dir, m))),
            Kind::File => {
                let sha = match self.hashes.get(path) {
                    Some((v, s)) if *v == m => *s,
                    _ => hash(dir, name, &m, &mut || Ok(()))?
                        .ok_or(Fail::Changed("it is being written"))?,
                };
                Ok(Some((Key::File(sha, m.mode & 0o100 != 0), m)))
            }
            _ => Err(Fail::Changed("a link or a special file is there now")),
        }
    }

    /// The version at a path, when it is the expected one.
    fn expected(&self, dir: &Dir, path: &str, expect: Key) -> Result<Meta, Fail> {
        match self.now(dir, path)? {
            Some((k, m)) if k == expect => Ok(m),
            Some((Key::File(a, _), m))
                if !self.exec && matches!(expect, Key::File(b, _) if a == b) =>
            {
                Ok(m)
            }
            _ => Err(Fail::Changed("it changed since the scan")),
        }
    }

    // ---- writing

    /// Receives a file under a temporary name. `body` gives its bytes piece by piece, then None.
    pub fn stage(
        &mut self,
        path: &str,
        key: Key,
        expect: Option<Key>,
        body: &mut dyn FnMut() -> io::Result<Option<Vec<u8>>>,
    ) -> Result<Staged, Fail> {
        let Key::File(sha, exec) = key else {
            return Err(Fail::Changed("not a file"));
        };
        let dir = self.parent(path, true)?;
        let like = match expect {
            Some(_) => dir.stat(split(path).1)?.map(|m| m.mode),
            None => None,
        };
        let tmp = tmp_name();
        let file = dir.create_file(&tmp, exec, like)?;
        let mut s = Staged {
            dir,
            tmp,
            file: Some(file),
            path: path.to_owned(),
            key,
            expect,
        };
        let mut h = Sha256::new();
        while let Some(b) = body()? {
            h.update(&b);
            if let Some(f) = &mut s.file {
                f.write_all(&b)?;
            }
        }
        if Sha::finish(h) != sha {
            return Err(Fail::Changed("its contents are not what the scan saw"));
        }
        Ok(s)
    }

    /// Puts staged files under their names, after their contents are on the disk.
    pub fn commit(&mut self, staged: Vec<Staged>) -> Vec<Result<(), Fail>> {
        let flushed: Vec<io::Result<()>> = std::thread::scope(|t| {
            // a drive takes many flushes at once far faster than one by one
            let n = staged.len().div_ceil(8).max(1);
            let each = |s: &Staged| s.file.as_ref().map_or(Ok(()), os::sync_file);
            let jobs: Vec<_> = staged
                .chunks(n)
                .map(|c| t.spawn(move || c.iter().map(each).collect::<Vec<_>>()))
                .collect();
            jobs.into_iter()
                .zip(staged.chunks(n))
                .flat_map(|(j, c)| {
                    j.join().unwrap_or_else(|_| {
                        c.iter().map(|_| Err(io::Error::other("flush"))).collect()
                    })
                })
                .collect()
        });
        if let Some(f) = staged.iter().find_map(|s| s.file.as_ref()) {
            if let Err(e) = os::sync_disk(f) {
                let e = Fail::Io(e).to_string();
                return staged
                    .iter()
                    .map(|_| Err(Fail::Io(io::Error::other(e.clone()))))
                    .collect();
            }
        }
        staged
            .into_iter()
            .zip(flushed)
            .map(|(s, f)| f.map_err(Fail::Io).and_then(|()| self.install(s)))
            .collect()
    }

    fn install(&mut self, mut s: Staged) -> Result<(), Fail> {
        let name = split(&s.path).1.to_owned();
        let Some(file) = s.file.take() else {
            return Err(Fail::Changed("not staged"));
        };
        let written = s.dir.file_meta(&file)?;
        drop(file); // Windows renames no file that is open for writing
        match s.expect {
            None => {
                s.dir.rename_new(&s.tmp, &s.dir, &name).map_err(taken)?;
                s.tmp.clear();
            }
            Some(k) => {
                let was = self.expected(&s.dir, &s.path, k)?;
                let old = old_name();
                s.dir.rename_new(&s.tmp, &s.dir, &old)?;
                s.tmp = old;
                if s.dir.exchange(&s.tmp, &name)? {
                    // now the replaced file is under our name: is it the one that was looked at?
                    if !self.is(&s.dir, &s.tmp, &was) {
                        let back = s.dir.exchange(&s.tmp, &name);
                        if back.is_err() || !self.is(&s.dir, &s.tmp, &written) {
                            s.tmp.clear(); // not ours: left for the next scan to keep
                        }
                        return Err(Fail::Changed("it was written meanwhile"));
                    }
                } else {
                    let aside = self.set_aside(&s.dir, &name, &was)?;
                    let put = s.dir.rename_new(&s.tmp, &s.dir, &name);
                    if put.is_err() {
                        // a file saved there meanwhile stays, and the old one goes to the history
                        let _ = s.dir.rename_new(&aside, &s.dir, &name);
                    }
                    put.map_err(taken)?;
                    s.tmp = aside;
                }
                // when this fails it stays where it is, and the next scan tries again
                let _ = self.history.keep(&s.dir, &s.tmp, &s.path);
                s.tmp.clear();
            }
        }
        if let (Ok(Some(m)), Key::File(sha, _)) = (s.dir.stat(&name), s.key) {
            if m.same_but_name(&written) {
                self.hashes.insert(s.path.clone(), (m, sha));
            }
        }
        self.unsynced
            .insert(split(&s.path).0.to_owned(), s.dir.clone());
        Ok(())
    }

    fn is(&self, dir: &Dir, name: &str, was: &Meta) -> bool {
        matches!(dir.stat(name), Ok(Some(m)) if m.same_but_name(was))
    }

    /// Takes the file `was` away from its name; when another one was there by then, puts it back.
    fn set_aside(&self, dir: &Dir, name: &str, was: &Meta) -> Result<String, Fail> {
        let old = old_name();
        dir.rename_new(name, dir, &old)?;
        if self.is(dir, &old, was) {
            return Ok(old);
        }
        // if the name is taken again, the next scan moves this one to the history
        let _ = dir.rename_new(&old, dir, name);
        Err(Fail::Changed("it was written meanwhile"))
    }

    /// Moves a file into the history.
    pub fn delete(&mut self, path: &str, expect: Key) -> Result<(), Fail> {
        let dir = self.parent(path, false)?;
        let was = self.expected(&dir, path, expect)?;
        if was.kind != Kind::File {
            return Err(Fail::Changed("not a file"));
        }
        let old = self.set_aside(&dir, split(path).1, &was)?;
        let _ = self.history.keep(&dir, &old, path);
        self.unsynced.insert(split(path).0.to_owned(), dir);
        Ok(())
    }

    /// Gives a file a name of its own, `<stem>.sync-conflict-<time>-host<ext>`, and returns its path.
    pub fn set_apart(&mut self, path: &str, expect: Key) -> Result<String, Fail> {
        let dir = self.parent(path, false)?;
        self.expected(&dir, path, expect)?;
        let (parent, name) = split(path);
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i > 0 && name.len() - i <= 32 => name.split_at(i),
            _ => (name, ""),
        };
        let mut stem = stem;
        while stem.len() > 180 {
            let mut c = stem.chars();
            c.next_back();
            stem = c.as_str();
        }
        for i in 1..1000 {
            let n = if i == 1 {
                String::new()
            } else {
                format!("-{i}")
            };
            let new = format!("{stem}{CONFLICT}{}-host{n}{ext}", stamp(SystemTime::now()));
            match dir.rename_new(name, &dir, &new) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                r => {
                    r?;
                    self.unsynced.insert(parent.to_owned(), dir);
                    return Ok(if parent.is_empty() {
                        new
                    } else {
                        format!("{parent}/{new}")
                    });
                }
            }
        }
        Err(Fail::Changed("no free name for the conflict copy"))
    }

    pub fn mkdir(&mut self, path: &str) -> Result<(), Fail> {
        self.parent = None;
        self.walk(path, true)?;
        let dir = self.parent(path, false)?;
        self.unsynced.insert(split(path).0.to_owned(), dir);
        Ok(())
    }

    /// False: it is not empty. What the Finder leaves in every directory does not count.
    pub fn rmdir(&mut self, path: &str) -> Result<bool, Fail> {
        let dir = match self.parent(path, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
            r => r?,
        };
        let name = split(path).1;
        let gone = |r: io::Result<()>| match r {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
            r => r.map(|()| true),
        };
        let mut done = gone(dir.remove_dir(name))?;
        if !done {
            let d = dir.open_dir(name)?;
            let junk = |e: &os::Entry| {
                let f = e.name.as_deref().map(fold).unwrap_or_default();
                (f == ".ds_store" || f.starts_with("._"))
                    && e.meta.is_some_and(|m| m.kind == Kind::File)
            };
            let left = d.list()?;
            if !left.iter().all(junk) {
                return Ok(false);
            }
            for n in left.iter().filter_map(|e| e.name.as_deref().ok()) {
                self.history.keep(&d, n, &format!("{path}/{n}"))?;
            }
            drop(d);
            done = gone(dir.remove_dir(name))?;
        }
        self.unsynced.insert(split(path).0.to_owned(), dir);
        Ok(done)
    }

    pub fn prune_history(&self, keep: Duration) {
        self.history.prune(keep);
    }
}

/// What marks a conflict copy's name.
pub const CONFLICT: &str = ".sync-conflict-";

fn taken(e: io::Error) -> Fail {
    match e.kind() {
        io::ErrorKind::AlreadyExists => Fail::Changed("another file took its name"),
        _ => Fail::Io(e),
    }
}

/// None when the file is not, or does not stay, the version `m`.
fn hash(
    dir: &Dir,
    name: &str,
    m: &Meta,
    tick: &mut dyn FnMut() -> io::Result<()>,
) -> io::Result<Option<Sha>> {
    let (mut f, now) = dir.open_file(name)?;
    if now != *m {
        return Ok(None);
    }
    let mut h = Sha256::new();
    let mut left = m.size + 1; // a file that grows for ever ends here
    let mut buf = vec![0; CHUNK.min(left as usize)];
    while left > 0 {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        left = left.saturating_sub(n as u64);
        tick()?;
    }
    Ok((dir.file_meta(&f)? == *m).then(|| Sha::finish(h)))
}

/// `20261230-154501`, in UTC.
fn stamp(t: SystemTime) -> String {
    let s = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (days, s) = ((s / 86400) as i64, s % 86400);
    // days to a date of the Gregorian calendar, counted in 400 year eras from 0000-03-01
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// What the sync replaced or removed: `<history>/<time>/<path>`.
struct History {
    path: PathBuf,
    dir: Dir,
}

impl History {
    fn open(path: &Path) -> io::Result<History> {
        std::fs::create_dir_all(path)?;
        let path = path.canonicalize()?;
        Ok(History {
            dir: Dir::open_path(&path)?,
            path,
        })
    }

    fn keep(&self, from: &Dir, name: &str, path: &str) -> io::Result<()> {
        let stamp = stamp(SystemTime::now());
        let mut last = io::Error::other("no free name in the history");
        for i in 0..1000 {
            let top = if i == 0 {
                stamp.clone()
            } else {
                format!("{stamp}-{i}")
            };
            match self.keep_in(&top, from, name, path) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory
                    ) =>
                {
                    last = e
                }
                r => return r,
            }
        }
        Err(last)
    }

    fn keep_in(&self, top: &str, from: &Dir, name: &str, path: &str) -> io::Result<()> {
        let (parent, last) = split(path);
        let mut d = self.dir.try_clone()?;
        for c in [top]
            .into_iter()
            .chain(parent.split('/').filter(|c| !c.is_empty()))
        {
            match d.create_dir(c) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
                _ => d = d.open_dir(c)?,
            }
        }
        match from.rename_new(name, &d, last) {
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {}
            r => return r,
        }
        let (mut f, m) = from.open_file(name)?;
        let mut to = d.create_file(last, false, Some(m.mode))?;
        let copied = io::copy(&mut f, &mut to).and_then(|n| {
            os::sync_file(&to)?;
            os::sync_disk(&to)?;
            if n == m.size && from.file_meta(&f)? == m {
                Ok(())
            } else {
                Err(io::Error::other("it changed while copied"))
            }
        });
        drop((f, to));
        if let Err(e) = copied {
            let _ = d.remove_file(last);
            return Err(e);
        }
        from.remove_file(name)
    }

    fn prune(&self, keep: Duration) {
        let Some(oldest) = SystemTime::now().checked_sub(keep).map(stamp) else {
            return;
        };
        for e in self.dir.list().unwrap_or_default() {
            if let Ok(n) = e.name {
                let ours = n.len() >= 15 && n.is_ascii() && n.as_bytes()[8] == b'-';
                if ours && n[..15] < oldest[..] {
                    let _ = std::fs::remove_dir_all(self.path.join(n));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (s, want) in [
            (0, "19700101-000000"),
            (951_782_399, "20000228-235959"),
            (951_782_400, "20000229-000000"),
            (4_107_542_400, "21000301-000000"),
            (1_798_645_501, "20261230-154501"),
        ] {
            assert_eq!(stamp(UNIX_EPOCH + Duration::from_secs(s)), want);
        }
    }
}
