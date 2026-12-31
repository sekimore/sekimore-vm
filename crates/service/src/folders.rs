//! The folders of the host that are synced with a zone's: which ones (the person's settings), and
//! the sync of each while the zone VM runs. `crates/sync` does the work and takes the zone's side
//! for hostile; here it gets its folder, its own directory and a connection.
//!
//! ```toml
//! [projects.shop.folders.work]
//! host = "~/sekimore/shop"
//! vm = "/work/shop"                    # the zone's folder: /work, the default, or below it
//! options.exclude = ["logs"]           # names left out besides those that always are
//! options.history = "5G"               # of replaced and removed files; this is the default
//! ```

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sekimore_vm_api::{FolderAnswer, FolderChoice, FolderQuestion, FolderState, FolderStatus};
use sekimore_vm_proto::enter::{ToHost, ASK_SYNC};
use sekimore_vm_sync::host::{self as sync, Answer, Handle, Options, State};
use sekimore_vm_sync::names::{name_problem, path_problem, printable, Exclude};
use sekimore_vm_sync::wire::Link;
use serde::Deserialize;

use crate::config::Paths;
use crate::host::{tolerate_closed, Deadline};
use crate::sizes::parse_size;
use crate::sock::Stream;
use crate::sys;
use crate::term::one_line;

/// For the guest agent's first answer.
const START: Duration = Duration::from_secs(15);
/// Between attempts to open a folder that is not there or was refused.
const AGAIN: Duration = Duration::from_secs(5);
/// For the last edits to get over before the zone VM stops.
const LAST: Duration = Duration::from_secs(3);
/// For the sync's thread to end.
const END: Duration = Duration::from_secs(5);

/// The folder whose parts can be synced, and the name of the one that is all of it by default.
const WORK: (&str, &str) = ("work", "/work");

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    projects: BTreeMap<String, Project>,
}

#[derive(Deserialize)]
struct Project {
    #[serde(default)]
    folders: BTreeMap<String, Table>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    host: Option<String>,
    vm: Option<String>,
    driver: Option<String>,
    #[serde(default)]
    options: TableOptions,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct TableOptions {
    direction: Option<String>,
    history: Option<String>,
    #[serde(default)]
    exclude: Vec<String>,
}

/// One folder of the settings that has a place on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub project: String,
    pub name: String,
    pub host: PathBuf,
    /// The zone's folder, below /work; empty: /work itself.
    pub below: String,
    /// Names left out besides the default ones.
    pub exclude: Vec<String>,
    /// Bytes of replaced and removed files that are kept.
    pub history: u64,
    /// Why the settings cannot be followed.
    pub wrong: Option<String>,
}

impl Folder {
    /// The zone's folder, as the zone names it.
    pub fn vm(&self) -> String {
        match self.below.as_str() {
            "" => WORK.1.into(),
            b => format!("{}/{b}", WORK.1),
        }
    }
}

/// The part of the zone's folder `vm` below /work. The guest's side takes the same path once more,
/// and there follows no link on it.
fn below_work(vm: &str, exclude: &Exclude) -> Result<String, String> {
    let below = match vm.strip_prefix(WORK.1) {
        Some("" | "/") => return Ok(String::new()),
        Some(b) if b.starts_with('/') => b[1..].strip_suffix('/').unwrap_or(&b[1..]),
        _ => return Err(format!("{vm}: only /work and folders in it can be synced")),
    };
    if let Some(why) = path_problem(below) {
        return Err(format!("{vm}: {why}"));
    }
    match exclude.path(below) {
        true => Err(format!("{vm}: a name in it is one that is never synced")),
        false => Ok(below.to_owned()),
    }
}

/// A project's or a folder's name, as the glossary has it: safe as a directory's and on a screen.
pub fn valid_name(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && !p.starts_with('-')
        && p.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The folders of a settings file. No file is none.
pub fn settings(paths: &Paths) -> Result<Vec<Folder>, String> {
    let f = &paths.settings;
    let text = match std::fs::read_to_string(f) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", f.display())),
    };
    parse(&text, paths.user.as_deref()).map_err(|e| format!("{}: {}", f.display(), e.trim_end()))
}

