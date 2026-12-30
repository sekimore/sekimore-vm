//! What the sync replaced or removed: `<history>/host/<time>/<path>` for the versions the host's
//! side wrote, `<history>/vm/<time>/<path>` for those the VM's side wrote.
//!
//! After [`crate::HISTORY_DAYS`] a version goes when there is a newer one of its path. The newest
//! stays whatever the clock says, and the days are counted back from the newest version of all: a
//! clock that is a year ahead for a moment removes nothing.
//!
//! It has a size it stays within. The VM's versions go first, so that a flood of writes in there
//! pushes out nothing of the person's; when only the host's are left, the caller has to ask.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::os::{self, Dir};
use crate::tree::{stamp, unstamp, Fail};

/// Whose version it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum By {
    #[default]
    Host,
    Vm,
}

/// How a version is to be kept.
#[derive(Debug, Clone, Copy, Default)]
pub struct Keep {
    pub by: By,
    /// Older versions of the host's may go for it.
    pub force: bool,
    /// It is the person's and in conflict: it stays in the folder, under a name of its own.
    pub apart: bool,
}

/// What a file of this size counts: a flood of tiny files fills a disk as well.
pub fn weight(size: u64) -> u64 {
    size.div_ceil(4096)
        .saturating_mul(4096)
        .saturating_add(4096)
}

/// A directory in the history, and a flood of deep ones.
const DIR: u64 = 4096;

/// The most that a file of this path and size can add.
pub fn cost(path: &str, size: u64) -> u64 {
    let dirs = 1 + path.matches('/').count() as u64;
    weight(size).saturating_add(DIR * dirs)
}

struct Part {
    path: PathBuf,
    dir: Dir,
    /// The weight of each `<time>`, oldest first.
    times: BTreeMap<String, u64>,
    size: u64,
}

impl Part {
    fn open(path: PathBuf) -> io::Result<Part> {
        std::fs::create_dir_all(&path)?;
        let mut times = BTreeMap::new();
        for e in std::fs::read_dir(&path)? {
            let e = e?;
            let n = weigh(&e.path())?;
            times.insert(e.file_name().to_string_lossy().into_owned(), n);
        }
        Ok(Part {
            dir: Dir::open_path(&path)?,
            path,
            size: times.values().sum(),
            times,
        })
    }

    /// Removes the oldest. None: there is none.
    fn drop_oldest(&mut self) -> Option<io::Result<()>> {
        let (t, n) = self.times.pop_first()?;
        let r = std::fs::remove_dir_all(self.path.join(&t));
        if r.is_err() && self.path.join(&t).exists() {
            self.times.insert(t, n);
            return Some(r);
        }
        self.size -= n;
        Some(Ok(()))
    }
}

impl Part {
    fn prune(&mut self, oldest: &str) -> io::Result<()> {
        if self
            .times
            .keys()
            .next()
            .is_none_or(|t| t.as_str() >= oldest)
        {
            return Ok(());
        }
        let mut newer: HashSet<PathBuf> = HashSet::new();
        let times: Vec<String> = self.times.keys().rev().cloned().collect();
        for t in times {
            let top = self.path.join(&t);
            let mut dirs = vec![top.clone()];
            let mut i = 0;
            while let Some(d) = dirs.get(i).cloned() {
                i += 1;
                for e in std::fs::read_dir(&d)? {
                    let e = e?;
                    let (path, m) = (e.path(), e.metadata()?);
                    if m.is_dir() {
                        dirs.push(path);
                        continue;
                    }
                    let rel = path.strip_prefix(&top).unwrap_or(&path).to_owned();
                    if newer.insert(rel) || t.as_str() >= oldest {
                        continue;
                    }
                    std::fs::remove_file(&path)?;
                }
            }
            if t.as_str() < oldest {
                // the empty ones, children first
                dirs.iter().rev().for_each(|d| drop(std::fs::remove_dir(d)));
                let was = self.times.remove(&t).unwrap_or_default();
                self.size = self.size.saturating_sub(was);
                if top.exists() {
                    let n = weigh(&top)?;
                    self.size += n;
                    self.times.insert(t, n);
                }
            }
        }
        Ok(())
    }
}

