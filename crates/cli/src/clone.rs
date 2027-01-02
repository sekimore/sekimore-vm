//! `sekimore-vm clone <url> <project> --to <folder>`: a project's first repository, fetched by git in
//! the trusted zone of the default zone VM (the host's git never reads it), while a temporary rule
//! opens the URL's host for trusted alone. Afterwards the rule is closed, and the host's folder is
//! synced with the clone, so that its `.sekimore/config.yml` can be looked at (`approve`). Nothing is
//! approved here.
//!
//! The rule is closed in every case: after git, on an error, at the time limit, on SIGINT, SIGTERM
//! and SIGHUP, and when this process is killed, by a guard: this binary again, in a process group
//! of its own, that closes it when our end of its stdin goes without a word. `up` closes anything
//! that is left all the same.
//!
//! While another project is approved (Issue #254), closing is putting its approved copy back in
//! force in trusted, signed again as `up` does; the sandbox keeps its rules throughout. What cannot
//! be put back (the copy, the key, a limit of the host config that is gone) is refused before
//! anything opens. When putting it back fails, trusted is closed, and the guard tries to put it
//! back until its time is over. When the upstream proxy of the settings cannot be set before the
//! rule, both zones are closed, as `up` does: nothing may go around it.
//!
//! `--json`, for a client without a terminal: one JSON object on a line for each step, on stdout,
//! and nothing else. The end of stdin cancels, as for `login --json`.
//!
//! - `{"event":"opened","host","zone":"trusted"}`: the host is open for trusted, git starts.
//! - `{"event":"progress","text","percent"}`: git's progress, at most four times a second.
//! - `{"event":"closed","host","approved"}`: the gateway says the rule is gone from trusted;
//!   `approved` is the project whose approved rules are in force there again, or null.
//! - `{"event":"syncing","folder","zone_folder"}`: the host's folder is set to be synced.
//! - last: `{"event":"done","project","url","folder","zone_folder","commit","config"}` (exit 0),
//!   `config` the host's path of `.sekimore/config.yml`, or null when the repository has none;
//!   or `{"event":"error","reason","error","closed","https","restored"}` (exit 1): `closed` is
//!   whether the gateway said the rule is gone (null: it was not opened), `https` for `reason`
//!   `ssh` only, `restored` when the rule was opened while a project is approved and the error
//!   came with its end: whether that project's rules are in force in trusted again.
//!
//! Reasons: `url`, `ssh`, `project`, `folder`, `folder-taken`, `approved` (what is approved could
//! not be put back in trusted afterwards: nothing was opened), `not-running`, `ceiling`,
//! `gateway`, `exists`, `git`, `timeout`, `cancelled`, `not-closed`, `not-restored`, `sync`,
//! `failed`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use sekimore_vm_api::enter::{exec_path, ExecRequest, Raw};
use sekimore_vm_api::{FolderState, VmState, PATH_STATUS};
use sekimore_vm_approve::clone::{self, Https};
use sekimore_vm_approve::key::Key;
use sekimore_vm_approve::review::safe;
use sekimore_vm_approve::store::{sha256_hex, Approval, Request, Store};
use sekimore_vm_approve::{apply, check, close, in_force, way_out, InForce};
use sekimore_vm_proto::enter::Zone as Tenant;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::folders::valid_name;
use sekimore_vm_service::sock::Stream;
use serde::Serialize;

use crate::approve::{
    approved_back, host_settings, open_store, trusted_files, trusted_zone, zones, Back, Rest,
};

pub const USAGE: &str =
    "       sekimore-vm clone <https URL> <project> --to <folder> [--timeout <n>s|m|h] [--json]";
/// The guard's first argument (hidden).
pub const GUARD: &str = "__clone-guard";
/// What we tell the guard when the rule is closed, or was never opened.
const DONE: &[u8] = b"done\n";
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// How long the guard looks for the rule: the daemon gives a step in the gw VM 90 s.
const GUARD_WAITS: Duration = Duration::from_secs(120);
/// How often the folder's state is looked at.
const POLL: Duration = Duration::from_millis(500);
/// Progress lines of `--json`, at most one in this time.
const PROGRESS: Duration = Duration::from_millis(250);
/// The zone's folder that the repository goes to: `/work/<project>`.
const WORK: &str = "/work";

