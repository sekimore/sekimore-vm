//! `sekimore-vm ls`, `create`, `rename` and `destroy`: the zone VMs and their names. Through the
//! daemon when one runs, else with the same functions the daemon calls
//! ([`sekimore_vm_service::vms`]).

use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;

use sekimore_vm_api::{
    CreateVm, Destroyed, ErrorBody, RenameVm, VmState, ZoneVm, ZoneVms, DEFAULT_VM, PATH_VMS,
};
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::sizes::{gib, parse_size};
use sekimore_vm_service::vms::{self, VmsError};
use sekimore_vm_service::{daemon, sys};
use serde::de::DeserializeOwned;

pub const USAGE: &str = "usage: sekimore-vm ls [--json]
       sekimore-vm create <name> [--memory <16G>] [--cpus <n>] [--disk <160G>] [--json]
       sekimore-vm rename <name> <new name> [--json]
       sekimore-vm destroy <name> [--yes] [--json]";

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn fail(cmd: &str, msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sekimore-vm: {cmd}: {msg}");
    ExitCode::FAILURE
}

/// A request to the running daemon; `None` when none runs.
fn ask<T: DeserializeOwned>(
    paths: &Paths,
    method: &str,
    path: &str,
    body: &[u8],
) -> Option<Result<T, String>> {
    let (code, b) = match daemon::request(paths, method, path, body, Duration::from_secs(60)) {
        Ok(r) => r,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return None
        }
        Err(e) => return Some(Err(e.to_string())),
    };
    Some(match code {
        200 => serde_json::from_slice(&b).map_err(|e| format!("bad answer from the daemon: {e}")),
        404 | 405
            if serde_json::from_slice::<ErrorBody>(&b)
                .is_ok_and(|e| e.error.starts_with("no such path")) =>
        {
            Err("the daemon is an older one: down, then up, brings the new daemon".into())
        }
        _ => Err(serde_json::from_slice::<ErrorBody>(&b)
            .map(|e| e.error)
            .unwrap_or_else(|_| format!("the daemon answered {code}"))),
    })
}

fn local<T>(r: Result<T, VmsError>) -> Result<T, String> {
    r.map_err(|e| e.to_string())
}

fn json<T: serde::Serialize>(v: &T) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

