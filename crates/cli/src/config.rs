//! `sekimore-vm config`: the host config, kept in the state file ([`sekimore_vm_service::hostconfig`]).
//! It writes the state file itself, as the daemon's API does: a daemon that runs reads each change
//! when it next needs it, and `up` puts the rules and the proxy in force.

use std::path::Path;
use std::process::ExitCode;

use sekimore_vm_approve::review::safe;
use sekimore_vm_approve::versions::rfc3339;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::hostconfig::{self, ConfigError};

use crate::folders;

pub const USAGE: &str = "       sekimore-vm config <key> [<value> | --unset]
       sekimore-vm config --list [--json] | --log [--json]
       sekimore-vm config --import <file>          (tests: a settings file in place of all keys)
       sekimore-vm config <project>.folders.work [<folder> [--vm <the zone's, /work or in it>] | --unset]";

fn usage() -> ExitCode {
    eprintln!("usage:\n{USAGE}");
    ExitCode::from(2)
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    crate::fail("config", safe(&msg.to_string()))
}

fn json<T: serde::Serialize>(v: &T) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

pub fn main(paths: &Paths, args: &[String]) -> ExitCode {
    if let Some(r) = folders::config(paths, args) {
        return match r {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(e) => fail(e),
        };
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    // the person's own settings file, left alone by another home: said, not taken
    if let Some(n) = hostconfig::untaken(paths).filter(|_| a.first() != Some(&"--import")) {
        eprintln!("note: {}", safe(&n));
    }
    let r = match a[..] {
        ["--list"] => list(paths, false),
        ["--list", "--json"] | ["--json", "--list"] => list(paths, true),
        ["--log"] => log(paths, false),
        ["--log", "--json"] | ["--json", "--log"] => log(paths, true),
        ["--import", f] => hostconfig::import(paths, Path::new(f)).map(|_| ()),
        [k] if !k.starts_with('-') => get(paths, k),
        [k, "--unset"] if !k.starts_with('-') => hostconfig::unset(paths, k).map(|_| ()),
        [k, v] if !k.starts_with('-') => hostconfig::value_of_text(k, v)
            .and_then(|v| hostconfig::set(paths, k, v))
            .map(|_| ()),
        _ => return usage(),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(e),
    }
}

fn get(paths: &Paths, key: &str) -> Result<(), ConfigError> {
    match hostconfig::get(paths, key)? {
        Some(v) => {
            println!("{}", hostconfig::shown(&v));
            Ok(())
        }
        None => Err(ConfigError::Invalid(format!("{key}: not set"))),
    }
}

fn list(paths: &Paths, as_json: bool) -> Result<(), ConfigError> {
    let c = hostconfig::list(paths)?;
    if as_json {
        json(&c);
        return Ok(());
    }
    let width = c.keys.iter().map(|k| k.key.len()).max().unwrap_or(0);
    for k in &c.keys {
        match &k.value {
            Some(v) => println!("{:width$}  {}", k.key, hostconfig::shown(v)),
            None => println!("{:width$}  ({})", k.key, k.default),
        }
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct Change {
    at: String,
    change: String,
    key: String,
}

fn log(paths: &Paths, as_json: bool) -> Result<(), ConfigError> {
    let l: Vec<Change> = hostconfig::log(paths)?
        .into_iter()
        .map(|(at, change, key)| Change {
            at: rfc3339(at.max(0) as u64),
            change,
            key,
        })
        .collect();
    if as_json {
        json(&l);
        return Ok(());
    }
    for c in &l {
        println!("{}  {:7}  {}", c.at, c.change, c.key);
    }
    Ok(())
}
