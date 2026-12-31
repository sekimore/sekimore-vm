use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use rustix::fs::{self, AtFlags, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;

use super::{part, Entry, Kind, Meta};

/// Files have an executable bit here.
pub const HAS_EXEC: bool = true;

const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
// not blocking on a FIFO, and never getting a terminal
const FILE: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::NOCTTY)
    .union(OFlags::CLOEXEC);

/// What `path` leads to, by the number of its file system and its own: the same for every path.
#[allow(clippy::unnecessary_cast)] // the types differ between Linux and macOS
pub fn number(path: &Path) -> io::Result<(u64, u64)> {
    let st = fs::stat(path)?;
    Ok((st.st_dev as u64, st.st_ino as u64))
}

#[derive(Debug)]
pub struct Dir {
    fd: OwnedFd,
    dev: u64,
}

#[allow(clippy::unnecessary_cast)] // the types differ between Linux and macOS
fn meta(st: &fs::Stat, dev: u64) -> Meta {
    let kind = match FileType::from_raw_mode(st.st_mode as _) {
        FileType::RegularFile => Kind::File,
        FileType::Directory if st.st_dev as u64 == dev => Kind::Dir,
        FileType::Symlink => Kind::Link,
        _ => Kind::Other,
    };
    Meta {
        kind,
        size: st.st_size as u64,
        mtime: (st.st_mtime as i64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(st.st_mtime_nsec as i64),
        ctime: (st.st_ctime as i64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(st.st_ctime_nsec as i64),
        id: st.st_ino as u64,
        dev: st.st_dev as u64,
        mode: st.st_mode as u32 & 0o7777,
    }
}

impl Dir {
    /// The directory at `path`; the path itself is the caller's and may lead through links.
    pub fn open_path(path: &Path) -> io::Result<Dir> {
        Dir::from_fd(fs::open(
            path,
            DIR.difference(OFlags::NOFOLLOW),
            Mode::empty(),
        )?)
    }

    fn from_fd(fd: OwnedFd) -> io::Result<Dir> {
        #[allow(clippy::unnecessary_cast)]
        let dev = fs::fstat(&fd)?.st_dev as u64;
        Ok(Dir { fd, dev })
    }

    pub fn meta(&self) -> io::Result<Meta> {
        Ok(meta(&fs::fstat(&self.fd)?, self.dev))
    }

    pub fn try_clone(&self) -> io::Result<Dir> {
        Ok(Dir {
            fd: self.fd.try_clone()?,
            dev: self.dev,
        })
    }

    pub fn open_dir(&self, name: &str) -> io::Result<Dir> {
        let d = Dir::from_fd(fs::openat(&self.fd, part(name)?, DIR, Mode::empty())?)?;
        if d.dev != self.dev {
            return Err(Errno::XDEV.into());
        }
        Ok(d)
    }

    pub fn create_dir(&self, name: &str) -> io::Result<()> {
        Ok(fs::mkdirat(
            &self.fd,
            part(name)?,
            Mode::from_raw_mode(0o777),
        )?)
    }

    pub fn list(&self) -> io::Result<Vec<Entry>> {
        let mut out = Vec::new();
        for e in fs::Dir::read_from(&self.fd)? {
            let e = e?;
            let name = e.file_name();
            if name.to_bytes() == b"." || name.to_bytes() == b".." {
                continue;
            }
            let meta = match fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) => Some(meta(&st, self.dev)),
                Err(Errno::NOENT) => None,
                Err(e) => return Err(e.into()),
            };
            let name = name
                .to_str()
                .map(str::to_owned)
                .map_err(|_| name.to_string_lossy().into_owned());
            out.push(Entry { name, meta });
        }
        Ok(out)
    }

    /// None when there is nothing of that name.
    pub fn stat(&self, name: &str) -> io::Result<Option<Meta>> {
        match fs::statat(&self.fd, part(name)?, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => Ok(Some(meta(&st, self.dev))),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// A regular file, for reading.
    pub fn open_file(&self, name: &str) -> io::Result<(File, Meta)> {
        let fd = fs::openat(&self.fd, part(name)?, FILE, Mode::empty())?;
        let m = meta(&fs::fstat(&fd)?, self.dev);
        if m.kind != Kind::File {
            return Err(io::Error::other("not a regular file"));
        }
        Ok((File::from(fd), m))
    }

    pub fn file_meta(&self, f: &File) -> io::Result<Meta> {
        Ok(meta(&fs::fstat(f)?, self.dev))
    }

    /// A new file, for writing. The umask applies, as to any file the person makes; `like`: the
    /// permissions of the file it will replace.
    pub fn create_file(&self, name: &str, exec: bool, like: Option<u32>) -> io::Result<File> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mode = if exec { 0o777 } else { 0o666 };
        let fd = fs::openat(&self.fd, part(name)?, flags, Mode::from_raw_mode(mode))?;
        if let Some(like) = like {
            let rw = like & 0o666;
            let mode = if exec {
                rw | (rw & 0o444) >> 2 | 0o100
            } else {
                rw
            };
            fs::fchmod(&fd, Mode::from_raw_mode(mode as _))?;
        }
        Ok(File::from(fd))
    }

    /// Renames without ever replacing: `AlreadyExists` when `to` is there.
    pub fn rename_new(&self, from: &str, to_dir: &Dir, to: &str) -> io::Result<()> {
        let (from, to) = (part(from)?, part(to)?);
        match fs::renameat_with(&self.fd, from, &to_dir.fd, to, RenameFlags::NOREPLACE) {
            Err(Errno::INVAL | Errno::NOTSUP | Errno::NOSYS) => {}
            r => return Ok(r?),
        }
        // a file system without it: a second name, then the first one goes
        match fs::linkat(&self.fd, from, &to_dir.fd, to, AtFlags::empty()) {
            Err(Errno::PERM | Errno::NOTSUP | Errno::NOSYS | Errno::MLINK) => {}
            r => {
                r?;
                return Ok(fs::unlinkat(&self.fd, from, AtFlags::empty())?);
            }
        }
        // no hard links either (exFAT): one look, then the rename
        if to_dir.stat(to)?.is_some() {
            return Err(Errno::EXIST.into());
        }
        Ok(fs::renameat(&self.fd, from, &to_dir.fd, to)?)
    }

    /// Swaps two names in one step. False: this file system cannot.
    pub fn exchange(&self, a: &str, b: &str) -> io::Result<bool> {
        match fs::renameat_with(
            &self.fd,
            part(a)?,
            &self.fd,
            part(b)?,
            RenameFlags::EXCHANGE,
        ) {
            Ok(()) => Ok(true),
            Err(Errno::INVAL | Errno::NOTSUP | Errno::NOSYS) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub fn remove_file(&self, name: &str) -> io::Result<()> {
        Ok(fs::unlinkat(&self.fd, part(name)?, AtFlags::empty())?)
    }

    pub fn remove_dir(&self, name: &str) -> io::Result<()> {
        Ok(fs::unlinkat(&self.fd, part(name)?, AtFlags::REMOVEDIR)?)
    }

    /// Makes the names in this directory durable (with [`sync_disk`] on macOS).
    pub fn sync(&self) -> io::Result<()> {
        Ok(fs::fsync(&self.fd)?)
    }

    /// Not a drive of another computer.
    pub fn is_local(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            // NFS, SMB, CIFS, SMB2, FUSE, 9p
            const REMOTE: [u32; 6] = [
                0x6969,
                0x517b,
                0xff53_4d42,
                0xfe53_4d42,
                0x6573_5546,
                0x0102_1997,
            ];
            fs::fstatfs(&self.fd).is_ok_and(|s| !REMOTE.contains(&(s.f_type as u32)))
        }
        #[cfg(not(target_os = "linux"))]
        {
            const MNT_LOCAL: u32 = 0x1000;
            fs::fstatfs(&self.fd).is_ok_and(|s| s.f_flags & MNT_LOCAL != 0)
        }
    }

    pub fn free_space(&self) -> io::Result<u64> {
        let s = fs::fstatvfs(&self.fd)?;
        Ok(s.f_bavail.saturating_mul(s.f_frsize))
    }

    #[cfg(target_os = "linux")]
    pub fn fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Makes a file's contents durable. On macOS only as far as the drive's cache: [`sync_disk`] once
/// for many files is far cheaper than for each.
pub fn sync_file(f: &File) -> io::Result<()> {
    Ok(fs::fsync(f.as_fd())?)
}

/// Empties the drive's own cache, which fsync does not on macOS.
pub fn sync_disk(f: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    fs::fcntl_fullfsync(f)?;
    let _ = f;
    Ok(())
}

/// Whether nobody else has it. Until the file is closed.
pub fn try_lock(f: &File) -> io::Result<bool> {
    match fs::flock(f, fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(Errno::WOULDBLOCK) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub fn unlock(f: &File) -> io::Result<()> {
    Ok(fs::flock(f, fs::FlockOperation::Unlock)?)
}
