//! A zone VM's saved state: what `suspend` writes and the next `up` restores (Issue #204).
//!
//! ```text
//! <disks>/<vm>/machine-id          the VM's machine identifier (vfkit keeps it; a restore needs it)
//! <disks>/<vm>/saved/              open to the user only
//!   state.vzvmsave                 the zone VM's memory and devices, as the VMM saved them
//!   writing.vzvmsave, restoring.vzvmsave
//!                                  the same while it is written, and once it is taken to restore
//! <home>/state.sqlite3, saves      one row per saved VM: when, how large, and what it is bound to
//! ```
//!
//! Only a zone VM is saved: the gw VM keeps the person's tokens in memory only, and they never go to
//! a disk. A state is used once: `up` takes it away before it restores it, and any boot of the VM
//! from its disk discards it. It is bound to the VMM build, the image's kernel, the VM's memory and
//! CPUs, the disk as it was after the save, the host's OS and this program's version; a state whose
//! binding differs is not restored (restoring memory onto a disk that has moved on would break its
//! file system), and the VM boots from its disk instead.

use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::config::Paths;

/// The step of the state's schema that adds this table ([`crate::vms`]).
pub(crate) const TABLE: &str = "
CREATE TABLE IF NOT EXISTS saves (
    vm TEXT PRIMARY KEY NOT NULL CHECK (vm = 'zone' OR vm GLOB 'z[0-9]*'),
    saved INTEGER NOT NULL,
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    binding TEXT NOT NULL
) STRICT;
";

/// The free space a save needs beyond the VM's memory, in MiB.
pub const MARGIN_MIB: u64 = 512;

/// What a saved state is bound to. Any difference at the restore and it is not used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    /// The sha256 of the VMM build that saved it.
    pub vmm_sha256: String,
    /// The sha256 of the image's boot.json (its kernel and initrd), or `uefi`.
    pub boot: String,
    pub memory_mib: u64,
    pub cpus: u32,
    /// The VM's disk after the save.
    pub disk: Disk,
    /// The host's OS and its version.
    pub os: String,
    /// sekimore-vm's version.
    pub program: String,
}

/// A disk file as it stands: a write, a copy over it or a new size changes one of these. The
/// change time also catches a modified time set back by hand (`touch -r`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    pub len: u64,
    pub modified_secs: u64,
    pub modified_nanos: u32,
    #[serde(default)]
    pub changed_secs: i64,
    #[serde(default)]
    pub changed_nanos: i64,
    pub id: u64,
}

/// One saved state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The VM's folder (`zone`, `z<id>`).
    pub vm: String,
    /// When it was saved, Unix time.
    pub at: u64,
    pub bytes: u64,
    pub binding: Binding,
}

fn ctx(p: &Path) -> impl Fn(io::Error) -> String + '_ {
    move |e| format!("{}: {e}", p.display())
}

/// The folder of a VM's saved state, open to the user only.
pub fn dir(paths: &Paths, vm: &str) -> PathBuf {
    paths.disks.join(vm).join("saved")
}

/// The saved state itself.
pub fn file(paths: &Paths, vm: &str) -> PathBuf {
    dir(paths, vm).join("state.vzvmsave")
}

/// Where the VMM writes it; it becomes [`file`] once it is whole. Every name keeps vz's
/// `.vzvmsave`, as the spike's did: with another one vz refused the save ("permission denied").
pub fn writing(paths: &Paths, vm: &str) -> PathBuf {
    dir(paths, vm).join("writing.vzvmsave")
}

/// Where it is while it is restored.
pub fn restoring(paths: &Paths, vm: &str) -> PathBuf {
    dir(paths, vm).join("restoring.vzvmsave")
}

/// The VM's machine identifier, kept across its starts.
pub fn machine_id(paths: &Paths, vm: &str) -> PathBuf {
    paths.disks.join(vm).join("machine-id")
}