/// What runs in trusted, as `dev`: `sh -c SCRIPT sekimore-clone <url> <project>`. The URL is an
/// argument, never a part of the script. Git runs in the background, so that the hang-up of a
/// cancelled session, which reaches `sh`, ends it at once (`sh` runs a trap only between commands).
/// Git writes into a hidden folder in trusted's own home: `/work` is the sandbox's too, and a
/// `.git/config` it changed there while git runs (a filter, fsmonitor) would run its commands in
/// trusted. Only the finished tree is copied into a hidden folder beside the target and renamed
/// into place; no git runs on it after. Both are removed when something fails (or by the next
/// clone, when the zone VM stopped in between). Exit 90: the target is there; 91: no git; 92: no
/// room for the temporary folders, or the copy or the rename failed; otherwise git's. Last on
/// stdout: `commit=` and `config=`.
const SCRIPT: &str = r#"set -u
url=$1 p=$2
dest=/work/$p
for d in "${HOME:?}"/.sekimore-clone-* /work/.sekimore-clone-*; do [ -d "$d" ] && rm -rf -- "${d:?}"; done
if [ -e "$dest" ] || [ -L "$dest" ]; then echo "$dest is there already" >&2; exit 90; fi
command -v git >/dev/null 2>&1 || { echo "no git in this container" >&2; exit 91; }
tmp= stage= kid=
trap '[ -z "$tmp" ] || rm -rf -- "${tmp:?}"; [ -z "$stage" ] || rm -rf -- "${stage:?}"' EXIT
trap '[ -z "$kid" ] || { kill $kid; wait $kid; }; exit 129' HUP
trap '[ -z "$kid" ] || { kill $kid; wait $kid; }; exit 130' INT
trap '[ -z "$kid" ] || { kill $kid; wait $kid; }; exit 143' TERM
tmp=$(mktemp -d "${HOME:?}/.sekimore-clone-XXXXXXXX") || exit 92
chmod 700 "$tmp" || exit 92
# git with the options every call takes. It replaces its shell: call it only in a subshell
g() {
  exec env GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_TERMINAL_PROMPT=0 \
    GIT_ASKPASS=/bin/false SSH_ASKPASS=/bin/false GIT_LFS_SKIP_SMUDGE=1 GIT_ALLOW_PROTOCOL=https \
    git -c protocol.allow=never -c protocol.https.allow=always -c credential.helper= \
    -c core.hooksPath=/dev/null -c submodule.recurse=false -c core.fsmonitor=false \
    -c http.followRedirects=false "$@"
}
(g clone --progress --no-recurse-submodules -- "$url" "$tmp/r") &
kid=$!
wait $kid || exit $?
kid=
head=$(g -C "$tmp/r" rev-parse --verify -q HEAD 2>/dev/null || true)
cfg=no
if [ -f "$tmp/r/.sekimore/config.yml" ] && [ ! -L "$tmp/r/.sekimore/config.yml" ] && [ ! -L "$tmp/r/.sekimore" ]; then cfg=yes; fi
if [ -e "$dest" ] || [ -L "$dest" ]; then echo "$dest is there already" >&2; exit 90; fi
stage=$(mktemp -d /work/.sekimore-clone-XXXXXXXX) || exit 92
cp -a -- "$tmp/r" "$stage/r" || exit 92
mv -T -- "$stage/r" "$dest" || exit 92
printf 'commit=%s\nconfig=%s\n' "$head" "$cfg"
"#;

#[derive(Debug, PartialEq, Eq)]
struct Args {
    url: String,
    project: String,
    to: String,
    timeout: Duration,
    json: bool,
}

fn duration(s: &str) -> Option<Duration> {
    let (n, unit) = s.split_at(s.len().checked_sub(1)?);
    let n: u64 = n.parse().ok().filter(|n| *n > 0)?;
    let secs = match unit {
        "s" => n,
        "m" => n.checked_mul(60)?,
        "h" => n.checked_mul(3600)?,
        _ => return None,
    };
    (secs <= 24 * 3600).then(|| Duration::from_secs(secs))
}

fn parse(args: &[String]) -> Option<Args> {
    let (mut free, mut to, mut timeout, mut json) = (Vec::new(), None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--to" if to.is_none() => to = Some(it.next()?.clone()),
            "--timeout" if timeout.is_none() => timeout = Some(duration(it.next()?)?),
            // a URL with a leading - is refused as a URL, below, not taken for an option
            "--" => free.extend(it.by_ref().cloned()),
            a if a.starts_with("--") => return None,
            a => free.push(a.to_string()),
        }
    }
    let [url, project] = <[String; 2]>::try_from(free).ok()?;
    Some(Args {
        url,
        project,
        to: to.filter(|t| !t.is_empty())?,
        timeout: timeout.unwrap_or(TIMEOUT),
        json,
    })
}

/// A line of `--json`; `event` comes first.
#[derive(Serialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Event<'a> {
    Opened {
        host: &'a str,
        zone: &'a str,
    },
    Progress {
        text: String,
        percent: Option<u8>,
    },
    Closed {
        host: &'a str,
        approved: Option<&'a str>,
    },
    Syncing {
        folder: String,
        zone_folder: String,
    },
    Done {
        project: &'a str,
        url: &'a str,
        folder: String,
        zone_folder: String,
        commit: Option<String>,
        config: Option<String>,
    },
    Error {
        reason: &'static str,
        error: String,
        closed: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        https: Option<String>,
        /// The zone's folder, when the clone is there and stays: `clone` again says `exists`.
        #[serde(skip_serializing_if = "Option::is_none")]
        kept: Option<String>,
        /// While a project is approved: whether its rules are in force in trusted again.
        #[serde(skip_serializing_if = "Option::is_none")]
        restored: Option<bool>,
    },
}

