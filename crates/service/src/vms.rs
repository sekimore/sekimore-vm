//! The zone VMs and their names: which there are, under which id the runtime keeps each one's disk,
//! sockets and logs, and the sizes each was given. The daemon's routes and the CLI (when no daemon
//! runs) both call these functions, so both give the same answers.
//!
//! ```text
//! <home>/vms.json   {"format": 1, "next": 3, "vms": [{"name": "shop", "id": "z2", "memory_mib": 8192}]}
//! <home>/vms.lock   held while the file is read and replaced
//! <disks>/<id>/     the zone VM's disk and boot files, as vm/zone/ is the default one's
//! ```
//!
//! The default zone VM ([`DEFAULT_VM`]) is not in the file: it is there without being created, with
//! the id `zone`, and its sizes are the settings' `[vm]`. An id is short and never used twice, so a
//! socket path stays short whatever the name, and a name (letter case, a device name on Windows)
//! never becomes a path. A rename changes the name only.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use sekimore_vm_api::{CreateVm, Destroyed, VmState, ZoneVm, ZoneVms, DEFAULT_VM};
use serde::{Deserialize, Serialize};

use crate::config::Paths;
use crate::sizes;

/// The format of `vms.json` this version writes, and the newest it reads.
const FORMAT: u32 = 1;
/// Names nobody can create: the gw VM's and the default zone VM's.
const RESERVED: [&str; 2] = ["gw", DEFAULT_VM];

/// Why a request about zone VMs is not done. Each says it in a sentence for a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmsError {
    /// A name or size that cannot be taken.
    Invalid(String),
    /// No zone VM of that name.
    Missing(String),
    /// The name is taken, or the zone VM runs.
    Conflict(String),
    /// Something on the disk did not work; what stays is named.
    Failed(String),
}

impl VmsError {
    /// The HTTP status of its answer.
    pub fn code(&self) -> u16 {
        match self {
            VmsError::Invalid(_) => 400,
            VmsError::Missing(_) => 404,
            VmsError::Conflict(_) => 409,
            VmsError::Failed(_) => 500,
        }
    }
    pub fn message(&self) -> &str {
        match self {
            VmsError::Invalid(m)
            | VmsError::Missing(m)
            | VmsError::Conflict(m)
            | VmsError::Failed(m) => m,
        }
    }
}

impl std::fmt::Display for VmsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    name: String,
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memory_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disk_mib: Option<u64>,
    /// What a later version of the same format wrote: kept as it is when the file is written again.
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Registry {
    format: u32,
    /// The number of the next id: ids are never used twice.
    next: u64,
    vms: Vec<Entry>,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry {
            format: FORMAT,
            next: 2,
            vms: Vec::new(),
            other: Default::default(),
        }
    }
}

/// A zone VM's name: `a-z 0-9 -`, 64 at most, not starting with `-` (as a project's name).
pub fn valid_name(n: &str) -> bool {
    crate::folders::valid_name(n)
}

/// An id this module gave: `z` and a number. Anything else in the file is not deleted.
fn valid_id(id: &str) -> bool {
    id.strip_prefix('z').is_some_and(|n| {
        !n.is_empty() && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit())
    })
}

/// The number of an id this module gave.
fn id_number(id: &str) -> Option<u64> {
    valid_id(id).then(|| id[1..].parse().ok()).flatten()
}

fn file(paths: &Paths) -> PathBuf {
    paths.home.join("vms.json")
}

/// Holds the lock on the registry while it lives.
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn lock(paths: &Paths) -> Result<Locked, VmsError> {
    let failed = |e: io::Error| VmsError::Failed(format!("{}: {e}", paths.home.display()));
    if cfg!(unix) {
        crate::sys::private_dir(&paths.home).map_err(failed)?;
    } else {
        fs::create_dir_all(&paths.home).map_err(failed)?;
    }
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.home.join("vms.lock"))
        .map_err(failed)?;
    f.lock().map_err(failed)?;
    Ok(Locked(f))
}

