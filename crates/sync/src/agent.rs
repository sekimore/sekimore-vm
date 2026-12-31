//! The guest's half: does in one folder what the host asks, over one link.
//!
//! It runs where the zone's processes write at the same time, so it reaches everything through
//! the folder's open directory ([`crate::os::Dir`]) and is to run as the folder's owner, not as
//! root. The host believes nothing it says.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::history::{By, Keep};
use crate::model::Key;
use crate::names::{path_problem, Exclude};
use crate::os::{Dir, Kind};
use crate::tree::{join, Ahead, Fail, Limits, Tree, CHUNK};
use crate::watch::Watch;
use crate::wire::{Conn, Link, Msg, Op, Outcome, PutFile, PROTOCOL, SPEAKS};
use crate::{BATCH_FILES, HISTORY_DAYS, STAGE_FILES};

/// How long a stalled host is waited for in the middle of something.
const TIMEOUT: Duration = Duration::from_secs(600);
/// How long the host has for its first message.
const FIRST: Duration = Duration::from_secs(60);
/// How long the program of the last link has to end.
const LAST_ONE: Duration = Duration::from_secs(10);
/// A listing is cut into messages of about this many bytes.
const PART: usize = 256 * 1024;
/// The history on this side. The oldest simply goes. What the host does fills it, and whoever makes
/// files in the folder that look like left ones; it lies on the VM's own disk, which has little room.
const HISTORY_MAX: u64 = 256 << 20;
const WAIT_MAX: Duration = Duration::from_secs(300);
/// Between looks whether the folder is still in its place: no notice tells that.
const IN_PLACE: Duration = Duration::from_secs(2);

const OLDEST_GOES: Keep = Keep {
    by: By::Host,
    force: true,
    apart: false,
};

/// The folder that is synced: `below` the one this program is for, which nobody can replace. What is
/// on the way there is the zone's, to rename and to turn into links.
struct Place<'a> {
    folder: &'a Path,
    below: String,
}

impl Place<'_> {
    /// Part by part, never through a link.
    fn open(&self) -> io::Result<Dir> {
        let mut dir = Dir::open_path(self.folder)?;
        let mut at = String::new();
        for part in self.below.split('/').filter(|p| !p.is_empty()) {
            at = join(&at, part);
            let no = |why: &str| Err(io::Error::other(format!("{at}: {why}")));
            dir = match dir.stat(part)?.map(|m| m.kind) {
                None => return no("there is no such folder in the zone"),
                Some(Kind::Link) => return no("a link, which is not followed"),
                Some(Kind::File | Kind::Other) => return no("not a folder"),
                // it may be another thing by now: then this fails
                Some(Kind::Dir) => dir.open_dir(part)?,
            };
        }
        Ok(dir)
    }

    fn holds(&self, tree: &Tree) -> bool {
        self.below.is_empty() || self.open().is_ok_and(|d| tree.is_of(&d))
    }
}

struct Agent<'a> {
    conn: Conn,
    place: Place<'a>,
    tree: Tree,
    watch: Watch,
    /// Something changed after the last scan began.
    changed: bool,
}

/// Serves `folder`, or the one below it that the host names, until the link ends. `private` is a
/// directory of the agent's own, outside the folder: the history, and the folder's id.
pub fn serve(link: Link, folder: &Path, private: &Path) -> io::Result<()> {
    let mut conn = Conn::new(link, TIMEOUT)?;
    // not a byte before the host's first message: until then others may write on this stream (the
    // guest agent says that this program started)
    let first = conn.recv_until(Instant::now() + FIRST)?;
    conn.keep_alive();
    let below = match first {
        Some(Msg::Hello {
            protocol: PROTOCOL,
            kind,
            folder,
        }) if kind == "sync" && (folder.is_empty() || path_problem(&folder).is_none()) => folder,
        _ => {
            conn.send(&Msg::Failed {
                why: format!("{SPEAKS}{PROTOCOL}"),
            })?;
            return conn.drain();
        }
    };
    let place = Place { folder, below };
    let opened = place.open().and_then(|top| open(top, private));
    let (tree, id, _lock) = match opened {
        Ok(r) => r,
        Err(e) => {
            conn.send(&Msg::Failed {
                why: format!("the folder cannot be opened: {e}"),
            })?;
            return conn.drain();
        }
    };
    conn.send(&Msg::Welcome {
        protocol: PROTOCOL,
        tree: id,
    })?;
    let mut a = Agent {
        conn,
        place,
        tree,
        watch: Watch::default(),
        changed: false,
    };
    let r = a.run();
    match a.conn.check() {
        Err(_) => Ok(()), // the host went away: the usual end
        Ok(()) => r,
    }
}

