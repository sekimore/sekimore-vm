//! The zone VMs and their names: which there are, under which id the runtime keeps each one's disk,
//! sockets and logs, and the sizes each was given. The daemon's routes and the CLI (when no daemon
//! runs) both call these functions, so both give the same answers.
//!
//! ```text
//! <home>/state.sqlite3   the runtime's state (0600; WAL): table vms, and meta with the next id;
//!                        the host config's tables ([`crate::hostconfig`])
//! <disks>/z<id>/         a zone VM's disk and boot files, as vm/zone/ is the default one's
//! ```
//!
//! The default zone VM ([`DEFAULT_VM`]) is not in the table: it is there without being created,
//! with the folder `zone`, and its sizes are the settings' `[vm]`. An id is a number that is never
//! used twice, so a socket path stays short whatever the name, and a name (letter case, a device
//! name on Windows) never becomes a path. A rename changes the name only.
//!
//! Writes are transactions (`BEGIN IMMEDIATE`), so CLIs and the daemon may write at once. The table
//! refuses what would give two names one disk (`UNIQUE`, `CHECK`), and every read checks the rows
//! once more: the file is the person's, and a hand can change it past its checks. Later state (a
//! rename's record, a suspended VM's mark: [`crate::saves`]) goes into the same file, as new tables
//! and columns;
//! the queries name their columns, so a column added by a later version does not disturb.

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use sekimore_vm_api::{CreateVm, Destroyed, VmState, ZoneVm, ZoneVms, DEFAULT_VM};

use crate::config::Paths;
use crate::sizes;

/// The schema this version makes (`PRAGMA user_version`), and the newest it reads. It goes up only
/// for a change that an older version would read wrong. Tables that are only added do not raise it:
/// they go in [`ADDED`], and an older version, which knows nothing of them, still reads the file, so
/// going back to it (docs: upgrade) keeps working.
const SCHEMA: i64 = 1;
/// Tables added after the first schema, each made where it is missing (`CREATE TABLE IF NOT
/// EXISTS`) whenever the file is opened. A later version appends, never changes one.
const ADDED: [&str; 2] = [crate::hostconfig::TABLES, crate::saves::TABLE];
/// Names nobody can create: the gw VM's and the default zone VM's.
const RESERVED: [&str; 2] = ["gw", DEFAULT_VM];
/// How long a write waits for another one (another CLI, the daemon) to end.
const BUSY: Duration = Duration::from_secs(10);
/// The first id: `z2`, beside the default `zone`.
const FIRST_ID: i64 = 2;

const TABLES: &str = "
CREATE TABLE meta (
    key TEXT PRIMARY KEY NOT NULL,
    value INTEGER NOT NULL
) STRICT;
CREATE TABLE vms (
    name TEXT NOT NULL UNIQUE CHECK (
        length(name) BETWEEN 1 AND 64 AND name NOT GLOB '*[^a-z0-9-]*'
        AND substr(name, 1, 1) <> '-' AND name NOT IN ('gw', 'zone')),
    id INTEGER NOT NULL UNIQUE CHECK (id >= 2),
    memory_mib INTEGER CHECK (memory_mib > 0),
    cpus INTEGER CHECK (cpus > 0),
    disk_mib INTEGER CHECK (disk_mib > 0),
    created INTEGER NOT NULL
) STRICT;
INSERT INTO meta (key, value) VALUES ('next_id', 2);
";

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

/// A zone VM's name: `a-z 0-9 -`, 64 at most, not starting with `-` (as a project's name).
pub fn valid_name(n: &str) -> bool {
    crate::folders::valid_name(n)
}

pub(crate) fn file(paths: &Paths) -> std::path::PathBuf {
    paths.home.join("state.sqlite3")
}

fn failed(paths: &Paths) -> impl Fn(rusqlite::Error) -> VmsError + '_ {
    move |e| VmsError::Failed(format!("{}: {e}", file(paths).display()))
}

/// One row, as it was read.
#[derive(Clone)]
struct Row {
    name: String,
    id: i64,
    memory_mib: Option<u64>,
    cpus: Option<u32>,
    disk_mib: Option<u64>,
}

/// The folder of a zone VM's disk: never anything but `z` and a number from 2.
fn folder(id: i64) -> String {
    format!("z{id}")
}

