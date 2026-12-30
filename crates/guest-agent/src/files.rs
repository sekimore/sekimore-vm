//! The files and variables of a zone's container that come from the gateway ([`Set`]). They lie in
//! a folder of the VM, one for each zone, which only the VM's root writes and which the container
//! has read-only.
//!
//! ```text
//! <root>/<zone>/.set-<n>/<name>    a set, never changed once it is in use
//! <root>/<zone>/.now               a link to the set in use: one rename changes all files at once
//! <root>/<zone>/<name>             a link to .now/<name>
//! <root>/<zone>.env                NAME=value, a line for each; not in the container
//! ```

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use sekimore_vm_proto::files::Set;

use crate::Config;

/// How long the container has to take a new set in, in seconds.
const HOOK_TIME: &str = "90";
/// What is kept of what it says then.
const SAID_MAX: u64 = 2048;

const NOW: &str = ".now";

/// One at a time: two `up` at once must not mix their sets.
static TURN: Mutex<()> = Mutex::new(());

/// Puts the set in place and has the container take it in.
pub fn take(set: &Set, cfg: &Config) -> Result<(), String> {
    if !set.arch.is_empty() && set.arch != std::env::consts::ARCH {
        return Err(format!(
            "the gateway's program is for {}, this is {}",
            set.arch,
            std::env::consts::ARCH
        ));
    }
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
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
    let new = format!(".set-{n}");
    folder(&dir.join(&new))?;
    for f in &set.files {
        let mode = if f.program { 0o555 } else { 0o444 };
        write(&dir.join(&new).join(&f.name), mode, &f.bytes)?;
        // it leads nowhere until the next step, and never to half a file
        if !names.iter().any(|n| *n == *f.name) {
            link(&Path::new(NOW).join(&f.name), &dir.join(&f.name))?;
        }
    }
    link(Path::new(&new), &dir.join(NOW))?;
    for n in &names {
        let at = dir.join(n);
        if number(n).is_some() {
            // the one before stays: somebody may just have looked where a link leads
            if before.as_deref() != Some(Path::new(n)) {
                fs::remove_dir_all(at)?;
            }
        } else if n != NOW && !set.files.iter().any(|f| *n == *f.name) {
            gone(fs::remove_file(at))?;
        }
    }
    let env = root.join(format!("{}.env", set.zone.as_str()));
    if set.env.is_empty() {
        return gone(fs::remove_file(env));
    }
    let lines: String = set.env.iter().map(|(n, v)| format!("{n}={v}\n")).collect();
    let new = env.with_extension("env.new");
    gone(fs::remove_file(&new))?;
    write(&new, 0o644, lines.as_bytes())?;
    fs::rename(new, env)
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
