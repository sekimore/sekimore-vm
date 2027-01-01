//! What a person approved, kept on the host in a folder of its own that no VM reaches.
//!
//! ```text
//! <folder>/
//!   key                          the approval key (32 bytes, open to the user only)
//!   current.json                 the approval that is to be in force: [`Approval`]
//!   approved/<sha256>/config.yml the approved copies, byte for byte what was shown
//!   trusted/<sha256>/Dockerfile   the approved trusted Dockerfiles, by their own hash
//!   history.jsonl                every approval and withdrawal, one line each
//! ```

use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// What sekimore-gw reads at most.
pub const REQUEST_MAX: usize = 256 * 1024;

/// A line of the history read at most: a line has a project's name, a version and a path.
pub const LINE_MAX: usize = 64 * 1024;

/// Approvals of a project kept from the history, the last ones.
pub const HISTORY_KEPT: usize = 64;

/// What [`Store::approvals`] read.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct History {
    /// Oldest first.
    pub approvals: Vec<Approved>,
    /// Lines passed over.
    pub unreadable: usize,
    /// A line passed over after the last of `approvals`: another approval may have come after it.
    pub unreadable_at_end: bool,
}

/// One approval in the history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approved {
    pub at_unix: u64,
    pub sha256: String,
    /// A line passed over since the approval of the project before it (or since the start): which
    /// version came before this one is not known.
    pub after_unreadable: bool,
}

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

/// A file a zone may be able to write: only a plain file is read, nothing is waited for, and
/// neither the file nor its `.sekimore` folder may be a link (on Windows also a junction, which
/// anybody can make). Links further up are the person's: they gave the path. At most `max` bytes.
pub(crate) fn read_plain(file: &Path, max: usize) -> io::Result<Vec<u8>> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    if std::fs::symlink_metadata(file)?.is_symlink() {
        return Err(io::Error::other("a link, not a file"));
    }
    if let Some(d) = file.parent().filter(|d| d.ends_with(".sekimore")) {
        if std::fs::symlink_metadata(d)?.is_symlink() {
            return Err(io::Error::other("its folder is a link"));
        }
    }
    let f = o.open(file)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::other("not a plain file"));
    }
    let mut bytes = Vec::new();
    f.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(io::Error::other(format!("over {max} bytes")));
    }
    Ok(bytes)
}

impl Request {
    /// A zone may be able to write there: read as [`read_plain`] reads.
    pub fn read(file: &Path) -> io::Result<Request> {
        read_plain(file, REQUEST_MAX).map(|bytes| Request { bytes })
    }

    /// The version: the whole hash of the content. It is what is compared, always; a part of it
    /// ([`short`]) is only for the eye, as two files with the same few digits are soon made.
    pub fn version(&self) -> String {
        sha256_hex(&self.bytes)
    }
}

/// A version as it is shown.
pub fn short(version: &str) -> String {
    version.chars().take(12).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub project: String,
    /// The project's file, where a newer request is looked for.
    pub file: PathBuf,
    /// The version approved, and the approval id the gateway is given.
    pub sha256: String,
    /// The keys of the file the gateway was told are not its own.
    pub caller_keys: Vec<String>,
    /// What the person's settings kept closed then (`Settings::limits`).
    pub limits: Vec<String>,
    pub at_unix: u64,
    /// The sha256 of the trusted Dockerfile approved with the rules, whose copy `build trusted`
    /// builds from. None: trusted is the image's own container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_dockerfile: Option<String>,
}

pub struct Store {
    dir: PathBuf,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A new file for this user only. What is there under that name (a run that was cut off left it, or
/// it is a link) is removed, never followed.
pub(crate) fn create_private(file: &Path) -> io::Result<std::fs::File> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(file)
}

/// Whole or not at all, and there after a power cut.
pub(crate) fn write(file: &Path, b: &[u8]) -> io::Result<()> {
    let tmp = file.with_extension("new");
    let mut f = create_private(&tmp)?;
    f.write_all(b)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, file)?;
    sync_folder(file)
}

