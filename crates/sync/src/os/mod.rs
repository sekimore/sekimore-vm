//! A directory held open, and the few operations the sync does in one.
//!
//! Every name given to a [`Dir`] is one component, resolved by the kernel relative to that open
//! directory and without following a link. So whatever is renamed, swapped or linked meanwhile,
//! an operation happens in the directory that was opened, never somewhere else.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{number, sync_disk, sync_file, try_lock, unlock, Dir, HAS_EXEC};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{number, sync_disk, sync_file, try_lock, unlock, Dir, HAS_EXEC};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// A symlink; on Windows any reparse point (junctions, mount points, cloud files).
    Link,
    /// A device, a FIFO, a socket, or a directory of another file system.
    Other,
}

/// What a name is, without following it. Two equal ones are the same version of the same file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub kind: Kind,
    pub size: u64,
    pub mtime: i64,
    /// Changes with every change of the contents or the name, and no tool can set it back.
    pub ctime: i64,
    pub id: u64,
    pub dev: u64,
    /// The permission bits (0 on Windows).
    pub mode: u32,
}

impl Meta {
    /// Equal but for the ctime, which a rename changes too.
    pub fn same_but_name(&self, o: &Meta) -> bool {
        Meta { ctime: 0, ..*self } == Meta { ctime: 0, ..*o }
    }
}

/// One name of a listing: a name that is not Unicode is given as it may be shown.
pub struct Entry {
    pub name: Result<String, String>,
    /// None: gone since it was listed.
    pub meta: Option<Meta>,
}

/// One component, and none that leads elsewhere. Every name is checked long before; this is the
/// last place that can.
fn part(name: &str) -> std::io::Result<&str> {
    if matches!(name, "" | "." | "..")
        || name.contains(['/', '\0'])
        || cfg!(windows) && name.contains(['\\', ':'])
    {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    Ok(name)
}