fn weigh(top: &Path) -> io::Result<u64> {
    let mut n = 0u64;
    let mut todo = vec![top.to_owned()];
    while let Some(d) = todo.pop() {
        let m = std::fs::symlink_metadata(&d)?;
        if m.is_dir() {
            n = n.saturating_add(DIR);
            for e in std::fs::read_dir(&d)? {
                todo.push(e?.path());
            }
        } else {
            n = n.saturating_add(weight(m.len()));
        }
    }
    Ok(n)
}

pub struct History {
    host: Part,
    vm: Part,
    pub max: u64,
}

impl History {
    pub fn open(path: &Path) -> io::Result<History> {
        std::fs::create_dir_all(path)?;
        let path = path.canonicalize()?;
        Ok(History {
            host: Part::open(path.join("host"))?,
            vm: Part::open(path.join("vm"))?,
            max: u64::MAX,
        })
    }

    pub fn size(&self) -> u64 {
        self.host.size.saturating_add(self.vm.size)
    }

    /// Whether so much more of the host's own fits without losing any of it.
    pub fn fits(&self, more: u64) -> bool {
        self.host.size.saturating_add(more) <= self.max
    }

    /// Makes room for a file. False: there can be none for it, and it is not to be kept.
    pub fn room(&mut self, path: &str, size: u64, k: Keep) -> Result<bool, Fail> {
        let n = cost(path, size);
        while self.size().saturating_add(n) > self.max {
            let r = match self.vm.drop_oldest() {
                Some(r) => r,
                None if k.by == By::Vm => return Ok(false),
                None if !k.force => return Err(Fail::Changed("the history is full")),
                None => match self.host.drop_oldest() {
                    Some(r) => r,
                    None => return Ok(false),
                },
            };
            r?;
        }
        Ok(true)
    }

    /// Moves a file in, or away when `fits` is false.
    pub fn take(
        &mut self,
        from: &Dir,
        name: &str,
        path: &str,
        by: By,
        fits: bool,
    ) -> io::Result<()> {
        if !fits {
            return from.remove_file(name);
        }
        let size = from.stat(name)?.map_or(0, |m| m.size);
        let part = match by {
            By::Host => &mut self.host,
            By::Vm => &mut self.vm,
        };
        let now = stamp(SystemTime::now());
        let mut last = io::Error::other("no free name in the history");
        for i in 0..1000 {
            let top = if i == 0 {
                now.clone()
            } else {
                format!("{now}-{i}")
            };
            match keep_in(&part.dir, &top, from, name, path) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory
                    ) =>
                {
                    last = e
                }
                Err(e) => return Err(e),
                Ok(dirs) => {
                    let n = weight(size) + DIR * dirs;
                    *part.times.entry(top).or_default() += n;
                    part.size += n;
                    return Ok(());
                }
            }
        }
        Err(last)
    }

    pub fn prune(&mut self, keep: Duration) {
        // by the newest version, where that is older than the clock says: a clock that is ahead
        // must not age everything at once
        let times = self.host.times.keys().chain(self.vm.times.keys());
        let Some(newest) = times.filter_map(|t| unstamp(t)).max() else {
            return;
        };
        let now = SystemTime::now().min(newest);
        let Some(oldest) = now.checked_sub(keep).map(stamp) else {
            return;
        };
        for p in [&mut self.host, &mut self.vm] {
            // what cannot be read or removed stays, and is tried again the next time
            let _ = p.prune(&oldest);
        }
    }
}

