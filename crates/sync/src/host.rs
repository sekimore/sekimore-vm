//! The host's half: compares both sides with what they last agreed on, and decides.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::agent::receive;
use crate::base::{write_new, Base, Coming};
use crate::history::{cost, By, Keep};
use crate::model::{adopt_exec, decide, Key, Rec, RecKind, Sha, Verdict};
use crate::names::{
    collision_kind, collisions, path_problem, printable, split, Exclude, DEFAULT_EXCLUDE,
};
use crate::os::{self, HAS_EXEC};
use crate::place::within;
use crate::tree::{Fail, Limits, Tree, CHUNK, CONFLICT};
use crate::watch::Watch;
use crate::wire::{Conn, Link, Msg, Op, Outcome, PutFile, Remote, PROTOCOL, SPEAKS};
use crate::{BATCH_BYTES, BATCH_FILES, HISTORY_DAYS, STAGE_FILES};

/// Two scans are at least this far apart.
const MIN_GAP: Duration = Duration::from_millis(100);
/// After writing there is a pause as long as that took, up to this.
const REST: Duration = Duration::from_secs(2);
/// Deletes and rewrites add up over this time toward [`Options::mass`].
const WINDOW: u64 = 600;
/// Deletes and conflicts from this number on also pause the folder when they are more than half of
/// its files: in a small project [`Options::mass`] is all of it.
const SHARE_FROM: usize = 10;
/// How much a listing may hold in all, so that the zone cannot fill the host's memory.
const LISTING_MAX: usize = 256 << 20;
/// While what is asked about goes on changing, the question that is shown stays for this long, and
/// twice as long each time, up to the second: whoever reads it has to be able to answer it.
const HOLD: (Duration, Duration) = (Duration::from_millis(500), Duration::from_secs(60));
/// So many questions that were shown can still be answered, with so many changes in all.
const PAST: (usize, usize) = (16, 1_000_000);
/// Entries of a list in [`Status`].
const SHOWN: usize = 100;
/// Characters of a text in it.
const SHOWN_CHARS: usize = 300;

#[derive(Debug, Clone)]
pub struct Options {
    /// The VM's folder, below the one that its agent is for; empty: that one.
    pub vm: String,
    /// Names left out on both sides, at any depth.
    pub exclude: Vec<String>,
    /// Larger files stay where they are.
    pub max_file: u64,
    /// A folder with more files and directories is not synced.
    pub max_entries: usize,
    /// More deletes, rewrites and conflicts than this on one side, in ten minutes, pause the folder.
    pub mass: usize,
    /// A change is taken over once it has looked the same for this long.
    pub quiet: Duration,
    /// Between scans, where a side gives no notice of changes.
    pub interval: Duration,
    /// Between scans of everything, where both sides do: what notices miss is found by them.
    pub poll: Duration,
    /// As long as such scans find nothing that notices missed, each comes later than the one
    /// before, up to this.
    pub poll_max: Duration,
    /// Bytes of replaced and removed files that are kept on the host.
    pub history_max: u64,
    /// Nothing is written to the host's disk when less than this would stay free.
    pub reserve: u64,
    /// For a link that stands still.
    pub timeout: Duration,
    /// Between attempts to connect.
    pub retry: Duration,
    /// Whether host files have an executable bit; without one the VM's is kept.
    pub exec: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            vm: String::new(),
            exclude: DEFAULT_EXCLUDE.map(String::from).to_vec(),
            max_file: 2 << 30,
            max_entries: 500_000,
            mass: 200,
            quiet: Duration::from_secs(1),
            interval: Duration::from_secs(1),
            poll: Duration::from_secs(10),
            poll_max: Duration::from_secs(300),
            history_max: 5 << 30,
            reserve: 2 << 30,
            timeout: Duration::from_secs(20),
            retry: Duration::from_secs(2),
            exec: HAS_EXEC,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// No link to the guest.
    #[default]
    Waiting,
    /// Differences are being found or carried over.
    Syncing,
    /// Both sides are the same, but for what [`Status::skipped`] lists.
    Synced,
    /// Waits for an answer to [`Status::question`].
    Paused,
    /// [`Status::error`] says why nothing is synced.
    Failed,
    Stopped,
}

/// What a paused folder asks: may these files be deleted or replaced? In a conflict the host's
/// file is replaced as well, and kept next to the VM's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// Names exactly these changes. An answer counts for them alone: what changed since is asked anew.
    pub id: String,
    pub on_host: usize,
    pub in_vm: usize,
    /// Done without asking in the last minutes; they count as well.
    pub lately: usize,
    /// How many of both are deletes.
    #[serde(default)]
    pub deleted: usize,
    /// How many of those on the host are conflicts.
    #[serde(default)]
    pub conflicts: usize,
    /// The VM's folder is another one than the host's was synced with, so what each side changed
    /// is not known.
    #[serde(default)]
    pub new_in_vm: bool,
    /// The same for the host's folder.
    #[serde(default)]
    pub new_on_host: bool,
    /// The record of what both sides had could not be read.
    #[serde(default)]
    pub record_lost: bool,
    /// One side has lost all its files.
    pub all_gone: bool,
    /// The history has no room for these versions but by dropping older ones of the host's.
    #[serde(default)]
    pub history_full: bool,
    /// The first of the paths.
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    /// Delete and replace them. The old ones go to the history; those in conflict stay as copies.
    Apply,
    /// Put back what the other side still has, in a conflict the host's; the new ones go to the
    /// history of their side.
    Restore,
}

/// Every string in it may be printed as it is.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Status {
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Files and directories both sides agree on.
    pub synced: usize,
    pub pending: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<Question>,
    /// Conflict copies that are in the folder now.
    pub conflicts: Vec<String>,
    pub conflict_count: usize,
    /// What stays on its side, and why.
    pub skipped: Vec<(String, String)>,
    pub skipped_count: usize,
    /// Names that [`Options::exclude`] leaves out on the host, and how often each is there.
    #[serde(default)]
    pub left_out: Vec<(String, usize)>,
    /// Bytes in the host's history.
    #[serde(default)]
    pub history: u64,
    /// Seconds since 1970 when both sides were last seen to be the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<u64>,
}

#[derive(Default)]
struct Control {
    status: Status,
    answer: Option<(String, Answer)>,
    /// Questions that can be answered: the one in `status`, and those shown before it.
    ids: Vec<String>,
    /// Since when something is waited for, and what. It can lie ahead.
    waits: Option<(Instant, &'static str)>,
    /// So long nobody is told about it.
    patience: Duration,
    stop: bool,
    /// Everything is to be looked at.
    look: bool,
    /// Rounds that came to their end, also those that found a side that cannot be looked at.
    rounds: u64,
    remote: Option<Remote>,
}

/// Reaches a running [`Folder`] from other threads.
#[derive(Clone, Default)]
pub struct Handle(Arc<(Mutex<Control>, Condvar)>);

impl Handle {
    fn lock(&self) -> MutexGuard<'_, Control> {
        self.0 .0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> Status {
        let c = self.lock();
        let mut s = c.status.clone();
        if let (State::Synced, Some((since, what))) = (s.state, c.waits) {
            let t = since.elapsed();
            if t > c.patience {
                // what was so then need not be so now
                s.state = State::Syncing;
                s.error = Some(format!("{what} has not answered for {} s", t.as_secs()));
            }
        }
        s
    }

