//! The files and variables of a zone's container that come from the gateway ([`Set`]). They lie in
//! a folder of the VM, one for each zone, which only the VM's root writes and which the container
//! has read-only.
//!
//! ```text
//! <root>/<zone>/.set-<n>/<name>    a set, never changed once it is in use
//! <root>/<zone>/.now               a link to the set in use: one rename changes all files at once
//! <root>/<zone>/<name>             a link to .now/<name>
//! <root>/<zone>/env                NAME=value, a line for each: part of the set
//! <root>/<zone>.env                the same for the agent, out of the container's reach
//! ```

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use sekimore_vm_proto::enter::Zone;
use sekimore_vm_proto::files::{Set, ENV_FILE};

use crate::Config;

/// How long the container has to take a new set in, in seconds.
const HOOK_TIME: &str = "90";
/// What is kept of what it says then.
const SAID_MAX: u64 = 2048;

const NOW: &str = ".now";

/// For each zone one at a time: two `up` at once must not mix their sets, and a container that does
/// not answer must not keep the other zone waiting.
static TURN: [Mutex<()>; Zone::ALL.len()] = [Mutex::new(()), Mutex::new(())];

/// Puts the set in place and has the container take it in.
pub fn take(set: &Set, cfg: &Config) -> Result<(), String> {
    if !set.arch.is_empty() && set.arch != std::env::consts::ARCH {
        return Err(format!(
            "the gateway's program is for {}, this is {}",
            set.arch,
            std::env::consts::ARCH
        ));
    }
    let _turn = TURN[set.zone as usize]
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    place(set, &cfg.files).map_err(|e| format!("{}: {e}", cfg.files.display()))?;
    hook(set.zone.as_str(), &cfg.hook)
}

fn gone(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// A file that is not there yet, with these rights whatever the umask is.
fn write(at: &Path, mode: u32, bytes: &[u8]) -> io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(at)?;
    f.write_all(bytes)?;
    f.set_permissions(fs::Permissions::from_mode(mode))
}

fn link(to: &Path, at: &Path) -> io::Result<()> {
    let new = at.with_file_name(".new");
    gone(fs::remove_file(&new))?;
    symlink(to, &new)?;
    fs::rename(new, at)
}

fn folder(at: &Path) -> io::Result<()> {
    match fs::create_dir(at) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        r => r?,
    }
    fs::set_permissions(at, fs::Permissions::from_mode(0o755))
}

fn place(set: &Set, root: &Path) -> io::Result<()> {
    let dir = root.join(set.zone.as_str());
    folder(&dir)?;
    let before = fs::read_link(dir.join(NOW)).ok();
    let number = |n: &OsStr| n.to_str()?.strip_prefix(".set-")?.parse::<u64>().ok();
    let names: Vec<_> = fs::read_dir(&dir)?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<io::Result<_>>()?;
    let n = names.iter().filter_map(|n| number(n)).max().unwrap_or(0) + 1;
    // the one in use stays when the next has its place: somebody may just have looked where a link
    // leads. All others go first, also what a full disk left half made: the room is for two
    for n in names.iter().filter(|n| number(n).is_some()) {
        if before.as_deref() != Some(Path::new(n)) {
            fs::remove_dir_all(dir.join(n))?;
        }
    }
    let new = format!(".set-{n}");
    folder(&dir.join(&new))?;
    let env: String = set.env.iter().map(|(n, v)| format!("{n}={v}\n")).collect();
    let mut files: Vec<(&str, u32, &[u8])> = set
        .files
        .iter()
        .map(|f| (&*f.name, if f.program { 0o555 } else { 0o444 }, &*f.bytes))
        .collect();
    if !env.is_empty() {
        files.push((ENV_FILE, 0o444, env.as_bytes()));
    }
    for (name, mode, bytes) in &files {
        write(&dir.join(&new).join(name), *mode, bytes)?;
        // it leads nowhere until the next step, and never to half a file
        if !names.iter().any(|n| n == name) {
            link(&Path::new(NOW).join(name), &dir.join(name))?;
        }
    }
    link(Path::new(&new), &dir.join(NOW))?;
    for n in &names {
        let used = n == NOW || files.iter().any(|f| n == f.0);
        if number(n).is_none() && !used {
            gone(fs::remove_file(dir.join(n)))?;
        }
    }
    let outside = root.join(format!("{}.env", set.zone.as_str()));
    if env.is_empty() {
        return gone(fs::remove_file(outside));
    }
    let new = outside.with_extension("env.new");
    gone(fs::remove_file(&new))?;
    write(&new, 0o644, env.as_bytes())?;
    fs::rename(new, outside)
}

/// Runs `<hook> <zone>`. What it says can come from the container: it is cut and has no control
/// characters.
fn hook(zone: &str, hook: &Path) -> Result<(), String> {
    let failed =
        |e: String| format!("the files are there, but the container did not take them in: {e}");
    let mut child = Command::new("timeout")
        .args(["-k", "5", HOOK_TIME])
        .arg(hook)
        .arg(zone)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| failed(e.to_string()))?;
    let mut said = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = (&mut out).take(SAID_MAX).read_to_end(&mut said);
        // the rest is not kept, and does not hold it up
        let _ = io::copy(&mut out, &mut io::sink());
    }
    let s = child.wait().map_err(|e| failed(e.to_string()))?;
    if s.success() {
        return Ok(());
    }
    let said: String = String::from_utf8_lossy(&said)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let said = said.trim();
    Err(failed(match (s.code(), said) {
        (Some(124 | 137), _) => format!("not done after {HOOK_TIME} s"),
        (_, "") => s.to_string(),
        _ => said.into(),
    }))
}
