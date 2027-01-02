//! `sekimore-vm up --gateway [-v] [--json]`: the gw VM alone, no zone VM, so that a project's
//! rules can be looked at (`approve --json`) and approved (`approve --id`) before any of its code
//! runs. The approved rules are put in force again, as after every start of the gw VM. One that
//! runs is left as it is, and so is what runs beside it. Plain `up` then starts the default zone VM
//! beside it; `down` stops everything.
//!
//! Its disk has to be there: this fetches nothing. `fetch` places it (`fetch --json` for a client
//! without a terminal).

use std::process::ExitCode;
use std::time::Duration;

use sekimore_vm_api::PATH_UP_GW;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::daemon;
use sekimore_vm_service::images::{self, Need};

use crate::{approve, fail, Opts, USAGE};

pub fn main(args: &[String]) -> ExitCode {
    let mut o = Opts {
        verbose: false,
        json: false,
        fresh: false,
    };
    for a in args {
        match a.as_str() {
            "--gateway" => {}
            "-v" | "--verbose" => o.verbose = true,
            "--json" => o.json = true,
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(paths) = Paths::from_env() else {
        return fail("up", "no home folder: set SEKIMORE_VM_HOME");
    };
    match up(&paths, &o) {
        Ok(code) => code,
        Err(e) => fail("up", e),
    }
}

fn up(paths: &Paths, o: &Opts) -> Result<ExitCode, String> {
    // without a pin the disk is built here: the daemon says what is wrong with it
    if images::missing(paths, Need::Gw) && images::pinned()?.is_some() {
        return Err("the gw VM's disk is missing: sekimore-vm fetch places it".into());
    }
    if !daemon::running(paths) {
        crate::start_daemon(paths)?;
    }
    // a poweroff of what a failed start left (up to 120 s), then a boot (up to 300 s for the control
    // channel)
    let st = match crate::call(paths, "POST", PATH_UP_GW, Duration::from_secs(450)) {
        Ok(Some(st)) => st,
        Ok(None) => return Err("the daemon went away".into()),
        Err(e) if e.starts_with("no such path") => {
            return Err(
                "the daemon is an older one: sekimore-vm down, then up --gateway, brings the new daemon"
                    .into(),
            )
        }
        Err(e) => return Err(e),
    };
    let rules = crate::rules_again(paths, o);
    crate::print(&st, Some(&approve::look(paths, Some(&st))), o);
    Ok(match rules {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(e)) | Err(e) => fail("up", e),
    })
}