    fn waits(&self, what: Option<(Instant, &'static str)>) {
        self.lock().waits = what;
    }

    /// Ends [`Folder::run`]. What is half done is undone or finished at the next start.
    pub fn stop(&self) {
        let mut c = self.lock();
        c.stop = true;
        if let Some(r) = &c.remote {
            r.cut("stopped");
        }
        self.0 .1.notify_all();
    }

    pub fn answer(&self, id: &str, a: Answer) -> Result<(), String> {
        let mut c = self.lock();
        match &c.status.question {
            None => return Err("nothing is asked".into()),
            Some(q) if !c.ids.iter().any(|i| i == id) => {
                return Err(format!("the question is {} now, not {id}", q.id))
            }
            Some(_) => {}
        }
        c.answer = Some((id.to_owned(), a));
        if let Some(r) = &c.remote {
            r.wake();
        }
        Ok(())
    }

    /// Looks at everything now, for changes that gave no notice.
    pub fn wake(&self) {
        let mut c = self.lock();
        c.look = true;
        if let Some(r) = &c.remote {
            r.wake();
        }
    }

    /// For tests: how often both sides were looked at, or that this failed, and what was found was
    /// told. One that ends may have begun before anything that was done just now; the second from
    /// here on did not.
    #[doc(hidden)]
    pub fn rounds(&self) -> u64 {
        self.lock().rounds
    }

    fn stopped(&self) -> bool {
        self.lock().stop
    }

    /// False: stopped.
    fn sleep(&self, t: Duration) -> bool {
        let until = Instant::now() + t;
        let mut c = self.lock();
        while !c.stop {
            let Some(left) = until
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
            else {
                return true;
            };
            c = self
                .0
                 .1
                .wait_timeout(c, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Side {
    Host,
    Vm,
}

/// Make `path` on `side` what it is on the other one.
#[derive(Debug, Clone)]
struct Act {
    side: Side,
    path: String,
    new: Option<Key>,
    old: Option<Key>,
    /// The host's file gets a name of its own first.
    conflict: bool,
}

/// Since when a pending change looks as it does.
struct Seen {
    vm: Option<Rec>,
    host: Option<Rec>,
    at: Instant,
    scan: u64,
    failed: u32,
    not_before: Instant,
    /// What went wrong the last time.
    why: Option<String>,
}

/// What is to be there instead.
type Changes = BTreeMap<(Side, String), Option<Key>>;

struct Asked {
    q: Question,
    changes: Changes,
    since: Instant,
    /// Asked only because an answer left it open, though it is few. When it changes once more it is
    /// a change like any other: a log that is written all the time does not keep the folder waiting.
    rest: bool,
}

/// An answer that is being carried out.
struct Given {
    answer: Answer,
    changes: Changes,
    /// It has begun, and some of it was still to be done.
    any: bool,
}

impl Given {
    fn is_about(&self, a: &Act) -> bool {
        let same = |side, k| self.changes.get(&(side, a.path.clone())) == Some(&k);
        // what a restore puts back was asked about the other way round
        same(a.side, a.new) || self.answer == Answer::Restore && same(other(a.side), a.old)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Late {
    at: u64,
    /// The person's side had it before.
    persons: bool,
    /// No file came in its place.
    gone: bool,
}

/// Paths deleted or replaced lately, per side.
type Lately = BTreeMap<String, Late>;

#[derive(Default, Serialize, Deserialize)]
struct Window {
    host: Lately,
    vm: Lately,
}

pub struct Folder {
    folder: PathBuf,
    state: PathBuf,
    opts: Options,
    exclude: Exclude,
    tree: Tree,
    base: Base,
    handle: Handle,
    _lock: Locked,

    vm: BTreeMap<String, Rec>,
    vm_odd: Vec<(String, String)>,
    vm_now: i64,
    vm_watching: bool,
    host: BTreeMap<String, Rec>,
    host_odd: Vec<(String, String)>,
    scans: u64,
    /// The last scan found a change that had given no notice.
    missed: bool,
    /// What changed since the last comparison. None: everything has to be compared, because names
    /// came or went, which concerns other names as well.
    changed: Option<BTreeSet<String>>,
    /// Conflict copies on the host.
    copies: Vec<String>,
    dirty: bool,
    since: HashMap<String, Seen>,
    next_due: Option<Instant>,
    /// How long the last round wrote.
    wrote: Duration,
    asked: Option<Asked>,
    given: Option<Given>,
    /// Questions that were shown before that one.
    past: VecDeque<Asked>,
    /// How often the question changed, and when it did last.
    moves: (u32, Instant),
    window: Window,
    skipped: BTreeMap<String, String>,
    done: HashSet<String>,
    trouble: Option<String>,
    base_lost: Option<String>,
    /// What got its name on the host before the last link or process ended, though it was not
    /// recorded: another version there is an edit of it.
    placed: HashSet<String>,
    /// Why the last link ended, until everything is synced again.
    broken: Option<String>,
}

/// A link's end. What goes wrong with a file is not one.
struct Broken(String);

impl From<io::Error> for Broken {
    fn from(e: io::Error) -> Broken {
        Broken(e.to_string())
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Unlocks by itself, for whoever opens the folder next: closing the file is not enough while a
/// program that this process starts has a copy of it, which every one has until it runs.
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = os::unlock(&self.0);
    }
}

/// Which folder it is, wherever it is moved. The number alone is not enough: a file system may give
/// that of a deleted folder to the next one. Not every one knows when a folder was made: then its
/// place counts. Not the disk's number, which a restart of the host can change.
fn identity(id: u64, born: Option<SystemTime>, folder: &Path) -> String {
    let born = born.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    match born.map(|t| t.as_nanos()).filter(|t| *t > 0) {
        Some(t) => format!("{id} born {t}"),
        None => format!("{id} at {}", folder.display()),
    }
}

/// But for what is never synced.
fn is_empty(folder: &Path, exclude: &Exclude) -> io::Result<bool> {
    for e in std::fs::read_dir(folder)? {
        if !exclude.name(&e?.file_name().to_string_lossy()) {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Folder {
    /// `folder`: the person's. `state`: a directory of ours, for this pair alone.
    pub fn open(folder: &Path, state: &Path, opts: Options) -> io::Result<Folder> {
        let bad = |s: String| io::Error::new(io::ErrorKind::InvalidInput, s);
        private_dir(state)?;
        let state = state.canonicalize()?;
        let lock = File::create(state.join("lock"))?;
        if !os::try_lock(&lock)? {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "another process syncs this folder",
            ));
        }
        let lock = Locked(lock);
        let (mut base, base_lost) = Base::open(&state.join("base"))?;
        if !folder.exists() {
            // only a folder that never held anything is made: a missing one may be a disk that is
            // not there, and an empty one in its place would mean "all deleted"
            if !base.map().is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("the folder {} is gone", folder.display()),
                ));
            }
            std::fs::create_dir_all(folder)?;
        }
        let folder = folder.canonicalize()?;
        if within(&state, &folder) || within(&folder, &state) {
            return Err(bad(format!(
                "{} and the sync's own {} overlap",
                folder.display(),
                state.display()
            )));
        }
        let mut tree = Tree::open(&folder, &state.join("history"))?;
        tree.exec = opts.exec;
        tree.history.max = opts.history_max;
        tree.history.prune(HISTORY_DAYS);
        let born = folder.metadata()?.created().ok();
        let (id, at) = (
            identity(tree.id()?, born, &folder),
            folder.to_string_lossy(),
        );
        let exclude = Exclude::new(&opts.exclude);
        // likely where its disk was mounted: the files are not to go there
        if base.is_replaced_by(&id, &at) && is_empty(&folder, &exclude)? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "the folder {at} is empty and another one than before: bring the one before back, or put a file into this one to begin anew"
                ),
            ));
        }
        base.of_host(&id, &at)?;
        let window = std::fs::read(state.join("window"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        let handle = Handle::default();
        handle.lock().patience = opts.timeout / 4;
        Ok(Folder {
            exclude,
            folder,
            state,
            opts,
            tree,
            base,
            handle,
            _lock: lock,
            vm: BTreeMap::new(),
            vm_odd: Vec::new(),
            vm_now: 0,
            vm_watching: false,
            host: BTreeMap::new(),
            host_odd: Vec::new(),
            scans: 0,
            missed: false,
            changed: None,
            copies: Vec::new(),
            dirty: true,
            since: HashMap::new(),
            next_due: None,
            wrote: Duration::ZERO,
            asked: None,
            given: None,
            past: VecDeque::new(),
            moves: (0, Instant::now()),
            window: window.unwrap_or_default(),
            skipped: BTreeMap::new(),
            done: HashSet::new(),
            trouble: None,
            base_lost,
            placed: HashSet::new(),
            broken: None,
        })
    }

    /// The person's folder, with links followed.
    pub fn path(&self) -> &Path {
        &self.folder
    }

    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }

    /// Syncs until [`Handle::stop`], over one link after the other.
    pub fn run(&mut self, connect: &mut dyn FnMut() -> io::Result<Link>) {
        while !self.handle.stopped() {
            let r = match self.look_what_was_placed() {
                Ok(()) => connect().map_err(Broken::from),
                Err(e) => Err(e),
            };
            let r = r.and_then(|l| self.session(l));
            let mut c = self.handle.lock();
            // both at once: in between it would be "synced"
            (c.remote, c.waits) = (None, None);
            if let Err(Broken(why)) = r {
                self.broken = Some(why.clone());
                if c.status.state != State::Failed {
                    c.status.state = State::Waiting;
                    c.status.error = Some(shown(&why));
                }
            }
            drop(c);
            if !self.handle.sleep(self.opts.retry) {
                break;
            }
        }
        self.handle.lock().status.state = State::Stopped;
    }

    /// Before a scan clears up.
    fn look_what_was_placed(&mut self) -> Result<(), Broken> {
        self.placed.clear();
        if !self.base.all_coming().values().any(|c| c.staged.is_some()) {
            return Ok(());
        }
        for (p, c) in self.base.all_coming().clone() {
            if let (Some(tmp), Some(key)) = (&c.staged, c.key) {
                if self.tree.placed(&p, tmp, key) {
                    self.placed.insert(p);
                } else {
                    self.base.not_coming(&p);
                }
            }
        }
        self.host_flushed()?;
        self.base
            .save()
            .map_err(|e| Broken(format!("what is synced cannot be noted: {e}")))?;
        // not before: the next time nothing would be left to tell it by
        self.tree.clear_failed();
        Ok(())
    }

    fn session(&mut self, link: Link) -> Result<(), Broken> {
        let mut conn = Conn::new(link, self.opts.timeout)?;
        {
            let mut c = self.handle.lock();
            c.remote = Some(conn.remote());
            if c.stop {
                return Ok(());
            }
        }
        conn.send(&Msg::Hello {
            protocol: PROTOCOL,
            kind: "sync".into(),
            folder: self.opts.vm.clone(),
        })?;
        let tree = match conn.recv()? {
            Msg::Welcome {
                protocol: PROTOCOL,
                tree,
            } if tree.len() <= 128 => tree,
            Msg::Failed { why } if why.starts_with(SPEAKS) => {
                let why = "the zone VM's image is of another version: build it again";
                return Err(Broken(why.into()));
            }
            Msg::Failed { why } => return Err(Broken(format!("the guest: {why}"))),
            _ => return Err(conn.refuse("the guest speaks another protocol").into()),
        };
        // what another folder there had says nothing about this one
        let tree = match self.opts.vm.as_str() {
            "" => tree,
            vm => format!("{tree} {vm}"),
        };
        if self.base.tree != tree {
            // a new disk in the VM: an empty folder there is new, not emptied. The zone can say so
            // at any time; see `ask`
            self.base.restart(&tree)?;
        }
        self.vm.clear();
        self.changed = None;
        self.vm_watching = false;
        self.dirty = true;
        self.since.clear();
        let remote = conn.remote();
        let mut watch = Watch::new(
            &self.folder,
            self.exclude.clone(),
            Arc::new(move || remote.wake()),
        );
        // notices make scans of everything rare; without them they are all there is
        let mut nap = Duration::ZERO;
        let mut scanned = Instant::now();
        let mut full = true;
        let mut quiet = false; // it is one by the clock
        loop {
            let began = Instant::now();
            let worked = self.round(&mut conn, &mut watch, full)?;
            self.handle.lock().rounds += 1;
            let noticed = watch.ok() && self.vm_watching;
            let (least, most) = if noticed {
                (self.opts.poll, self.opts.poll_max)
            } else {
                // a scan costs the more the larger the folder is
                let least = self.opts.interval.max(4 * worked);
                (least, self.opts.poll.max(20 * worked))
            };
            if full {
                scanned = began;
                nap = if quiet && !self.missed {
                    2 * nap
                } else {
                    least
                };
            }
            nap = nap.clamp(least, most.max(least));
            let look = scanned + nap;
            // looking takes at most half of the time, however often a side says it changed
            let gap = began + (2 * worked).max(MIN_GAP);
            // nor does a side that writes the same files again and again keep the disk busy
            let wrote = std::mem::take(&mut self.wrote);
            let gap = gap.max(Instant::now() + wrote.min(REST));
            let until = self.next_due.map_or(look, |d| d.min(look)).max(gap);
            self.wait(&mut conn, until)?;
            let asked = std::mem::take(&mut self.handle.lock().look);
            full = asked || Instant::now() >= look;
            quiet = full && !asked;
            if !self
                .handle
                .sleep(gap.saturating_duration_since(Instant::now()))
            {
                return Ok(());
            }
        }
    }

    /// Until `until`, or a change on either side.
    fn wait(&mut self, conn: &mut Conn, until: Instant) -> Result<(), Broken> {
        let left = until.saturating_duration_since(Instant::now());
        conn.send(&Msg::Wait {
            ms: left.as_millis() as u64,
        })?;
        const ZONE: &str = "the zone's side";
        let mut limit = until.max(Instant::now()) + self.opts.timeout;
        self.handle.waits(Some((until, ZONE)));
        loop {
            match conn.recv_or_wake(Some(limit))? {
                Some(Msg::Waited { watching }) => {
                    self.vm_watching = watching;
                    return Ok(());
                }
                Some(Msg::Busy) => {}
                Some(_) => return Err(conn.refuse("not an answer to a wait").into()),
                None => {
                    conn.send(&Msg::Cancel)?;
                    // from now on it is waited for, however often somebody wakes this up
                    let now = Instant::now();
                    if now + self.opts.timeout < limit {
                        limit = now + self.opts.timeout;
                        self.handle.waits(Some((now, ZONE)));
                    }
                }
            }
        }
    }

    // ---- one round

    fn listing(
        conn: &mut Conn,
        vm: &mut BTreeMap<String, Rec>,
        changed: &mut Option<BTreeSet<String>>,
        limits: Limits,
    ) -> Result<Heard, Broken> {
        let mut heard = Heard::default();
        let max = limits.entries;
        let mut size = None;
        // each name can be set, gone or odd once
        let mut left = max.saturating_mul(3);
        loop {
            match conn.recv()? {
                Msg::Listing {
                    now,
                    set,
                    gone,
                    odd,
                    missed,
                    more,
                } => {
                    let n = set.len() + gone.len() + odd.len();
                    if n == 0 && more || n > left {
                        return Err(conn.refuse("a listing without end").into());
                    }
                    left -= n;
                    heard.missed |= missed;
                    heard.now = now;
                    // only counted when something came: it takes a walk through all names
                    let quiet = set.is_empty() && gone.is_empty() && odd.is_empty();
                    let size: &mut usize = match &mut size {
                        None if quiet => &mut 0,
                        s => s.get_or_insert_with(|| vm.keys().map(|p| p.len() + 100).sum()),
                    };
                    heard.changed |= !set.is_empty() || !gone.is_empty();
                    if !gone.is_empty() {
                        *changed = None;
                    }
                    for p in gone {
                        if vm.remove(&p).is_some() {
                            *size = size.saturating_sub(p.len() + 100);
                        }
                    }
                    for (p, r) in set {
                        *size += p.len() + 100;
                        update(vm, changed, (p, r), limits.file);
                    }
                    *size += odd
                        .iter()
                        .map(|(p, w)| p.len() + w.len() + 100)
                        .sum::<usize>();
                    heard.odd.extend(odd);
                    if vm.len() + heard.odd.len() > max || *size > LISTING_MAX {
                        heard.failed = Some(format!(
                            "the VM's folder has more than {max} files, or too long names"
                        ));
                    }
                    if heard.failed.is_some() {
                        heard.cut = more; // no more of it is taken in
                        return Ok(heard);
                    }
                    if !more {
                        return Ok(heard);
                    }
                }
                Msg::Failed { why } => {
                    heard.failed = Some(why);
                    return Ok(heard);
                }
                _ => return Err(conn.refuse("not a listing").into()),
            }
        }
    }

    /// Returns how long it took to look and to decide.
    fn round(
        &mut self,
        conn: &mut Conn,
        watch: &mut Watch,
        full: bool,
    ) -> Result<Duration, Broken> {
        let began = Instant::now();
        if !self.tree.is_at(&self.folder) {
            // moved, or its disk went away. It is not looked for: what is there now is another one
            self.fail("the folder on the host is gone or was moved".into());
            return Err(Broken("no folder".into()));
        }
        // the scan removes every temporary file it finds
        if !self.clear_failed() {
            let why = self.trouble.take().unwrap_or_default();
            self.fail(why);
            return Ok(began.elapsed());
        }
        let limits = Limits {
            entries: self.opts.max_entries,
            file: self.opts.max_file,
        };
        self.handle.waits(Some((began, "the zone's side")));
        conn.send(&Msg::Scan {
            exclude: self.opts.exclude.clone(),
            entries: limits.entries,
            file: limits.file,
            full,
        })?;
        let host_now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as i64;
        let (tree, vm, exclude, handle) =
            (&mut self.tree, &mut self.vm, &self.exclude, &self.handle);
        let changed = &mut self.changed;
        let (host, heard) = std::thread::scope(|s| {
            let mine = s.spawn(move || {
                tree.scan(exclude, limits, watch, full, &mut || {
                    if handle.stopped() {
                        Err(io::Error::other("stopped"))
                    } else {
                        Ok(())
                    }
                })
            });
            let heard = Self::listing(conn, vm, changed, limits);
            if heard.is_ok() {
                self.handle.waits(Some((began, "the host's folder")));
            }
            (
                mine.join()
                    .unwrap_or_else(|_| Err(io::Error::other("the scan failed"))),
                heard,
            )
        });
        let host = host.map(|d| {
            let any = !d.set.is_empty() || !d.gone.is_empty();
            if !d.gone.is_empty() {
                self.changed = None;
            }
            for p in &d.gone {
                self.host.remove(p);
            }
            for (p, r) in d.set {
                update(&mut self.host, &mut self.changed, (p, r), limits.file);
            }
            any
        });
        if matches!(host, Ok(true)) {
            self.dirty = true; // also when the other side's listing did not get here
        }
        let heard = heard?;
        self.handle.waits(None);
        let worked = began.elapsed();
        self.missed = heard.missed || self.tree.missed;
        match (host, &heard.failed) {
            (Ok(_), None) => {}
            (Err(e), _) => {
                self.fail(format!("the folder on the host: {e}"));
                return Ok(worked);
            }
            (_, Some(why)) => {
                self.fail(format!("the folder in the VM: {why}"));
                return if heard.cut {
                    Err(conn.refuse(why).into())
                } else {
                    Ok(worked)
                };
            }
        }
        self.scans += 1;
        let answered = self.take_answer();
        let odd = heard.odd != self.vm_odd || self.tree.odd() != self.host_odd;
        let same = !heard.changed && !odd && !self.dirty && !answered;
        self.vm_now = heard.now;
        self.vm_odd = heard.odd;
        self.host_odd = self.tree.odd().to_vec();
        self.trouble = None;
        if odd || answered || self.asked.is_some() || self.given.is_some() {
            self.changed = None;
        }
        if same {
            self.next_due = None;
            self.publish(0);
            return Ok(worked);
        }
        let decided = self.decide_all(conn, host_now)?;
        Ok(worked + decided)
    }

    fn take_answer(&mut self) -> bool {
        let Some((id, a)) = self.handle.lock().answer.take() else {
            return false;
        };
        let is = |q: &Asked| q.q.id == id;
        let q = match self.past.iter().position(is) {
            _ if self.asked.as_ref().is_some_and(is) => self.asked.take(),
            Some(i) => self.past.remove(i),
            None => None,
        };
        let Some(q) = q else {
            return false;
        };
        (self.asked, self.past) = (None, VecDeque::new());
        self.given = Some(Given {
            answer: a,
            changes: q.changes,
            any: false,
        });
        true
    }

    fn fail(&mut self, why: String) {
        self.dirty = true;
        self.next_due = None;
        let mut c = self.handle.lock();
        c.status.state = State::Failed;
        c.status.error = Some(shown(&why));
    }

    fn skip(&mut self, p: &str, why: impl Into<String>) {
        self.skipped.insert(p.to_owned(), why.into());
    }

    fn keys(&self, p: &str) -> (Option<Key>, Option<Key>, Option<Key>) {
        let (v, b) = (self.vm.get(p).and_then(Rec::key), self.base.get(p));
        let h = self.host.get(p).and_then(Rec::key);
        (
            v,
            if self.opts.exec {
                h
            } else {
                adopt_exec(h, b, v)
            },
            b,
        )
    }

    /// Fills `skipped`. Returns the paths that wait until another spelling of theirs is gone.
    fn look(&mut self) -> HashSet<String> {
        self.skipped.clear();
        let copy = |p: &&String| split(p).1.contains(CONFLICT);
        self.copies = self.host.keys().filter(copy).cloned().collect();
        // these are no paths: another form keeps them apart from those that are
        let odd = self
            .vm_odd
            .iter()
            .map(|o| ("in the VM", o))
            .chain(self.host_odd.iter().map(|o| ("on the host", o)));
        let odd: Vec<_> = odd
            .map(|(side, (p, w))| (format!("{p} ({side})"), w.clone()))
            .collect();
        self.skipped.extend(odd);
        // the agent was asked to leave these out
        let unasked: Vec<String> = self
            .vm
            .keys()
            .filter(|p| self.exclude.path(p))
            .cloned()
            .collect();
        for p in unasked {
            self.vm.remove(&p);
        }
        let mut found = Vec::new();
        for (side, list) in [("VM", &self.vm), ("host", &self.host)] {
            for (p, r) in list {
                let why = path_problem(p).map(str::to_owned).or(match r.kind {
                    RecKind::Link => Some(format!("a link on the {side}")),
                    RecKind::Other => Some(format!("a special file on the {side}")),
                    RecKind::Unreadable => Some(format!("not readable on the {side}")),
                    RecKind::File if r.size > self.opts.max_file => Some("too-large".into()),
                    _ => None,
                });
                found.extend(why.map(|w| (p.clone(), w)));
            }
        }
        let mut later = HashSet::new();
        let all = self
            .vm
            .keys()
            .chain(self.host.keys().filter(|p| !self.vm.contains_key(*p)));
        for g in collisions(all.map(String::as_str)) {
            // a name whose spelling was changed on one side: the old one goes first
            let going = |p: &&&str| {
                let (v, h, b) = self.keys(p);
                b.is_some() && (v.is_none() && h == b || h.is_none() && v == b)
            };
            let stay: Vec<&str> = g.iter().filter(|p| !going(p)).copied().collect();
            if stay.len() == 1 {
                later.insert(stay[0].to_owned());
            } else if stay.len() > 1 {
                let why = collision_kind(&g);
                found.extend(g.iter().map(|p| ((*p).to_owned(), why.to_owned())));
            }
        }
        self.skipped.extend(found);
        later
    }

    fn under_skipped(&self, p: &str) -> bool {
        let mut q = p;
        while !q.is_empty() {
            if self.skipped.contains_key(q) {
                return true;
            }
            q = split(q).0;
        }
        false
    }

    /// What was on its way when the last link or process ended. Where it arrived, it is what both
    /// sides had: an edit of the other side since then is one edit, not two.
    fn what_came(&mut self) {
        for (p, Coming { key, by, .. }) in self.base.all_coming().clone() {
            let side = match by {
                By::Host => &self.vm,
                By::Vm => &self.host,
            };
            let there = side.get(&p);
            if there.is_some_and(|r| r.kind == RecKind::File && r.sha.is_none()) {
                continue; // being written: looked at again
            }
            let mut now = there.and_then(Rec::key);
            if by == By::Vm && !self.opts.exec {
                now = adopt_exec(now, key, None);
            }
            let old = self.base.get(&p);
            // a link or what cannot be read is there, and has no key. What both had before is no
            // edit of what came: somebody put it back
            let edited =
                self.placed.contains(&p) && (now.is_some() || there.is_none()) && now != old;
            if edited || now == key && there.is_some() == key.is_some() {
                self.base.set(&p, key, by);
            } else {
                self.base.not_coming(&p);
            }
            self.placed.remove(&p);
        }
    }

    fn decide_all(&mut self, conn: &mut Conn, host_now: i64) -> Result<Duration, Broken> {
        let began = Instant::now();
        self.what_came();
        let all = self.base.all_coming().is_empty();
        let some = self.changed.take().filter(|_| all);
        let later = match &some {
            // what is left out, and why, depends on names and kinds alone
            Some(_) => HashSet::new(),
            None => self.look(),
        };
        let paths: BTreeSet<&String> = match &some {
            Some(l) => l.iter().chain(self.since.keys()).collect(),
            None => self
                .vm
                .keys()
                .chain(self.host.keys())
                .chain(self.base.map().keys())
                .collect(),
        };
        let (mut acts, mut agreed, mut clash, mut changing) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for p in paths {
            if p.is_empty() || !self.skipped.is_empty() && self.under_skipped(p) {
                continue;
            }
            let written =
                |r: Option<&Rec>| r.is_some_and(|r| r.kind == RecKind::File && r.sha.is_none());
            if written(self.vm.get(p)) || written(self.host.get(p)) || later.contains(p) {
                changing.push(p.clone());
                continue;
            }
            let (v, h, b) = self.keys(p);
            let act = |side, new, old, conflict| Act {
                side,
                path: p.clone(),
                new,
                old,
                conflict,
            };
            let restore = |side| {
                self.answer_for(side, p, if side == Side::Host { v } else { h })
                    == Some(Answer::Restore)
            };
            match decide(v, h, b) {
                Verdict::Nothing => {}
                Verdict::Record => agreed.push((p.clone(), v)),
                Verdict::ToHost if b.is_some() && restore(Side::Host) => {
                    acts.push(act(Side::Vm, h, v, false))
                }
                Verdict::ToVm if b.is_some() && restore(Side::Vm) => {
                    acts.push(act(Side::Host, v, h, false))
                }
                Verdict::ToHost => acts.push(act(Side::Host, v, h, false)),
                Verdict::ToVm => acts.push(act(Side::Vm, h, v, false)),
                Verdict::Conflict if restore(Side::Host) => acts.push(act(Side::Vm, h, v, false)),
                Verdict::Conflict => acts.push(act(Side::Host, v, h, true)),
                Verdict::TypeConflict => clash.push(p.clone()),
            }
        }
        for (p, k) in agreed {
            self.base.set(&p, k, By::Host);
        }
        clash.extend(self.in_the_way(&acts));
        if !clash.is_empty() {
            for p in clash {
                self.skip(&p, "a file on one side and a directory on the other");
            }
            acts.retain(|a| !self.under_skipped(&a.path));
        }
        let now = Instant::now();
        let mut since = HashMap::with_capacity(acts.len());
        for a in &acts {
            let (vm, host) = (
                self.vm.get(&a.path).copied(),
                self.host.get(&a.path).copied(),
            );
            let s = self
                .since
                .remove(&a.path)
                .filter(|s| s.vm == vm && s.host == host);
            let new = Seen {
                vm,
                host,
                at: now,
                scan: self.scans,
                failed: 0,
                not_before: now,
                why: None,
            };
            since.insert(a.path.clone(), s.unwrap_or(new));
        }
        self.since = since;
        // a change that is still pending is in `since`; one that is being written is not
        self.changed = later.is_empty().then(|| changing.iter().cloned().collect());

        let mut held = 0;
        if let Some(open) = self.ask(&acts) {
            if self.given.is_none() {
                self.save();
                self.dirty = true;
                self.next_due = self.asked.as_ref().and_then(|a| {
                    // the question that is shown is not quite the one of now
                    (a.changes != changes_of(&acts)).then(|| a.since + self.hold())
                });
                self.publish(acts.len() + changing.len());
                return Ok(began.elapsed());
            }
            held = acts.len();
            acts = without(acts, &open);
            held -= acts.len();
        }
        let mut ready: Vec<bool> = acts
            .iter()
            .map(|a| self.stable(&a.path, now, host_now))
            .collect();
        // a file takes its directories along: made without a note, they would come back when
        // somebody deletes them
        let mut above: HashSet<(Side, &str)> = HashSet::new();
        for (a, _) in acts.iter().zip(&ready).filter(|(_, r)| **r) {
            let mut p = split(&a.path).0;
            while a.new.is_some() && !p.is_empty() && above.insert((a.side, p)) {
                p = split(p).0;
            }
        }
        for (a, r) in acts.iter().zip(&mut ready) {
            let made = a.new == Some(Key::Dir) && a.old.is_none();
            *r |= made && above.contains(&(a.side, a.path.as_str()));
        }
        let ready: Vec<Act> = acts
            .iter()
            .zip(ready)
            .filter(|(_, r)| *r)
            .map(|(a, _)| a.clone())
            .collect();
        self.done.clear();
        let persons: HashSet<String> = ready
            .iter()
            .filter(|a| self.base.persons(&a.path))
            .map(|a| a.path.clone())
            .collect();
        let decided = began.elapsed();
        let writing = Instant::now();
        let r = self.apply(conn, &ready);
        self.wrote = writing.elapsed();
        self.note_lately(&ready, &persons);
        if self.base.fresh && self.all_known() {
            self.base.settled(|p| self.host.contains_key(p));
        }
        self.save();
        let r = r.and_then(|()| Ok(conn.check()?));
        let left: Vec<&Act> = acts
            .iter()
            .filter(|a| !self.done.contains(&a.path))
            .collect();
        for a in ready.iter().filter(|a| !self.done.contains(&a.path)) {
            if let Some(s) = self.since.get_mut(&a.path) {
                s.failed += 1;
                s.not_before = Instant::now() + self.opts.interval * (1 << s.failed.min(6));
            }
        }
        let due = left
            .iter()
            .filter_map(|a| self.since.get(&a.path))
            .map(|s| {
                if s.failed > 0 {
                    s.not_before
                } else {
                    now + self.opts.quiet.saturating_sub(now - s.at)
                }
            });
        // a settled file needs only a second look
        let soon = acts.iter().any(|a| {
            !self.done.contains(&a.path)
                && self.settled(&a.path, host_now)
                && self.since[&a.path].failed == 0
        });
        self.next_due = due.min().map(|t| if soon { now } else { t });
        if !changing.is_empty() {
            let t = now + self.opts.interval;
            self.next_due = Some(self.next_due.map_or(t, |d| d.min(t)));
        }
        let pending = left.len() + changing.len() + held;
        // What was written has been in no listing yet: it is compared once more, as it is in
        // `since`, and nothing is said to be the same before that. No notice may come of it.
        if !self.done.is_empty() {
            self.next_due = Some(now);
        }
        let pending = pending + self.done.len();
        self.dirty = pending > 0;
        self.answered(&acts);
        self.publish(pending);
        r.map(|()| decided)
    }

    /// Files where the other side goes on working in a directory of that name: what changed in there
    /// has no place on the side of the file.
    fn in_the_way(&self, acts: &[Act]) -> BTreeSet<String> {
        let made: HashSet<(Side, &str)> = acts
            .iter()
            .filter(|a| a.new == Some(Key::Dir))
            .map(|a| (a.side, a.path.as_str()))
            .collect();
        let mut out = BTreeSet::new();
        for a in acts.iter().filter(|a| a.new.is_some()) {
            let there = match a.side {
                Side::Host => &self.host,
                Side::Vm => &self.vm,
            };
            let mut p = split(&a.path).0;
            while !p.is_empty() {
                if there.get(p).is_some_and(|r| r.kind != RecKind::Dir)
                    && !made.contains(&(a.side, p))
                {
                    out.insert(p.to_owned());
                }
                p = split(p).0;
            }
        }
        out
    }

    /// What every file of the host was when both sides had it is noted, but for those that are
    /// never synced. "Nothing to do" would not do: the zone can hide a name for a while behind a
    /// link or a second spelling.
    fn all_known(&self) -> bool {
        self.host.iter().all(|(p, r)| {
            r.kind != RecKind::File
                || self.base.get(p).is_some()
                || r.size > self.opts.max_file
                || path_problem(p).is_some()
        })
    }

    // ---- when to act

    /// Older than the quiet time by the clock of its side; what is gone has no age, unless it
    /// never was there. The zone can say what it likes about its clock, but not about the host's
    /// file: one that was just written is not replaced again before that time.
    fn settled(&self, p: &str, host_now: i64) -> bool {
        let quiet = self.opts.quiet.as_nanos() as i64;
        let Some(s) = self.since.get(p) else {
            return false;
        };
        [(s.vm, self.vm_now), (s.host, host_now)]
            .iter()
            .all(|(r, now)| match r {
                None => self.base.get(p).is_none(),
                Some(r) if r.kind == RecKind::File => {
                    // whole seconds: a coarse clock (FAT, a network drive)
                    let coarse = if r.ctime % 1_000_000_000 == 0 {
                        2_000_000_000
                    } else {
                        0
                    };
                    now.saturating_sub(r.ctime) >= quiet + coarse
                }
                Some(_) => false,
            })
    }

    /// Whoever writes it is done: it looked the same in two scans, for long enough.
    fn stable(&self, p: &str, now: Instant, host_now: i64) -> bool {
        let Some(s) = self.since.get(p) else {
            return false;
        };
        s.scan < self.scans
            && now >= s.not_before
            && (now - s.at >= self.opts.quiet || self.settled(p, host_now))
    }

    // ---- asking

    fn answer_for(&self, side: Side, p: &str, new: Option<Key>) -> Option<Answer> {
        let g = self.given.as_ref()?;
        let k = g.changes.get(&(side, p.to_owned()))?;
        (*k == new).then_some(g.answer)
    }

    /// How long the question that is shown stays.
    fn hold(&self) -> Duration {
        (HOLD.0 * (1 << self.moves.0.min(10))).min(HOLD.1)
    }

    /// The changes that have to wait for an answer.
    fn ask(&mut self, acts: &[Act]) -> Option<HashSet<String>> {
        let now = unix_now();
        for w in [&mut self.window.host, &mut self.window.vm] {
            w.retain(|_, l| now.saturating_sub(l.at) < WINDOW);
        }
        let hits: Vec<&Act> = acts.iter().filter(|a| destroys(a)).collect();
        let open = |a: &&&Act| !self.given.as_ref().is_some_and(|g| g.is_about(a));
        let count = |side: Side, lately: &Lately| {
            // each path once, however often it changed
            let new = hits
                .iter()
                .filter(|a| a.side == side)
                .filter(open)
                .filter(|a| !lately.contains_key(&a.path))
                .count();
            if hits.iter().filter(|a| a.side == side).filter(open).count() == 0 {
                0
            } else {
                new + lately.len()
            }
        };
        let most = count(Side::Host, &self.window.host).max(count(Side::Vm, &self.window.vm));
        let files = |l: &BTreeMap<String, Rec>| l.values().any(|r| r.kind != RecKind::Dir);
        let had = self
            .base
            .map()
            .values()
            .filter(|k| k.is_file())
            .take(2)
            .count()
            > 1;
        let all_gone =
            had && (!files(&self.vm) || !files(&self.host)) && hits.iter().filter(open).count() > 0;
        let share = [Side::Host, Side::Vm].iter().any(|side| {
            let lost =
                |a: &&&Act| a.side == *side && (a.conflict || !a.new.is_some_and(|k| k.is_file()));
            let lost: Vec<&Act> = hits.iter().filter(lost).filter(open).copied().collect();
            self.most_of_it(*side, &lost)
        });
        // whoever forgets what both had turns every change into a conflict
        let unknown = self.base.fresh && hits.iter().filter(open).count() > 0;
        let need = hits
            .iter()
            .filter(|a| a.side == Side::Host && !a.conflict && self.base.by(&a.path) == By::Host)
            .filter(open)
            .filter_map(|a| self.host.get_key_value(&a.path))
            .map(|(p, r)| cost(p, r.size))
            .sum();
        let history_full = need > 0 && !self.tree.history.fits(need);
        let left = self.given.as_ref().is_some_and(|g| !g.any);
        let stands = |a: &&Act| {
            let asked = self.asked.as_ref().filter(|q| q.rest);
            asked.is_some_and(|q| q.changes.get(&(a.side, a.path.clone())) == Some(&a.new))
        };
        let rest = hits.iter().filter(open).any(|a| left || stands(a));
        let few = most <= self.opts.mass && !share && !all_gone && !history_full && !unknown;
        if few && !rest {
            let undone = self.asked.take(); // by whoever did it
            self.no_longer_shown(undone);
            return None;
        }
        let hits: Vec<&Act> = hits.iter().filter(open).copied().collect();
        let held = hits.iter().map(|a| a.path.clone()).collect();
        let changes = changes_of(hits.iter().copied());
        if let Some(a) = &self.asked {
            let stands = || a.changes.iter().any(|(p, k)| changes.get(p) == Some(k));
            if a.changes == changes || a.since.elapsed() < self.hold() && stands() {
                return Some(held);
            }
            let calm = self.moves.1.elapsed() > 10 * HOLD.1;
            self.moves = (if calm { 0 } else { self.moves.0 + 1 }, Instant::now());
        }
        let id =
            Sha::of(&serde_json::to_vec(&changes.iter().collect::<Vec<_>>()).unwrap_or_default())
                .to_string();
        let n = |s: Side| changes.keys().filter(|(t, _)| *t == s).count();
        let q = Question {
            id: id[..12].to_owned(),
            on_host: n(Side::Host),
            in_vm: n(Side::Vm),
            lately: self.window.host.len() + self.window.vm.len(),
            deleted: hits.iter().filter(|a| a.new.is_none()).count(),
            conflicts: hits.iter().filter(|a| a.conflict).count(),
            new_in_vm: unknown && !self.base.lost && !self.base.moved,
            new_on_host: unknown && self.base.moved,
            record_lost: unknown && self.base.lost,
            all_gone,
            history_full,
            paths: changes.keys().take(SHOWN).map(|(_, p)| shown(p)).collect(),
        };
        let before = self.asked.replace(Asked {
            q,
            changes,
            since: Instant::now(),
            rest: few,
        });
        self.no_longer_shown(before);
        Some(held)
    }

    /// It can still be answered for a while: it may be the one that somebody is reading.
    fn no_longer_shown(&mut self, q: Option<Asked>) {
        let Some(q) = q else { return };
        self.past.retain(|p| p.q.id != q.q.id);
        self.past.push_front(q);
        let mut n = 0;
        let mut fits = |p: &Asked| {
            n += p.changes.len();
            n <= PAST.1
        };
        let many = self
            .past
            .iter()
            .map_while(|p| fits(p).then_some(()))
            .count();
        self.past.truncate(many.clamp(1, PAST.0));
    }

    /// Whether these are more than half of the files both sides had; or of those the person's side
    /// had, which the VM's side cannot add to, nor take from by writing them anew.
    fn most_of_it(&self, side: Side, lost: &[&Act]) -> bool {
        if lost.is_empty() {
            return false;
        }
        let lately = match side {
            Side::Host => &self.window.host,
            Side::Vm => &self.window.vm,
        };
        let known = |p: &str| self.base.get(p).is_some();
        let of = |mine: bool| {
            let counts = |p: &str| !mine || self.base.persons(p);
            // a file that the VM's side made in its place is no longer the person's
            let gone = lately
                .iter()
                .filter(|(p, l)| l.gone && (l.persons || !mine) && !(known(p) && counts(p)));
            let gone = gone.count();
            let lost: Vec<&&Act> = lost.iter().filter(|a| counts(&a.path)).collect();
            let n = lost.len() + gone;
            let files = self.base.map().iter();
            let files = || {
                files
                    .clone()
                    .filter(|(p, k)| k.is_file() && counts(p))
                    .count()
            };
            // in conflict from the start: neither side's list of what both had knows them
            let new = lost.iter().filter(|a| !known(&a.path)).count();
            n >= SHARE_FROM && !lost.is_empty() && 2 * n > files() + new + gone
        };
        of(false) || of(true)
    }

    /// The question is closed once everything it was about is done.
    fn answered(&mut self, acts: &[Act]) {
        let Some(g) = &mut self.given else {
            return;
        };
        let mut about = acts.iter().filter(|a| g.is_about(a)).peekable();
        let any = g.any || about.peek().is_some();
        if about.all(|a| self.done.contains(&a.path)) {
            self.given = None;
            // an answer to what was no longer so changes nothing
            if any {
                self.moves.0 = 0;
                self.window = Window::default();
                self.save_window();
            }
        } else {
            g.any = any;
        }
    }

    fn save_window(&self) {
        // losing it only makes the folder ask later
        let _ = serde_json::to_vec(&self.window).map(|b| write_new(&self.state.join("window"), &b));
    }

    fn save(&mut self) -> bool {
        let r = self.base.save();
        if let Err(e) = &r {
            self.trouble = Some(format!("what is synced cannot be noted: {e}"));
        }
        r.is_ok()
    }

    /// Notes what `acts` are about to write. False: it could not be noted, so nothing is written.
    fn note_ahead<'a>(&mut self, acts: impl Iterator<Item = (&'a Act, Option<Key>)>) -> bool {
        let mut noted = Vec::new();
        for (a, k) in acts {
            self.base.coming(&a.path, k, whose(a.side));
            noted.push(a);
        }
        let ok = self.save();
        if !ok {
            for a in noted {
                self.base.not_coming(&a.path);
                self.went_wrong(a, Some("on the host: it cannot be noted".into()));
            }
        }
        ok
    }