/// Why it did not end well.
#[derive(Debug)]
struct Fail {
    reason: &'static str,
    error: String,
    /// `None`: the rule was not opened.
    closed: Option<bool>,
    https: Option<String>,
    kept: Option<String>,
    /// `None`: nothing is approved, or the rule was not opened.
    restored: Option<bool>,
}

fn fail(reason: &'static str, error: impl Into<String>) -> Fail {
    Fail {
        reason,
        error: error.into(),
        closed: None,
        https: None,
        kept: None,
        restored: None,
    }
}

impl Fail {
    fn after(mut self, closed: bool) -> Fail {
        self.closed = Some(closed);
        self
    }
}

/// Stdout and stderr for the person, or stdout's lines for a client.
struct Out {
    json: bool,
    gone: bool,
    last_progress: Option<Instant>,
}

impl Out {
    fn line(&mut self, e: &Event) {
        if !self.json {
            return self.text(e);
        }
        let Ok(v) = serde_json::to_string(e) else {
            return;
        };
        let mut o = std::io::stdout().lock();
        self.gone = self.gone || writeln!(o, "{v}").and_then(|()| o.flush()).is_err();
    }

    fn text(&self, e: &Event) {
        match e {
            Event::Opened { host, zone } => eprintln!("opened {host} for {zone} while git runs"),
            Event::Progress { .. } => {}
            Event::Closed { host, approved } => match approved {
                Some(p) => {
                    eprintln!("closed {host} again: {p}'s approved rules are in force in trusted")
                }
                None => eprintln!("closed {host} again"),
            },
            Event::Syncing {
                folder,
                zone_folder,
            } => eprintln!("syncing {} with the zones' {zone_folder}", safe(folder)),
            Event::Done {
                project,
                url,
                folder,
                config,
                ..
            } => {
                println!("cloned {url} into {}", safe(folder));
                match config.as_deref().map(safe) {
                    Some(c) => {
                        let q = if c.contains(' ') { "\"" } else { "" };
                        println!(
                            "look at its rules: sekimore-vm approve {project} --file {q}{c}{q}"
                        );
                    }
                    None => println!("it has no .sekimore/config.yml: nothing is open for it"),
                }
            }
            Event::Error { error, .. } => eprintln!("sekimore-vm: clone: {error}"),
        }
    }

    /// One line of git's stderr, of the `\r`-separated progress as well.
    fn progress(&mut self, text: &str) {
        let text = safe(text.trim());
        if text.is_empty() {
            return;
        }
        let percent = text
            .split_once('%')
            .and_then(|(a, _)| a.rsplit(' ').next()?.parse::<u8>().ok())
            .filter(|p| *p <= 100);
        let now = Instant::now();
        // what is not a count (a warning, an error) is never left out
        let soon = self
            .last_progress
            .is_some_and(|l| now.duration_since(l) < PROGRESS);
        if percent.is_some_and(|p| p < 100) && soon {
            return;
        }
        self.last_progress = Some(now);
        self.line(&Event::Progress { text, percent });
    }
}

/// Why it was stopped: 0 not, a signal's number, or one of these.
static WHY: AtomicI32 = AtomicI32::new(0);
const BY_STDIN: i32 = -1;
const BY_TIME: i32 = -2;
/// The session in trusted, for the stops: closing it ends git (the guest agent hangs it up).
static SESSION: OnceLock<Stream> = OnceLock::new();
#[cfg(unix)]
static SESSION_FD: AtomicI32 = AtomicI32::new(-1);

fn stop(why: i32) {
    let _ = WHY.compare_exchange(0, why, Ordering::SeqCst, Ordering::SeqCst);
    if let Some(s) = SESSION.get() {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
}

/// SIGTERM, SIGINT and SIGHUP, Ctrl-C on Windows, the time limit, and with `--json` the end of stdin.
fn stops(json: bool, deadline: Instant) {
    #[cfg(unix)]
    {
        extern "C" fn on(sig: libc::c_int) {
            let _ = WHY.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
            let fd = SESSION_FD.load(Ordering::SeqCst);
            if fd >= 0 {
                // shutdown(2) may be called in a signal handler
                unsafe { libc::shutdown(fd, libc::SHUT_RDWR) };
            }
        }
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            unsafe { libc::signal(sig, on as extern "C" fn(libc::c_int) as libc::sighandler_t) };
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        unsafe extern "system" fn on(_: u32) -> i32 {
            stop(2);
            1
        }
        unsafe { SetConsoleCtrlHandler(Some(on), 1) };
    }
    std::thread::spawn(move || {
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(200));
        }
        stop(BY_TIME);
    });
    if json {
        std::thread::spawn(|| {
            let mut b = [0u8; 256];
            let mut i = std::io::stdin().lock();
            loop {
                match i.read(&mut b) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            stop(BY_STDIN);
        });
    }
}

