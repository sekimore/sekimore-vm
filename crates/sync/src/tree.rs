//! One side's folder: listed, read and changed only through its open top directory.
//!
//! A change is made only when what is there is still what the decision was made on, and what it
//! replaces or removes is moved into the history, never deleted. A file appears under its name
//! only once it is complete and on the disk.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::ops::Bound;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::history::{By, History, Keep};
use crate::model::{Key, Rec, RecKind, Sha};
use crate::names::{fold, path_problem, split, Exclude, TMP_PREFIX};
use crate::os::{self, Dir, Kind, Meta};
use crate::watch::{Dirty, Watch};

/// A program that has a file mapped into its memory changes the times with its first write only,
/// and gives no notice of those that follow until the system has written the pages back (Linux: 30
/// seconds, and up to 5 more). Contents read before that are read once more after it.
const MAPPED: Duration = Duration::from_secs(60);
/// So many paths that are left out are counted.
const LEFT_OUT: usize = 100_000;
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

/// What a scan found changed since the one before.
#[derive(Debug, Default)]
pub struct Delta {
    pub set: Vec<(String, Rec)>,
    pub gone: Vec<String>,
}

/// What a walk of the folder, or of a part of it, found.
#[derive(Default)]
struct Found {
    entries: BTreeMap<String, Rec>,
    odd: Vec<(String, String)>,
    hashes: HashMap<String, Hashed>,
    /// Which directory each one is.
    dirs: HashMap<String, (u64, u64)>,
    left_out: Vec<String>,
}

/// The contents of one version of a file.
#[derive(Clone, Copy)]
struct Hashed {
    meta: Meta,
    sha: Sha,
    /// Read when no write through memory to that version could still come.
    late: bool,
}

/// Notes which path has which temporary name, durably.
pub type Ahead<'a> = dyn FnMut(&[(&str, &str)]) -> io::Result<()> + 'a;

/// A complete file under a temporary name, next to where it will go.
pub struct Staged {
    dir: Arc<Dir>,
    tmp: String,
    file: Option<File>,
    path: String,
    key: Key,
    expect: Option<Key>,
}

/// One that did not get its name. It is not removed by itself: as long as the note says that it was
/// about to get there, its absence would mean that it did.
struct Unnamed {
    /// By its path: there may be more of them than a process has open files.
    dir: String,
    tmp: String,
}

impl Staged {
    fn unnamed(mut self) -> Unnamed {
        self.file = None;
        Unnamed {
            dir: split(&self.path).0.to_owned(),
            tmp: std::mem::take(&mut self.tmp),
        }
    }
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
    pub history: History,
    /// Whose version a file is that a cut run left on its way into the history.
    pub leftovers: By,
    /// After this a file's times are believed: [`MAPPED`].
    pub mapped: Duration,
    /// The last scan found a change that no notice had named. Where there are no notices: any.
    pub missed: bool,
    /// The scan under way is one of everything.
    full: bool,
    pruned: Instant,
    /// The last scan: every name, and those that cannot be on a host, as they may be shown, with
    /// why. The latter are not looked into.
    entries: BTreeMap<String, Rec>,
    odd: Vec<(String, String)>,
    /// What the rules leave out, but for what no person made by hand.
    left_out: Vec<String>,
    /// The sha256 of every file of it, for as long as the file stays the same version.
    hashes: HashMap<String, Hashed>,
    dirs: HashMap<String, (u64, u64)>,
    /// Directories to look at again whether or not there is a notice: changed by this side, or
    /// with something in them that could not be read.
    again: BTreeSet<String>,
    /// The last scan is not to be built on.
    stale: bool,
    parent: Option<(String, Arc<Dir>)>,
    /// Received files that did not get their name.
    failed: Vec<Unnamed>,
    unsynced: HashMap<String, Arc<Dir>>,
    /// How it went with those that were not left for the end of the batch.
    synced: io::Result<()>,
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

/// What a received file is called while it changes places with the old one.
fn swap_name(tmp: &str) -> String {
    format!("{TMP_PREFIX}old-{}", &tmp[TMP_PREFIX.len()..])
}

impl Tree {
    pub fn open(folder: &Path, history: &Path) -> io::Result<Tree> {
        Tree::of(Dir::open_path(folder)?, history)
    }