    /// Removes what did not get its name, once that is noted: before, it would look as if it had
    /// arrived. False: it is still to be done.
    fn clear_failed(&mut self) -> bool {
        if self.tree.has_failed() {
            if !self.save() {
                return false;
            }
            self.tree.clear_failed();
        }
        true
    }

    // ---- acting

    /// `persons`: those that the person's side had until now.
    fn note_lately(&mut self, acts: &[Act], persons: &HashSet<String>) {
        let mut any = false;
        for a in acts
            .iter()
            .filter(|a| destroys(a) && self.done.contains(&a.path))
        {
            if self.given.as_ref().is_some_and(|g| g.is_about(a)) {
                continue;
            }
            any = true;
            let w = match a.side {
                Side::Host => &mut self.window.host,
                Side::Vm => &mut self.window.vm,
            };
            let l = w.entry(a.path.clone()).or_insert(Late {
                at: 0,
                persons: false,
                gone: false,
            });
            l.at = unix_now();
            l.persons |= persons.contains(&a.path);
            l.gone |= !a.new.is_some_and(|k| k.is_file());
        }
        if any {
            self.save_window();
        }
    }

    fn did(&mut self, a: &Act) {
        self.base.set(&a.path, a.new, whose(a.side));
        self.done.insert(a.path.clone());
    }

