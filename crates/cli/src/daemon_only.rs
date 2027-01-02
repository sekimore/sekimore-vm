//! `sekimore-vm up --daemon [--json]`: the daemon alone, for a client that talks to it before
//! anything is started. No image is fetched, no VM boots; a daemon that runs already is taken as
//! it is. `down` ends it, as after `up`.
//!
//! What works with the daemon alone: `config` and `credentials ls`. `credentials set` refuses every
//! name: the daemon learns which are approved from `approve` or `up`. `approve` does not work: the
//! gateway in the gw VM reads the rules, both for the look and for `--id`, and nothing is kept
//! before it has (`the gw VM does not run`).

use std::process::ExitCode;
use std::time::{Duration, Instant};

use sekimore_vm_api::{DaemonInfo, PATH_STATUS};
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::daemon;
use serde::Serialize;

use crate::{fail, USAGE};

/// What `--json` prints: one object.
#[derive(Serialize)]
struct Started {
    /// This call started it; false when one ran already.
    started: bool,
    daemon: DaemonInfo,
}

pub fn main(args: &[String]) -> ExitCode {
    let mut json = false;
    for a in args {
        match a.as_str() {
            "--daemon" => {}
            "--json" => json = true,
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(paths) = Paths::from_env() else {
        return fail("up", "no home folder: set SEKIMORE_VM_HOME");
    };
    let ours = match start(&paths) {
        Ok(p) => p,
        Err(e) => return fail("up", e),
    };
    let daemon = match info(&paths) {
        Ok(d) => d,
        Err(e) => return fail("up", e),
    };
    let started = ours == Some(daemon.pid);
    if json {
        let s = Started { started, daemon };
        println!("{}", serde_json::to_string(&s).unwrap_or_default());
    } else if started {
        println!("daemon started, pid {}", daemon.pid);
    } else {
        println!("daemon running, pid {}", daemon.pid);
    }
    ExitCode::SUCCESS
}

/// The pid of the process this call started, if it started one; `None` when one ran already. A
/// daemon that another call started meanwhile counts as running: the later of the two exits, as it
/// finds the lock taken.
fn start(paths: &Paths) -> Result<Option<u32>, String> {
    if daemon::running(paths) {
        return Ok(None);
    }
    let e = match crate::start_daemon(paths) {
        Ok(pid) => return Ok(Some(pid)),
        Err(e) => e,
    };
    // the other one binds its socket a moment after it took the lock
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if daemon::running(paths) {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(e)
}

/// The daemon's own account of itself.
fn info(paths: &Paths) -> Result<DaemonInfo, String> {
    match crate::call(paths, "GET", PATH_STATUS, Duration::from_secs(30)) {
        Ok(Some(st)) => st
            .daemon
            .ok_or_else(|| "the daemon did not say who it is".to_string()),
        Ok(None) => Err("the daemon went away".into()),
        Err(e) => Err(e),
    }
}