fn read(paths: &Paths) -> Result<Registry, VmsError> {
    let f = file(paths);
    let bytes = match fs::read(&f) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Registry::default()),
        Err(e) => return Err(VmsError::Failed(format!("{}: {e}", f.display()))),
    };
    let r: Registry = serde_json::from_slice(&bytes)
        .map_err(|e| VmsError::Failed(format!("{}: {e}", f.display())))?;
    if r.format > FORMAT {
        return Err(VmsError::Failed(format!(
            "{}: written by a newer sekimore-vm (format {}): use that one",
            f.display(),
            r.format
        )));
    }
    // a name is printed as it is, and an id names the folder that destroy deletes: a file edited
    // by hand that could have two names on one disk, or a new one on an old disk, is not taken
    let broken = |why: String| {
        Err(VmsError::Failed(format!(
            "{}: {why}: nothing is changed; put it right by hand",
            f.display()
        )))
    };
    let mut names = std::collections::HashSet::new();
    let mut ids = std::collections::HashSet::new();
    for e in &r.vms {
        if !valid_name(&e.name) {
            return broken(format!("{:?} is not a name this program gave", e.name));
        }
        let Some(n) = id_number(&e.id) else {
            return broken(format!(
                "{} has the id {:?}, which this program did not give",
                e.name, e.id
            ));
        };
        if !names.insert(e.name.as_str()) {
            return broken(format!("{} is in it twice", e.name));
        }
        if !ids.insert(n) {
            return broken(format!("the id {} is in it twice", e.id));
        }
        if n >= r.next {
            return broken(format!("the id {} is not below next ({})", e.id, r.next));
        }
    }
    if r.next < 2 {
        return broken(format!("next is {}, below the first id", r.next));
    }
    Ok(r)
}

fn write(paths: &Paths, r: &Registry) -> Result<(), VmsError> {
    let f = file(paths);
    let tmp = f.with_extension("json.new");
    let failed = |e: io::Error| VmsError::Failed(format!("{}: {e}", f.display()));
    let body = serde_json::to_vec_pretty(r).map_err(|e| VmsError::Failed(e.to_string()))?;
    let mut t = File::create(&tmp).map_err(failed)?;
    t.write_all(&body)
        .and_then(|_| t.sync_all())
        .map_err(failed)?;
    drop(t);
    replace(&tmp, &f).map_err(failed)?;
    // the rename itself on the disk, too (Unix; Windows has no handle for a folder to flush)
    #[cfg(unix)]
    File::open(&paths.home)
        .and_then(|d| d.sync_all())
        .map_err(failed)?;
    Ok(())
}

/// `rename`, tried again for a moment on Windows while another program (a virus scanner, an
/// indexer) has the file open without sharing it.
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match fs::rename(from, to) {
            Err(e) if cfg!(windows) && tries < 20 && sharing(&e) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

/// ERROR_ACCESS_DENIED and ERROR_SHARING_VIOLATION.
fn sharing(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(5 | 32))
}

fn zone_vm(paths: &Paths, name: &str, id: &str, state: VmState) -> ZoneVm {
    let disk = paths.disk(id);
    ZoneVm {
        name: name.into(),
        default: id == DEFAULT_VM,
        state,
        memory_mib: None,
        cpus: None,
        disk_mib: None,
        disk_made: disk.is_file(),
        disk: disk.display().to_string(),
    }
}

/// Every zone VM, the default one first and the others by name. `default` is the default one's
/// state, as the daemon knows it (stopped when none runs). None of the others runs yet.
pub fn list(paths: &Paths, default: VmState) -> Result<ZoneVms, VmsError> {
    // no lock: the file is only ever replaced whole, and a list makes no folder
    let r = read(paths)?;
    let mut first = zone_vm(paths, DEFAULT_VM, DEFAULT_VM, default);
    // the settings' [vm]; what cannot be read there, `status` and `up` say
    if let Ok(s) = sizes::wanted(paths) {
        first.memory_mib = Some(s.memory_mib);
        first.cpus = Some(s.cpus);
        first.disk_mib = Some(s.disk_mib);
    }
    let mut vms = vec![first];
    let mut rest: Vec<ZoneVm> = r
        .vms
        .iter()
        .map(|e| ZoneVm {
            memory_mib: e.memory_mib,
            cpus: e.cpus,
            disk_mib: e.disk_mib,
            ..zone_vm(paths, &e.name, &e.id, VmState::Stopped)
        })
        .collect();
    rest.sort_by(|a, b| a.name.cmp(&b.name));
    vms.extend(rest);
    Ok(ZoneVms { vms })
}