/// Whether it was stopped, as a failure.
fn stopped() -> Option<Fail> {
    match WHY.load(Ordering::SeqCst) {
        0 => None,
        BY_TIME => Some(fail("timeout", "the time limit (--timeout) is over")),
        BY_STDIN => Some(fail("cancelled", "cancelled: stdin ended")),
        #[cfg(unix)]
        libc::SIGTERM => Some(fail("cancelled", "cancelled by SIGTERM")),
        #[cfg(unix)]
        libc::SIGHUP => Some(fail("cancelled", "cancelled by SIGHUP")),
        _ => Some(fail("cancelled", "cancelled by SIGINT")),
    }
}

pub fn main(paths: Option<Paths>, args: &[String]) -> ExitCode {
    let Some(a) = parse(args) else {
        eprintln!("usage:\n{USAGE}");
        return ExitCode::from(2);
    };
    let mut out = Out {
        json: a.json,
        gone: false,
        last_progress: None,
    };
    let r = match &paths {
        Some(p) => run(p, &a, &mut out),
        None => Err(fail("failed", "no home folder: set SEKIMORE_VM_HOME")),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(f) => {
            out.line(&Event::Error {
                reason: f.reason,
                error: f.error,
                closed: f.closed,
                https: f.https,
                kept: f.kept,
                restored: f.restored,
            });
            ExitCode::FAILURE
        }
    }
}

fn shown(p: &Path) -> String {
    safe(&p.display().to_string())
}

/// The host's folder, if it can be the project's: not yet there, or an empty folder.
fn folder(paths: &Paths, to: &str) -> Result<PathBuf, Fail> {
    let bad = |e: String| fail("folder", e);
    let to = match (to.strip_prefix('~'), &paths.user) {
        (Some(rest), Some(u)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            u.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => std::path::absolute(to).map_err(|e| bad(e.to_string()))?,
    };
    if to.to_str().is_none() {
        return Err(bad("the path is not Unicode".into()));
    }
    if let Some(why) = paths.not_shareable(&to) {
        return Err(bad(format!("{} cannot be synced: {why}", shown(&to))));
    }
    match std::fs::symlink_metadata(&to) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(to),
        Err(e) => Err(bad(format!("{}: {e}", shown(&to)))),
        Ok(m) if !m.is_dir() => Err(bad(format!("{} is not a folder", shown(&to)))),
        Ok(_) => match std::fs::read_dir(&to).map(|mut d| d.next().is_none()) {
            Ok(true) => Ok(to),
            Ok(false) => Err(bad(format!(
                "{} is not empty: nothing is cloned over it",
                shown(&to)
            ))),
            Err(e) => Err(bad(format!("{}: {e}", shown(&to)))),
        },
    }
}