pub fn parse(text: &str, user: Option<&Path>) -> Result<Vec<Folder>, String> {
    let file: File = toml::from_str(text).map_err(|e| crate::settings::mistake(text, &e))?;
    let mut out: Vec<Folder> = Vec::new();
    for (project, p) in file.projects {
        for (name, t) in p.folders {
            if !valid_name(&project) || !valid_name(&name) {
                return Err(format!(
                    "projects.{project:?}.folders.{name:?}: a name is a-z 0-9 -"
                ));
            }
            let Some(host) = &t.host else { continue };
            let mut wrong = Vec::new();
            let exclude = t.options.exclude;
            for n in &exclude {
                if name_problem(n).is_some() {
                    wrong.push(format!(
                        "exclude {n:?}: not a name; paths and patterns are not taken"
                    ));
                }
            }
            let mut names = Options::default().exclude;
            names.extend(exclude.iter().cloned());
            let below = match t.vm.as_deref().or((name == WORK.0).then_some(WORK.1)) {
                Some(vm) => below_work(vm, &Exclude::new(&names)),
                None => Err("the zone's folder is missing: vm = \"/work/...\"".into()),
            };
            if let Err(e) = &below {
                wrong.push(e.clone());
            } else if let Some(o) = out.iter().find(|o| o.wrong.is_none()) {
                wrong.push(format!(
                    "only one folder can be synced yet, and that is {}.{}",
                    o.project, o.name
                ));
            }
            if t.driver.as_deref().is_some_and(|d| d != "sync") {
                wrong.push("the only driver yet is sync".into());
            }
            if t.options
                .direction
                .as_deref()
                .is_some_and(|d| d != "two-way")
            {
                wrong.push("the only direction yet is two-way".into());
            }
            let history = match t.options.history.as_deref() {
                None => Ok(Options::default().history_max),
                Some(h) => parse_size("history", h).map(|mib| mib << 20),
            };
            if let Err(e) = &history {
                wrong.push(e.clone());
            }
            let host = match (host.strip_prefix('~'), user) {
                (Some(rest), Some(u)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
                    u.join(rest.trim_start_matches(['/', '\\']))
                }
                _ => PathBuf::from(host),
            };
            if !host.is_absolute() {
                wrong.push(format!("{} is not a full path", host.display()));
            }
            out.push(Folder {
                project: project.clone(),
                name,
                host,
                below: below.unwrap_or_default(),
                exclude,
                history: history.unwrap_or_default(),
                wrong: (!wrong.is_empty()).then(|| printable(&wrong.join("; "))),
            });
        }
    }
    Ok(out)
}

/// The settings with the folder's place on the host set, or taken out, and with its place in the
/// zone set, if one is given. Everything else stays as the person wrote it; where that is not
/// possible, it is an error.
pub fn set_places(
    text: &str,
    folder: (&str, &str),
    host: Option<&str>,
    vm: Option<&str>,
) -> Result<String, String> {
    let text = set(text, folder, "host", host)?;
    match vm {
        Some(_) => set(&text, folder, "vm", vm),
        None => Ok(text),
    }
}

fn set(
    text: &str,
    (project, name): (&str, &str),
    what: &str,
    value: Option<&str>,
) -> Result<String, String> {
    let by_hand = "this file is not one that can be changed here: edit it";
    let quoted = |h: &str| match h.contains(['\'', '\n', '\r']) {
        // a literal string: no escapes in it, so a Windows path stays as it is
        false => Ok(format!("{what} = '{h}'")),
        true => Err("a path with a quote or a line break in it".to_owned()),
    };
    let head = format!("[projects.{project}.folders.{name}]");
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let is_head = |l: &str| {
        let l: String = l
            .split('#')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        l == head
    };
    let key = |l: &str| l.split_once('=').is_some_and(|(k, _)| k.trim() == what);
    match lines.iter().position(|l| is_head(l)) {
        Some(at) => {
            let end = lines[at + 1..]
                .iter()
                .position(|l| l.trim_start().starts_with('['))
                .map_or(lines.len(), |n| at + 1 + n);
            let old = (at + 1..end).find(|i| key(&lines[*i]));
            match (old, value) {
                (Some(i), Some(h)) => lines[i] = quoted(h)?,
                (Some(i), None) => drop(lines.remove(i)),
                (None, Some(h)) => lines.insert(at + 1, quoted(h)?),
                (None, None) => {}
            }
        }
        None => {
            if let Some(h) = value {
                if lines.last().is_some_and(|l| !l.is_empty()) {
                    lines.push(String::new());
                }
                lines.push(head.clone());
                lines.push(quoted(h)?);
            }
        }
    }
    let new = lines.join("\n") + "\n";
    // the change is the one that was meant, and nothing else changed
    let all = |t: &str| toml::from_str::<toml::Table>(t).map_err(|e| e.to_string());
    let mut want = if text.trim().is_empty() {
        toml::Table::new()
    } else {
        all(text)?
    };
    let mut at = &mut want;
    if value.is_some() || lines.iter().any(|l| is_head(l)) {
        for k in ["projects", project, "folders", name] {
            at = at
                .entry(k)
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
                .ok_or(by_hand)?;
        }
        match value {
            Some(h) => at.insert(what.into(), h.into()),
            None => at.remove(what),
        };
    }
    if all(&new).ok().as_ref() != Some(&want) {
        return Err(by_hand.into());
    }
    Ok(new)
}

