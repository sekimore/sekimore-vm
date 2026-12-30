//! The guest's half: does in one folder what the host asks, over one link.
//!
//! It runs where the zone's processes write at the same time, so it reaches everything through
//! the folder's open directory ([`crate::os::Dir`]) and is to run as the folder's owner, not as
//! root. The host believes nothing it says.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::model::{Key, Rec};
use crate::names::{path_problem, Exclude};
use crate::tree::{Fail, Limits, Scan, Tree, CHUNK};
use crate::watch::Watch;
use crate::wire::{Conn, Link, Msg, Op, Outcome, PutFile, PROTOCOL};
use crate::{BATCH_FILES, HISTORY_DAYS, STAGE_FILES};

/// How long a stalled host is waited for in the middle of something.
const TIMEOUT: Duration = Duration::from_secs(600);
/// A listing is cut into messages of about this many bytes.
const PART: usize = 256 * 1024;
const WAIT_MAX: Duration = Duration::from_secs(300);

struct Agent {
    conn: Conn,
    tree: Tree,
    watch: Watch,
    listed: BTreeMap<String, Rec>,
    /// Something changed after the last scan began.
    changed: bool,
}

/// Serves `folder` until the link ends. `private` is a directory of the agent's own, outside the
/// folder: the history, and the folder's id.
pub fn serve(link: Link, folder: &Path, private: &Path) -> io::Result<()> {
    let mut conn = Conn::new(link, TIMEOUT)?;
    match conn.recv_or_wake(None)? {
        Some(Msg::Hello {
            protocol: PROTOCOL,
            kind,
        }) if kind == "sync" => {}
        _ => {
            conn.send(&Msg::Failed {
                why: format!("this side speaks sync, protocol {PROTOCOL}"),
            })?;
            return conn.drain();
        }
    }
    let opened = open(folder, private);
    let (tree, id) = match opened {
        Ok(r) => r,
        Err(e) => {
            conn.send(&Msg::Failed {
                why: format!("the folder cannot be opened: {e}"),
            })?;
            return conn.drain();
        }
    };
    tree.prune_history(HISTORY_DAYS);
    conn.send(&Msg::Welcome {
        protocol: PROTOCOL,
        tree: id,
    })?;
    let mut a = Agent {
        conn,
        tree,
        watch: Watch::default(),
        listed: BTreeMap::new(),
        changed: false,
    };
    let r = a.run(folder);
    match a.conn.check() {
        Err(_) => Ok(()), // the host went away: the usual end
        Ok(()) => r,
    }
}

fn open(folder: &Path, private: &Path) -> io::Result<(Tree, String)> {
    let tree = Tree::open(folder, &private.join("history"))?;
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
    Ok((tree, id))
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

impl Agent {
    fn run(&mut self, folder: &Path) -> io::Result<()> {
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
                } => {
                    let exclude = Exclude::new(&exclude);
                    if !watching {
                        let r = self.conn.remote();
                        self.watch = Watch::new(
                            folder,
                            exclude.clone(),
                            std::sync::Arc::new(move || r.wake()),
                        );
                        watching = true;
                    }
                    self.scan(&exclude, Limits { entries, file })?;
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

    fn scan(&mut self, exclude: &Exclude, limits: Limits) -> io::Result<()> {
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
        self.watch.begin();
        let r = self.tree.scan(exclude, limits, &mut self.watch, &mut tick);
        self.watch.end();
        let Scan { entries, odd } = match r {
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
        for (p, r) in &entries {
            if self.listed.get(p) != Some(r) {
                set.push((p.clone(), *r));
                count!(p.len() + 160);
            }
        }
        for p in self.listed.keys().filter(|p| !entries.contains_key(*p)) {
            gone.push(p.clone());
            count!(p.len() + 8);
        }
        for (p, why) in odd {
            // a name that is no name may be as long as the file system lets it: cut for showing
            let p: String = p.chars().take(1000).collect();
            // control characters grow to six bytes in JSON
            let n = p.len() * 6 + why.len() + 16;
            odds.push((p, why));
            count!(n);
        }
        let _ = size;
        part!(false);
        self.listed = entries;
        self.conn.flush()
    }

    fn wait(&mut self, t: Duration) -> io::Result<()> {
        let until = Instant::now() + if self.changed { Duration::ZERO } else { t };
        // a link that ends here is an end like any other
        let r = self.conn.recv_until(until)?;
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
            out.extend(
                receive(&mut self.conn, &mut self.tree, group)?
                    .into_iter()
                    .map(outcome),
            );
            self.conn.send(&Msg::Busy)?;
        }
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
                Op::Delete { path, expect } => outcome(self.tree.delete(&path, expect)),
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
) -> io::Result<Vec<Result<(), Fail>>> {
    let mut out: Vec<Result<(), Fail>> = Vec::with_capacity(group.len());
    let (mut staged, mut at) = (Vec::new(), Vec::new());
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
                out.push(Ok(()));
            }
            Ok(_) => out.push(Err(Fail::Changed("it could not be read to its end"))),
            Err(e) => out.push(Err(e)),
        }
    }
    for (i, r) in at.into_iter().zip(tree.commit(staged)) {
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
