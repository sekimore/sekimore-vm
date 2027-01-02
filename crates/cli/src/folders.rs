//! The folders synced with a zone, for the person: `config <project>.folders.work` (which folder of
//! the host), `sync` and `restore` (the answer to a paused one), and their lines in `status`.

use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Write as _};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use sekimore_vm_api::{
    ErrorBody, FolderAnswer, FolderChoice, FolderQuestion, FolderState, FolderStatus, PATH_FOLDERS,
    PATH_FOLDER_ANSWER, PATH_STATUS,
};
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::folders::{settings, valid_name};
use sekimore_vm_service::hostconfig;
use sekimore_vm_service::{daemon, sys};

use crate::{call, fail};

pub const USAGE: &str = "       sekimore-vm sync|restore [<project>] [--id <question>]";

/// Paths listed before a question and with `-v`.
const LISTED: usize = 20;

pub fn main(cmd: &str, paths: &Paths, args: &[String]) -> ExitCode {
    let r = match cmd {
        "sync" => answer(paths, args, FolderChoice::Apply),
        _ => answer(paths, args, FolderChoice::Restore),
    };
    match r {
        Some(Ok(true)) => ExitCode::SUCCESS,
        Some(Ok(false)) => ExitCode::FAILURE,
        Some(Err(e)) => fail(cmd, e),
        None => {
            eprintln!("usage:\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn many(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// What the question is about, in a few words.
fn about(q: &FolderQuestion) -> String {
    let side = |n: usize, wher: &str| (n > 0).then(|| format!("{n} {wher}"));
    let all = q.on_host + q.in_vm;
    let wher = [side(q.on_host, "here"), side(q.in_vm, "in the zone")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
    let replaced = all - q.deleted.min(all) - q.conflicts.min(all);
    let what = [
        (q.deleted, "deleted"),
        (replaced, "replaced"),
        (q.conflicts, "in conflict"),
    ]
    .iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, w)| {
        if *n == all {
            format!("{} {w}", many(*n, "file"))
        } else {
            format!("{n} {w}")
        }
    })
    .collect::<Vec<_>>()
    .join(", ");
    let mut s = format!("{what} ({wher})");
    for (is, why) in [
        (q.new_in_vm, "the zone's folder is a new one"),
        (q.new_on_host, "the folder here is another one than before"),
        (
            q.record_lost,
            "the record of what both sides had could not be read",
        ),
        (q.all_gone, "one side has lost all its files"),
        (
            q.history_full,
            "the history is full: older versions of yours would go",
        ),
    ] {
        if is {
            let _ = write!(s, "; {why}");
        }
    }
    s
}

fn bytes(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GiB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{} MiB", n >> 20),
        n => format!("{} KiB", n.div_ceil(1024)),
    }
}

pub fn render(folders: &[FolderStatus], verbose: bool) -> String {
    let mut out = String::new();
    for f in folders {
        if f.project.is_empty() {
            let _ = writeln!(out, "folders  {}", f.error.as_deref().unwrap_or_default());
            continue;
        }
        let _ = write!(out, "folder {}.{}  ", f.project, f.name);
        match f.state {
            FolderState::Stopped => out.push_str("stopped"),
            FolderState::Waiting => out.push_str("waiting for the zone"),
            FolderState::Syncing => {
                let _ = write!(out, "syncing, {} to go", f.pending);
            }
            FolderState::Synced => out.push_str("synced"),
            FolderState::Paused => out.push_str("sync paused"),
            FolderState::Failed => out.push_str("failed"),
            FolderState::Refused => out.push_str("refused"),
        }
        if let Some(q) = &f.question {
            let _ = write!(out, ", {}", about(q));
        }
        if let Some(e) = &f.error {
            let _ = write!(out, "  {e}");
        }
        if f.conflict_count > 0 {
            let _ = write!(
                out,
                "  {}",
                many(f.conflict_count, "conflict copy").replace("copys", "copies")
            );
        }
        if f.skipped_count > 0 {
            let _ = write!(out, "  {} not synced", f.skipped_count);
        }
        out.push('\n');
        if f.question.is_some() {
            let _ = writeln!(
                out,
                "  go on: sekimore-vm sync {0}   put them back: sekimore-vm restore {0}",
                f.project
            );
        }
        if verbose {
            let _ = writeln!(out, "  host {}\n  zone {}", f.host, f.vm);
            let _ = writeln!(out, "  {} the same  history {}", f.synced, bytes(f.history));
            let q = f.question.as_ref().map(|q| (&q.paths, q.on_host + q.in_vm));
            if let Some((p, n)) = q {
                list(&mut out, "asked", p.iter().cloned(), n);
            }
            list(
                &mut out,
                "conflict",
                f.conflicts.iter().cloned(),
                f.conflict_count,
            );
            list(
                &mut out,
                "not synced",
                f.skipped.iter().map(|(p, w)| format!("{p}: {w}")),
                f.skipped_count,
            );
            let left = f.left_out.iter().map(|(name, n)| match n {
                1 => name.clone(),
                n => format!("{name} ({n})"),
            });
            let left: Vec<String> = left.collect();
            if !left.is_empty() {
                let _ = writeln!(out, "  never synced  {}", left.join(", "));
            }
        }
    }
    out
}

fn list(out: &mut String, what: &str, items: impl Iterator<Item = String>, all: usize) {
    let mut n = 0;
    for i in items.take(LISTED) {
        n += 1;
        let _ = writeln!(out, "  {what}  {i}");
    }
    if all > n {
        let _ = writeln!(out, "  {what}  and {} more", all - n);
    }
}

/// The folders of the settings, while no daemon runs.
pub fn stopped(paths: &Paths) -> Vec<FolderStatus> {
    match settings(paths) {
        Ok(v) => v
            .into_iter()
            .map(|f| FolderStatus {
                vm: f.vm(),
                project: f.project,
                name: f.name,
                host: f.host.display().to_string(),
                state: match f.wrong {
                    Some(_) => FolderState::Refused,
                    None => FolderState::Stopped,
                },
                error: f.wrong,
                ..FolderStatus::default()
            })
            .collect(),
        Err(e) => vec![FolderStatus {
            state: FolderState::Refused,
            error: Some(e),
            ..FolderStatus::default()
        }],
    }
}

/// `config <project>.folders.<folder> ...`; `None` for another key, or another form.
pub fn config(paths: &Paths, args: &[String]) -> Option<Result<bool, String>> {
    let (key, value, vm) = match args {
        [k] => (k, None, None),
        [k, v] if v == "--unset" => (k, Some(None), None),
        [k, v] if !v.starts_with('-') => (k, Some(Some(v.as_str())), None),
        [k, v, o, vm] if !v.starts_with('-') && o == "--vm" => {
            (k, Some(Some(v.as_str())), Some(vm.as_str()))
        }
        _ => return None,
    };
    let (project, name) = key.split_once(".folders.")?;
    if !valid_name(project) || !valid_name(name) {
        return None;
    }
    Some(configure(paths, (project, name), value, vm))
}

fn configure(
    paths: &Paths,
    (project, name): (&str, &str),
    value: Option<Option<&str>>,
    vm: Option<&str>,
) -> Result<bool, String> {
    let of = |v: Vec<sekimore_vm_service::folders::Folder>| {
        v.into_iter()
            .find(|f| f.project == project && f.name == name)
    };
    let Some(value) = value else {
        match of(settings(paths)?) {
            Some(f) => println!("{}", f.host.display()),
            None => return Err("not set".into()),
        }
        return Ok(true);
    };
    let host = match value {
        // the settings outlive the folder this was called in
        Some(v) if v != "~" && !v.starts_with("~/") && !v.starts_with("~\\") => Some(
            std::path::absolute(Path::new(v))
                .map_err(|e| e.to_string())?
                .to_str()
                .ok_or("the path is not Unicode")?
                .to_owned(),
        ),
        v => v.map(str::to_owned),
    };
    match set(paths, (project, name), host, vm)? {
        Ok(Some(st)) => print!("{}", render(&st.folders, false)),
        Ok(None) => print!("{}", render(&stopped(paths), false)),
        Err(e) => return Err(format!("set, but not in force yet: {e}")),
    }
    Ok(true)
}

/// Whether a folder's host side and zone's side would be taken, as [`set`] judges them, but without
/// the host's folder being there yet, and changing nothing.
pub fn check(
    paths: &Paths,
    (project, name): (&str, &str),
    host: &str,
    vm: &str,
) -> Result<(), String> {
    let key = |what: &str| format!("projects.{project}.folders.{name}.{what}");
    let (host_key, vm_key) = (key("host"), key("vm"));
    let changes = [
        (host_key.as_str(), Some(host.into())),
        (vm_key.as_str(), Some(vm.into())),
    ];
    let new = hostconfig::preview(paths, &changes)?;
    let all = sekimore_vm_service::folders::parse(&new, paths.user.as_deref())?;
    let f = all
        .into_iter()
        .find(|f| f.project == project && f.name == name)
        .ok_or("not read back from the host config")?;
    match paths.not_shareable(&f.host).or(f.wrong) {
        Some(why) => Err(format!("{} is not synced: {why}", f.host.display())),
        None => Ok(()),
    }
}

/// Sets a folder's host side (`None`: unsets it), and its zone's side if given, after the checks a
/// person's `config` gets; then has the daemon follow. The outer error: nothing was set. The inner
/// one: set, but the daemon did not take it; `Ok(None)`: no daemon runs.
pub fn set(
    paths: &Paths,
    (project, name): (&str, &str),
    host: Option<String>,
    vm: Option<&str>,
) -> Result<Result<Option<sekimore_vm_api::Status>, String>, String> {
    let of = |v: Vec<sekimore_vm_service::folders::Folder>| {
        v.into_iter()
            .find(|f| f.project == project && f.name == name)
    };
    let key = |what: &str| format!("projects.{project}.folders.{name}.{what}");
    let (host_key, vm_key) = (key("host"), key("vm"));
    let mut changes = vec![(host_key.as_str(), host.map(serde_json::Value::from))];
    if let Some(v) = vm {
        changes.push((vm_key.as_str(), Some(v.into())));
    }
    let new = hostconfig::preview(paths, &changes)?;
    let f = of(sekimore_vm_service::folders::parse(
        &new,
        paths.user.as_deref(),
    )?);
    if let Some(f) = &f {
        if let Some(why) = paths.not_shareable(&f.host).or(f.wrong.clone()) {
            return Err(format!("{} is not synced: {why}", f.host.display()));
        }
        // a slip in the name would sync an empty folder
        if let Err(e) = std::fs::read_dir(&f.host) {
            let why = match e.kind() {
                std::io::ErrorKind::NotFound => "there is no such folder".into(),
                _ => e.to_string(),
            };
            return Err(format!("{}: {why}", f.host.display()));
        }
    }
    hostconfig::set_many(paths, &changes)?;
    Ok(call(paths, "POST", PATH_FOLDERS, Duration::from_secs(60)))
}

fn answer(paths: &Paths, args: &[String], choice: FolderChoice) -> Option<Result<bool, String>> {
    let (mut project, mut id) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--id" if id.is_none() => id = Some(it.next()?.as_str()),
            p if !p.starts_with('-') && project.is_none() => project = Some(p),
            _ => return None,
        }
    }
    Some(give(paths, project, id, choice))
}