/// Opens the state, making it (and the home) when `make`; `None` when it is not there and not to
/// be made. A newer schema is refused, not written.
pub(crate) fn open(paths: &Paths, make: bool) -> Result<Option<Connection>, VmsError> {
    let f = file(paths);
    let io_failed = |e: io::Error| VmsError::Failed(format!("{}: {e}", f.display()));
    if !make && !f.exists() {
        return Ok(None);
    }
    if make {
        if cfg!(unix) {
            crate::sys::private_dir(&paths.home).map_err(io_failed)?;
        } else {
            fs::create_dir_all(&paths.home).map_err(io_failed)?;
        }
        // made 0600 before SQLite opens it; its -wal and -shm files take the same mode
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .open(&f)
                .map_err(io_failed)?;
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | if make {
            OpenFlags::SQLITE_OPEN_CREATE
        } else {
            OpenFlags::empty()
        };
    let c = Connection::open_with_flags(&f, flags).map_err(failed(paths))?;
    c.busy_timeout(BUSY).map_err(failed(paths))?;
    // SQLite does not wait on its own for this one: another connection may be making the file
    let end = std::time::Instant::now() + BUSY;
    loop {
        match c.pragma_update(None, "journal_mode", "WAL") {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy
                    && std::time::Instant::now() < end =>
            {
                std::thread::sleep(Duration::from_millis(20))
            }
            r => break r.map_err(failed(paths))?,
        }
    }
    c.pragma_update(None, "foreign_keys", true)
        .map_err(failed(paths))?;
    let v: i64 = c
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(failed(paths))?;
    if v > SCHEMA {
        return Err(VmsError::Failed(format!(
            "{}: written by a newer sekimore-vm (schema {v}): use that one",
            f.display()
        )));
    }
    let mut c = c;
    if v < SCHEMA {
        if !make {
            // nothing was ever written: as no file
            return Ok(None);
        }
        let t = c
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed(paths))?;
        // another one may have made it while this one waited
        let v: i64 = t
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(failed(paths))?;
        if v < SCHEMA {
            t.execute_batch(TABLES).map_err(failed(paths))?;
            t.pragma_update(None, "user_version", SCHEMA)
                .map_err(failed(paths))?;
        }
        t.commit().map_err(failed(paths))?;
    }
    // a file of a version before them gets them, also from a reader; where they are this writes
    // nothing
    for added in ADDED {
        c.execute_batch(added).map_err(failed(paths))?;
    }
    Ok(Some(c))
}

/// Every row, checked once more, and the next id. The table's checks hold for what this program
/// writes; a file changed by hand past them (or with them off) is refused whole, before an id
/// can name another VM's disk.
fn rows(paths: &Paths, c: &Connection) -> Result<(Vec<Row>, i64), VmsError> {
    let broken = |why: String| {
        Err(VmsError::Failed(format!(
            "{}: {why}: nothing is changed; put it right by hand",
            file(paths).display()
        )))
    };
    let next: Option<i64> = c
        .query_row("SELECT value FROM meta WHERE key = 'next_id'", [], |r| {
            r.get(0)
        })
        .optional()
        .map_err(failed(paths))?;
    let Some(next) = next else {
        return broken("no next id".into());
    };
    let mut q = c
        .prepare("SELECT name, id, memory_mib, cpus, disk_mib FROM vms ORDER BY name")
        .map_err(failed(paths))?;
    let read = q
        .query_map([], |r| {
            Ok(Row {
                name: r.get(0)?,
                id: r.get(1)?,
                memory_mib: r.get::<_, Option<i64>>(2)?.map(|v| v as u64),
                cpus: r.get(3)?,
                disk_mib: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
            })
        })
        .map_err(failed(paths))?;
    let mut out: Vec<Row> = Vec::new();
    for r in read {
        let r = r.map_err(failed(paths))?;
        if !valid_name(&r.name) || RESERVED.contains(&r.name.as_str()) {
            return broken(format!("{:?} is not a name this program gave", r.name));
        }
        // the table's CHECK keeps them above 0; past it, a negative one would read as huge
        if [r.memory_mib, r.disk_mib]
            .iter()
            .flatten()
            .any(|v| *v > i64::MAX as u64)
            || r.cpus == Some(0)
        {
            return broken(format!("{} has a size that is not one", r.name));
        }
        if r.id < FIRST_ID {
            return broken(format!(
                "{} has the id {}, which this program did not give",
                r.name, r.id
            ));
        }
        if let Some(o) = out.iter().find(|o| o.id == r.id || o.name == r.name) {
            return broken(format!("{} and {} share a name or an id", o.name, r.name));
        }
        if r.id >= next {
            return broken(format!(
                "the id of {} is not below the next id ({next})",
                r.name
            ));
        }
        out.push(r);
    }
    if next < FIRST_ID {
        return broken(format!("the next id is {next}, below the first"));
    }
    Ok((out, next))
}