fn run(paths: &Paths, a: &Args, out: &mut Out) -> Result<(), Fail> {
    let deadline = Instant::now() + a.timeout;
    let url = clone::parse(&a.url).map_err(|e| Fail {
        https: e.https,
        ..fail(e.reason, e.error)
    })?;
    if !valid_name(&a.project) {
        return Err(fail(
            "project",
            "a project's name is 1 to 64 of a-z 0-9 -, not starting with -",
        ));
    }
    let to = folder(paths, &a.to)?;
    let synced = sekimore_vm_service::folders::settings(paths).map_err(|e| fail("failed", e))?;
    if let Some(f) = synced.first() {
        return Err(fail(
            "folder-taken",
            format!(
                "{}.folders.{} is synced with {} already, and only one folder can be synced yet",
                f.project,
                f.name,
                shown(&f.host)
            ),
        ));
    }
    let zone_folder = format!("{WORK}/{}", a.project);
    // what the settings would refuse after the clone is refused before it (a name never synced)
    crate::folders::check(
        paths,
        (&a.project, "work"),
        &to.display().to_string(),
        &zone_folder,
    )
    .map_err(|e| fail("project", e))?;
    let st = crate::call(paths, "GET", PATH_STATUS, Duration::from_secs(30))
        .map_err(|e| fail("not-running", e))?
        .ok_or_else(|| {
            fail(
                "not-running",
                "the VMs do not run: sekimore-vm up starts them",
            )
        })?;
    for vm in ["gw", sekimore_vm_api::DEFAULT_VM] {
        if !st
            .vms
            .iter()
            .any(|v| v.name == vm && v.state == VmState::Running)
        {
            return Err(fail(
                "not-running",
                format!("the {vm} VM does not run: sekimore-vm up starts it"),
            ));
        }
    }
    let settings = host_settings(paths).map_err(|e| fail("failed", e))?;
    let rule_settings =
        clone::settings(&settings.document, &a.project).map_err(|e| fail("failed", e))?;
    stops(a.json, deadline);

    let store = open_store(paths).map_err(|e| fail("failed", e))?;
    let lock = store.lock().map_err(|e| fail("failed", e.to_string()))?;
    // trusted gets the approved rules back afterwards: what could not be put back is not opened
    let back = approved_back(paths, &store).map_err(|e| {
        fail(
            "approved",
            format!("the approved rules could not be put back in trusted after the clone: {e}"),
        )
    })?;
    let cloned = opened(
        paths,
        &store,
        a,
        &url,
        &rule_settings,
        &settings,
        back.as_ref(),
        out,
    );
    drop(lock);
    let cloned = cloned?;

    let made = !to.exists();
    let keep = |f: Fail| {
        Fail {
            error: format!(
                "{}. The clone stays in the zones' {zone_folder}: sekimore-vm config {}.folders.work <folder> --vm {zone_folder} syncs it",
                f.error, a.project
            ),
            kept: Some(zone_folder.clone()),
            ..f
        }
        .after(true)
    };
    std::fs::create_dir_all(&to)
        .map_err(|e| keep(fail("folder", format!("{}: {e}", shown(&to)))))?;
    // anything in it since the first look is not ours to sync over
    let here = folder(paths, &to.display().to_string()).map_err(keep)?;
    let text = here.display().to_string();
    let set = crate::folders::set(paths, (&a.project, "work"), Some(text), Some(&zone_folder));
    match set {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return Err(keep(fail("sync", format!("set, but not in force: {e}")))),
        Err(e) => {
            if made {
                let _ = std::fs::remove_dir(&here);
            }
            return Err(keep(fail("folder", e)));
        }
    }
    // whole, for a client (the path is Unicode, see `folder`); made safe where a terminal shows it
    out.line(&Event::Syncing {
        folder: here.display().to_string(),
        zone_folder: zone_folder.clone(),
    });
    let config = here.join(".sekimore").join("config.yml");
    wait_synced(paths, &a.project, cloned.config.then_some(&config)).map_err(keep)?;
    out.line(&Event::Done {
        project: &a.project,
        url: &url.url,
        folder: here.display().to_string(),
        zone_folder,
        commit: cloned.commit,
        config: cloned.config.then(|| config.display().to_string()),
    });
    Ok(())
}

/// What the script said of the clone.
struct Cloned {
    commit: Option<String>,
    config: bool,
}

