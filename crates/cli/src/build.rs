//! `build`: a zone's next container from a Dockerfile of the host. The bytes of the file go to the
//! zone VM, nothing else does; it is built there, in the zone's own network.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use sekimore_vm_api::enter::{build_path, BuildRequest};
use sekimore_vm_proto::enter::{is_build_arg, Zone};
use sekimore_vm_service::config::Paths;

use crate::{enter, tty};

pub const USAGE: &str =
    "       sekimore-vm build sandbox [--file <Dockerfile>|-] [--build-arg <NAME>=<value>]...
       sekimore-vm build sandbox --log";

/// The file of a project, from its folder.
const FILE: &str = ".sekimore/Dockerfile";
/// What `ct-build.sh` takes.
const FILE_MAX: u64 = 1024 * 1024;

#[derive(Debug, PartialEq)]
struct Args {
    zone: Zone,
    file: PathBuf,
    req: BuildRequest,
}

/// `None`: not a use of the command.
fn parse(args: &[String]) -> Option<Args> {
    let (mut zone, mut file) = (None, None);
    let mut req = BuildRequest::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--file" if file.is_none() => file = Some(PathBuf::from(it.next()?)),
            "--build-arg" => req
                .args
                .push(it.next().filter(|a| is_build_arg(a))?.clone()),
            "--log" => req.log = true,
            a if zone.is_none() && !a.starts_with('-') => zone = Some(Zone::from_name(a)?),
            _ => return None,
        }
    }
    if req.log && (file.is_some() || !req.args.is_empty()) {
        return None;
    }
    Some(Args {
        zone: zone?,
        file: file.unwrap_or_else(|| FILE.into()),
        req,
    })
}

fn read(file: &Path) -> Result<Vec<u8>, String> {
    let mut b = Vec::new();
    let r: io::Result<usize> = if file == Path::new("-") {
        io::stdin().take(FILE_MAX + 1).read_to_end(&mut b)
    } else {
        std::fs::File::open(file).and_then(|f| f.take(FILE_MAX + 1).read_to_end(&mut b))
    };
    r.map_err(|e| format!("{}: {e}", file.display()))?;
    match b.len() as u64 {
        0 => Err(format!("{} is empty", file.display())),
        n if n > FILE_MAX => Err(format!("{} is larger than 1 MiB", file.display())),
        _ => Ok(b),
    }
}

pub fn main(args: &[String]) -> ExitCode {
    let Some(a) = parse(args) else {
        eprintln!("usage:\n{USAGE}");
        return ExitCode::from(2);
    };
    let r = match Paths::from_env() {
        Some(p) => run(&p, &a),
        None => Err("no home folder: set SEKIMORE_VM_HOME".into()),
    };
    match r {
        Ok(0) => {
            if !a.req.log {
                eprintln!("{}", taken(a.zone.as_str()));
            }
            ExitCode::SUCCESS
        }
        Ok(c) => {
            if !a.req.log {
                eprintln!("sekimore-vm: {} stays as it is", a.zone.as_str());
            }
            ExitCode::from(c)
        }
        Err(e) => {
            eprintln!("sekimore-vm: build: {e}");
            ExitCode::from(enter::FAILED)
        }
    }
}

fn taken(zone: &str) -> String {
    format!(
        "sekimore-vm: the new {zone} is ready. It is taken at the next `sekimore-vm down` and `sekimore-vm up`,
which end what runs in both zones.
  kept: /work, /home, docker's images and volumes
  lost: everything else that was written in the old {zone}"
    )
}

fn run(paths: &Paths, a: &Args) -> Result<u8, String> {
    let file = match a.req.log {
        true => Vec::new(),
        false => read(&a.file)?,
    };
    let body = serde_json::to_vec(&a.req).map_err(|e| e.to_string())?;
    let conn = enter::ask(paths, &build_path(a.zone.as_str()), &body)?;
    enter::session(conn, false, Some(file), |b| {
        tty::write(&mut io::stdout(), b)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Option<Args> {
        parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn a_build_names_its_zone_file_and_arguments() {
        let a = p(&["sandbox"]).unwrap();
        assert_eq!((a.zone, a.file), (Zone::Sandbox, FILE.into()));
        let a = p(&[
            "--build-arg",
            "A=b c",
            "sandbox",
            "--file",
            "-",
            "--build-arg",
            "B=",
        ])
        .unwrap();
        assert_eq!(
            (a.file, a.req.args),
            ("-".into(), vec!["A=b c".into(), "B=".into()])
        );
        assert!(p(&["sandbox", "--log"]).unwrap().req.log);
    }

    #[test]
    fn wrong_uses() {
        for a in [
            &[][..],
            &["gw"],
            &["sandbox", "trusted"],
            &["sandbox", "--file"],
            &["sandbox", "--build-arg"],
            &["sandbox", "--build-arg", "A"],
            &["sandbox", "--build-arg", "--output=/x"],
            &["sandbox", "--log", "--file", "x"],
            &["sandbox", "--now"],
        ] {
            assert_eq!(p(a), None, "{a:?}");
        }
    }
}