/// Makes the folder for a save, open to the user only, without what an earlier save left half-way.
pub fn prepare(paths: &Paths, vm: &str) -> Result<PathBuf, String> {
    let d = dir(paths, vm);
    #[cfg(unix)]
    crate::sys::private_dir(&d).map_err(ctx(&d))?;
    #[cfg(not(unix))]
    std::fs::create_dir_all(&d).map_err(ctx(&d))?;
    let w = writing(paths, vm);
    remove_any(&w).map_err(ctx(&w))?;
    Ok(w)
}

/// Removes a file or a folder (the VMM may write either); not there is fine.
pub fn remove_any(p: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(p),
        Ok(_) => std::fs::remove_file(p),
    }
}

/// The bytes of a file, or of the files in a folder.
fn bytes_of(p: &Path) -> io::Result<u64> {
    let m = std::fs::symlink_metadata(p)?;
    if !m.is_dir() {
        return Ok(m.len());
    }
    let mut n = 0;
    for e in std::fs::read_dir(p)? {
        n += bytes_of(&e?.path())?;
    }
    Ok(n)
}

/// Only the user may read it: the zone VM's memory has what the containers had in theirs.
fn private(p: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::symlink_metadata(p)?;
        let mode = if m.is_dir() { 0o700 } else { 0o600 };
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))?;
        if m.is_dir() {
            for e in std::fs::read_dir(p)? {
                private(&e?.path())?;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = p;
    Ok(())
}

pub fn disk(p: &Path) -> io::Result<Disk> {
    let m = std::fs::metadata(p)?;
    let t = m
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    #[cfg(unix)]
    let (id, changed_secs, changed_nanos) = {
        use std::os::unix::fs::MetadataExt;
        (m.ino(), m.ctime(), m.ctime_nsec())
    };
    #[cfg(not(unix))]
    let (id, changed_secs, changed_nanos) = (0, 0, 0);
    Ok(Disk {
        len: m.len(),
        modified_secs: t.as_secs(),
        modified_nanos: t.subsec_nanos(),
        changed_secs,
        changed_nanos,
        id,
    })
}

/// The image's kernel and initrd, as its boot.json pins them; `uefi` without one.
pub fn boot(dir: &Path) -> Result<String, String> {
    let m = dir.join(sekimore_vm_vmm::boot::MANIFEST);
    match std::fs::File::open(&m) {
        Ok(mut f) => sekimore_vm_vmm::pin::sha256_hex(&mut f).map_err(|e| e.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok("uefi".into()),
        Err(e) => Err(ctx(&m)(e)),
    }
}

/// The host's OS and its version: a save from another macOS may not be restored.
pub fn os() -> String {
    let (cmd, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("sysctl", &["-n", "kern.osproductversion"])
    } else if cfg!(unix) {
        ("uname", &["-r"])
    } else {
        return std::env::consts::OS.into();
    };
    let v = std::process::Command::new(cmd)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    format!("{} {v}", std::env::consts::OS).trim().to_string()
}

/// What a state saved now, or restored now, is bound to.
pub fn binding(
    paths: &Paths,
    vm: &str,
    vmm_sha256: &str,
    memory_mib: u64,
    cpus: u32,
) -> Result<Binding, String> {
    let d = paths.disk(vm);
    Ok(Binding {
        vmm_sha256: vmm_sha256.into(),
        boot: boot(&paths.boot(vm))?,
        memory_mib,
        cpus,
        disk: disk(&d).map_err(ctx(&d))?,
        os: os(),
        program: env!("CARGO_PKG_VERSION").into(),
    })
}

/// Why a state bound to `saved` cannot be restored as things are `now`, or `None`.
pub fn mismatch(saved: &Binding, now: &Binding) -> Option<String> {
    if saved.vmm_sha256 != now.vmm_sha256 {
        return Some("the VMM changed since the save".into());
    }
    if saved.boot != now.boot {
        return Some("the image's kernel changed since the save".into());
    }
    if (saved.memory_mib, saved.cpus) != (now.memory_mib, now.cpus) {
        return Some(format!(
            "the settings ask for {} MiB and {} CPUs, it was saved with {} MiB and {}",
            now.memory_mib, now.cpus, saved.memory_mib, saved.cpus
        ));
    }
    if saved.disk != now.disk {
        return Some("its disk changed since the save".into());
    }
    if saved.os != now.os {
        return Some(format!("the OS changed since the save ({} then)", saved.os));
    }
    if saved.program != now.program {
        return Some(format!(
            "sekimore-vm changed since the save ({} then)",
            saved.program
        ));
    }
    None
}

fn sql(paths: &Paths) -> impl Fn(rusqlite::Error) -> String + '_ {
    move |e| format!("{}: {e}", paths.home.join("state.sqlite3").display())
}

/// The state to read, when it has this table.
fn with_table(paths: &Paths) -> Result<Option<rusqlite::Connection>, String> {
    let Some(c) = crate::vms::open(paths, false).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let has: Option<i64> = c
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'saves'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql(paths))?;
    Ok(has.map(|_| c))
}