/// Opens the host for trusted, clones, and closes it again (puts `back` in force there again): the
/// guard does it if this process ends before.
#[allow(clippy::too_many_arguments)]
fn opened(
    paths: &Paths,
    store: &Store,
    a: &Args,
    url: &Https,
    rule_settings: &[u8],
    settings: &sekimore_vm_approve::settings::Settings,
    back: Option<&Back>,
    out: &mut Out,
) -> Result<Cloned, Fail> {
    let gw = Rest(paths);
    let tz = [trusted_zone()];
    let gateway = |e: String| fail("gateway", e);
    // a rule that a clone killed with its guard left; with nothing approved it is nobody's (with an
    // approval, the rule of this clone is replaced by it at the end)
    if back.is_none() {
        let left = in_force(&gw, &tz, "").map_err(gateway)?;
        if let Some(InForce::Approved { .. }) = left.first() {
            close(&gw, &tz).map_err(gateway)?;
        }
    }
    let rule = Request {
        bytes: clone::rule(&url.host),
    };
    let (checked, _) = check(&gw, &rule, &a.project, None, rule_settings).map_err(gateway)?;
    let over = checked
        .over_ceiling
        .iter()
        .flatten()
        .chain(checked.held_back.iter().flatten());
    if let Some(c) = over.map(|c| &c.entry).next() {
        return Err(fail(
            "ceiling",
            format!("the host config keeps {} closed", safe(c)),
        ));
    }
    let opens = checked.changes.as_ref().map(|c| c.added.as_slice());
    let one = matches!(opens, Some([c]) if c.entry == url.host && c.effect == "opens");
    if !checked.ok || !one {
        let errors = checked.errors.iter().map(|e| safe(e)).collect::<Vec<_>>();
        return Err(gateway(format!(
            "the gateway does not read the rule as opening {} alone{}",
            url.host,
            if errors.is_empty() {
                String::new()
            } else {
                format!(": {}", errors.join("; "))
            }
        )));
    }
    let key = Key::load_or_create(&store.key_file())
        .map_err(|e| fail("failed", format!("{}: {e}", store.key_file().display())))?;
    let id = rule.version();
    let files_of = back.and_then(|b| b.files_of.as_deref());
    let mut guard = Guard::start(&id, files_of).map_err(|e| fail("failed", e))?;
    if let Some(f) = stopped() {
        guard.done();
        return Err(f);
    }
    let approval = Approval {
        project: a.project.clone(),
        file: PathBuf::new(),
        sha256: sha256_hex(&rule.bytes),
        caller_keys: Vec::new(),
        limits: Vec::new(),
        at_unix: 0,
        trusted_dockerfile: None,
    };
    let applied = way_out(&gw, &zones(), &key, settings.proxy)
        .and_then(|()| apply(&gw, &tz, &key, &approval, &rule.bytes, rule_settings));
    let cloned = match applied {
        Err(e) => Err(gateway(format!(
            "the rule for {} is not in force: {e}",
            url.host
        ))),
        Ok(()) => {
            out.line(&Event::Opened {
                host: &url.host,
                zone: Tenant::Trusted.as_str(),
            });
            match stopped() {
                Some(f) => Err(f),
                None => git(paths, a, url, out),
            }
        }
    };
    // also when the apply failed: part of it may be in force
    let ended = end(paths, back);
    // the files a trusted that was stopped meanwhile wants are still owed: the guard brings them
    if matches!(ended, Ok(true)) {
        guard.done();
    }
    let ended = ended.map(|_| ());
    // otherwise the guard is not told: when it is dropped, its stdin ends and it closes trusted (puts
    // the approved rules back) again until its time is over
    let approved = back.map(|b| b.approval.project.as_str());
    let restored = back.map(|_| ended.is_ok());
    let closed = !matches!(ended, Err((false, _)));
    if closed {
        let host = &url.host;
        out.line(&Event::Closed {
            host,
            approved: approved.filter(|_| ended.is_ok()),
        });
    }
    let up = match approved {
        Some(p) => format!("sekimore-vm up puts {p}'s approved rules back"),
        None => "sekimore-vm up closes it".into(),
    };
    let left = |e: &str| match closed {
        true => format!(
            "{} is closed again, but {}'s approved rules are not in force in trusted ({e}): {up}",
            url.host,
            approved.unwrap_or_default()
        ),
        false => format!("{} may still be open for trusted ({e}): {up}", url.host),
    };
    let done = |f: Fail| Fail { restored, ..f }.after(closed);
    match (cloned, ended) {
        (Ok(c), Ok(())) => Ok(c),
        (Err(f), Ok(())) => Err(done(f)),
        (Ok(_), Err((_, e))) => Err(done(Fail {
            kept: Some(format!("{WORK}/{}", a.project)),
            ..fail(
                if closed { "not-restored" } else { "not-closed" },
                format!(
                    "cloned into the zones' {WORK}/{}, but {}",
                    a.project,
                    left(&e)
                ),
            )
        })),
        (Err(f), Err((_, e))) => Err(done(Fail {
            error: format!("{}. And {}", f.error, left(&e)),
            ..f
        })),
    }
}

/// Ends the rule in trusted: puts the approved rules back in force there, or closes it when nothing
/// is approved. When they cannot be put back, trusted is closed. `Ok`: whether the containers have
/// the gateway's files of now too. `Err`: whether the rule is gone all the same, and why it did
/// not end well.
fn end(paths: &Paths, back: Option<&Back>) -> Result<bool, (bool, String)> {
    let (gw, tz) = (Rest(paths), [trusted_zone()]);
    let Some(b) = back else {
        return close(&gw, &tz).map(|()| true).map_err(|e| (false, e));
    };
    let Err(e) = b.put(paths) else {
        return Ok(trusted_files(paths, b.files_of.as_deref()).is_ok());
    };
    match close(&gw, &tz) {
        Ok(()) => Err((true, e)),
        Err(c) => Err((false, format!("{e}; closing trusted: {c}"))),
    }
}