    /// How the version is kept that this act takes from the host's folder.
    fn keep(&self, a: &Act) -> Keep {
        Keep {
            by: self.base.by(&a.path),
            force: self.answer_for(a.side, &a.path, a.new) == Some(Answer::Apply),
            apart: a.conflict && a.side == Side::Host,
        }
    }

    fn went_wrong(&mut self, a: &Act, why: Option<String>) {
        self.base.not_coming(&a.path);
        if let Some(s) = self.since.get_mut(&a.path) {
            s.why = why;
        }
    }

    fn host_result(&mut self, a: &Act, r: Result<(), Fail>) {
        match r {
            Ok(()) => self.did(a),
            Err(Fail::Changed(_)) => self.went_wrong(a, None),
            Err(Fail::Io(e)) => {
                if matches!(
                    e.kind(),
                    io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
                ) {
                    self.trouble = Some("the host's disk is full".into());
                }
                self.went_wrong(a, Some(format!("on the host: {e}")));
            }
        }
    }

    fn vm_result(&mut self, a: &Act, o: Outcome) {
        let why = match o {
            Outcome::Ok => return self.did(a),
            Outcome::NotEmpty => {
                self.base.not_coming(&a.path);
                self.done.insert(a.path.clone());
                return self.skip(
                    &a.path,
                    "deleted on the host; in the VM it holds files that are not synced",
                );
            }
            Outcome::Changed => None,
            Outcome::NoSpace => {
                self.trouble = Some("the VM's folder is full".into());
                Some("in the VM: no space".into())
            }
            Outcome::Denied => Some("in the VM: not allowed".into()),
            Outcome::Error => Some("in the VM: an error".into()),
        };
        self.went_wrong(a, why);
    }