/// The VM's saved state, when there is one: its row and its file. Makes no file.
pub fn read(paths: &Paths, vm: &str) -> Result<Option<Saved>, String> {
    let Some(c) = with_table(paths)? else {
        return Ok(None);
    };
    let row: Option<(i64, i64, String)> = c
        .query_row(
            "SELECT saved, bytes, binding FROM saves WHERE vm = ?1",
            params![vm],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(sql(paths))?;
    let Some((at, bytes, binding)) = row else {
        return Ok(None);
    };
    // a row without its file is no save; a hand may have removed it
    if !file(paths, vm).exists() {
        return Ok(None);
    }
    let binding: Binding = serde_json::from_str(&binding)
        .map_err(|e| format!("the saved state of {vm}: its record: {e}"))?;
    Ok(Some(Saved {
        vm: vm.into(),
        at: at.max(0) as u64,
        bytes: bytes.max(0) as u64,
        binding,
    }))
}

/// Keeps what the VMM wrote at [`writing`] as the VM's saved state, user-only.
pub fn keep(paths: &Paths, vm: &str, at: u64, binding: &Binding) -> Result<Saved, String> {
    let (w, f) = (writing(paths, vm), file(paths, vm));
    private(&w).map_err(ctx(&w))?;
    let bytes = bytes_of(&w).map_err(ctx(&w))?;
    remove_any(&f).map_err(ctx(&f))?;
    std::fs::rename(&w, &f).map_err(ctx(&f))?;
    let s = Saved {
        vm: vm.into(),
        at,
        bytes,
        binding: binding.clone(),
    };
    let r = (|| {
        let c = crate::vms::open(paths, true)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no state file".to_string())?;
        let b = serde_json::to_string(binding).map_err(|e| e.to_string())?;
        c.execute(
            "INSERT OR REPLACE INTO saves (vm, saved, bytes, binding) VALUES (?1, ?2, ?3, ?4)",
            params![vm, at as i64, bytes as i64, b],
        )
        .map_err(sql(paths))?;
        Ok::<_, String>(())
    })();
    if let Err(e) = r {
        let _ = remove_any(&f);
        return Err(e);
    }
    Ok(s)
}

/// Takes the saved state away to restore it: it is used once, whatever the restore does.
pub fn take(paths: &Paths, vm: &str) -> Result<PathBuf, String> {
    let (f, r) = (file(paths, vm), restoring(paths, vm));
    remove_any(&r).map_err(ctx(&r))?;
    std::fs::rename(&f, &r).map_err(ctx(&f))?;
    delete_row(paths, vm)?;
    Ok(r)
}

fn delete_row(paths: &Paths, vm: &str) -> Result<(), String> {
    if let Some(c) = with_table(paths)? {
        c.execute("DELETE FROM saves WHERE vm = ?1", params![vm])
            .map_err(sql(paths))?;
    }
    Ok(())
}

/// Discards the VM's saved state and whatever a save or a restore left of one.
pub fn forget(paths: &Paths, vm: &str) -> Result<(), String> {
    delete_row(paths, vm)?;
    for p in [file(paths, vm), writing(paths, vm), restoring(paths, vm)] {
        remove_any(&p).map_err(ctx(&p))?;
    }
    Ok(())
}

/// Unix time now.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sekimore_vm_sync::testdir::TestDir;

    fn home() -> (TestDir, Paths) {
        let d = TestDir::new();
        let h = d.join("h");
        let p = Paths::from_lookup(|k| (k == "SEKIMORE_VM_HOME").then(|| h.clone())).unwrap();
        std::fs::create_dir_all(p.disks.join("zone")).unwrap();
        std::fs::write(p.disk("zone"), b"disk").unwrap();
        (d, p)
    }

    fn bound(p: &Paths) -> Binding {
        binding(p, "zone", "ab", 2048, 2).unwrap()
    }

    #[test]
    fn a_save_is_kept_private_read_taken_once_and_forgotten() {
        let (_d, p) = home();
        assert_eq!(read(&p, "zone").unwrap(), None);
        // a read makes no state file
        assert!(!p.home.join("state.sqlite3").exists());
        let w = prepare(&p, "zone").unwrap();
        std::fs::write(&w, b"saved memory").unwrap();
        let b = bound(&p);
        let s = keep(&p, "zone", 1_800_000_000, &b).unwrap();
        assert_eq!((s.bytes, s.at), (12, 1_800_000_000));
        assert_eq!(read(&p, "zone").unwrap(), Some(s));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file(&p, "zone")), 0o600);
            assert_eq!(mode(&dir(&p, "zone")), 0o700);
        }
        // taken: no save any more, the file only where the restore reads it
        let r = take(&p, "zone").unwrap();
        assert_eq!(std::fs::read(&r).unwrap(), b"saved memory");
        assert_eq!(read(&p, "zone").unwrap(), None);
        assert!(take(&p, "zone").is_err());
        forget(&p, "zone").unwrap();
        assert!(!r.exists());
        // a row whose file a hand removed is no save
        std::fs::write(prepare(&p, "zone").unwrap(), b"x").unwrap();
        keep(&p, "zone", 1, &b).unwrap();
        std::fs::remove_file(file(&p, "zone")).unwrap();
        assert_eq!(read(&p, "zone").unwrap(), None);
    }

    #[test]
    fn a_state_whose_binding_differs_says_why() {
        let (_d, p) = home();
        let b = bound(&p);
        assert_eq!(mismatch(&b, &bound(&p)), None);
        let other = |f: &dyn Fn(&mut Binding)| {
            let mut n = b.clone();
            f(&mut n);
            mismatch(&b, &n).unwrap()
        };
        assert!(other(&|n| n.vmm_sha256 = "cd".into()).contains("VMM"));
        assert!(other(&|n| n.boot = "0f".repeat(32)).contains("kernel"));
        assert!(other(&|n| n.memory_mib = 4096).contains("4096 MiB"));
        assert!(other(&|n| n.os = "macos 27.0".into()).contains("OS"));
        assert!(other(&|n| n.program = "9.9.9".into()).contains("sekimore-vm"));
        // the disk written after the save
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(p.disk("zone"), b"disk, written to").unwrap();
        assert!(mismatch(&b, &bound(&p)).unwrap().contains("disk"));
    }

    /// A disk written to, of the same length, with its modified time put back: the change time
    /// still tells.
    #[cfg(unix)]
    #[test]
    fn a_disk_whose_modified_time_was_put_back_differs() {
        let (_d, p) = home();
        let b = bound(&p);
        let then = std::fs::metadata(p.disk("zone"))
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(p.disk("zone"), b"DISK").unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(p.disk("zone"))
            .unwrap();
        f.set_modified(then).unwrap();
        drop(f);
        let now = bound(&p);
        assert_eq!(
            (
                now.disk.len,
                now.disk.modified_secs,
                now.disk.modified_nanos
            ),
            (b.disk.len, b.disk.modified_secs, b.disk.modified_nanos)
        );
        assert!(mismatch(&b, &now).unwrap().contains("disk"));
    }
}