/// Runs the script in trusted.
fn git(paths: &Paths, a: &Args, url: &Https, out: &mut Out) -> Result<Cloned, Fail> {
    let req = ExecRequest {
        command: [
            "sh",
            "-c",
            SCRIPT,
            "sekimore-clone",
            url.url.as_str(),
            a.project.as_str(),
        ]
        .map(String::from)
        .to_vec(),
        root: false,
        // for a terminal the daemon cleans git's progress; a client gets each line made safe here
        raw: Raw {
            stdout: true,
            stderr: a.json,
        },
        tty: None,
    };
    let body = serde_json::to_vec(&req).map_err(|e| fail("failed", e.to_string()))?;
    let conn = crate::enter::ask(paths, &exec_path(Tenant::Trusted.as_str()), &body)
        .map_err(|e| fail("failed", e))?;
    let own = conn
        .try_clone()
        .map_err(|e| fail("failed", e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        SESSION_FD.store(own.as_raw_fd(), Ordering::SeqCst);
    }
    let _ = SESSION.set(own);
    // a stop before the session was there
    if WHY.load(Ordering::SeqCst) != 0 {
        stop(0);
    }
    let (mut said, mut partial, mut last) = (Vec::new(), Vec::new(), String::new());
    let json = a.json;
    let code = crate::enter::session_with(
        conn,
        false,
        Some(Vec::new()),
        |b| {
            if said.len() < 64 * 1024 {
                said.extend_from_slice(b);
            }
            Ok(())
        },
        |b| {
            partial.extend_from_slice(b);
            while let Some(i) = partial.iter().position(|c| *c == b'\r' || *c == b'\n') {
                let line = String::from_utf8_lossy(&partial[..i]).into_owned();
                partial.drain(..=i);
                if !line.trim().is_empty() && !line.contains('%') {
                    last = safe(line.trim());
                }
                if json {
                    out.progress(&line);
                }
            }
            if partial.len() > 4096 {
                partial.clear();
            }
            match json {
                true => Ok(()),
                false => crate::tty::write(&mut std::io::stderr(), b),
            }
        },
    );
    if let Some(f) = stopped() {
        return Err(f);
    }
    let code = code.map_err(|e| fail("failed", e))?;
    let said = String::from_utf8_lossy(&said);
    let value = |k: &str| {
        said.lines()
            .find_map(|l| l.strip_prefix(k))
            .map(|v| safe(v.trim()))
    };
    let last = if last.is_empty() {
        String::new()
    } else {
        format!(": {last}")
    };
    match code {
        0 => Ok(Cloned {
            commit: value("commit=").filter(|c| !c.is_empty()),
            config: value("config=").as_deref() == Some("yes"),
        }),
        90 => Err(fail(
            "exists",
            format!("the zones' {WORK}/{} is there already", a.project),
        )),
        91 => Err(fail("git", "there is no git in trusted")),
        92 => Err(fail(
            "failed",
            format!("the clone could not be put in place{last}"),
        )),
        c => Err(fail("git", format!("git ended with {c}{last}"))),
    }
}

/// Until the folder is synced, and its `.sekimore/config.yml` is on the host if the clone had one.
fn wait_synced(paths: &Paths, project: &str, config: Option<&Path>) -> Result<(), Fail> {
    loop {
        if let Some(f) = stopped() {
            return Err(f);
        }
        let st = crate::call(paths, "GET", PATH_STATUS, Duration::from_secs(30))
            .map_err(|e| fail("sync", e))?
            .ok_or_else(|| fail("sync", "the daemon ended"))?;
        let f = st
            .folders
            .iter()
            .find(|f| f.project == project && f.name == "work");
        let why = |f: &sekimore_vm_api::FolderStatus| f.error.clone().unwrap_or_default();
        match f {
            Some(f) if f.state == FolderState::Synced && f.pending == 0 => {
                if config.is_none_or(|c| c.is_file()) {
                    return Ok(());
                }
            }
            Some(f) if f.state == FolderState::Paused => {
                return Err(fail(
                    "sync",
                    format!("the folder's sync waits for an answer: sekimore-vm sync {project}"),
                ))
            }
            Some(f) if matches!(f.state, FolderState::Failed | FolderState::Refused) => {
                return Err(fail(
                    "sync",
                    format!("the folder is not synced: {}", why(f)),
                ))
            }
            _ => {}
        }
        std::thread::sleep(POLL);
    }
}

/// The guard's end: it closes the rule unless told that it is done.
struct Guard {
    child: std::process::Child,
    told: bool,
}

impl Guard {
    /// `files_of`: the instance of trusted whose files its containers have, while a project is
    /// approved.
    fn start(id: &str, files_of: Option<&str>) -> Result<Guard, String> {
        let exe = std::env::current_exe().map_err(|e| format!("the guard: {e}"))?;
        let mut c = std::process::Command::new(exe);
        c.arg(GUARD)
            .arg(id)
            .args(files_of)
            .stdin(Stdio::piped())
            // nothing of ours stays open in it: a client reads our stdout to its end
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // a client that ends our process group does not end it
            c.process_group(0);
        }
        let child = c.spawn().map_err(|e| format!("the guard: {e}"))?;
        Ok(Guard { child, told: false })
    }

    /// The rule is closed, or was never opened.
    fn done(&mut self) {
        if let Some(mut i) = self.child.stdin.take() {
            let _ = i.write_all(DONE);
        }
        self.told = true;
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.told {
            // its stdin ends: it closes the rule
            drop(self.child.stdin.take());
        }
    }
}

