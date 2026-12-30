//! What a person approved, kept on the host in a folder of its own that no VM reaches.
//!
//! ```text
//! <folder>/
//!   key                          the approval key (32 bytes, open to the user only)
//!   current.json                 the approval that is to be in force: [`Approval`]
//!   approved/<sha256>/config.yml the approved copies, byte for byte what was shown
//!   history.jsonl                every approval and withdrawal, one line each
//! ```

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What sekimore-gw reads at most.
pub const REQUEST_MAX: usize = 256 * 1024;

pub fn sha256_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A request, read once: what is checked, shown, kept and signed are these bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub bytes: Vec<u8>,
}

impl Request {
    /// A zone may be able to write there: only a plain file is read, nothing is waited for.
    pub fn read(file: &Path) -> io::Result<Request> {
        let mut o = std::fs::OpenOptions::new();
        o.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        // Windows has no such flag; making a link there takes a right that a zone has not
        if std::fs::symlink_metadata(file)?.is_symlink() {
            return Err(io::Error::other("a link, not a file"));
        }
        let f = o.open(file)?;
        if !f.metadata()?.is_file() {
            return Err(io::Error::other("not a plain file"));
        }
        let mut bytes = Vec::new();
        f.take(REQUEST_MAX as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > REQUEST_MAX {
            return Err(io::Error::other(format!("over {REQUEST_MAX} bytes")));
        }
        Ok(Request { bytes })
    }

    /// The approval id: the start of the content's hash.
    pub fn id(&self) -> String {
        let mut h = sha256_hex(&self.bytes);
        h.truncate(12);
        h
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub project: String,
    /// The project's file, where a newer request is looked for.
    pub file: PathBuf,
    pub sha256: String,
    pub approval_id: String,
    /// The keys of the file the gateway was told are not its own.
    pub caller_keys: Vec<String>,
    pub at_unix: u64,
}

pub struct Store {
    dir: PathBuf,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Whole or not at all.
fn write(file: &Path, b: &[u8]) -> io::Result<()> {
    let tmp = file.with_extension("new");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(b)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, file)
}

impl Store {
    /// `dir` must be there and open to the user only when something is to be written.
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    pub fn key_file(&self) -> PathBuf {
        self.dir.join("key")
    }

    /// Held while an approval is made or put in force: one at a time.
    pub fn lock(&self) -> io::Result<std::fs::File> {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("lock"))?;
        f.lock()?;
        Ok(f)
    }

    fn copy(&self, sha256: &str) -> PathBuf {
        self.dir.join("approved").join(sha256).join("config.yml")
    }

    pub fn current(&self) -> io::Result<Option<Approval>> {
        let f = self.dir.join("current.json");
        match std::fs::read(&f) {
            Ok(b) => serde_json::from_slice(&b)
                .map(Some)
                .map_err(|e| io::Error::other(format!("{}: {e}", f.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The approved copy, if it still is what was approved.
    pub fn approved(&self, a: &Approval) -> io::Result<Vec<u8>> {
        let f = self.copy(&a.sha256);
        let b = std::fs::read(&f)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", f.display())))?;
        if sha256_hex(&b) != a.sha256 {
            return Err(io::Error::other(format!(
                "{} is not what was approved",
                f.display()
            )));
        }
        Ok(b)
    }

    /// Keeps the bytes of `req` as the approved ones.
    pub fn approve(
        &self,
        project: &str,
        file: &Path,
        req: &Request,
        caller_keys: Vec<String>,
    ) -> io::Result<Approval> {
        let a = Approval {
            project: project.into(),
            file: file.into(),
            sha256: sha256_hex(&req.bytes),
            approval_id: req.id(),
            caller_keys,
            at_unix: now(),
        };
        let copy = self.copy(&a.sha256);
        if let Some(d) = copy.parent() {
            std::fs::create_dir_all(d)?;
        }
        write(&copy, &req.bytes)?;
        self.record("approved", &a)?;
        write(
            &self.dir.join("current.json"),
            &serde_json::to_vec_pretty(&a)?,
        )?;
        Ok(a)
    }

    /// Nothing is approved any more. The copy and the history stay.
    pub fn withdraw(&self, a: &Approval) -> io::Result<()> {
        std::fs::remove_file(self.dir.join("current.json"))?;
        self.record("withdrawn", a)
    }

    fn record(&self, event: &str, a: &Approval) -> io::Result<()> {
        let line = serde_json::json!({
            "at_unix": now(), "event": event, "project": a.project, "approval_id": a.approval_id,
            "sha256": a.sha256, "file": a.file,
        });
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("history.jsonl"))?;
        writeln!(f, "{line}")
    }
}