    pub fn of(top: Dir, history: &Path) -> io::Result<Tree> {
        Ok(Tree {
            exec: os::HAS_EXEC,
            top,
            history: History::open(history)?,
            leftovers: By::Host,
            mapped: MAPPED,
            missed: false,
            full: false,
            pruned: Instant::now(),
            entries: BTreeMap::new(),
            odd: Vec::new(),
            left_out: Vec::new(),
            hashes: HashMap::new(),
            dirs: HashMap::new(),
            again: BTreeSet::new(),
            stale: true,
            parent: None,
            failed: Vec::new(),
            unsynced: HashMap::new(),
            synced: Ok(()),
        })
    }

    /// The number that the folder itself has on its disk.
    pub fn id(&self) -> io::Result<u64> {
        Ok(self.top.meta()?.id)
    }

    /// The names that the rules left out in the last scan, and how often each was there.
    pub fn left_out(&self) -> BTreeMap<String, usize> {
        let mut n = BTreeMap::new();
        for p in &self.left_out {
            *n.entry(split(p).1.to_owned()).or_default() += 1;
        }
        n
    }

    /// Whether `folder` still names the directory that is open.
    pub fn is_at(&self, folder: &Path) -> bool {
        Dir::open_path(folder).is_ok_and(|d| self.is_of(&d))
    }