/// The guard: waits for its stdin to end. Without [`DONE`] before, it closes trusted if the rule
/// with this id is what is in force there; whatever came after it (an approval) stays. While a
/// project is approved, it puts its rules back in trusted instead, whenever they are not in force
/// there, until its time is over: the rule may still be on its way, and the approved rules are
/// what was there before it, too. Then trusted's containers get the gateway's files, when its
/// tenant is another instance than the one whose files they have (the second argument).
///
/// Every clone of one host has the same id: an older guard does not take a newer clone's rule for
/// its own, as the client holds the approval lock from before its rule until after its end.
pub fn guard(paths: Option<Paths>, args: &[String]) -> ExitCode {
    let mut told = Vec::new();
    let _ = std::io::stdin().take(64).read_to_end(&mut told);
    if told == DONE {
        return ExitCode::SUCCESS;
    }
    let (Some(paths), Some((id, files_of))) = (paths, args.split_first()) else {
        return ExitCode::from(2);
    };
    let mut files_of = match files_of {
        [] => None,
        [i] => Some(i.clone()),
        _ => return ExitCode::from(2),
    };
    let store = Store::new(paths.approvals.clone());
    let gw = Rest(&paths);
    let tz = [trusted_zone()];
    // the client may have been killed while the rule was on its way to the gateway: until it is
    // there, or something else is (an approval), or the daemon's time for it is over, and once
    // more after that
    let end = Instant::now() + GUARD_WAITS;
    // a lock, a close or a put that fails is tried again until then
    let mut failed = false;
    loop {
        let last = Instant::now() >= end;
        if let Ok(lock) = store.lock() {
            let now = in_force(&gw, &tz, "");
            let ours = matches!(now.as_deref().map(<[InForce]>::first),
                Ok(Some(InForce::Approved { version, .. })) if version == id);
            match approved_back(&paths, &store) {
                Ok(Some(b)) => {
                    let put = match b.in_force(&paths) {
                        Ok(true) => Ok(()),
                        _ => b.put(&paths),
                    };
                    // what cannot be put back does not leave the clone's host open
                    if put.is_err() && ours {
                        let _ = close(&gw, &tz);
                    }
                    let files = put.and_then(|()| trusted_files(&paths, files_of.as_deref()));
                    failed = match files {
                        Ok(i) => {
                            files_of = i;
                            false
                        }
                        Err(_) => true,
                    };
                }
                // cannot be put back: nothing of the clone stays, at least
                Err(_) => {
                    if ours {
                        let _ = close(&gw, &tz);
                    }
                    failed = true;
                }
                Ok(None) if ours => {
                    if close(&gw, &tz).is_ok() {
                        return ExitCode::SUCCESS;
                    }
                    failed = true;
                }
                Ok(None) => {
                    if let Ok(Some(InForce::Approved { .. })) =
                        now.as_deref().map(<[InForce]>::first)
                    {
                        return ExitCode::SUCCESS;
                    }
                    // not there (yet), or the gateway did not answer
                }
            }
            drop(lock);
        } else {
            failed = true;
        }
        if last {
            return if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &str) -> Option<Args> {
        let a: Vec<String> = a.split_whitespace().map(String::from).collect();
        parse(&a)
    }

    #[test]
    fn the_uses() {
        let a = p("https://git.example/a shop --to /tmp/shop").unwrap();
        assert_eq!(
            a,
            Args {
                url: "https://git.example/a".into(),
                project: "shop".into(),
                to: "/tmp/shop".into(),
                timeout: TIMEOUT,
                json: false,
            }
        );
        let a = p("--json --timeout 2h --to ~/x -- -u shop").unwrap();
        assert_eq!((a.url.as_str(), a.json), ("-u", true));
        assert_eq!(a.timeout, Duration::from_secs(7200));
        assert_eq!(
            p("u s --to t --timeout 90s").unwrap().timeout,
            Duration::from_secs(90)
        );
        for bad in [
            "",
            "u s",
            "u --to t",
            "u s x --to t",
            "u s --to",
            "u s --to t --to t",
            "u s --to t --timeout 0m",
            "u s --to t --timeout 5",
            "u s --to t --timeout 25h",
            "u s --to t --verbose",
        ] {
            assert_eq!(p(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_script_takes_the_url_as_an_argument() {
        assert!(!SCRIPT.contains("{url}"));
        assert!(SCRIPT.contains(r#"-- "$url" "$tmp/r""#));
        assert!(SCRIPT.contains("--no-recurse-submodules"));
        assert!(SCRIPT.contains("protocol.allow=never"));
        // every git call takes them, rev-parse too
        assert!(SCRIPT.contains("-c core.fsmonitor=false"));
        assert!(SCRIPT.contains("-c http.followRedirects=false"));
        assert!(SCRIPT.contains(r#"(g clone "#) && SCRIPT.contains(r#"$(g -C "$tmp/r" rev-parse"#));
        assert_eq!(SCRIPT.matches("git -c").count(), 1);
        // git writes only in trusted's home, never in /work that the sandbox sees
        assert!(SCRIPT.contains(r#"tmp=$(mktemp -d "${HOME:?}/.sekimore-clone-"#));
        assert!(SCRIPT.len() < sekimore_vm_proto::enter::START_MAX / 4);
    }
}
