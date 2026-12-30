//! Two-way sync of a folder on the host with one in a zone VM, over any byte stream.
//!
//! [`host::Folder`] is the host's half and decides everything; [`agent::serve`] is the guest's
//! and does what it is asked. The zone's side is taken for hostile: whatever arrives, the host
//! reads and writes only regular files and directories inside the folder.
//!
//! What it promises about the files:
//!
//! - A change on one side goes to the other. Two different changes are both kept: the VM's under
//!   the name, the host's as `<stem>.sync-conflict-<time>-host<ext>`. An edit wins over a delete.
//! - What is replaced or removed goes to a history on its side, for [`HISTORY_DAYS`]; the last
//!   version of a path stays longer, while there is room.
//! - A file appears whole or not at all, whatever is cut, full or killed.
//! - Many deletes, rewrites or conflicts, or more than half of the files, or a side that lost all
//!   of them, pause the folder until the person has answered.
//! - Links, devices, colliding names and names some host cannot have stay where they are and are
//!   listed. Repositories and build outputs are left out ([`names::DEFAULT_EXCLUDE`]).
//!
//! What it does not do: judge what is in a file. A script, a `.vscode/tasks.json`, an `.envrc` or
//! a bare repository that the zone wrote is synced like any other file, and is as dangerous to
//! open or run on the host as it looks.
//!
//! Ported from spike/vz-wiring (`folders.py`, `guest/sync/sync.py`), whose rules and tests it keeps.

/// Milliseconds since the parent started this process.
pub fn mark(what: &str) {
    use std::io::Write;
    let Some(t0) = std::env::var("SEKIMORE_T0")
        .ok()
        .and_then(|t| t.parse::<u128>().ok())
    else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let _ = std::io::stderr().write_all(format!("MARK {:>5} {what}\n", now - t0).as_bytes());
}

pub mod agent;
mod base;
pub mod history;
pub mod host;
pub mod model;
pub mod names;
pub mod os;
pub mod tree;
pub mod watch;
pub mod wire;

#[doc(hidden)]
pub mod testdir;

use std::time::Duration;

/// How long a replaced or removed file is kept for certain when a newer version of it is kept, too.
pub const HISTORY_DAYS: Duration = Duration::from_secs(30 * 24 * 3600);
/// Files in one request.
pub(crate) const BATCH_FILES: usize = 256;
/// Bytes in one request, but for a single larger file.
pub(crate) const BATCH_BYTES: u64 = 64 << 20;
/// Files flushed to the disk together. Each holds a descriptor, and macOS gives 256.
pub(crate) const STAGE_FILES: usize = 32;