/// Records a new zone VM. Its disk is made at its first start; the sizes it is given are checked
/// against this computer now.
pub fn create(paths: &Paths, c: &CreateVm) -> Result<ZoneVm, VmsError> {
    let n = &c.name;
    if !valid_name(n) {
        return Err(VmsError::Invalid(format!(
            "{:?}: a name is a-z 0-9 -, 64 at most, not starting with -",
            n
        )));
    }
    if RESERVED.contains(&n.as_str()) {
        return Err(VmsError::Invalid(format!(
            "{n}: that name is the runtime's own"
        )));
    }
    if c.memory_mib.is_some() || c.cpus.is_some() || c.disk_mib.is_some() {
        // that this computer cannot be measured is not the caller's mistake
        let computer = crate::sys::computer(&paths.disks)
            .map_err(|e| VmsError::Failed(format!("this computer's size: {e}")))?;
        sizes::check_new(&computer, c.memory_mib, c.cpus, c.disk_mib).map_err(VmsError::Invalid)?;
    }
    let _l = lock(paths)?;
    let mut r = read(paths)?;
    if r.vms.iter().any(|e| e.name == *n) {
        return Err(VmsError::Conflict(format!("{n} is there already")));
    }
    let id = format!("z{}", r.next);
    let e = Entry {
        name: n.clone(),
        id: id.clone(),
        memory_mib: c.memory_mib,
        cpus: c.cpus,
        disk_mib: c.disk_mib,
        other: Default::default(),
    };
    r.next += 1;
    r.vms.push(e);
    write(paths, &r)?;
    Ok(ZoneVm {
        memory_mib: c.memory_mib,
        cpus: c.cpus,
        disk_mib: c.disk_mib,
        ..zone_vm(paths, n, &id, VmState::Stopped)
    })
}

/// Removes `p` if it is there; what stays, with why.
fn remove(p: &Path, removed: &mut Vec<String>) -> Result<(), String> {
    let r = match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => fs::remove_dir_all(p),
        Ok(_) => fs::remove_file(p),
    };
    match r {
        Ok(()) => {
            removed.push(p.display().to_string());
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{} stays: {e}", p.display())),
    }
}