    /// Directories and files that appear, parents first; then files that go; then directories,
    /// children first, and the files that take their names.
    fn apply(&mut self, conn: &mut Conn, acts: &[Act]) -> Result<(), Broken> {
        let is = |k: Option<Key>, dir: bool| k.is_some_and(|k| k.is_file() != dir);
        let on = |side: Side, f: &dyn Fn(&Act) -> bool| -> Vec<Act> {
            acts.iter()
                .filter(|a| a.side == side && f(a))
                .cloned()
                .collect()
        };
        let made = |a: &Act| is(a.new, true);
        let file = |a: &Act| is(a.new, false) && !is(a.old, true);
        let went = |a: &Act| a.new.is_none() && !is(a.old, true);
        let emptied = |a: &Act| !made(a) && is(a.old, true);

        let mut dirs = on(Side::Host, &made);
        if !dirs.is_empty() && !self.note_ahead(dirs.iter().map(|a| (a, a.new))) {
            dirs.clear();
        }
        for a in dirs {
            let keep = self.keep(&a);
            let r = a
                .old
                .map_or(Ok(()), |k| self.tree.delete(&a.path, k, keep))
                .and_then(|()| self.tree.mkdir(&a.path));
            self.host_result(&a, r);
        }
        self.host_flushed()?;
        self.vm_ops(conn, &on(Side::Vm, &made))?;
        self.fetch(conn, on(Side::Host, &file))?;
        self.put(conn, on(Side::Vm, &file))?;
        for a in on(Side::Host, &went) {
            let keep = self.keep(&a);
            let r = a.old.map_or(Ok(()), |k| self.tree.delete(&a.path, k, keep));
            self.host_result(&a, r);
        }
        self.host_flushed()?;
        self.vm_ops(conn, &on(Side::Vm, &went))?;

        let (mut host, mut vm) = (on(Side::Host, &emptied), on(Side::Vm, &emptied));
        host.reverse();
        vm.reverse();
        for a in &host {
            match self.tree.rmdir(&a.path) {
                Ok(true) => self.did(&Act {
                    new: None,
                    ..a.clone()
                }),
                Ok(false) => {
                    self.done.insert(a.path.clone());
                    self.skip(
                        &a.path,
                        "deleted in the VM; on the host it holds files that are not synced",
                    );
                }
                Err(e) => self.host_result(a, Err(e)),
            }
        }
        self.host_flushed()?;
        self.vm_ops(conn, &vm)?;
        let mut then = |l: Vec<Act>| -> Vec<Act> {
            let l: Vec<Act> = l
                .into_iter()
                .filter(|a| {
                    a.new.is_some() && self.base.get(&a.path).is_none() && self.done.remove(&a.path)
                })
                .collect();
            l.into_iter().map(|a| Act { old: None, ..a }).collect()
        };
        let (host, vm) = (then(host), then(vm));
        self.fetch(conn, host)?;
        self.put(conn, vm)
    }