    /// Whether `dir` is the directory that is open.
    pub fn is_of(&self, dir: &Dir) -> bool {
        let same = || -> io::Result<bool> {
            let (a, b) = (dir.meta()?, self.top.meta()?);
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
        self.sync_open();
        std::mem::replace(&mut self.synced, Ok(()))
    }

    fn sync_open(&mut self) {
        for (_, d) in self.unsynced.drain() {
            let r = d.sync();
            if self.synced.is_ok() {
                self.synced = r;
            }
        }
    }

    /// To be made durable by the next [`Tree::flush_dirs`]. A batch can have any number of
    /// directories, and a process only so many open files (256 on macOS).
    fn sync_later(&mut self, path: &str, dir: Arc<Dir>) {
        if self.unsynced.len() >= OPEN_DIRS && !self.unsynced.contains_key(path) {
            self.sync_open();
        }
        self.unsynced.insert(path.to_owned(), dir);
    }

    // ---- reading

    pub fn entries(&self) -> &BTreeMap<String, Rec> {
        &self.entries
    }

    pub fn odd(&self) -> &[(String, String)] {
        &self.odd
    }

    /// Brings [`Tree::entries`] up to date: of the whole folder when `full`, or when the notices
    /// of `watch` do not say enough, and else of the directories they name. `tick` is called
    /// often; an error from it ends the scan.
    pub fn scan(
        &mut self,
        exclude: &Exclude,
        limits: Limits,
        watch: &mut Watch,
        full: bool,
        tick: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Delta> {
        if full && self.pruned.elapsed() > Duration::from_secs(24 * 3600) {
            self.history.prune(crate::HISTORY_DAYS);
            self.pruned = Instant::now();
        }
        self.parent = None;
        // taken before anything is looked at: what changes from here on is noted for the next one
        let dirty = watch.take();
        self.full = full;
        self.missed = false;
        let r = if full || self.stale || dirty.all || !watch.ok() {
            let named = (!self.stale && !dirty.all && watch.ok()).then(|| {
                let mut places = self.again.clone();
                places.extend(dirty.dirs);
                (places, dirty.deep)
            });
            let first = self.stale;
            self.stale = true;
            let r = self.scan_all(exclude, limits, watch, tick);
            if let Ok(d) = &r {
                self.missed = !first && missed(d, named.as_ref());
            }
            r
        } else {
            self.stale = true;
            self.scan_some(exclude, limits, watch, dirty, tick)
        };
        self.stale = r.is_err();
        r
    }

    fn scan_all(
        &mut self,
        exclude: &Exclude,
        limits: Limits,
        watch: &mut Watch,
        tick: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Delta> {
        let mut out = Found {
            hashes: HashMap::with_capacity(self.hashes.len()),
            ..Found::default()
        };
        watch.begin();
        let top = self.top.try_clone()?;
        let r = self.descend(String::new(), top, exclude, limits, watch, &mut out, tick);
        watch.end();
        r?;
        self.again = troubled(&out, limits);
        let mut d = Delta::default();
        for (p, r) in &out.entries {
            if self.entries.get(p) != Some(r) {
                d.set.push((p.clone(), *r));
            }
        }
        let gone = |p: &&String| !out.entries.contains_key(*p);
        d.gone.extend(self.entries.keys().filter(gone).cloned());
        (self.entries, self.odd, self.hashes, self.dirs) =
            (out.entries, out.odd, out.hashes, out.dirs);
        self.left_out = out.left_out;
        Ok(d)
    }

    fn scan_some(
        &mut self,
        exclude: &Exclude,
        limits: Limits,
        watch: &mut Watch,
        dirty: Dirty,
        tick: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Delta> {
        let mut out = Found::default();
        let mut places = std::mem::take(&mut self.again);
        places.extend(dirty.dirs);
        places.extend(dirty.deep.iter().map(|p| split(p).0.to_owned()));
        // of a directory that is not known yet, the nearest one that is: it is found from there
        let places: BTreeSet<String> = places
            .into_iter()
            .map(|p| {
                let mut p = p.as_str();
                while !p.is_empty() && !self.dirs.contains_key(p) {
                    p = split(p).0;
                }
                p.to_owned()
            })
            .collect();
        let mut listed: HashSet<String> = HashSet::new();
        // looked through with all that is in them
        let mut whole: HashSet<String> = HashSet::new();
        for at in places {
            tick()?;
            if above(&at, &whole) {
                continue;
            }
            let looked = self.walk(&at, false).and_then(|dir| {
                watch.directory(&at, &dir);
                self.list(&at, &dir, exclude, limits, &mut out, tick)
                    .map(|todo| (dir, todo))
            });
            let (dir, todo) = match looked {
                Ok(r) => r,
                Err(e) if at.is_empty() || e.kind() == io::ErrorKind::QuotaExceeded => {
                    return Err(e)
                }
                // no directory any more: its parent has changed as well, and is looked at now or next
                Err(_) if !self.is_dir(&at) => {
                    self.again.insert(split(&at).0.to_owned());
                    continue;
                }
                Err(_) => {
                    tick()?;
                    out.entries
                        .insert(at.clone(), Rec::plain(RecKind::Unreadable));
                    out.dirs.remove(&at);
                    whole.insert(at);
                    continue;
                }
            };
            for name in todo {
                let path = join(&at, &name);
                let known = self
                    .dirs
                    .get(&path)
                    .is_some_and(|d| out.dirs.get(&path) == Some(d));
                if known && !dirty.deep.contains(&path) {
                    continue;
                }
                match dir.open_dir(&name) {
                    Ok(d) => {
                        self.descend(path.clone(), d, exclude, limits, watch, &mut out, tick)?
                    }
                    Err(e) => unopened(&path, &e, &mut out),
                }
                whole.insert(path);
            }
            listed.insert(at);
        }
        self.again.extend(troubled(&out, limits));

        // what was there before in the places that were looked at
        let mut gone = Vec::new();
        for at in &listed {
            let start = if at.is_empty() {
                String::new()
            } else {
                format!("{at}/")
            };
            let mut from = Bound::Excluded(start.clone());
            while let Some((p, _)) = self
                .entries
                .range::<str, _>((as_str(&from), Bound::Unbounded))
                .next()
            {
                let Some(rest) = p.strip_prefix(&start) else {
                    break;
                };
                if let Some((sub, _)) = rest.split_once('/') {
                    // '0' follows '/': past everything in there
                    from = Bound::Included(format!("{start}{sub}0"));
                    continue;
                }
                let stays = out.entries.get(p);
                if stays.is_none() {
                    gone.push(p.clone());
                }
                if self.dirs.contains_key(p) && stays.is_none_or(|r| r.kind != RecKind::Dir) {
                    whole.insert(p.clone());
                }
                from = Bound::Excluded(p.clone());
            }
        }
        for at in &whole {
            let (from, to) = (format!("{at}/"), format!("{at}0"));
            let inside = self
                .entries
                .range::<str, _>((Bound::Excluded(from.as_str()), Bound::Excluded(to.as_str())));
            let left = |p: &&String| !out.entries.contains_key(*p);
            gone.extend(inside.map(|(p, _)| p).filter(left).cloned());
        }
        gone.sort_unstable();
        gone.dedup();

        let new = |p: &&String| !self.entries.contains_key(*p);
        let count = self.entries.len() + out.entries.keys().filter(new).count() - gone.len();
        if count + self.odd.len() > limits.entries {
            return Err(too_many(limits));
        }
        for p in &gone {
            self.entries.remove(p);
        }
        for p in gone.iter().chain(out.entries.keys()) {
            self.hashes.remove(p);
            self.dirs.remove(p);
        }
        self.odd
            .retain(|(p, _)| !listed.contains(split(p).0) && !above(p, &whole));
        self.odd.append(&mut out.odd);
        self.left_out
            .retain(|p| !listed.contains(split(p).0) && !above(p, &whole));
        self.left_out.append(&mut out.left_out);
        self.hashes.extend(out.hashes);
        self.dirs.extend(out.dirs);
        let mut d = Delta {
            set: Vec::new(),
            gone,
        };
        for (p, r) in out.entries {
            if self.entries.get(&p) != Some(&r) {
                self.entries.insert(p.clone(), r);
                d.set.push((p, r));
            }
        }
        Ok(d)
    }

    fn is_dir(&self, path: &str) -> bool {
        let (parent, name) = split(path);
        let m = self.walk(parent, false).and_then(|d| d.stat(name));
        matches!(m, Ok(Some(m)) if m.kind == Kind::Dir)
    }

    /// Everything in `dir`, whose path is `path`.
    #[allow(clippy::too_many_arguments)] // the parts of one scan
    fn descend(
        &mut self,
        path: String,
        dir: Dir,
        exclude: &Exclude,
        limits: Limits,
        watch: &mut Watch,
        out: &mut Found,
        tick: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        struct Level {
            path: String,
            dir: Option<Dir>,
            todo: Vec<String>,
        }
        let mut stack: Vec<Level> = Vec::new();
        let mut next = Some((path, dir));
        loop {
            if let Some((path, dir)) = next.take() {
                watch.directory(&path, &dir);
                match self.list(&path, &dir, exclude, limits, out, tick) {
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
                        out.dirs.remove(&path);
                        out.entries.insert(path, Rec::plain(RecKind::Unreadable));
                    }
                    Err(e) => return Err(e),
                }
                if stack.len() > OPEN_DIRS {
                    let i = stack.len() - 1 - OPEN_DIRS;
                    stack[i].dir = None;
                }
            }
            let Some(l) = stack.last_mut() else {
                return Ok(());
            };
            let Some(name) = l.todo.pop() else {
                stack.pop();
                continue;
            };
            let path = join(&l.path, &name);
            let opened = match &l.dir {
                Some(d) => d.open_dir(&name),
                None => self.walk(&path, false),
            };
            match opened {
                Ok(d) => next = Some((path, d)),
                Err(e) => unopened(&path, &e, out),
            }
        }
    }

    /// Lists one directory into `out`, and returns the names of those in it.
    fn list(
        &mut self,
        at: &str,
        dir: &Dir,
        exclude: &Exclude,
        limits: Limits,
        out: &mut Found,
        tick: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<Vec<String>> {
        let full = |name: &str| join(at, name);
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
                let told = !name.starts_with("._") && name != ".DS_Store";
                if told && out.left_out.len() < LEFT_OUT {
                    out.left_out.push(full(&name));
                }
                continue;
            }
            let path = full(&name);
            if out.entries.len() + out.odd.len() >= limits.entries {
                return Err(too_many(limits));
            }
            if let Some(why) = path_problem(&path) {
                out.odd.push((path, why.into()));
                continue;
            }
            let rec = match m.kind {
                Kind::Dir => {
                    todo.push(name);
                    out.dirs.insert(path.clone(), (m.dev, m.id));
                    Rec::plain(RecKind::Dir)
                }
                Kind::Link => Rec::plain(RecKind::Link),
                Kind::Other => Rec::plain(RecKind::Other),
                Kind::File => {
                    let late = self.is_old(&m);
                    let known = self
                        .hashes
                        .get(&path)
                        .filter(|h| h.meta == m && (h.late || !late || !self.full))
                        .copied();
                    let late = known.map_or(late, |h| h.late);
                    let sha = match known {
                        Some(h) => Ok(Some(h.sha)),
                        None if m.size > limits.file => Ok(None),
                        None => hash(dir, &name, &m, tick),
                    };
                    match sha {
                        Ok(sha) => {
                            if let Some(sha) = sha {
                                out.hashes
                                    .insert(path.clone(), Hashed { meta: m, sha, late });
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

    fn is_old(&self, m: &Meta) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().as_nanos() as i64;
        now.saturating_sub(m.mtime.max(m.ctime)) > self.mapped.as_nanos() as i64
    }

    /// Only a run that was cut leaves one: no write is under way during a scan.
    fn leftover(&mut self, dir: &Dir, name: &str, path: &str, m: Meta) {
        if m.kind != Kind::File || path_problem(path).is_some() {
            return;
        }
        if name[TMP_PREFIX.len()..].starts_with("old-") {
            let k = Keep {
                by: self.leftovers,
                force: self.leftovers == By::Vm,
                apart: false,
            };
            if let Ok(fits) = self.history.room(path, m.size, k) {
                let _ = self.history.take(dir, name, path, k.by, fits);
            }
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
                    Some(h) if h.meta == m => h.sha,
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

    /// Not left to the notices: some systems give none of what this process does.
    fn touched(&mut self, path: &str) {
        self.again.insert(split(path).0.to_owned());
    }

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
        self.touched(path);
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

    /// Puts staged files under their names, after their contents are on the disk, and after
    /// `ahead` has noted the temporary name of each path. See [`Tree::placed`].
    pub fn commit(
        &mut self,
        staged: Vec<Staged>,
        keep: &[Keep],
        ahead: &mut Ahead<'_>,
    ) -> Vec<Result<(), Fail>> {
        let all = |e: String| -> Vec<Result<(), Fail>> {
            let one = |_| Err(Fail::Io(io::Error::other(e.clone())));
            (0..staged.len()).map(one).collect()
        };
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
                return all(e.to_string());
            }
        }
        let names: Vec<(&str, &str)> = staged.iter().map(|s| (&*s.path, &*s.tmp)).collect();
        if let Err(e) = ahead(&names) {
            let r = all(e.to_string());
            // it may have been noted all the same
            self.failed.extend(staged.into_iter().map(Staged::unnamed));
            return r;
        }
        staged
            .into_iter()
            .zip(flushed)
            .enumerate()
            .map(|(i, (mut s, f))| {
                let k = keep.get(i).copied().unwrap_or_default();
                let r = f.map_err(Fail::Io).and_then(|()| self.install(&mut s, k));
                if r.is_err() {
                    self.failed.push(s.unnamed());
                }
                r
            })
            .collect()
    }

    pub fn has_failed(&self) -> bool {
        !self.failed.is_empty()
    }

    /// Removes the received files that did not get their name: once that is noted, where
    /// [`Tree::placed`] is used. Without this they stay, also when the process ends.
    pub fn clear_failed(&mut self) {
        for s in std::mem::take(&mut self.failed) {
            // in a directory that was moved the next scan finds it
            if let Ok(d) = self.walk(&s.dir, false) {
                let _ = d.remove_file(&s.tmp);
            }
        }
    }

    /// Whether a file got its name before the process ended: then its temporary name is gone, or
    /// holds the version it took the place of. What the name holds would not tell, once somebody
    /// has edited it. To be asked before the next scan clears up. A file that did not get there
    /// is one more for [`Tree::clear_failed`]; but where nothing has the name, it gets it now: without an exchange (Windows)
    /// the process may have ended between "the old one is away" and "the new one is there".
    pub fn placed(&mut self, path: &str, tmp: &str, key: Key) -> bool {
        let Key::File(sha, _) = key else { return false };
        if !tmp.starts_with(TMP_PREFIX) || tmp.contains(['/', '\\']) {
            return false;
        }
        self.parent = None;
        let Ok(dir) = self.parent(path, false) else {
            return false;
        };
        for n in [tmp, &swap_name(tmp)] {
            let is = match dir.stat(n) {
                Ok(None) => continue,
                Ok(Some(m)) if m.kind == Kind::File => hash(&dir, n, &m, &mut || Ok(())),
                _ => return false,
            };
            match is {
                Ok(Some(s)) if s != sha => {}
                Ok(Some(_)) => {
                    let name = split(path).1;
                    if matches!(dir.stat(name), Ok(None)) && dir.rename_new(n, &dir, name).is_ok() {
                        self.touched(path);
                        self.sync_later(split(path).0, dir);
                        return true;
                    }
                    self.failed.push(Unnamed {
                        dir: split(path).0.to_owned(),
                        tmp: n.to_owned(),
                    });
                    return false;
                }
                _ => return false,
            }
        }
        true
    }

    fn install(&mut self, s: &mut Staged, keep: Keep) -> Result<(), Fail> {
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
            Some(k) if keep.apart => {
                let apart = self.set_apart(&s.path, k)?;
                if let Err(e) = s.dir.rename_new(&s.tmp, &s.dir, &name) {
                    // the person's gets its name back, unless a newer one has it
                    let _ = s.dir.rename_new(split(&apart).1, &s.dir, &name);
                    return Err(taken(e));
                }
                s.tmp.clear();
            }
            Some(k) => {
                let was = self.expected(&s.dir, &s.path, k)?;
                let fits = self.history.room(&s.path, was.size, keep)?;
                let old = swap_name(&s.tmp);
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
                let _ = self.history.take(&s.dir, &s.tmp, &s.path, keep.by, fits);
                s.tmp.clear();
            }
        }
        if let (Ok(Some(m)), Key::File(sha, _)) = (s.dir.stat(&name), s.key) {
            if m.same_but_name(&written) {
                let late = false;
                self.hashes
                    .insert(s.path.clone(), Hashed { meta: m, sha, late });
            }
        }
        self.sync_later(split(&s.path).0, s.dir.clone());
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
    pub fn delete(&mut self, path: &str, expect: Key, keep: Keep) -> Result<(), Fail> {
        self.touched(path);
        let dir = self.parent(path, false)?;
        let was = self.expected(&dir, path, expect)?;
        if was.kind != Kind::File {
            return Err(Fail::Changed("not a file"));
        }
        let fits = self.history.room(path, was.size, keep)?;
        let old = self.set_aside(&dir, split(path).1, &was)?;
        let _ = self.history.take(&dir, &old, path, keep.by, fits);
        self.sync_later(split(path).0, dir);
        Ok(())
    }

    /// Gives a file a name of its own, `<stem>.sync-conflict-<time>-host<ext>`, and returns its path.
    pub fn set_apart(&mut self, path: &str, expect: Key) -> Result<String, Fail> {
        self.touched(path);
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
                    self.sync_later(parent, dir);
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
        self.touched(path);
        self.parent = None;
        self.walk(path, true)?;
        let dir = self.parent(path, false)?;
        self.sync_later(split(path).0, dir);
        Ok(())
    }

    /// False: it is not empty. What the Finder leaves in every directory does not count.
    pub fn rmdir(&mut self, path: &str) -> Result<bool, Fail> {
        self.touched(path);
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
            for e in &left {
                if let (Ok(n), Some(m)) = (&e.name, e.meta) {
                    let at = format!("{path}/{n}");
                    let fits = self.history.room(&at, m.size, Keep::default())?;
                    self.history.take(&d, n, &at, By::Host, fits)?;
                }
            }
            drop(d);
            done = gone(dir.remove_dir(name))?;
        }
        self.sync_later(split(path).0, dir);
        Ok(done)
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
pub(crate) fn stamp(t: SystemTime) -> String {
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

/// The time of a [`stamp`], or of a name that begins with one.
pub(crate) fn unstamp(s: &str) -> Option<SystemTime> {
    let b = s.as_bytes();
    if b.len() < 15 || b[8] != b'-' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| {
        b[r].iter().try_fold(0i64, |n, c| {
            c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0'))
        })
    };
    let (y, m, d) = (n(0..4)?, n(4..6)?, n(6..8)?);
    let y = y - i64::from(m <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + (153 * mp + 2) / 5 + d - 1;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86400 + n(9..11)? * 3600 + n(11..13)? * 60 + n(13..15)?;
    UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(secs).ok()?))
}

/// Whether something changed in none of the named places.
fn missed(d: &Delta, named: Option<&(BTreeSet<String>, BTreeSet<String>)>) -> bool {
    let all: HashSet<&str> = d
        .gone
        .iter()
        .chain(d.set.iter().map(|(p, _)| p))
        .map(String::as_str)
        .collect();
    let Some((places, deep)) = named else {
        return !all.is_empty();
    };
    all.iter().any(|p| {
        let at = split(p).0;
        // what is in a directory that came or went has no notice of its own
        !(places.contains(at) || deep.contains(*p) || deep.contains(at) || all.contains(at))
    })
}

pub(crate) fn join(at: &str, name: &str) -> String {
    if at.is_empty() {
        name.to_owned()
    } else {
        format!("{at}/{name}")
    }
}

fn as_str(b: &Bound<String>) -> Bound<&str> {
    b.as_ref().map(String::as_str)
}

/// Whether `path` or a directory it is in is one of these.
fn above(path: &str, of: &HashSet<String>) -> bool {
    let mut p = path;
    while !p.is_empty() {
        if of.contains(p) {
            return true;
        }
        p = split(p).0;
    }
    false
}

fn too_many(limits: Limits) -> io::Error {
    io::Error::new(
        io::ErrorKind::QuotaExceeded,
        format!("more than {} files", limits.entries),
    )
}

fn unopened(path: &str, e: &io::Error, out: &mut Found) {
    out.dirs.remove(path);
    if e.kind() == io::ErrorKind::NotFound {
        out.entries.remove(path);
    } else {
        out.entries
            .insert(path.to_owned(), Rec::plain(RecKind::Unreadable));
    }
}

/// The directories of what could not be read, or was being written.
fn troubled(f: &Found, limits: Limits) -> BTreeSet<String> {
    f.entries
        .iter()
        .filter(|(_, r)| match r.kind {
            RecKind::Unreadable => true,
            RecKind::File => r.sha.is_none() && r.size <= limits.file,
            _ => false,
        })
        .map(|(p, _)| split(p).0.to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    /// A batch may have any number of directories; few stay open, and none is left out.
    #[test]
    fn many_directories_are_made_durable_and_few_stay_open() {
        let d = TestDir::new();
        std::fs::create_dir(d.join("w")).unwrap();
        let mut t = Tree::open(&d.join("w"), &d.join("h")).unwrap();
        for i in 0..3 * OPEN_DIRS {
            assert!(t.mkdir(&format!("{i}/d")).is_ok());
            assert!(t.unsynced.len() <= OPEN_DIRS);
        }
        assert!(t.unsynced.contains_key(&(3 * OPEN_DIRS - 1).to_string()));
        t.flush_dirs().unwrap();
        assert!(t.unsynced.is_empty());

        // one that cannot be made durable, early in the batch: its end says so, and once
        #[cfg(target_os = "linux")]
        {
            let proc = Dir::open_path(Path::new("/proc/self")).unwrap();
            assert!(proc.sync().is_err());
            t.sync_later("bad", Arc::new(proc));
            for i in 0..2 * OPEN_DIRS {
                assert!(t.mkdir(&format!("{i}/e")).is_ok());
            }
            assert!(!t.unsynced.contains_key("bad"));
            assert!(t.flush_dirs().is_err());
            t.flush_dirs().unwrap();
        }
    }

    /// A process that ended after the note, at each point where the names can stand then.
    #[test]
    fn what_a_kill_left_gets_its_name_or_goes() {
        let key = |c: &str| Key::File(Sha::of(c.as_bytes()), false);
        for (name_is, want) in [(Some("old"), false), (Some("edited"), false), (None, true)] {
            let d = TestDir::new();
            std::fs::create_dir(d.join("w")).unwrap();
            std::fs::write(d.join("w/f"), "old").unwrap();
            let mut t = Tree::open(&d.join("w"), &d.join("h")).unwrap();
            let mut body = Some(b"new".to_vec());
            let s = t.stage("f", key("new"), Some(key("old")), &mut || Ok(body.take()));
            let mut tmp = String::new();
            let r = t.commit(vec![s.unwrap()], &[], &mut |names| {
                tmp = names[0].1.to_owned();
                Err(io::Error::other("the end"))
            });
            assert!(r[0].is_err() && t.has_failed());
            // the kill: nothing is cleared up. The file is closed by then
            std::mem::forget(t);
            match name_is {
                Some(c) => std::fs::write(d.join("w/f"), c).unwrap(),
                None => std::fs::remove_file(d.join("w/f")).unwrap(),
            }
            let mut t = Tree::open(&d.join("w"), &d.join("h2")).unwrap();
            // asked again, as after one more kill, it says the same until it is cleared up
            for _ in 0..2 {
                assert_eq!(t.placed("f", &tmp, key("new")), want, "{name_is:?}");
            }
            t.clear_failed();
            let now = std::fs::read_to_string(d.join("w/f")).unwrap();
            assert_eq!(now, name_is.unwrap_or("new"));
            assert_eq!(std::fs::read_dir(d.join("w")).unwrap().count(), 1);
            // and nothing under the temporary name: it had arrived
            assert!(t.placed("f", &tmp, key("new")));
        }
    }

    /// As in the zone VM: `/work` is a file system of its own.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_history_may_be_on_another_file_system() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        struct Gone(std::path::PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let d = TestDir::new();
        let h = Gone(format!("/dev/shm/sekimore-sync-test-{}", std::process::id()).into());
        std::fs::create_dir_all(&h.0).unwrap();
        let dev = |p: &Path| std::fs::metadata(p).unwrap().dev();
        if dev(&d) == dev(&h.0) {
            return eprintln!("one file system here: nothing tested");
        }
        let key = |c: &str| Key::File(Sha::of(c.as_bytes()), false);
        let keep = Keep {
            by: By::Host,
            force: true,
            apart: false,
        };
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/gone"), "deleted").unwrap();
        std::fs::write(d.join("f"), "old").unwrap();
        std::fs::set_permissions(d.join("f"), std::fs::Permissions::from_mode(0o640)).unwrap();
        let mut t = Tree::open(&d, &h.0).unwrap();
        assert!(t.delete("sub/gone", key("deleted"), keep).is_ok());
        let mut body = Some(b"new".to_vec());
        let s = t.stage("f", key("new"), Some(key("old")), &mut || Ok(body.take()));
        let r = t.commit(vec![s.unwrap()], &[keep], &mut |_| Ok(()));
        assert!(r[0].is_ok());
        assert!(!d.join("sub/gone").exists());
        assert_eq!(std::fs::read_to_string(d.join("f")).unwrap(), "new");
        let mut kept: Vec<_> = std::fs::read_dir(h.0.join("host"))
            .unwrap()
            .flatten()
            .flat_map(|t| ["f", "sub/gone"].map(|f| std::fs::read_to_string(t.path().join(f)).ok()))
            .flatten()
            .collect();
        kept.sort();
        assert_eq!(kept, ["deleted", "old"]);
    }

    /// The person's version was set apart, and then the new one does not get the name.
    #[test]
    fn a_conflict_that_fails_gives_the_name_back() {
        let key = |c: &str| Key::File(Sha::of(c.as_bytes()), false);
        let d = TestDir::new();
        std::fs::create_dir(d.join("w")).unwrap();
        std::fs::write(d.join("w/f"), "mine").unwrap();
        let mut t = Tree::open(&d.join("w"), &d.join("h")).unwrap();
        let mut body = Some(b"new".to_vec());
        let s = t.stage("f", key("new"), Some(key("mine")), &mut || Ok(body.take()));
        let s = s.unwrap_or_else(|e| panic!("{e}"));
        let keep = Keep {
            apart: true,
            ..Keep::default()
        };
        let r = t.commit(vec![s], &[keep], &mut |names| {
            // away for a moment: it is still open here
            std::fs::rename(d.join("w").join(names[0].1), d.join("away"))
        });
        assert!(r[0].is_err());
        t.clear_failed();
        let all: Vec<_> = std::fs::read_dir(d.join("w"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(all, ["f"]);
        assert_eq!(std::fs::read_to_string(d.join("w/f")).unwrap(), "mine");
    }

    #[test]
    fn dates() {
        for (s, want) in [
            (0, "19700101-000000"),
            (951_782_399, "20000228-235959"),
            (951_782_400, "20000229-000000"),
            (4_107_542_400, "21000301-000000"),
            (1_798_645_501, "20261230-154501"),
        ] {
            let t = UNIX_EPOCH + Duration::from_secs(s);
            assert_eq!(stamp(t), want);
            assert_eq!(unstamp(&format!("{want}-1")), Some(t));
        }
        for bad in [
            "",
            "20261230",
            "2026123x-154501",
            "ä0261230-154501",
            "19691231-235959",
        ] {
            assert_eq!(unstamp(bad), None, "{bad}");
        }
    }
}