/// Deletes a zone VM that does not run: its folder of disks and its logs, then its name. When
/// something stays, the name stays too, and the next call finishes the job.
pub fn destroy(paths: &Paths, name: &str) -> Result<Destroyed, VmsError> {
    if name == DEFAULT_VM {
        return Err(VmsError::Conflict(format!(
            "{name} is the default zone VM: this version does not delete it"
        )));
    }
    if !valid_name(name) {
        return Err(VmsError::Missing(format!(
            "{name:?}: no zone VM of that name"
        )));
    }
    let _l = lock(paths)?;
    let mut r = read(paths)?;
    let Some(i) = r.vms.iter().position(|e| e.name == name) else {
        return Err(VmsError::Missing(format!(
            "{name}: no zone VM of that name"
        )));
    };
    let id = r.vms[i].id.clone();
    if !valid_id(&id) {
        return Err(VmsError::Failed(format!(
            "{}: {name} has the id {id:?}, which this program did not give: nothing is deleted",
            file(paths).display()
        )));
    }
    let mut removed = Vec::new();
    let mut stays = Vec::new();
    let log = |name: String| paths.log_dir().join(name);
    let logs = [
        paths.console(&id),
        log(format!("{id}-com1-old.log")),
        log(format!("{id}-com1-new.log")),
        paths.vmm_log(&id).with_extension("out"),
        paths.vmm_log(&id).with_extension("err"),
    ];
    for p in std::iter::once(paths.disks.join(&id)).chain(logs) {
        if let Err(e) = remove(&p, &mut removed) {
            stays.push(e);
        }
    }
    if !stays.is_empty() {
        return Err(VmsError::Failed(format!(
            "{}. {name} is still listed: run destroy again",
            stays.join("; ")
        )));
    }
    r.vms.remove(i);
    write(paths, &r)?;
    Ok(Destroyed {
        name: name.into(),
        removed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sekimore_vm_sync::testdir::TestDir;

    fn paths(home: &Path) -> Paths {
        fs::create_dir_all(home).unwrap();
        let h = home.to_path_buf();
        Paths::from_lookup(|k| match k {
            "SEKIMORE_VM_HOME" => Some(h.clone()),
            "SEKIMORE_VM_CONFIG" => Some(h.join("config.toml")),
            "HOME" | "USERPROFILE" => Some(h.join("user")),
            _ => None,
        })
        .unwrap()
    }

    fn named(name: &str) -> CreateVm {
        CreateVm {
            name: name.into(),
            ..Default::default()
        }
    }

    fn home() -> TestDir {
        TestDir::new()
    }

    #[test]
    fn ids_are_never_used_twice() {
        let h = home();
        let p = paths(&h.join("state"));
        assert_eq!(
            create(&p, &named("a")).unwrap().disk,
            p.disk("z2").display().to_string()
        );
        destroy(&p, "a").unwrap();
        create(&p, &named("a")).unwrap();
        let r = read(&p).unwrap();
        assert_eq!(r.vms[0].id, "z3");
        assert_eq!(r.next, 4);
    }

    #[test]
    fn a_name_is_never_a_path() {
        let h = home();
        let p = paths(&h.join("state"));
        for n in [
            "",
            "../x",
            "A",
            "con.",
            "-a",
            "a b",
            "gw",
            "zone",
            &"a".repeat(65),
        ] {
            assert!(
                matches!(create(&p, &named(n)), Err(VmsError::Invalid(_))),
                "{n:?}"
            );
        }
        assert!(!file(&p).exists());
    }

    #[test]
    fn destroy_removes_the_folder_and_the_logs() {
        let h = home();
        let p = paths(&h.join("state"));
        create(&p, &named("shop")).unwrap();
        fs::create_dir_all(p.disks.join("z2")).unwrap();
        fs::write(p.disk("z2"), b"x").unwrap();
        fs::create_dir_all(p.log_dir()).unwrap();
        fs::write(p.console("z2"), b"x").unwrap();
        assert!(list(&p, VmState::Stopped).unwrap().vms[1].disk_made);
        let d = destroy(&p, "shop").unwrap();
        assert_eq!(d.removed.len(), 2, "{:?}", d.removed);
        assert!(!p.disks.join("z2").exists() && !p.console("z2").exists());
        // the default one's are not touched
        assert_eq!(destroy(&p, "zone").unwrap_err().code(), 409);
    }

    /// What stays is named, the name stays listed, and the next destroy finishes the job.
    #[cfg(unix)]
    #[test]
    fn a_destroy_cut_short_is_finished_by_the_next() {
        use std::os::unix::fs::PermissionsExt;
        let h = home();
        let p = paths(&h.join("state"));
        create(&p, &named("shop")).unwrap();
        let inner = p.disks.join("z2").join("boot");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("vmlinuz"), b"k").unwrap();
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o500)).unwrap();
        // root may delete it all the same: then there is nothing to see here
        if fs::remove_file(inner.join("vmlinuz")).is_ok() {
            return;
        }
        let e = destroy(&p, "shop").unwrap_err();
        assert_eq!(e.code(), 500);
        assert!(
            e.message().contains("stays") && e.message().contains("run destroy again"),
            "{e}"
        );
        assert_eq!(list(&p, VmState::Stopped).unwrap().vms.len(), 2);
        fs::set_permissions(&inner, fs::Permissions::from_mode(0o700)).unwrap();
        destroy(&p, "shop").unwrap();
        assert!(!p.disks.join("z2").exists());
        assert_eq!(list(&p, VmState::Stopped).unwrap().vms.len(), 1);
    }

    /// A file put together by hand: destroy must not take another VM's disk for this one's.
    #[test]
    fn a_file_whose_ids_do_not_add_up_deletes_nothing() {
        let h = home();
        let p = paths(&h.join("state"));
        for d in ["zone", "z2", "z3"] {
            fs::create_dir_all(p.disks.join(d)).unwrap();
        }
        let entry = |name: &str, id: &str| format!(r#"{{"name": "{name}", "id": "{id}"}}"#);
        let cases = [
            ("an id not given", 4, vec![entry("x", "zone")]),
            ("a path as id", 4, vec![entry("x", "z2/../zone")]),
            ("z0", 4, vec![entry("x", "z0")]),
            ("z", 4, vec![entry("x", "z")]),
            ("z02", 4, vec![entry("x", "z02")]),
            (
                "one disk, two names",
                4,
                vec![entry("x", "z2"), entry("y", "z2")],
            ),
            (
                "one name twice",
                4,
                vec![entry("x", "z2"), entry("x", "z3")],
            ),
            // the next create would get the disk of y
            (
                "next not above the ids",
                3,
                vec![entry("x", "z2"), entry("y", "z3")],
            ),
            ("next below the first", 1, vec![]),
        ];
        for (what, next, vms) in cases {
            let body = format!(
                r#"{{"format": 1, "next": {next}, "vms": [{}]}}"#,
                vms.join(",")
            );
            fs::write(file(&p), &body).unwrap();
            assert_eq!(destroy(&p, "x").unwrap_err().code(), 500, "{what}");
            assert_eq!(create(&p, &named("new")).unwrap_err().code(), 500, "{what}");
            assert_eq!(
                list(&p, VmState::Stopped).unwrap_err().code(),
                500,
                "{what}"
            );
            assert_eq!(fs::read_to_string(file(&p)).unwrap(), body, "{what}");
        }
        for d in ["zone", "z2", "z3"] {
            assert!(p.disks.join(d).exists(), "{d}");
        }
    }

    #[test]
    fn what_a_later_version_wrote_stays() {
        let h = home();
        let p = paths(&h.join("state"));
        let body = r#"{"format": 1, "next": 3, "later": [1],
            "vms": [{"name": "a", "id": "z2", "label": "kept"}]}"#;
        fs::write(file(&p), body).unwrap();
        create(&p, &named("b")).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&fs::read(file(&p)).unwrap()).unwrap();
        assert_eq!(v["later"], serde_json::json!([1]));
        assert_eq!(v["vms"][0]["label"], "kept");
        assert_eq!(v["vms"][1]["id"], "z3");
    }

    #[test]
    fn creates_at_once_get_ids_of_their_own() {
        let h = home();
        let p = paths(&h.join("state"));
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let p = p.clone();
                std::thread::spawn(move || create(&p, &named(&format!("vm{i}"))).unwrap().disk)
            })
            .collect();
        let disks: std::collections::HashSet<String> =
            threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(disks.len(), 8);
        let r = read(&p).unwrap();
        assert_eq!((r.vms.len(), r.next), (8, 10));
    }

    #[test]
    fn a_name_edited_in_is_not_printed() {
        let h = home();
        let p = paths(&h.join("state"));
        let bad = "\u{1b}[2J";
        let name = serde_json::to_string(bad).unwrap();
        let body =
            format!(r#"{{"format": 1, "next": 3, "vms": [{{"name": {name}, "id": "z2"}}]}}"#);
        fs::write(file(&p), body).unwrap();
        let e = list(&p, VmState::Stopped).unwrap_err();
        assert_eq!(e.code(), 500);
        assert!(!e.message().contains('\u{1b}'), "{e}");
    }

    #[test]
    fn a_newer_format_is_not_overwritten() {
        let h = home();
        let p = paths(&h.join("state"));
        fs::write(file(&p), br#"{"format": 2, "next": 9, "vms": []}"#).unwrap();
        assert_eq!(create(&p, &named("a")).unwrap_err().code(), 500);
        assert!(fs::read_to_string(file(&p))
            .unwrap()
            .contains("\"format\": 2"));
    }
}