    /// The base may only say what is on the disk.
    fn host_flushed(&mut self) -> Result<(), Broken> {
        self.tree.flush_dirs().map_err(|e| {
            self.trouble = Some(format!("the host's disk: {e}"));
            Broken(format!("the host's disk: {e}"))
        })
    }

    fn vm_ops(&mut self, conn: &mut Conn, acts: &[Act]) -> Result<(), Broken> {
        for batch in acts.chunks(BATCH_FILES) {
            // a file that takes a directory's name follows later
            let after = |a: &Act| a.new.filter(|k| !k.is_file());
            if !self.note_ahead(batch.iter().map(|a| (a, after(a)))) {
                continue;
            }
            let mut ops = Vec::new();
            let mut counts = Vec::new();
            for a in batch {
                let n = ops.len();
                let path = || a.path.clone();
                match a.old {
                    Some(k) if k.is_file() => ops.push(Op::Delete {
                        path: path(),
                        expect: k,
                    }),
                    Some(_) => ops.push(Op::Rmdir { path: path() }),
                    None => {}
                }
                if a.new == Some(Key::Dir) {
                    ops.push(Op::Mkdir { path: path() });
                }
                counts.push(ops.len() - n);
            }
            let n = ops.len();
            conn.send(&Msg::Do { ops })?;
            let mut r = self.results(conn, n)?.into_iter();
            for (a, n) in batch.iter().zip(counts) {
                let o = r
                    .by_ref()
                    .take(n)
                    .fold(Outcome::Ok, |a, b| if a == Outcome::Ok { b } else { a });
                let part = Act {
                    new: after(a),
                    ..a.clone()
                };
                self.vm_result(&part, o);
            }
        }
        Ok(())
    }