/// Opens a connection to the zone VM's control port.
pub type Opener = Arc<dyn Fn() -> Result<Stream, String> + Send + Sync>;

/// What a folder's thread and the others know of it.
#[derive(Default)]
struct Now {
    stop: bool,
    handle: Option<Handle>,
    /// Why there is no sync.
    refused: Option<String>,
}

type Shared = Arc<(Mutex<Now>, Condvar)>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Run {
    folder: Folder,
    now: Shared,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct All {
    runs: Vec<Run>,
    /// What is wrong with the settings as a whole.
    error: Option<String>,
}

/// The folders that are synced now.
pub struct Folders {
    paths: Paths,
    open: Opener,
    options: Options,
    all: Mutex<All>,
}

impl Folders {
    pub fn new(paths: Paths, open: Opener) -> Folders {
        Folders {
            paths,
            open,
            options: Options::default(),
            all: Mutex::default(),
        }
    }

    pub fn with_options(mut self, options: Options) -> Folders {
        self.options = options;
        self
    }

    /// Reads the settings, and starts and stops what is not as they say. A sync that failed is
    /// started again.
    pub fn start(&self) {
        let mut all = lock(&self.all);
        let want = match settings(&self.paths) {
            Ok(w) => w,
            Err(e) => {
                // what runs goes on: a slip in the file is no wish to stop
                all.error = Some(printable(&e));
                return;
            }
        };
        all.error = None;
        let (keep, go): (Vec<Run>, Vec<Run>) = std::mem::take(&mut all.runs)
            .into_iter()
            .partition(|r| want.contains(&r.folder) && !r.failed());
        stop(go);
        all.runs = keep;
        for f in want {
            if !all.runs.iter().any(|r| r.folder == f) {
                all.runs.push(self.run(f));
            }
        }
        all.runs.sort_by(|a, b| {
            (&a.folder.project, &a.folder.name).cmp(&(&b.folder.project, &b.folder.name))
        });
    }

    /// Lets what is under way get over, for a moment, and ends every sync. Before the zone VM
    /// stops.
    pub fn stop(&self) {
        let runs = std::mem::take(&mut lock(&self.all).runs);
        let end = Instant::now() + LAST;
        let busy = |r: &Run| {
            r.handle()
                .is_some_and(|h| h.status().state == State::Syncing)
        };
        while runs.iter().any(busy) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        stop(runs);
    }

    pub fn status(&self) -> Vec<FolderStatus> {
        let all = lock(&self.all);
        let mut v: Vec<FolderStatus> = all.runs.iter().map(Run::status).collect();
        if let Some(e) = &all.error {
            v.push(FolderStatus {
                state: FolderState::Refused,
                error: Some(e.clone()),
                ..FolderStatus::default()
            });
        }
        v
    }

    pub fn answer(&self, a: &FolderAnswer) -> Result<(), String> {
        let all = lock(&self.all);
        let r = all
            .runs
            .iter()
            .find(|r| (&r.folder.project, &r.folder.name) == (&a.project, &a.folder))
            .ok_or("no such folder is synced now")?;
        let h = r.handle().ok_or("it is not synced now")?;
        h.answer(
            &a.id,
            match a.answer {
                FolderChoice::Apply => Answer::Apply,
                FolderChoice::Restore => Answer::Restore,
            },
        )
    }

    fn run(&self, folder: Folder) -> Run {
        let now = Shared::default();
        if let Some(w) = &folder.wrong {
            lock(&now.0).refused = Some(w.clone());
            return Run {
                folder,
                now,
                thread: None,
            };
        }
        let (n, f, paths, open) = (
            now.clone(),
            folder.clone(),
            self.paths.clone(),
            self.open.clone(),
        );
        let mut options = Options {
            history_max: folder.history,
            vm: folder.below.clone(),
            ..self.options.clone()
        };
        options.exclude.extend(folder.exclude.iter().cloned());
        let thread = std::thread::Builder::new()
            .name("sync".into())
            .spawn(move || work(&n, &f, &paths, &open, &options));
        if let Err(e) = &thread {
            lock(&now.0).refused = Some(e.to_string());
        }
        Run {
            folder,
            now,
            thread: thread.ok(),
        }
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        stop(std::mem::take(&mut lock(&self.all).runs));
    }
}

/// Ends them; one that does not end in time ends by itself later.
fn stop(runs: Vec<Run>) {
    for r in &runs {
        let mut n = lock(&r.now.0);
        n.stop = true;
        if let Some(h) = &n.handle {
            h.stop();
        }
        r.now.1.notify_all();
    }
    let end = Instant::now() + END;
    for t in runs.into_iter().filter_map(|r| r.thread) {
        while !t.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// One folder until it is stopped.
fn work(now: &Shared, f: &Folder, paths: &Paths, open: &Opener, options: &Options) {
    loop {
        // at each start: a link may lead elsewhere now
        let opened = match paths.not_shareable(&f.host) {
            Some(why) => Err(format!("{} is not synced: {why}", f.host.display())),
            None => begin(f, paths, options).map_err(|e| e.to_string()),
        };
        let mut n = lock(&now.0);
        if n.stop {
            return;
        }
        match opened {
            Ok(mut folder) => {
                n.handle = Some(folder.handle());
                n.refused = None;
                drop(n);
                folder.run(&mut || connect(open));
                return;
            }
            Err(e) => {
                n.refused = Some(printable(&e));
                drop(now.1.wait_timeout_while(n, AGAIN, |n| !n.stop));
            }
        }
    }
}

fn begin(f: &Folder, paths: &Paths, options: &Options) -> io::Result<sync::Folder> {
    let dir = paths.sync_dir(&f.project, &f.name);
    sys::private_dir(&paths.home.join("sync"))?;
    let folder = sync::Folder::open(&f.host, &dir, options.clone())?;
    // what is open now, whatever the path led to a moment ago
    match paths.not_shareable(folder.path()) {
        Some(why) => Err(io::Error::other(format!(
            "{} is not synced: {why}",
            folder.path().display()
        ))),
        None => Ok(folder),
    }
}

fn connect(open: &Opener) -> io::Result<Link> {
    let other = |e: String| io::Error::other(e);
    let mut s = open().map_err(other)?;
    s.write_all(&ASK_SYNC)?;
    let mut answer = Deadline {
        s: &mut s,
        end: Instant::now() + START,
    };
    match ToHost::read(&mut answer) {
        Ok(Some(ToHost::Started)) => {}
        Ok(Some(ToHost::Failed(m))) => return Err(other(one_line(&m))),
        Ok(Some(_)) => {
            return Err(other(
                "the zone VM's image is too old for this: build it again".into(),
            ))
        }
        Ok(None) => return Err(other("the zone VM closed the connection".into())),
        Err(e) => return Err(other(e.to_string())),
    }
    tolerate_closed(s.set_read_timeout(None))?;
    tolerate_closed(s.set_write_timeout(None))?;
    let (reader, writer) = (s.try_clone()?, s.try_clone()?);
    Ok(Link {
        reader: Box::new(reader),
        writer: Box::new(writer),
        close: Box::new(move || drop(s.shutdown(Shutdown::Both))),
    })
}

impl Run {
    fn handle(&self) -> Option<Handle> {
        lock(&self.now.0).handle.clone()
    }

    fn failed(&self) -> bool {
        let n = lock(&self.now.0);
        n.refused.is_some()
            || n.handle
                .as_ref()
                .is_some_and(|h| h.status().state == State::Failed)
    }

    fn status(&self) -> FolderStatus {
        let at = FolderStatus {
            project: self.folder.project.clone(),
            name: self.folder.name.clone(),
            host: printable(&self.folder.host.display().to_string()),
            vm: self.folder.vm(),
            ..FolderStatus::default()
        };
        let (handle, refused) = {
            let n = lock(&self.now.0);
            (n.handle.clone(), n.refused.clone())
        };
        let Some(h) = handle else {
            return FolderStatus {
                state: match refused {
                    Some(_) => FolderState::Refused,
                    None => FolderState::Waiting,
                },
                error: refused,
                ..at
            };
        };
        let s = h.status();
        FolderStatus {
            state: match s.state {
                State::Waiting => FolderState::Waiting,
                State::Syncing => FolderState::Syncing,
                State::Synced => FolderState::Synced,
                State::Paused => FolderState::Paused,
                State::Failed => FolderState::Failed,
                State::Stopped => FolderState::Stopped,
            },
            error: s.error,
            synced: s.synced,
            pending: s.pending,
            question: s.question.map(|q| FolderQuestion {
                id: q.id,
                on_host: q.on_host,
                in_vm: q.in_vm,
                deleted: q.deleted,
                conflicts: q.conflicts,
                lately: q.lately,
                new_in_vm: q.new_in_vm,
                new_on_host: q.new_on_host,
                record_lost: q.record_lost,
                all_gone: q.all_gone,
                history_full: q.history_full,
                paths: q.paths,
            }),
            conflicts: s.conflicts,
            conflict_count: s.conflict_count,
            skipped: s.skipped,
            skipped_count: s.skipped_count,
            left_out: s.left_out,
            history: s.history,
            last_sync: s.last_sync,
            ..at
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            "C:\\Users\\u"
        } else {
            "/home/u"
        })
    }

    fn one(text: &str) -> Folder {
        let mut v = parse(text, Some(&at())).unwrap();
        assert_eq!(v.len(), 1);
        v.remove(0)
    }

    #[test]
    fn the_folder_of_a_project() {
        let f = one("[ceiling]\ndeny_domains = []\n[projects.shop]\ntrusted.add = [\"a.example\"]\n[projects.shop.folders.work]\nhost = \"~/shop\"\n");
        assert_eq!((f.project.as_str(), f.name.as_str()), ("shop", "work"));
        assert_eq!(f.host, at().join("shop"));
        assert_eq!((f.history, f.wrong), (5 << 30, None));
        let f = one("[projects.shop.folders.code]\nhost = '~/x'\nvm = '/work'\ndriver = 'sync'\noptions = { direction = 'two-way', history = '500 MiB' }");
        assert_eq!((f.history, f.wrong), (500 << 20, None));
        // without a place on the host nothing is synced
        assert!(parse("[projects.shop.folders.work]\n", None)
            .unwrap()
            .is_empty());
        assert!(parse("", None).unwrap().is_empty());
    }

    /// The path was fine when it was asked about, and leads elsewhere when it is opened.
    #[test]
    fn what_is_open_is_asked_about_again() {
        let d = sekimore_vm_sync::testdir::TestDir::new();
        std::fs::create_dir_all(d.join("u/.ssh")).unwrap();
        std::fs::create_dir_all(d.join("u/shop")).unwrap();
        let user = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let paths = Paths::from_lookup(|k| match k {
            "SEKIMORE_VM_HOME" => Some(d.join("state")),
            k => (k == user).then(|| d.join("u")),
        })
        .unwrap();
        std::fs::create_dir_all(&paths.home).unwrap();
        let mut f = one("[projects.shop.folders.work]\nhost = '/x'\n");
        for (at, why) in [("u/shop", None), ("u/.ssh", Some("keys"))] {
            f.host = d.join(at);
            let e = begin(&f, &paths, &Options::default()).err();
            let e = e.map(|e| e.to_string());
            assert_eq!(e.is_some(), why.is_some(), "{e:?}");
            assert!(e.unwrap_or_default().contains(why.unwrap_or("")), "{at}");
        }
    }

    /// The same file has how the person signs in to a forge: a mistake there is said by `up` and
    /// `login`, and does not end the sync. One in a folder is said here.
    #[test]
    fn a_forge_in_the_same_file_changes_nothing_for_a_folder() {
        let folder = "[projects.shop.folders.work]\nhost = \"~/shop\"\n";
        for forge in ["oauth_client_id = \"x\"", "client = 1"] {
            let f = one(&format!("[forges.\"ghes.example\"]\n{forge}\n{folder}"));
            assert_eq!((f.host, f.wrong), (at().join("shop"), None));
        }
        let e = parse(&format!("{folder}hots = 1\n[forges.\"a.example\"]\n"), None);
        assert!(e.unwrap_err().contains("hots"));
    }

    #[test]
    fn what_cannot_be_followed_is_said() {
        for (t, why) in [
            ("host = '~/x'\nvm = '/data'", "only /work"),
            ("host = '~/x'\nvm = '/workspace'", "only /work"),
            ("host = '~/x'\nvm = 'work/a'", "only /work"),
            ("host = '~/x'\nvm = '/work/../etc'", "invalid-name"),
            ("host = '~/x'\nvm = '/work/a/..'", "invalid-name"),
            ("host = '~/x'\nvm = '/work//a'", "invalid-path"),
            ("host = '~/x'\nvm = '/work/a//'", "invalid-name"),
            ("host = '~/x'\nvm = '/work/shop/.Git'", "never synced"),
            (
                "host = '~/x'\nvm = '/work/a/logs'\noptions = { exclude = ['Logs'] }",
                "never synced",
            ),
            (
                "host = '~/x'\noptions = { exclude = ['a/b'] }",
                "not a name",
            ),
            (
                "host = '~/x'\noptions = { exclude = ['*.log'] }",
                "not a name",
            ),
            ("host = '~/x'\noptions = { exclude = [''] }", "not a name"),
            ("host = '~/x'\ndriver = 'virtiofs'", "driver"),
            (
                "host = '~/x'\noptions = { direction = 'vm-to-host' }",
                "direction",
            ),
            ("host = '~/x'\noptions = { history = '5' }", "history"),
            ("host = '~/x'\noptions = { history = '0GiB' }", "history"),
            ("host = 'x'", "not a full path"),
            ("host = '~other/x'", "not a full path"),
        ] {
            let f = one(&format!("[projects.shop.folders.work]\n{t}\n"));
            assert!(
                f.wrong.as_ref().is_some_and(|w| w.contains(why)),
                "{t}: {f:?}"
            );
        }
        for t in [
            "[projects.shop.folders.work]\nhots = 'x'",
            "[projects.shop.folders.'../x']\nhost = '/x'",
            "[projects.SHOP.folders.work]\nhost = '/x'",
        ] {
            assert!(parse(t, None).is_err(), "{t}");
        }
        // one /work
        let two =
            "[projects.a.folders.work]\nhost = '~/a'\n[projects.b.folders.work]\nhost = '~/b'\n";
        let v = parse(two, Some(&at())).unwrap();
        assert_eq!(v[0].wrong, None);
        assert!(v[1].wrong.as_ref().unwrap().contains("a.work"));
    }

    #[test]
    fn setting_a_folder_changes_nothing_else() {
        let set = |t: &str, h| set_places(t, ("shop", "work"), h, None);
        let new = set("", Some("/h/shop")).unwrap();
        assert_eq!(new, "[projects.shop.folders.work]\nhost = '/h/shop'\n");
        let mine = "# mine\n[ceiling]\ndeny_domains = [\"x\"] # why\n";
        let new = set(mine, Some("C:\\Users\\u\\shop")).unwrap();
        assert!(new.starts_with(mine) && new.ends_with("host = 'C:\\Users\\u\\shop'\n"));
        let t = "[ projects.shop.folders.work ] # here\nvm = '/work'\nhost = \"/old\"\n\n[projects.b]\ntrusted.add = []\n";
        let new = set(t, Some("/new")).unwrap();
        assert_eq!(new, t.replace("host = \"/old\"", "host = '/new'"));
        let off = set(&new, None).unwrap();
        assert_eq!(off, t.replace("host = \"/old\"\n", ""));
        assert_eq!(set(mine, None).unwrap(), mine);
        // written in another way: not guessed at
        for t in [
            "[projects.shop]\nfolders.work.host = '/old'\n",
            "[projects.shop.folders]\nwork = { host = '/old' }\n",
        ] {
            assert!(set(t, Some("/new")).unwrap_err().contains("edit it"), "{t}");
            assert!(set(t, None).is_ok_and(|n| n == *t) || set(t, None).is_err());
        }
        assert!(set("", Some("a'b")).is_err());

        let both = |t: &str, h, v| set_places(t, ("shop", "work"), h, v).unwrap();
        let t = both(mine, Some("/h"), Some("/work/a"));
        let f = &parse(&t, None).unwrap()[0];
        assert_eq!((f.vm().as_str(), f.below.as_str()), ("/work/a", "a"));
        assert!(t.starts_with(mine));
        // the zone's stays as it is unless one is given
        let t = both(&t, Some("/other"), None);
        assert!(t.contains("vm = '/work/a'"), "{t}");
        assert!(both(&t, Some("/other"), Some("/work")).contains("vm = '/work'\n"));
    }
}