pub fn main(cmd: &str, paths: &Paths, args: &[String]) -> ExitCode {
    let json_out = args.iter().any(|a| a == "--json");
    let args: Vec<&String> = args.iter().filter(|a| *a != "--json").collect();
    match cmd {
        "ls" => {
            if !args.is_empty() {
                return usage();
            }
            let r = ask::<ZoneVms>(paths, "GET", PATH_VMS, b"")
                .unwrap_or_else(|| local(vms::list(paths, VmState::Stopped)));
            match r {
                Ok(l) if json_out => {
                    json(&l);
                    ExitCode::SUCCESS
                }
                Ok(l) => {
                    print!("{}", render(&l));
                    ExitCode::SUCCESS
                }
                Err(e) => fail(cmd, e),
            }
        }
        "create" => {
            let c = match create_args(&args) {
                Ok(c) => c,
                Err(None) => return usage(),
                Err(Some(e)) => return fail(cmd, e),
            };
            let body = serde_json::to_vec(&c).unwrap_or_default();
            let r = ask::<ZoneVm>(paths, "POST", PATH_VMS, &body)
                .unwrap_or_else(|| local(vms::create(paths, &c)));
            match r {
                Ok(v) if json_out => {
                    json(&v);
                    ExitCode::SUCCESS
                }
                Ok(v) => {
                    println!("created {}", v.name);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(cmd, e),
            }
        }
        "rename" => {
            let [old, new] = args[..] else {
                return usage();
            };
            if old.starts_with('-') {
                return usage();
            }
            // it goes into the request's path: only a name that can be one
            if !vms::valid_name(old) {
                return fail(cmd, format!("{old:?}: no zone VM of that name"));
            }
            let body = serde_json::to_vec(&RenameVm { to: new.clone() }).unwrap_or_default();
            let path = format!("{PATH_VMS}/{old}/rename");
            let r = ask::<ZoneVm>(paths, "POST", &path, &body)
                .unwrap_or_else(|| local(vms::rename(paths, old, new)));
            match r {
                Ok(v) if json_out => {
                    json(&v);
                    ExitCode::SUCCESS
                }
                Ok(v) => {
                    println!("renamed {old} to {}", v.name);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(cmd, e),
            }
        }
        "destroy" => {
            let yes = args.iter().any(|a| *a == "--yes");
            let rest: Vec<&&String> = args.iter().filter(|a| **a != "--yes").collect();
            let [name] = rest[..] else {
                return usage();
            };
            if name.starts_with('-') {
                return usage();
            }
            // it goes into the request's path: only a name that can be one
            if !vms::valid_name(name) {
                return fail(cmd, format!("{name:?}: no zone VM of that name"));
            }
            // refused before anybody types a name for it
            if name.as_str() == DEFAULT_VM {
                return fail(
                    cmd,
                    local(vms::destroy(paths, name)).err().unwrap_or_default(),
                );
            }
            if !yes {
                match confirmed(name) {
                    Ok(true) => {}
                    Ok(false) => return fail(cmd, "the name was not typed: nothing deleted"),
                    Err(e) => return fail(cmd, e),
                }
            }
            let path = format!("{PATH_VMS}/{name}");
            let r = ask::<Destroyed>(paths, "DELETE", &path, b"")
                .unwrap_or_else(|| local(vms::destroy(paths, name)));
            match r {
                Ok(d) if json_out => {
                    json(&d);
                    ExitCode::SUCCESS
                }
                Ok(d) => {
                    println!("destroyed {}", d.name);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(cmd, e),
            }
        }
        _ => usage(),
    }
}

/// `Err(None)`: not what the usage says.
fn create_args(args: &[&String]) -> Result<CreateVm, Option<String>> {
    let mut c = CreateVm::default();
    let mut name = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().map(|v| v.as_str()).ok_or(None);
        match a.as_str() {
            "--memory" => c.memory_mib = Some(parse_size("--memory", value()?)?),
            "--disk" => c.disk_mib = Some(parse_size("--disk", value()?)?),
            "--cpus" => {
                let v = value()?;
                c.cpus = Some(
                    v.parse()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or_else(|| Some(format!("--cpus {v:?}: a number from 1")))?,
                );
            }
            n if !n.starts_with('-') && name.is_none() => name = Some(n.to_string()),
            _ => return Err(None),
        }
    }
    c.name = name.ok_or(None)?;
    Ok(c)
}

/// The person types the name. Without a terminal nothing is asked, and nothing deleted.
fn confirmed(name: &str) -> Result<bool, String> {
    // the question goes to stderr, so stdout may be a pipe (--json)
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Err(format!(
            "not a terminal, nothing deleted. To delete {name} and its disk: sekimore-vm destroy {name} --yes"
        ));
    }
    // an answer from before the question is not one
    sys::drop_typed()
        .map_err(|e| format!("this terminal cannot be asked ({e}), nothing deleted"))?;
    // on stderr: stdout is the answer, JSON with --json
    eprint!("{name} and its disk go for good. Type its name: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim() == name)
}

fn size(mib: Option<u64>) -> String {
    mib.map_or_else(|| "auto".into(), gib)
}

/// One line for each zone VM. Names are `a-z 0-9 -`, so they are printed as they are.
pub fn render(l: &ZoneVms) -> String {
    let rows: Vec<[String; 5]> = l
        .vms
        .iter()
        .map(|v| {
            [
                v.name.clone(),
                v.state.as_str().into(),
                size(v.memory_mib),
                v.cpus.map_or_else(|| "auto".into(), |c| c.to_string()),
                match v.disk_made {
                    true => size(v.disk_mib),
                    false => format!("{} (not made yet)", size(v.disk_mib)),
                },
            ]
        })
        .collect();
    let head = ["NAME", "STATE", "MEMORY", "CPUS", "DISK"].map(String::from);
    let width: Vec<usize> = (0..4)
        .map(|i| {
            rows.iter()
                .chain([&head])
                .map(|r| r[i].len())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut out = String::new();
    for r in std::iter::once(&head).chain(&rows) {
        for (i, w) in width.iter().enumerate() {
            out.push_str(&format!("{:<w$}  ", r[i]));
        }
        out.push_str(&r[4]);
        out.push('\n');
    }
    out
}