    fn results(&mut self, conn: &mut Conn, n: usize) -> Result<Vec<Outcome>, Broken> {
        match conn.recv()? {
            Msg::Results { r } if r.len() == n => Ok(r),
            _ => Err(conn.refuse("not the results").into()),
        }
    }

    /// Cut into requests of a bounded number of files and bytes.
    fn batches(acts: Vec<Act>, size: impl Fn(&str) -> u64) -> Vec<Vec<(Act, u64)>> {
        let mut out: Vec<Vec<(Act, u64)>> = Vec::new();
        let mut bytes = 0;
        for a in acts {
            let n = size(&a.path);
            match out.last_mut() {
                Some(l) if l.len() < BATCH_FILES && bytes + n <= BATCH_BYTES => {
                    bytes += n;
                    l.push((a, n));
                }
                _ => {
                    bytes = n;
                    out.push(vec![(a, n)]);
                }
            }
        }
        out
    }

    fn fetch(&mut self, conn: &mut Conn, acts: Vec<Act>) -> Result<(), Broken> {
        let vm = &self.vm;
        for batch in Self::batches(acts, |p| vm.get(p).map_or(0, |r| r.size)) {
            let bytes: u64 = batch.iter().map(|(_, n)| n).sum();
            if self
                .tree
                .free_space()
                .is_ok_and(|free| free < self.opts.reserve.saturating_add(bytes))
            {
                let why = format!(
                    "the host's disk is nearly full: {} MiB have to stay free",
                    self.opts.reserve >> 20
                );
                self.trouble = Some(why);
                batch
                    .iter()
                    .for_each(|(a, _)| self.went_wrong(a, Some("on the host: no space".into())));
                continue;
            }
            let mut files = Vec::with_capacity(batch.len());
            let mut ready = Vec::with_capacity(batch.len());
            for (a, size) in batch {
                let Some(key) = a.new else { continue };
                files.push(PutFile {
                    path: a.path.clone(),
                    size,
                    key,
                    expect: a.old,
                });
                ready.push(a);
            }
            if !self.note_ahead(ready.iter().map(|a| (a, a.new))) {
                continue;
            }
            conn.send(&Msg::Get {
                files: files.iter().map(|f| (f.path.clone(), f.size)).collect(),
            })?;
            for (group, acts) in files.chunks(STAGE_FILES).zip(ready.chunks(STAGE_FILES)) {
                let keep: Vec<Keep> = acts.iter().map(|a| self.keep(a)).collect();
                let base = &mut self.base;
                let r = receive(conn, &mut self.tree, group, &keep, &mut |names| {
                    names.iter().for_each(|(p, tmp)| base.staged(p, tmp));
                    base.save()
                });
                // also of a link that broke: what came before it is in place
                self.host_flushed()?;
                for (a, r) in acts.iter().zip(r?) {
                    self.host_result(a, r);
                }
                self.clear_failed();
            }
            self.save();
        }
        Ok(())
    }

    fn put(&mut self, conn: &mut Conn, acts: Vec<Act>) -> Result<(), Broken> {
        let host = &self.host;
        let mut buf = vec![0; CHUNK];
        for batch in Self::batches(acts, |p| host.get(p).map_or(0, |r| r.size)) {
            let file = |(a, size): &(Act, u64)| {
                Some(PutFile {
                    path: a.path.clone(),
                    size: *size,
                    key: a.new?,
                    expect: a.old,
                })
            };
            let files: Vec<PutFile> = batch.iter().filter_map(file).collect();
            if !self.note_ahead(batch.iter().map(|(a, _)| (a, a.new))) {
                continue;
            }
            conn.queue(&Msg::Put {
                files: files.clone(),
            })?;
            for f in &files {
                let mut left = f.size;
                let mut from = self.tree.read(&f.path).ok();
                while let (Some((r, _)), true) = (&mut from, left > 0) {
                    let n = CHUNK.min(left as usize);
                    match r.read(&mut buf[..n]) {
                        Ok(n) if n > 0 => {
                            left -= n as u64;
                            conn.data(&buf[..n])?;
                        }
                        _ => break,
                    }
                }
                // the guest checks the hash as well: a file that changed is refused there
                conn.queue(&Msg::End {
                    ok: from.is_some() && left == 0,
                })?;
            }
            conn.flush()?;
            let r = self.results(conn, files.len())?;
            for ((a, _), o) in batch.iter().zip(r) {
                self.vm_result(a, o);
            }
            self.save();
        }
        Ok(())
    }

    // ---- telling

    fn publish(&mut self, pending: usize) {
        let question = self.asked.as_ref().map(|a| a.q.clone());
        let ids = self.asked.iter().chain(&self.past).map(|a| a.q.id.clone());
        let ids = ids.collect();
        let left_out = self.tree.left_out().into_iter().take(SHOWN);
        let left_out = left_out.map(|(n, c)| (shown(&n), c)).collect();
        let mut skipped: Vec<(String, String)> = self
            .skipped
            .iter()
            .map(|(p, w)| (p.clone(), w.clone()))
            .collect();
        skipped.extend(
            self.since
                .iter()
                .filter(|(p, _)| !self.done.contains(*p))
                .filter_map(|(p, s)| Some((p.clone(), s.why.clone()?))),
        );
        let skipped_count = skipped.len();
        skipped.truncate(SHOWN);
        if pending == 0 && question.is_none() {
            self.broken = None;
        }
        let mut c = self.handle.lock();
        c.ids = ids;
        let last_sync = if pending == 0 && question.is_none() {
            Some(unix_now())
        } else {
            c.status.last_sync
        };
        c.status = Status {
            state: match (&question, pending) {
                (Some(_), _) => State::Paused,
                (_, 0) => State::Synced,
                _ => State::Syncing,
            },
            error: self.trouble.as_deref().or(self.broken.as_deref()).map(shown).or_else(|| {
                self.base_lost.as_ref().map(|w| format!("the record of what was synced could not be read ({}); both sides were compared anew", shown(w)))
            }),
            synced: self.base.map().len(),
            pending,
            question,
            conflicts: self.copies.iter().take(SHOWN).map(|p| shown(p)).collect(),
            conflict_count: self.copies.len(),
            skipped: skipped.into_iter().map(|(p, w)| (shown(&p), shown(&w))).collect(),
            skipped_count,
            left_out,
            history: self.tree.history.size(),
            last_sync,
        };
    }
}

fn changes_of<'a>(acts: impl IntoIterator<Item = &'a Act>) -> Changes {
    let hits = acts.into_iter().filter(|a| destroys(a));
    hits.map(|a| ((a.side, a.path.clone()), a.new)).collect()
}

/// `acts` but for those in `held`, what is to come below them, and the directories they are in.
fn without(acts: Vec<Act>, held: &HashSet<String>) -> Vec<Act> {
    let mut above: HashSet<&str> = HashSet::new();
    for p in held {
        let mut p = split(p).0;
        while !p.is_empty() && above.insert(p) {
            p = split(p).0;
        }
    }
    let goes = |a: &Act| {
        let mut p = a.path.as_str();
        while !p.is_empty() {
            if held.contains(p) {
                return false;
            }
            p = split(p).0;
        }
        a.old != Some(Key::Dir) || !above.contains(a.path.as_str())
    };
    acts.into_iter().filter(goes).collect()
}