fn give(
    paths: &Paths,
    project: Option<&str>,
    id: Option<&str>,
    choice: FolderChoice,
) -> Result<bool, String> {
    let st = call(paths, "GET", PATH_STATUS, Duration::from_secs(30))?
        .ok_or("no daemon runs: run up")?;
    let asked: Vec<&FolderStatus> = st
        .folders
        .iter()
        .filter(|f| f.question.is_some() && project.is_none_or(|p| p == f.project))
        .collect();
    let (f, q) = match asked[..] {
        [f] => (f, f.question.as_ref().ok_or("nothing is asked")?),
        [] => return Err("no folder is paused: nothing to answer".into()),
        _ => return Err("name the project: more than one folder is paused".into()),
    };
    let (word, what) = match choice {
        FolderChoice::Apply => (
            "sync",
            "does it on the other side too; what it replaces goes to the history",
        ),
        FolderChoice::Restore => ("restore", "puts the files back where they were changed"),
    };
    match id {
        Some(i) if i == q.id => {}
        Some(i) => return Err(format!("the question is {} now, not {i}: look again", q.id)),
        None => {
            println!("folder {}.{}  {}", f.project, f.name, about(q));
            let mut s = String::new();
            list(&mut s, "", q.paths.iter().cloned(), q.on_host + q.in_vm);
            print!("{s}");
            println!("{word}: {what}");
            let again = format!("sekimore-vm {word} {} --id {}", f.project, q.id);
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                return Err(format!(
                    "not a terminal, nothing changed. To do it: {again}"
                ));
            }
            // an answer from before the question is not one
            sys::drop_typed()
                .map_err(|e| format!("this terminal cannot be asked ({e}): {again}"))?;
            print!("{word}? [y/N] ");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            std::io::stdin()
                .lock()
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            if !matches!(line.trim(), "y" | "Y" | "yes") {
                println!("nothing changed");
                return Ok(false);
            }
        }
    }
    let a = FolderAnswer {
        project: f.project.clone(),
        folder: f.name.clone(),
        id: q.id.clone(),
        answer: choice,
    };
    let body = serde_json::to_vec(&a).map_err(|e| e.to_string())?;
    let (code, b) = daemon::request(
        paths,
        "POST",
        PATH_FOLDER_ANSWER,
        &body,
        Duration::from_secs(30),
    )
    .map_err(|e| e.to_string())?;
    if code != 200 {
        return Err(serde_json::from_slice::<ErrorBody>(&b)
            .map(|b| b.error)
            .unwrap_or_else(|_| format!("the daemon answered {code}")));
    }
    println!(
        "{}.{}  {}",
        f.project,
        f.name,
        match choice {
            FolderChoice::Apply => "goes on",
            FolderChoice::Restore => "puts them back",
        }
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paused(q: FolderQuestion) -> FolderStatus {
        FolderStatus {
            project: "shop".into(),
            name: "work".into(),
            state: FolderState::Paused,
            question: Some(q),
            ..FolderStatus::default()
        }
    }

    fn q() -> FolderQuestion {
        FolderQuestion {
            id: "abc".into(),
            on_host: 412,
            in_vm: 0,
            deleted: 412,
            conflicts: 0,
            lately: 0,
            new_in_vm: false,
            new_on_host: false,
            record_lost: false,
            all_gone: false,
            history_full: false,
            paths: vec!["src/a".into(), "src/b".into()],
        }
    }

    #[test]
    fn a_paused_folder_says_what_it_waits_for() {
        let s = render(&[paused(q())], false);
        assert_eq!(
            s,
            "folder shop.work  sync paused, 412 files deleted (412 here)\n  \
             go on: sekimore-vm sync shop   put them back: sekimore-vm restore shop\n"
        );
        let s = render(&[paused(q())], true);
        assert!(s.contains("  asked  src/b\n  asked  and 410 more\n"), "{s}");
        let mixed = FolderQuestion {
            on_host: 5,
            in_vm: 3,
            deleted: 2,
            conflicts: 1,
            new_in_vm: true,
            ..q()
        };
        assert_eq!(
            about(&mixed),
            "2 deleted, 5 replaced, 1 in conflict (5 here, 3 in the zone); the zone's folder is a new one"
        );
    }

    #[test]
    fn one_line_for_each_folder() {
        let f = FolderStatus {
            project: "shop".into(),
            name: "work".into(),
            state: FolderState::Synced,
            conflict_count: 1,
            skipped_count: 2,
            conflicts: vec!["a.sync-conflict-1-host".into()],
            skipped: vec![("l".into(), "a link in the VM".into())],
            left_out: vec![(".git".into(), 1), ("target".into(), 3)],
            host: "/h/shop".into(),
            history: 3 << 20,
            ..FolderStatus::default()
        };
        let refused = FolderStatus {
            state: FolderState::Refused,
            error: Some("it is or contains your home folder".into()),
            conflict_count: 0,
            skipped_count: 0,
            ..f.clone()
        };
        let broken = FolderStatus {
            error: Some("vm.cpus: a whole number from 1".into()),
            ..FolderStatus::default()
        };
        assert_eq!(
            render(&[f.clone(), refused, broken], false),
            "folder shop.work  synced  1 conflict copy  2 not synced\n\
             folder shop.work  refused  it is or contains your home folder\n\
             folders  vm.cpus: a whole number from 1\n"
        );
        let s = render(&[f], true);
        for want in [
            "  host /h/shop\n",
            "history 3 MiB\n",
            "  conflict  a.sync-conflict-1-host\n",
            "  not synced  l: a link in the VM\n  not synced  and 1 more\n",
            "  never synced  .git, target (3)\n",
        ] {
            assert!(s.contains(want), "{want}: {s}");
        }
    }
}
