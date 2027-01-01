//! `build`: a zone's next container from a Dockerfile of the host. The bytes of the file go to the
//! zone VM, nothing else does; it is built there, in the zone's own network. Trusted is built only
//! from the Dockerfile the person approved, the copy kept with the approval, in trusted itself:
//! never in sandbox, whose root the AI has, and never from the project's file as it is now.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use sekimore_vm_api::enter::{build_path, BuildRequest};
use sekimore_vm_proto::enter::{is_build_arg, Zone};
use sekimore_vm_service::config::Paths;
use sekimore_vm_sync::os::Dir;

use crate::{enter, tty};

pub const USAGE: &str =
    "       sekimore-vm build sandbox [--file <Dockerfile>|-] [--build-arg <NAME>=<value>]...
       sekimore-vm build trusted
       sekimore-vm build sandbox|trusted --log";

/// The file of a project, from its folder.
const FILE: &str = ".sekimore/Dockerfile";
/// What `ct-build.sh` takes.
const FILE_MAX: u64 = 1024 * 1024;
/// How `ct-build.sh` refuses its arguments: those of a newer client, as the client checks them.
const USAGE_CODE: u8 = 2;
const OLD_IMAGE: &str = "the zone VM has no build of this version: build the zone VM's image again";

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
    // what is approved, and nothing else
    if zone == Some(Zone::Trusted) && (file.is_some() || !req.args.is_empty()) {
        return None;
    }
    Some(Args {
        zone: zone?,
        file: file.unwrap_or_else(|| FILE.into()),
        req,
    })
}

/// The file's bytes. Only a regular file is read, and no link is followed to it: a link in a project,
/// which anybody may have written, could lead to a secret of the person's, and the bytes go into
/// sandbox. A path given with `--file` is the person's own up to its last part; the default one is
/// the project's from the folder on, so `.sekimore` must not be a link either.
fn read(file: &Path) -> Result<Vec<u8>, String> {
    let mut b = Vec::new();
    let r: io::Result<usize> = if file == Path::new("-") {
        io::stdin().take(FILE_MAX + 1).read_to_end(&mut b)
    } else {
        open(file)?.take(FILE_MAX + 1).read_to_end(&mut b)
    };
    r.map_err(|e| format!("{}: {e}", file.display()))?;
    match b.len() as u64 {
        0 => Err(format!("{} is empty", file.display())),
        n if n > FILE_MAX => Err(format!("{} is larger than 1 MiB", file.display())),
        _ => Ok(b),
    }
}

fn open(file: &Path) -> Result<std::fs::File, String> {
    if file != Path::new(FILE) {
        let parent = match file.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let name = file.file_name().and_then(|n| n.to_str());
        let name = name.ok_or_else(|| format!("{}: not the name of a file", file.display()))?;
        let d = Dir::open_path(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        return d
            .open_file(name)
            .map(|(f, _)| f)
            .map_err(|e| refused(file, &[file], e));
    }
    let here = std::env::current_dir().map_err(|e| format!("the current folder: {e}"))?;
    let (sekimore, at) = (here.join(".sekimore"), here.join(FILE));
    let why = |e: io::Error| match e.kind() {
        io::ErrorKind::NotFound => format!(
            "no {FILE} in {}: write one there, or name one with --file",
            here.display()
        ),
        _ => refused(&at, &[&sekimore, &at], e),
    };
    let d = Dir::open_path(&here).map_err(|e| format!("{}: {e}", here.display()))?;
    let d = d.open_dir(".sekimore").map_err(why)?;
    d.open_file("Dockerfile").map(|(f, _)| f).map_err(why)
}

/// Why `path` was not read, with a link among `links` named as such.
fn refused(path: &Path, links: &[&Path], e: io::Error) -> String {
    let link = |p: &&&Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    match links.iter().find(link) {
        Some(l) => format!(
            "{}: a link, which build does not follow; give the file itself",
            l.display()
        ),
        None => format!("{}: {e}", path.display()),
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
        // what ct-build.sh says when it does not know --live or --log
        Ok(USAGE_CODE) => {
            eprintln!("sekimore-vm: build: {OLD_IMAGE}");
            ExitCode::from(enter::FAILED)
        }
        Ok(c) => {
            if !a.req.log {
                let z = a.zone.as_str();
                eprintln!("sekimore-vm: no new {z} from this build; the {z} in use stays as it is");
            }
            ExitCode::from(c)
        }
        // a zone VM from before ct-build.sh
        Err(e) if e.contains("the build: ") && e.contains("(os error 2)") => {
            eprintln!("sekimore-vm: build: {OLD_IMAGE}");
            ExitCode::from(enter::FAILED)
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
    let mut built_from = None;
    let file = match (a.req.log, a.zone) {
        (true, _) => Vec::new(),
        (false, Zone::Trusted) => {
            let (project, version, b) = crate::approve::approved_dockerfile(paths)?;
            built_from = Some(version.clone());
            eprintln!(
                "sekimore-vm: build: trusted from the {} approved with {project}, {}",
                sekimore_vm_approve::dockerfile::FILE,
                sekimore_vm_approve::store::short(&version)
            );
            b
        }
        (false, Zone::Sandbox) => read(&a.file)?,
    };
    let body = serde_json::to_vec(&a.req).map_err(|e| e.to_string())?;
    let conn = enter::ask(paths, &build_path(a.zone.as_str()), &body)?;
    let code = enter::session(conn, false, Some(file), |b| {
        tty::write(&mut io::stdout(), b)
    })?;
    // approved anew meanwhile: the zone VM starts trusted only from the Dockerfile approved then,
    // so this one is never taken
    if let (0, Some(v)) = (code, built_from) {
        let now = crate::approve::approved_dockerfile(paths)
            .ok()
            .map(|(_, v, _)| v);
        if now.as_ref() != Some(&v) {
            return Err(format!(
                "trusted.Dockerfile {} is not approved any more: trusted does not start from this build",
                sekimore_vm_approve::store::short(&v)
            ));
        }
    }
    Ok(code)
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
        assert_eq!(p(&["trusted"]).unwrap().zone, Zone::Trusted);
        assert!(p(&["trusted", "--log"]).unwrap().req.log);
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
            &["trusted", "--file", "-"],
            &["trusted", "--build-arg", "A=b"],
        ] {
            assert_eq!(p(a), None, "{a:?}");
        }
    }
}