/// A size as SQLite keeps it (a signed integer).
fn mib(v: Option<u64>) -> Result<Option<i64>, VmsError> {
    v.map(|v| i64::try_from(v).map_err(|_| VmsError::Invalid(format!("{v} MiB: not a size"))))
        .transpose()
}

fn zone_vm(paths: &Paths, name: &str, folder: &str, state: VmState) -> ZoneVm {
    let disk = paths.disk(folder);
    ZoneVm {
        name: name.into(),
        default: folder == DEFAULT_VM,
        state,
        memory_mib: None,
        cpus: None,
        disk_mib: None,
        disk_made: disk.is_file(),
        disk: disk.display().to_string(),
    }
}

fn row_vm(paths: &Paths, r: &Row) -> ZoneVm {
    ZoneVm {
        memory_mib: r.memory_mib,
        cpus: r.cpus,
        disk_mib: r.disk_mib,
        ..zone_vm(paths, &r.name, &folder(r.id), VmState::Stopped)
    }
}

/// A named zone VM as a start needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    /// Its folder of disks, and the name of its sockets and logs: `z<id>`.
    pub id: String,
    pub memory_mib: Option<u64>,
    pub cpus: Option<u32>,
    pub disk_mib: Option<u64>,
}

/// The named zone VM `name`: 404 when there is none.
pub fn find(paths: &Paths, name: &str) -> Result<Found, VmsError> {
    let missing = || VmsError::Missing(format!("{name}: no zone VM of that name"));
    if !valid_name(name) || RESERVED.contains(&name) {
        return Err(missing());
    }
    let Some(c) = open(paths, false)? else {
        return Err(missing());
    };
    let (rows, _) = rows(paths, &c)?;
    let r = rows
        .into_iter()
        .find(|r| r.name == name)
        .ok_or_else(missing)?;
    Ok(Found {
        id: folder(r.id),
        name: r.name,
        memory_mib: r.memory_mib,
        cpus: r.cpus,
        disk_mib: r.disk_mib,
    })
}

/// Every zone VM, the default one first and the others by name. `default` is the default one's
/// state, as the daemon knows it (stopped when none runs). A list makes no file.
pub fn list(paths: &Paths, default: VmState) -> Result<ZoneVms, VmsError> {
    list_with(paths, default, &|_| VmState::Stopped)
}

/// [`list`] with the state of each named one by its id (`z<id>`), as the daemon knows it.
pub fn list_with(
    paths: &Paths,
    default: VmState,
    state: &dyn Fn(&str) -> VmState,
) -> Result<ZoneVms, VmsError> {
    let rows = match open(paths, false)? {
        Some(c) => rows(paths, &c)?.0,
        None => Vec::new(),
    };
    let mut first = zone_vm(paths, DEFAULT_VM, DEFAULT_VM, default);
    // the settings' [vm]; what cannot be read there, `status` and `up` say
    if let Ok(s) = sizes::wanted(paths) {
        first.memory_mib = Some(s.memory_mib);
        first.cpus = Some(s.cpus);
        first.disk_mib = Some(s.disk_mib);
    }
    let mut vms = vec![first];
    vms.extend(rows.iter().map(|r| ZoneVm {
        state: state(&folder(r.id)),
        ..row_vm(paths, r)
    }));
    Ok(ZoneVms { vms })
}