/// Takes a changed name in, and notes what has to be compared for it.
fn update(
    side: &mut BTreeMap<String, Rec>,
    changed: &mut Option<BTreeSet<String>>,
    (path, rec): (String, Rec),
    limit: u64,
) {
    let old = side.insert(path.clone(), rec);
    let file = |r: Rec| r.kind == RecKind::File;
    // sizes: a file may have become too large, or no longer be
    let alike = old.is_some_and(|o| file(o) && file(rec) && o.size.max(rec.size) <= limit);
    match changed {
        Some(c) if alike => drop(c.insert(path)),
        _ => *changed = None,
    }
}

#[derive(Default)]
struct Heard {
    now: i64,
    changed: bool,
    missed: bool,
    odd: Vec<(String, String)>,
    failed: Option<String>,
    /// The rest of the listing is still on its way.
    cut: bool,
}

/// A text of the zone's, short and harmless enough for a terminal.
fn shown(s: &str) -> String {
    let mut out: String = s.chars().take(SHOWN_CHARS).collect();
    if out.len() < s.len() {
        out.push_str("...");
    }
    printable(&out)
}

/// Whose version it is that is written on this side.
fn whose(s: Side) -> By {
    match s {
        Side::Host => By::Vm,
        Side::Vm => By::Host,
    }
}

fn other(s: Side) -> Side {
    match s {
        Side::Host => Side::Vm,
        Side::Vm => Side::Host,
    }
}

/// A file would be deleted or replaced by it. In a conflict it is kept under another name; to
/// whoever has a thousand of them that is no less of a mess.
fn destroys(a: &Act) -> bool {
    a.old.is_some_and(|k| k.is_file())
}

/// Only for the person: it holds old versions of their files.
fn private_dir(p: &Path) -> io::Result<()> {
    std::fs::create_dir_all(p)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;
    use std::sync::atomic::Ordering;

    const TREE: &str = "0123456789abcdef0123456789abcdef";

    fn key(c: &str) -> Key {
        // as a file here is found that nobody made executable
        Key::File(Sha::of(c.as_bytes()), false)
    }

    #[test]
    fn a_folder_is_known_by_its_birth_or_else_by_its_place() {
        // Windows counts in steps of 100 ns
        let at = |s: u64| Some(UNIX_EPOCH + Duration::from_nanos(100 * s));
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        assert_eq!(identity(7, at(5), a), identity(7, at(5), b));
        assert_ne!(identity(7, at(5), a), identity(7, at(6), a));
        assert_ne!(identity(7, at(5), a), identity(8, at(5), a));
        // not known, or a file system that says 0
        for no in [None, at(0)] {
            assert_eq!(identity(7, no, a), identity(7, no, a));
            assert_ne!(identity(7, no, a), identity(7, no, b));
        }
    }

    /// `f` is "old" on both sides, and "new" in the VM; the record says that "new" was about to get
    /// its name on the host, from under `tmp`.
    fn half_way(d: &TestDir, tmp: &str) -> Folder {
        for (side, c) in [("host", "old"), ("vm", "new")] {
            std::fs::create_dir(d.join(side)).unwrap();
            std::fs::write(d.join(side).join("f"), c).unwrap();
        }
        let o = Options {
            quiet: Duration::from_millis(50),
            interval: Duration::from_millis(50),
            poll: Duration::from_millis(100),
            retry: Duration::from_millis(20),
            exec: false,
            reserve: 0,
            ..Options::default()
        };
        let mut f = Folder::open(&d.join("host"), &d.join("state"), o).unwrap();
        std::fs::create_dir_all(d.join("private")).unwrap();
        std::fs::write(d.join("private/tree-id"), TREE).unwrap();
        f.base.restart(TREE).unwrap();
        f.base.set("f", Some(key("old")), By::Host);
        f.base.coming("f", Some(key("new")), By::Vm);
        f.base.staged("f", tmp);
        f.base.save().unwrap();
        f
    }

    fn read(d: &TestDir, p: &str) -> Option<String> {
        std::fs::read_to_string(d.join(p)).ok()
    }

    /// Runs with the real agent while `during` looks on.
    fn run(mut f: Folder, d: &TestDir, during: impl FnOnce(&Handle)) {
        let h = f.handle();
        let (vm, private) = (d.join("vm"), d.join("private"));
        std::thread::scope(|s| {
            s.spawn(move || {
                f.run(&mut || {
                    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
                    let a = std::net::TcpStream::connect(l.local_addr()?)?;
                    let b = l.accept()?.0;
                    let (vm, private) = (vm.clone(), private.clone());
                    std::thread::spawn(move || {
                        drop(crate::agent::serve(b.into(), &vm, &private));
                    });
                    Ok(a.into())
                })
            });
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| during(&h)));
            h.stop();
            r.unwrap_or_else(|e| std::panic::resume_unwind(e));
        });
    }

    fn until(h: &Handle, what: &str, f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(
                t.elapsed() < Duration::from_secs(120),
                "{what}: {:#?}",
                h.status()
            );
            h.wake();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn rounds(h: &Handle, n: u64) {
        let end = h.rounds() + n;
        until(h, "it stands still", || h.rounds() >= end);
    }

    /// What a kill left is looked at once: afterwards it is gone, and the record says that nothing
    /// is under way. As long as that cannot be noted the file stays, and tells it again.
    #[test]
    fn what_a_kill_left_goes_only_when_that_is_noted() {
        let d = TestDir::new();
        let tmp = ".sekimore-sync-tmp-1";
        let mut f = half_way(&d, tmp);
        std::fs::write(d.join("host").join(tmp), "new").unwrap();
        f.base.broken.store(true, Ordering::SeqCst);
        assert!(f.look_what_was_placed().is_err());
        // what a scan does first
        assert!(!f.clear_failed());
        assert!(f.placed.is_empty());
        assert!(d.join("host").join(tmp).exists());
        f.base.broken.store(false, Ordering::SeqCst);
        assert!(f.look_what_was_placed().is_ok() && f.clear_failed());
        assert!(!d.join("host").join(tmp).exists());
        let (b, _) = Base::open(&d.join("state/base")).unwrap();
        assert!(b.all_coming().is_empty());
    }

    /// The same for one that did not get its name while the process goes on.
    #[test]
    fn what_got_no_name_goes_only_when_that_is_noted() {
        let d = TestDir::new();
        let mut f = half_way(&d, ".sekimore-sync-gone");
        f.base.not_coming("f");
        let mut body = Some(b"new".to_vec());
        let s = f
            .tree
            .stage("f", key("new"), Some(key("old")), &mut || Ok(body.take()));
        let s = s.unwrap_or_else(|e| panic!("{e}"));
        let r = f
            .tree
            .commit(vec![s], &[], &mut |_| Err(io::Error::other("full")));
        assert!(r[0].is_err());
        let files = || std::fs::read_dir(d.join("host")).unwrap().count();
        f.base.broken.store(true, Ordering::SeqCst);
        assert!(!f.clear_failed());
        assert_eq!(files(), 2);
        f.base.broken.store(false, Ordering::SeqCst);
        assert!(f.clear_failed());
        assert_eq!(files(), 1);
        let (b, _) = Base::open(&d.join("state/base")).unwrap();
        assert!(b.all_coming().is_empty());
    }

    #[test]
    fn what_cannot_be_noted_is_not_written() {
        let d = TestDir::new();
        let mut f = half_way(&d, ".sekimore-sync-gone");
        f.base.not_coming("f");
        let broken = f.base.broken.clone();
        run(f, &d, |h| {
            until(h, "the first sync", || h.status().state == State::Synced);
            broken.store(true, Ordering::SeqCst);
            std::fs::write(d.join("host/mine"), "1").unwrap();
            std::fs::create_dir(d.join("host/dir")).unwrap();
            std::fs::write(d.join("vm/theirs"), "1").unwrap();
            until(h, "it is told", || {
                h.status().error.is_some_and(|e| e.contains("noted"))
            });
            rounds(h, 10);
            assert_eq!(read(&d, "host/theirs"), None);
            assert!(read(&d, "vm/mine").is_none() && !d.join("vm/dir").exists());
            broken.store(false, Ordering::SeqCst);
            until(h, "they go over", || {
                read(&d, "host/theirs").is_some() && read(&d, "vm/mine").is_some()
            });
        });
    }

    /// The new version had got its name before the kill. Then an edit of it is the person's, and
    /// goes to the VM; the version from before is not one: somebody put it back, and it is replaced.
    #[test]
    fn after_a_kill_an_edit_is_told_from_the_old_version() {
        for (now, want) in [("edited", "edited"), ("old", "new"), ("new", "new")] {
            let d = TestDir::new();
            let f = half_way(&d, ".sekimore-sync-arrived");
            std::fs::write(d.join("host/f"), now).unwrap();
            run(f, &d, |h| {
                rounds(h, 2);
                until(h, now, || h.status().state == State::Synced);
                assert_eq!(h.status().conflict_count, 0, "{now}");
            });
            for side in ["host/f", "vm/f"] {
                assert_eq!(read(&d, side).as_deref(), Some(want), "{now}: {side}");
            }
        }
    }
}