/// A message, a notice, or the end at `until`, whichever comes first; and every `step` whether the
/// folder `holds` still: if not, that ends it as well.
fn wait_until(
    conn: &mut Conn,
    until: Instant,
    step: Duration,
    mut holds: impl FnMut() -> bool,
) -> io::Result<Option<Msg>> {
    loop {
        let look = until.min(Instant::now() + step);
        match conn.recv_by(look)? {
            // a message, or a notice before its time, however late it is read
            Some(r) => return Ok(r),
            None if look == until || !holds() => return Ok(None),
            None => {}
        }
    }
}

fn open(top: Dir, private: &Path) -> io::Result<(Tree, String, File)> {
    let lock = alone(private)?;
    let mut tree = Tree::of(top, &private.join("history"))?;
    tree.history.max = HISTORY_MAX;
    tree.history.prune(HISTORY_DAYS);
    // anybody in the zone can make a file that looks like one
    tree.leftovers = By::Vm;
    let f = private.join("tree-id");
    let id = match std::fs::read_to_string(&f) {
        Ok(s) if !s.is_empty() => s,
        _ => {
            let t = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let id =
                crate::model::Sha::of(format!("{t:?} {} {:p}", std::process::id(), &t).as_bytes())
                    .to_string();
            crate::base::write_new(&f, id.as_bytes())?;
            id
        }
    };
    Ok((tree, id, lock))
}