/// Records a new zone VM. Its disk is made at its first start; the sizes it is given are checked
/// against this computer now.
pub fn create(paths: &Paths, c: &CreateVm) -> Result<ZoneVm, VmsError> {
    let n = &c.name;
    if !valid_name(n) {
        return Err(VmsError::Invalid(format!(
            "{n:?}: a name is a-z 0-9 -, 64 at most, not starting with -"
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
    let mut db = open(paths, true)?.ok_or_else(|| VmsError::Failed("no state".into()))?;
    let t = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(failed(paths))?;
    let (rows, id) = rows(paths, &t)?;
    if rows.iter().any(|r| r.name == *n) {
        return Err(VmsError::Conflict(format!("{n} is there already")));
    }
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    t.execute(
        "INSERT INTO vms (name, id, memory_mib, cpus, disk_mib, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![n, id, mib(c.memory_mib)?, c.cpus, mib(c.disk_mib)?, created],
    )
    .map_err(failed(paths))?;
    t.execute(
        "UPDATE meta SET value = ?1 WHERE key = 'next_id'",
        params![id + 1],
    )
    .map_err(failed(paths))?;
    t.commit().map_err(failed(paths))?;
    Ok(row_vm(
        paths,
        &Row {
            name: n.clone(),
            id,
            memory_mib: c.memory_mib,
            cpus: c.cpus,
            disk_mib: c.disk_mib,
        },
    ))
}

/// Gives a zone VM that does not run another name. Only the name changes: its disk, sockets and
/// logs are kept under its id, so nothing on the disk moves and nothing can be left half-moved.
/// The caller checks that it does not run (the daemon knows; without one none runs).
pub fn rename(paths: &Paths, old: &str, new: &str) -> Result<ZoneVm, VmsError> {
    if old == DEFAULT_VM {
        return Err(VmsError::Conflict(format!(
            "{old} is the default zone VM: this version does not rename it"
        )));
    }
    let missing = || VmsError::Missing(format!("{old}: no zone VM of that name"));
    if !valid_name(old) {
        return Err(VmsError::Missing(format!(
            "{old:?}: no zone VM of that name"
        )));
    }
    if !valid_name(new) {
        return Err(VmsError::Invalid(format!(
            "{new:?}: a name is a-z 0-9 -, 64 at most, not starting with -"
        )));
    }
    if RESERVED.contains(&new) {
        return Err(VmsError::Invalid(format!(
            "{new}: that name is the runtime's own"
        )));
    }
    let Some(mut db) = open(paths, false)? else {
        return Err(missing());
    };
    let t = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(failed(paths))?;
    let (rows, _) = rows(paths, &t)?;
    let Some(r) = rows.iter().find(|r| r.name == old) else {
        return Err(missing());
    };
    if old == new {
        return Ok(row_vm(paths, r));
    }
    if rows.iter().any(|r| r.name == new) {
        return Err(VmsError::Conflict(format!(
            "{new} is there already: nothing changed"
        )));
    }
    t.execute(
        "UPDATE vms SET name = ?1 WHERE name = ?2",
        params![new, old],
    )
    .map_err(failed(paths))?;
    t.commit().map_err(failed(paths))?;
    Ok(row_vm(
        paths,
        &Row {
            name: new.into(),
            ..r.clone()
        },
    ))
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
    let missing = || VmsError::Missing(format!("{name}: no zone VM of that name"));
    if !valid_name(name) {
        return Err(VmsError::Missing(format!(
            "{name:?}: no zone VM of that name"
        )));
    }
    let Some(mut db) = open(paths, false)? else {
        return Err(missing());
    };
    // the files go while no other write can give the name or the id to another VM
    let t = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(failed(paths))?;
    let (rows, _) = rows(paths, &t)?;
    let Some(r) = rows.iter().find(|r| r.name == name) else {
        return Err(missing());
    };
    let id = folder(r.id);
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
    t.execute("DELETE FROM vms WHERE name = ?1", params![name])
        .map_err(failed(paths))?;
    t.commit().map_err(failed(paths))?;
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

    fn home() -> (TestDir, Paths) {
        let d = TestDir::new();
        let p = paths(&d.join("state"));
        (d, p)
    }

    /// The state as a person's hand would change it: past the table's checks.
    fn by_hand(p: &Paths, sql: &str) {
        let c = Connection::open(file(p)).unwrap();
        c.pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        c.execute_batch(sql).unwrap();
    }

    fn next_id(p: &Paths) -> i64 {
        let c = Connection::open(file(p)).unwrap();
        c.query_row("SELECT value FROM meta WHERE key = 'next_id'", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn ids_are_never_used_twice() {
        let (_d, p) = home();
        assert_eq!(
            create(&p, &named("a")).unwrap().disk,
            p.disk("z2").display().to_string()
        );
        destroy(&p, "a").unwrap();
        let again = create(&p, &named("a")).unwrap();
        assert_eq!(again.disk, p.disk("z3").display().to_string());
        assert_eq!(next_id(&p), 4);
    }

    #[cfg(unix)]
    #[test]
    fn the_state_is_the_users_alone() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, p) = home();
        create(&p, &named("a")).unwrap();
        let mode = |f: &Path| fs::metadata(f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file(&p)), 0o600);
        assert_eq!(mode(&p.home), 0o700);
    }

    #[test]
    fn a_name_is_never_a_path() {
        let (_d, p) = home();
        for n in [
            "",
            "../x",
            "A",
            "con.",
            "-a",
            "a b",
            "gw",
            "zone",
            "é",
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
    fn the_table_itself_refuses_what_could_share_a_disk() {
        let (_d, p) = home();
        create(&p, &named("a")).unwrap();
        let c = Connection::open(file(&p)).unwrap();
        for sql in [
            "INSERT INTO vms (name, id, created) VALUES ('b', 2, 0)",
            "INSERT INTO vms (name, id, created) VALUES ('a', 9, 0)",
            "INSERT INTO vms (name, id, created) VALUES ('c', 1, 0)",
            "INSERT INTO vms (name, id, created) VALUES ('zone', 9, 0)",
            "INSERT INTO vms (name, id, created) VALUES ('B', 9, 0)",
            "INSERT INTO vms (name, id, created) VALUES ('x', 'z9', 0)",
            "INSERT INTO vms (name, id, created, memory_mib) VALUES ('y', 9, 0, 0)",
        ] {
            assert!(c.execute(sql, []).is_err(), "{sql}");
        }
    }

    #[test]
    fn destroy_removes_the_folder_and_the_logs() {
        let (_d, p) = home();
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
        let (_d, p) = home();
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

    /// A state changed by hand: destroy must not take another VM's disk for this one's.
    #[test]
    fn a_state_whose_ids_do_not_add_up_deletes_nothing() {
        for (what, sql) in [
            (
                "an id below the first",
                "UPDATE vms SET id = 1 WHERE name = 'x'",
            ),
            (
                "a name not given",
                "UPDATE vms SET name = 'X' WHERE name = 'y'",
            ),
            (
                "a reserved name",
                "UPDATE vms SET name = 'zone' WHERE name = 'y'",
            ),
            // the next create would get the disk of y
            (
                "next not above the ids",
                "UPDATE meta SET value = 3 WHERE key = 'next_id'",
            ),
            (
                "next below the first",
                "UPDATE meta SET value = 1 WHERE key = 'next_id'",
            ),
            ("no next", "DELETE FROM meta"),
        ] {
            let (_d, p) = home();
            create(&p, &named("x")).unwrap();
            create(&p, &named("y")).unwrap();
            for d in ["zone", "z2", "z3"] {
                fs::create_dir_all(p.disks.join(d)).unwrap();
            }
            by_hand(&p, sql);
            assert_eq!(destroy(&p, "x").unwrap_err().code(), 500, "{what}");
            assert_eq!(create(&p, &named("new")).unwrap_err().code(), 500, "{what}");
            assert_eq!(
                list(&p, VmState::Stopped).unwrap_err().code(),
                500,
                "{what}"
            );
            for d in ["zone", "z2", "z3"] {
                assert!(p.disks.join(d).exists(), "{what}: {d}");
            }
        }
    }

    #[test]
    fn a_name_put_in_by_hand_is_not_printed() {
        let (_d, p) = home();
        create(&p, &named("x")).unwrap();
        by_hand(
            &p,
            "UPDATE vms SET name = char(27) || '[2J' WHERE name = 'x'",
        );
        let e = list(&p, VmState::Stopped).unwrap_err();
        assert_eq!(e.code(), 500);
        assert!(!e.message().contains('\u{1b}'), "{e}");
    }

    #[test]
    fn a_column_a_later_version_added_is_kept() {
        let (_d, p) = home();
        create(&p, &named("a")).unwrap();
        by_hand(
            &p,
            "ALTER TABLE vms ADD COLUMN label TEXT; UPDATE vms SET label = 'kept';",
        );
        create(&p, &named("b")).unwrap();
        assert_eq!(list(&p, VmState::Stopped).unwrap().vms.len(), 3);
        let c = Connection::open(file(&p)).unwrap();
        let l: String = c
            .query_row("SELECT label FROM vms WHERE name = 'a'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(l, "kept");
    }

    #[test]
    fn a_newer_schema_is_not_written() {
        let (_d, p) = home();
        create(&p, &named("a")).unwrap();
        by_hand(&p, &format!("PRAGMA user_version = {}", SCHEMA + 1));
        assert_eq!(create(&p, &named("b")).unwrap_err().code(), 500);
        assert!(list(&p, VmState::Stopped)
            .unwrap_err()
            .message()
            .contains("newer"));
        let c = Connection::open(file(&p)).unwrap();
        let n: i64 = c
            .query_row("SELECT count(*) FROM vms", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    /// The file of a version before the saved states: it gets the table and keeps the schema, so
    /// that version still reads it.
    #[test]
    fn a_table_added_later_keeps_the_schema() {
        let (_d, p) = home();
        create(&p, &named("a")).unwrap();
        by_hand(&p, "DROP TABLE saves");
        let names = |p: &Paths| {
            let l = list(p, VmState::Stopped).unwrap();
            l.vms.into_iter().map(|v| v.name).collect::<Vec<_>>()
        };
        let tables = || {
            let c = Connection::open(file(&p)).unwrap();
            let v: i64 = c
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            let n: i64 = c
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'saves'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            (v, n)
        };
        assert_eq!(tables(), (1, 0));
        assert_eq!(names(&p), ["zone", "a"]);
        assert_eq!(crate::saves::read(&p, "zone").unwrap(), None);
        assert_eq!(tables(), (1, 1));
        create(&p, &named("b")).unwrap();
        assert_eq!(names(&p), ["zone", "a", "b"]);
        assert_eq!(tables(), (1, 1));
    }

    /// A file as the version before the host config made it: its VMs are listed, also by a reader,
    /// and it gets the added tables without a new schema, so that version still reads it.
    #[test]
    fn a_file_of_before_gets_the_added_tables_and_keeps_its_schema() {
        let (_d, p) = home();
        let f = file(&p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        let c = Connection::open(&f).unwrap();
        c.execute_batch(TABLES).unwrap();
        c.execute_batch(
            "INSERT INTO vms (name, id, created) VALUES ('old', 2, 0);
             UPDATE meta SET value = 3 WHERE key = 'next_id'; PRAGMA user_version = 1;",
        )
        .unwrap();
        drop(c);
        let names = |l: ZoneVms| l.vms.into_iter().map(|v| v.name).collect::<Vec<_>>();
        assert_eq!(names(list(&p, VmState::Stopped).unwrap()), ["zone", "old"]);
        let c = Connection::open(&f).unwrap();
        let v: i64 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, 1);
        let n: i64 = c
            .query_row("SELECT count(*) FROM config", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        assert!(create(&p, &named("b")).unwrap().disk.contains("z3"));
    }

    #[test]
    fn rename_keeps_the_disk_and_the_id() {
        let (_d, p) = home();
        create(&p, &named("shop")).unwrap();
        create(&p, &named("other")).unwrap();
        fs::create_dir_all(p.disks.join("z2")).unwrap();
        fs::write(p.disk("z2"), b"x").unwrap();
        let v = rename(&p, "shop", "store").unwrap();
        assert_eq!(v.name, "store");
        assert_eq!(v.disk, p.disk("z2").display().to_string());
        assert!(v.disk_made);
        let names: Vec<String> = list(&p, VmState::Stopped)
            .unwrap()
            .vms
            .into_iter()
            .map(|v| v.name)
            .collect();
        assert_eq!(names, ["zone", "other", "store"]);
        // the next create does not get its id
        assert!(create(&p, &named("shop")).unwrap().disk.contains("z4"));
    }

    #[test]
    fn rename_refuses_and_changes_nothing() {
        let (_d, p) = home();
        create(&p, &named("a")).unwrap();
        create(&p, &named("b")).unwrap();
        for (old, new, code) in [
            ("a", "b", 409),
            ("a", "zone", 400),
            ("a", "gw", 400),
            ("a", "Bad_Name", 400),
            ("a", "-a", 400),
            ("nope", "c", 404),
            ("zone", "c", 409),
            ("../a", "c", 404),
        ] {
            assert_eq!(
                rename(&p, old, new).unwrap_err().code(),
                code,
                "{old} -> {new}"
            );
        }
        let names: Vec<String> = list(&p, VmState::Stopped)
            .unwrap()
            .vms
            .into_iter()
            .map(|v| v.name)
            .collect();
        assert_eq!(names, ["zone", "a", "b"]);
        assert_eq!(rename(&p, "a", "a").unwrap().name, "a");
    }

    /// Several CLIs and the daemon at once: each its own id, none lost.
    #[test]
    fn creates_at_once_get_ids_of_their_own() {
        let (_d, p) = home();
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let p = p.clone();
                std::thread::spawn(move || create(&p, &named(&format!("vm{i}"))).unwrap().disk)
            })
            .collect();
        let disks: std::collections::HashSet<String> =
            threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(disks.len(), 8);
        assert_eq!(list(&p, VmState::Stopped).unwrap().vms.len(), 9);
        assert_eq!(next_id(&p), 10);
    }
}