/// Returns how many directories it made.
fn keep_in(history: &Dir, top: &str, from: &Dir, name: &str, path: &str) -> io::Result<u64> {
    let (parent, last) = crate::names::split(path);
    let (mut d, mut made) = (history.try_clone()?, 0);
    for c in [top]
        .into_iter()
        .chain(parent.split('/').filter(|c| !c.is_empty()))
    {
        match d.create_dir(c) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            r => made += u64::from(r.is_ok()),
        }
        d = d.open_dir(c)?;
    }
    match from.rename_new(name, &d, last) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {}
        r => return r.map(|()| made),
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
    from.remove_file(name).map(|()| made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn the_clock_alone_removes_no_last_version() {
        let d = TestDir::new();
        for (t, p, c) in [
            ("20200101-000000", "a/x", "first"),
            ("20200101-000000", "a/only", "last of it"),
            ("20200102-000000", "a/x", "second"),
            ("20200103-000000", "b", "1"),
            ("20200104-000000", "b", "2"),
        ] {
            let f = d.join("h/host").join(t).join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, c).unwrap();
        }
        let mut h = History::open(&d.join("h")).unwrap();
        let of = |files: u64, dirs: u64| files * weight(1) + dirs * DIR;
        assert_eq!(h.size(), of(5, 6));
        h.prune(Duration::from_secs(1));
        let left =
            |t: &str, p: &str| std::fs::read_to_string(d.join("h/host").join(t).join(p)).ok();
        assert_eq!(left("20200101-000000", "a/x"), None);
        assert_eq!(left("20200101-000000", "a/only").unwrap(), "last of it");
        assert_eq!(left("20200102-000000", "a/x").unwrap(), "second");
        assert!(!d.join("h/host/20200103-000000").exists());
        assert_eq!(left("20200104-000000", "b").unwrap(), "2");
        assert_eq!(h.size(), of(3, 5));
        assert_eq!(History::open(&d.join("h")).unwrap().size(), h.size());
        // younger than that: every version stays
        h.prune(Duration::from_secs(200 * 365 * 24 * 3600));
        assert_eq!(h.size(), of(3, 5));
        // two days, and the clock says years later
        h.prune(Duration::from_secs(2 * 86400 + 1));
        assert_eq!(h.size(), of(3, 5));
    }

    /// Both versions are of the same two days, whatever the year of the clock is.
    #[test]
    fn a_clock_that_is_ahead_ages_nothing() {
        let d = TestDir::new();
        for t in ["20200101-000000", "20200102-000000"] {
            std::fs::create_dir_all(d.join("h/host").join(t)).unwrap();
            std::fs::write(d.join("h/host").join(t).join("a"), t).unwrap();
        }
        let mut h = History::open(&d.join("h")).unwrap();
        h.prune(Duration::from_secs(2 * 86400));
        assert!(d.join("h/host/20200101-000000/a").exists());
        h.prune(Duration::from_secs(86400 - 1));
        assert!(!d.join("h/host/20200101-000000").exists());
        assert!(d.join("h/host/20200102-000000/a").exists());
    }

    #[test]
    fn a_flood_pushes_out_only_its_own() {
        let d = TestDir::new();
        std::fs::create_dir(d.join("w")).unwrap();
        let w = Dir::open_path(&d.join("w")).unwrap();
        let mut h = History::open(&d.join("h")).unwrap();
        h.max = 20 * weight(1);
        let put = |h: &mut History, n: &str, k: Keep| -> Result<bool, Fail> {
            std::fs::write(d.join("w/f"), "x").unwrap();
            let fits = h.room(n, 1, k)?;
            h.take(&w, "f", n, k.by, fits)?;
            Ok(fits)
        };
        let (host, vm) = (
            Keep::default(),
            Keep {
                by: By::Vm,
                ..Keep::default()
            },
        );
        for i in 0..4 {
            assert!(put(&mut h, &format!("mine{i}"), host).unwrap());
        }
        for i in 0..50 {
            assert!(put(&mut h, &format!("d/flood{i}"), vm).unwrap());
            assert!(h.size() <= h.max);
        }
        let mut mine = 4;
        while h.fits(cost("mine", 1)) {
            assert!(put(&mut h, &format!("mine{mine}"), host).unwrap());
            mine += 1;
        }
        assert!(mine > 12, "{mine}");
        // only the person's are left: the VM's are not kept, the person's have to be asked about
        assert!(!put(&mut h, "late", vm).unwrap());
        assert!(matches!(put(&mut h, "more", host), Err(Fail::Changed(_))));
        // counted anew it is the same
        let size = h.size();
        drop(h);
        let mut h = History::open(&d.join("h")).unwrap();
        assert_eq!(h.size(), size);
        h.max = size;
        assert!(put(
            &mut h,
            "more",
            Keep {
                force: true,
                ..host
            }
        )
        .unwrap());
        assert!(h.size() <= size);
        // larger than all of it
        assert!(!h
            .room(
                "large",
                1 << 30,
                Keep {
                    force: true,
                    ..host
                }
            )
            .unwrap());
        assert_eq!(h.size(), 0);
    }
}