/// The one before may still write what it had received when its link ended. Nothing is looked at
/// until it is done.
fn alone(private: &Path) -> io::Result<File> {
    std::fs::create_dir_all(private)?;
    let lock = File::create(private.join("lock"))?;
    let until = Instant::now() + LAST_ONE;
    loop {
        match crate::os::try_lock(&lock)? {
            true => return Ok(lock),
            false if Instant::now() > until => {
                return Err(io::Error::new(
                    io::ErrorKind::ResourceBusy,
                    "another one still works in it",
                ))
            }
            false => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn outcome(r: Result<(), Fail>) -> Outcome {
    match r {
        Ok(()) => Outcome::Ok,
        Err(Fail::Changed(_)) => Outcome::Changed,
        Err(Fail::Io(e)) => match e.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Outcome::NoSpace,
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => Outcome::Denied,
            _ => Outcome::Error,
        },
    }
}

impl Agent<'_> {
    fn run(&mut self) -> io::Result<()> {
        let mut watching = false;
        loop {
            let m = match self.conn.recv_or_wake(None)? {
                Some(m) => m,
                None => {
                    self.changed = true; // the next wait ends at once
                    continue;
                }
            };
            match m {
                Msg::Scan {
                    exclude,
                    entries,
                    file,
                    full,
                } => {
                    let exclude = Exclude::new(&exclude);
                    if !watching {
                        let r = self.conn.remote();
                        self.watch = Watch::new(
                            // for notices alone: what they lead to goes through the open one
                            &self.place.folder.join(&self.place.below),
                            exclude.clone(),
                            std::sync::Arc::new(move || r.wake()),
                        );
                        watching = true;
                    }
                    self.scan(&exclude, Limits { entries, file }, full)?;
                }
                Msg::Wait { ms } => self.wait(Duration::from_millis(ms).min(WAIT_MAX))?,
                Msg::Cancel => {}
                Msg::Get { files } => self.get(&files)?,
                Msg::Put { files } => self.put(files)?,
                Msg::Do { ops } => self.ops(ops)?,
                _ => return Err(self.conn.refuse("not a request")),
            }
        }
    }

    fn scan(&mut self, exclude: &Exclude, limits: Limits, full: bool) -> io::Result<()> {
        // before anything is looked at, so a file is never taken for older than it is
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as i64;
        let conn = &mut self.conn;
        let mut said = Instant::now();
        let mut tick = || {
            if said.elapsed() > Duration::from_secs(1) {
                said = Instant::now();
                conn.send(&Msg::Busy)?;
                conn.check()?;
            }
            Ok(())
        };
        self.changed = false;
        if !self.place.holds(&self.tree) {
            let why = format!("{}: moved or replaced in the zone", self.place.below);
            self.conn.send(&Msg::Failed { why: why.clone() })?;
            // the next link opens what is there then
            self.conn.drain()?;
            return Err(io::Error::other(why));
        }
        let r = self
            .tree
            .scan(exclude, limits, &mut self.watch, full, &mut tick);
        let delta = match r {
            Ok(s) => s,
            Err(e) => {
                self.conn.check()?;
                return self.conn.send(&Msg::Failed { why: e.to_string() });
            }
        };
        let (mut set, mut gone, mut odds, mut size) = (Vec::new(), Vec::new(), Vec::new(), 0);
        macro_rules! part {
            ($more:expr) => {
                self.conn.queue(&Msg::Listing {
                    now,
                    set: std::mem::take(&mut set),
                    gone: std::mem::take(&mut gone),
                    odd: std::mem::take(&mut odds),
                    missed: self.tree.missed,
                    more: $more,
                })?
            };
        }
        macro_rules! count {
            ($n:expr) => {
                size += $n;
                if size > PART {
                    size = 0;
                    part!(true);
                }
            };
        }
        for (p, r) in delta.set {
            let n = p.len() + 160;
            set.push((p, r));
            count!(n);
        }
        for p in delta.gone {
            let n = p.len() + 8;
            gone.push(p);
            count!(n);
        }
        for (p, why) in self.tree.odd() {
            // a name that is no name may be as long as the file system lets it: cut for showing
            let p: String = p.chars().take(1000).collect();
            // control characters grow to six bytes in JSON
            let n = p.len() * 6 + why.len() + 16;
            odds.push((p, why.clone()));
            count!(n);
        }
        let _ = size;
        part!(false);
        self.conn.flush()
    }

    fn wait(&mut self, t: Duration) -> io::Result<()> {
        let until = Instant::now() + if self.changed { Duration::ZERO } else { t };
        // a link that ends here is an end like any other
        let (place, tree) = (&self.place, &self.tree);
        let r = wait_until(&mut self.conn, until, IN_PLACE, || place.holds(tree))?;
        self.conn.send(&Msg::Waited {
            watching: self.watch.ok(),
        })?;
        match r {
            None | Some(Msg::Cancel) => Ok(()),
            Some(_) => Err(self.conn.refuse("a request during a wait")),
        }
    }

    fn get(&mut self, files: &[(String, u64)]) -> io::Result<()> {
        let mut buf = vec![0; CHUNK];
        for (path, size) in files {
            let mut ok = false;
            if path_problem(path).is_none() {
                if let Ok((mut f, _)) = self.tree.read(path) {
                    let mut left = *size;
                    ok = loop {
                        let n = CHUNK.min(left as usize);
                        match f.read(&mut buf[..n]) {
                            Ok(0) => break left == 0,
                            Ok(n) => {
                                left -= n as u64;
                                self.conn.data(&buf[..n])?;
                            }
                            Err(_) => break false,
                        }
                    };
                }
            }
            self.conn.queue(&Msg::End { ok })?;
        }
        self.conn.flush()
    }

    fn put(&mut self, files: Vec<PutFile>) -> io::Result<()> {
        if files.len() > BATCH_FILES {
            return Err(self.conn.refuse("too many files at once"));
        }
        let mut out = Vec::with_capacity(files.len());
        for group in files.chunks(STAGE_FILES) {
            self.tree.clear_failed();
            out.extend(
                receive(
                    &mut self.conn,
                    &mut self.tree,
                    group,
                    &[OLDEST_GOES; STAGE_FILES],
                    &mut |_| Ok(()),
                )?
                .into_iter()
                .map(outcome),
            );
            self.conn.send(&Msg::Busy)?;
        }
        self.tree.clear_failed();
        self.results(out)
    }

    fn ops(&mut self, ops: Vec<Op>) -> io::Result<()> {
        let mut out = Vec::with_capacity(ops.len());
        for op in ops {
            let (Op::Delete { path, .. } | Op::Mkdir { path } | Op::Rmdir { path }) = &op;
            if path_problem(path).is_some() {
                return Err(self.conn.refuse("a bad path"));
            }
            out.push(match op {
                Op::Delete { path, expect } => {
                    outcome(self.tree.delete(&path, expect, OLDEST_GOES))
                }
                Op::Mkdir { path } => outcome(self.tree.mkdir(&path)),
                Op::Rmdir { path } => match self.tree.rmdir(&path) {
                    Ok(false) => Outcome::NotEmpty,
                    r => outcome(r.map(|_| ())),
                },
            });
        }
        self.results(out)
    }

    /// Only what is on the disk is reported as done.
    fn results(&mut self, mut r: Vec<Outcome>) -> io::Result<()> {
        if self.tree.flush_dirs().is_err() {
            for o in r.iter_mut().filter(|o| **o == Outcome::Ok) {
                *o = Outcome::Error;
            }
        }
        self.conn.send(&Msg::Results { r })
    }
}

/// Reads the files of `group` off the link and puts them in place. An error is the link's; what
/// went wrong with a file is its own result.
pub(crate) fn receive(
    conn: &mut Conn,
    tree: &mut Tree,
    group: &[PutFile],
    keep: &[Keep],
    ahead: &mut Ahead<'_>,
) -> io::Result<Vec<Result<(), Fail>>> {
    let mut out: Vec<Result<(), Fail>> = Vec::with_capacity(group.len());
    let (mut staged, mut at, mut kept) = (Vec::new(), Vec::new(), Vec::new());
    for (i, f) in group.iter().enumerate() {
        let mut body = conn.body(f.size);
        let r = if path_problem(&f.path).is_some() {
            Err(Fail::Changed("a bad path"))
        } else {
            stage(tree, f, &mut || body.piece())
        };
        let whole = body.finish()?;
        match r {
            Ok(s) if whole => {
                staged.push(s);
                at.push(i);
                kept.push(keep[i]);
                out.push(Ok(()));
            }
            Ok(_) => out.push(Err(Fail::Changed("it could not be read to its end"))),
            Err(e) => out.push(Err(e)),
        }
    }
    for (i, r) in at.into_iter().zip(tree.commit(staged, &kept, ahead)) {
        out[i] = r;
    }
    Ok(out)
}

type Body<'a> = dyn FnMut() -> io::Result<Option<Vec<u8>>> + 'a;

fn stage(tree: &mut Tree, f: &PutFile, body: &mut Body<'_>) -> Result<crate::tree::Staged, Fail> {
    match f.key {
        Key::File(..) => tree.stage(&f.path, f.key, f.expect, body),
        Key::Dir => Err(Fail::Changed("not a file")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A notice that is read only after the look at the folder was due still ends the wait. With
    /// no time between the looks, every notice is read after one.
    #[test]
    fn a_notice_read_after_a_look_was_due_ends_the_wait() {
        use std::net::{TcpListener, TcpStream};
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let _b = l.accept().unwrap().0;
        let mut c = Conn::new(a.into(), Duration::from_secs(30)).unwrap();
        c.remote().wake();
        let began = Instant::now();
        let r = wait_until(
            &mut c,
            began + Duration::from_secs(5),
            Duration::ZERO,
            || true,
        );
        assert_eq!(r.unwrap(), None);
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "{:?}",
            began.elapsed()
        );
        // without a notice, the end of the time
        let began = Instant::now();
        let r = wait_until(
            &mut c,
            began + Duration::from_millis(300),
            Duration::ZERO,
            || true,
        );
        assert_eq!(r.unwrap(), None);
        assert!(began.elapsed() >= Duration::from_millis(300));
        // a folder that no longer holds ends it at the first look
        let began = Instant::now();
        let step = Duration::from_millis(100);
        let r = wait_until(&mut c, began + Duration::from_secs(5), step, || false);
        assert_eq!(r.unwrap(), None);
        assert!(began.elapsed() < Duration::from_secs(2));
    }
}