/// The names in the folder of `file` as they are now, on the disk. Windows has no such call.
fn sync_folder(file: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(d) = file.parent() {
        std::fs::File::open(d)?.sync_all()?;
    }
    let _ = file;
    Ok(())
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

    fn dockerfile_copy(&self, sha256: &str) -> PathBuf {
        self.dir.join("trusted").join(sha256).join("Dockerfile")
    }

    /// The approved trusted Dockerfile of `a`, if it still is what was approved: `None` when none
    /// was approved with it, `InvalidData` when the copy is not that version. Reads only.
    pub fn trusted_dockerfile(&self, a: &Approval) -> io::Result<Option<Vec<u8>>> {
        let Some(sha) = &a.trusted_dockerfile else {
            return Ok(None);
        };
        let f = self.dockerfile_copy(sha);
        let mut b = Vec::new();
        std::fs::File::open(&f)
            .and_then(|r| {
                r.take(crate::dockerfile::MAX as u64 + 1)
                    .read_to_end(&mut b)
            })
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", f.display())))?;
        if b.len() > crate::dockerfile::MAX || sha256_hex(&b) != *sha {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not what was approved", f.display()),
            ));
        }
        Ok(Some(b))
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
        self.copy_of(&a.sha256).map_err(|e| {
            let colon = if e.kind() == io::ErrorKind::InvalidData {
                ""
            } else {
                ":"
            };
            io::Error::new(e.kind(), format!("{}{colon} {e}", f.display()))
        })
    }

    /// The kept copy of `sha256`, if it still is that version: `InvalidData` when it is not, or is
    /// larger than any request. Reads only, and no more than that.
    pub fn copy_of(&self, sha256: &str) -> io::Result<Vec<u8>> {
        let mut b = Vec::new();
        std::fs::File::open(self.copy(sha256))?
            .take(REQUEST_MAX as u64 + 1)
            .read_to_end(&mut b)?;
        if b.len() > REQUEST_MAX || sha256_hex(&b) != sha256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "is not what was approved",
            ));
        }
        Ok(b)
    }

    /// The approvals of `project` in the history, oldest first: when, and which version; the same
    /// version again in a row, with no line passed over between, is one, and only the last
    /// [`HISTORY_KEPT`] are kept. A line that does not read (one cut off, or longer than
    /// [`LINE_MAX`]) is passed over and counted, of whichever project it was. Reads only, a line
    /// at a time, each bounded.
    pub fn approvals(&self, project: &str) -> History {
        #[derive(Deserialize)]
        struct Line {
            at_unix: u64,
            event: String,
            project: Option<String>,
            sha256: Option<String>,
        }
        let mut h = History::default();
        let Ok(f) = std::fs::File::open(self.dir.join("history.jsonl")) else {
            return h;
        };
        let mut r = io::BufReader::new(f);
        // a line passed over since the last approval kept
        let mut gap = false;
        loop {
            let mut l = Vec::new();
            let Ok(n) = (&mut r).take(LINE_MAX as u64 + 1).read_until(b'\n', &mut l) else {
                h.unreadable += 1;
                gap = true;
                break;
            };
            if n == 0 {
                break;
            }
            if l.len() > LINE_MAX {
                // the rest of it, a bounded piece at a time
                while !l.ends_with(b"\n") {
                    l.clear();
                    match (&mut r).take(LINE_MAX as u64).read_until(b'\n', &mut l) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                h.unreadable += 1;
                gap = true;
                continue;
            }
            if l.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let Ok(l) = serde_json::from_slice::<Line>(&l) else {
                h.unreadable += 1;
                gap = true;
                continue;
            };
            let Some(sha) = l.sha256 else { continue };
            if l.event != "approved" || l.project.as_deref() != Some(project) {
                continue;
            }
            // the same again, with nothing unknown between: one
            if !gap && h.approvals.last().is_some_and(|a| a.sha256 == sha) {
                continue;
            }
            h.approvals.push(Approved {
                at_unix: l.at_unix,
                sha256: sha,
                after_unreadable: gap,
            });
            gap = false;
            if h.approvals.len() > 2 * HISTORY_KEPT {
                h.approvals.drain(..HISTORY_KEPT);
            }
        }
        let over = h.approvals.len().saturating_sub(HISTORY_KEPT);
        h.approvals.drain(..over);
        h.unreadable_at_end = gap;
        h
    }

    /// Keeps the bytes of `req`, and of the trusted Dockerfile that was shown with it, as the
    /// approved ones.
    pub fn approve(
        &self,
        project: &str,
        file: &Path,
        req: &Request,
        dockerfile: Option<&[u8]>,
        caller_keys: Vec<String>,
        limits: Vec<String>,
    ) -> io::Result<Approval> {
        let a = Approval {
            project: project.into(),
            file: file.into(),
            sha256: sha256_hex(&req.bytes),
            caller_keys,
            limits,
            at_unix: now(),
            trusted_dockerfile: dockerfile.map(sha256_hex),
        };
        if let (Some(b), Some(sha)) = (dockerfile, &a.trusted_dockerfile) {
            let copy = self.dockerfile_copy(sha);
            if let Some(d) = copy.parent() {
                std::fs::create_dir_all(d)?;
            }
            write(&copy, b)?;
        }
        let copy = self.copy(&a.sha256);
        if let Some(d) = copy.parent() {
            std::fs::create_dir_all(d)?;
        }
        write(&copy, &req.bytes)?;
        self.record("approved", Some(&a))?;
        write(
            &self.dir.join("current.json"),
            &serde_json::to_vec_pretty(&a)?,
        )?;
        Ok(a)
    }

    /// Nothing is approved any more. The copy and the history stay. `a` is `None` when what was
    /// approved cannot be read.
    pub fn withdraw(&self, a: Option<&Approval>) -> io::Result<()> {
        let f = self.dir.join("current.json");
        std::fs::remove_file(&f)?;
        sync_folder(&f)?;
        self.record("withdrawn", a)
    }

    fn back_file(&self) -> PathBuf {
        self.dir.join("trusted-back")
    }

    /// Whether trusted is still to go back to the image's own container: a Dockerfile was approved,
    /// and no longer is, and the zone VM has not been told yet.
    pub fn trusted_back_due(&self) -> bool {
        self.back_file().exists()
    }

    pub fn set_trusted_back_due(&self, due: bool) -> io::Result<()> {
        match due {
            true => write(&self.back_file(), b""),
            false => match std::fs::remove_file(self.back_file()) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        }
    }

    /// Whether anything was ever approved here: only then can the gateway have rules from here.
    pub fn used(&self) -> bool {
        self.dir.join("history.jsonl").exists()
    }

    /// The key for signatures that `up` said is on, the last time any was: whether `key` is another.
    /// `None`: none is on.
    pub fn signing_is_new(&self, key: Option<&str>) -> io::Result<bool> {
        let f = self.dir.join("signing-told");
        let told = match std::fs::read_to_string(&f) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        if told.as_deref() == key {
            return Ok(false);
        }
        match key {
            Some(k) => write(&f, k.as_bytes())?,
            None => std::fs::remove_file(&f)?,
        }
        Ok(key.is_some())
    }

    fn record(&self, event: &str, a: Option<&Approval>) -> io::Result<()> {
        let mut line = serde_json::json!({
            "at_unix": now(), "event": event, "project": a.map(|a| &a.project),
            "sha256": a.map(|a| &a.sha256), "file": a.map(|a| &a.file),
        });
        if let Some(d) = a.and_then(|a| a.trusted_dockerfile.as_ref()) {
            line["trusted_dockerfile"] = d.as_str().into();
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("history.jsonl"))?;
        writeln!(f, "{line}")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_linked_file_or_sekimore_folder_is_not_read() {
        let d = std::env::temp_dir().join(format!("sva-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("real")).unwrap();
        std::fs::write(d.join("real/config.yml"), "x").unwrap();
        std::os::unix::fs::symlink("real", d.join(".sekimore")).unwrap();
        std::os::unix::fs::symlink("real/config.yml", d.join("l.yml")).unwrap();
        assert!(Request::read(&d.join("real/config.yml")).is_ok());
        assert!(Request::read(&d.join(".sekimore/config.yml")).is_err());
        assert!(Request::read(&d.join("l.yml")).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
