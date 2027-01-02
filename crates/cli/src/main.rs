//! `sekimore-vm`: the CLI and the daemon, one binary.
//!
//! ```text
//! sekimore-vm up [-v] [--fresh]    start the daemon if needed, boot the gw VM and the zone VM; a
//!                                  suspended zone VM is restored (--fresh: booted from its disk)
//! sekimore-vm up --gateway [-v] [--json]
//!                                  start the daemon if needed and the gw VM alone, no zone VM; the
//!                                  approved rules in force again. Its disk has to be there. Plain
//!                                  up starts the default zone VM beside it; macOS
//! sekimore-vm up <name> [--json]   start a named zone VM beside the others (and the gw VM with the
//!                                  first); macOS
//! sekimore-vm down <name> [--json] stop it (and the gw VM with the last zone VM)
//! sekimore-vm status [-v] [--json] one line per VM and per wire
//! sekimore-vm fetch [-v] [--json]  the pinned gw and zone VM images, from the registry, placed
//!                                  where a disk is missing; up does it first when one is.
//!                                  --json: one JSON object on a line for each step, for a client
//!                                  without a terminal
//! sekimore-vm fetch --check [--json]
//!                                  ready, missing, busy or none, and the bytes there; no network
//! sekimore-vm down [-v]            power the guests off; the daemon exits; disks stay
//! sekimore-vm suspend [<zone>] [-v] [--json]
//!                                  save the zone VM's state to the disk; the gw VM powers off,
//!                                  never saved; the daemon exits. The next up restores the zone
//! sekimore-vm restart gw [-v]      boot the gw VM again; the zone VM and the wires stay up
//! sekimore-vm ls [--json]          the zone VMs: the default one (zone) and those created by name
//! sekimore-vm create <name> [--memory <16G>] [--cpus <n>] [--disk <160G>]
//!                                  record a zone VM; its disk is made at its first start
//! sekimore-vm rename <name> <new name>
//!                                  give a zone VM that does not run another name; its disk stays
//! sekimore-vm destroy <name> [--yes]
//!                                  delete a zone VM that does not run, and its disk
//! sekimore-vm shell sandbox|trusted [--root]
//!                                  a terminal in the zone's container
//! sekimore-vm exec sandbox|trusted [--root] [--raw] [--] <command> [<argument>...]
//!                                  a command in it: stdin, stdout, stderr and the exit code
//! sekimore-vm clone <https URL> <project> --to <folder> [--timeout <n>s|m|h] [--json]
//!                                  a project's first repository: git fetches it in trusted while
//!                                  the URL's host alone is open for trusted; then the folder is
//!                                  synced with the zones' /work/<project>. Approves nothing
//! sekimore-vm config <key> [<value> | --unset] | --list [--json] | --log [--json]
//!                                  the host config, kept in <home>/state.sqlite3
//! sekimore-vm config <project>.folders.work [<folder> [--vm <the zone's>] | --unset]
//!                                  the folder of the host that is synced with the zones' /work
//! sekimore-vm sync|restore [<project>] [--id <question>]
//!                                  the answer to a paused folder: go on, or put the files back
//! sekimore-vm ssh-config [--sandbox] [--file <ssh configuration>]|--check|--remove
//!                                  the SSH configuration for editors, for ~/.ssh/config to include
//! sekimore-vm ssh-proxy <zone>     ssh's connection to a container; ssh runs it
//! sekimore-vm approve [<project>] [--file <.sekimore/config.yml>] [--id <version>
//!                  [--trusted-id <version>]] [--all] [--json]
//!                                  what the project's rules (and trusted.Dockerfile beside them)
//!                                  would change; put in force after a yes. --json without --id:
//!                                  what a terminal shows, as one JSON object, changing nothing;
//!                                  with --id: the result as one JSON object
//! sekimore-vm approve [<project>] --withdraw   close the zones again
//! sekimore-vm approve --history <project>     what each approved version opened and closed
//! sekimore-vm login <name> [--host <forge>] [--json]    sign in to a forge, for the secret of that name
//! sekimore-vm logout <name> [--host <forge>] [--json]   forget that token
//!                                  --json: one JSON object on a line for each step, for a client
//!                                  without a terminal
//! sekimore-vm credentials set <name> [--profile <AWS profile>] [--expires <n>m|h|d]
//!                                  the value of a credential for a model provider that the approved
//!                                  rules name: from stdin or typed (never an argument), or an AWS
//!                                  profile's; kept in the daemon's memory until down
//! sekimore-vm credentials clear <name> | ls [--json]
//! sekimore-vm proxy password [--forget]        keep the password for the upstream proxy
//! sekimore-vm proxy check                      whether the gateway reaches it
//! sekimore-vm gw-config [--allow <tenant>=<name>,...] [--allow-tcp <tenant>=<host>:22,...]
//!                                  print the gw VM's gateway.yml: one tenant per wire
//! sekimore-vm boot-files <folder> --release <uname -r> --root <partuuid>
//!                        --kernel-sha256 <hex> --initrd-sha256 <hex>
//!                                  when an image is built: pin the vmlinuz and initrd.img in
//!                                  <folder>, so the VM boots them directly (sekimore_vm_vmm::boot)
//! ```

use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use sekimore_vm_api::{
    ErrorBody, Status, Up, VmState, VmStatus, Wait, DEFAULT_VM, PATH_DOWN, PATH_READY,
    PATH_RESTART_GW, PATH_STATUS, PATH_UP, PATH_WIRES,
};
use sekimore_vm_service::config::{Paths, VMS, WIRES};
use sekimore_vm_service::gwconf::{self, Allow};
use sekimore_vm_service::{daemon, relay, sizes, sys};
use sekimore_vm_vmm::boot::{self, Taken};

mod approve;
mod build;
mod clone;
mod config;
mod credentials;
mod enter;
mod fetch;
mod folders;
mod gateway_only;
mod login;
mod login_json;
mod proxy;
mod render;
mod ssh;
mod tty;
mod vms;

const USAGE: &str = "usage: sekimore-vm up|status|down [-v] [--json]
       sekimore-vm up --fresh [-v] [--json]
       sekimore-vm up --gateway [-v] [--json]
       sekimore-vm suspend [<zone>] [-v] [--json]
       sekimore-vm up|down <name> [--json]
       sekimore-vm restart gw [-v] [--json]
       sekimore-vm approve [<project>] [--file <.sekimore/config.yml>] [--id <version> [--trusted-id <version>]] [--all] [--json]
       sekimore-vm approve [<project>] --withdraw
       sekimore-vm approve --history <project>
       sekimore-vm gw-config [--allow <tenant>=<name>,...] [--allow-tcp <tenant>=<host>:<port>,...]
       sekimore-vm boot-files <folder> --release <uname -r> --root <partuuid> --kernel-sha256 <hex> --initrd-sha256 <hex>";

struct Opts {
    verbose: bool,
    json: bool,
    /// `up`: boot the zone VM from its disk, its saved state discarded.
    fresh: bool,
}

fn fail(cmd: &str, msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sekimore-vm: {cmd}: {msg}");
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    // the daemon starts each VMM process under this binary as its guard (Unix)
    #[cfg(unix)]
    if cmd == sekimore_vm_vmm::guard::ARG {
        let code = sekimore_vm_vmm::guard::main(&args[1..]);
        return ExitCode::from(code.clamp(0, 255) as u8);
    }
    if cmd == "gw-config" {
        return gw_config(&args[1..]);
    }
    if cmd == "boot-files" {
        return boot_files(&args[1..]);
    }
    if matches!(cmd, "shell" | "exec") {
        return enter::main(cmd, &args[1..]);
    }
    if cmd == "build" {
        return build::main(&args[1..]);
    }
    if cmd == "clone" {
        return clone::main(Paths::from_env(), &args[1..]);
    }
    if cmd == clone::GUARD {
        return clone::guard(Paths::from_env(), &args[1..]);
    }
    if cmd == "fetch" {
        return match Paths::from_env() {
            Some(p) => fetch::main(&p, &args[1..]),
            None => fail(cmd, "no home folder: set SEKIMORE_VM_HOME"),
        };
    }
    if matches!(cmd, "login" | "logout") {
        return login::main(Paths::from_env(), cmd, &args[1..]);
    }
    if cmd == "credentials" {
        return match Paths::from_env() {
            Some(p) => credentials::main(&p, &args[1..]),
            None => fail(cmd, "no home folder: set SEKIMORE_VM_HOME"),
        };
    }
    if cmd == "proxy" {
        return match Paths::from_env() {
            Some(p) => proxy::main(&p, &args[1..]),
            None => fail(cmd, "no home folder: set SEKIMORE_VM_HOME"),
        };
    }
    if cmd == "config" {
        return match Paths::from_env() {
            Some(p) => config::main(&p, &args[1..]),
            None => fail(cmd, "no home folder: set SEKIMORE_VM_HOME"),
        };
    }
    if matches!(cmd, "sync" | "restore") {
        return match Paths::from_env() {
            Some(p) => folders::main(cmd, &p, &args[1..]),
            None => fail(cmd, "no home folder: set SEKIMORE_VM_HOME"),
        };
    }
    if cmd == "ssh-config" {
        return ssh::ssh_config(&args[1..]);
    }
    if cmd == "ssh-proxy" {
        return ssh::ssh_proxy(&args[1..]);
    }
    if matches!(cmd, "ls" | "create" | "rename" | "destroy") {
        return match Paths::from_env() {
            Some(p) => vms::main(cmd, &p, &args[1..]),
            None => fail(cmd, "no home folder: set SEKIMORE_VM_HOME"),
        };
    }
    if cmd == "approve" {
        return match Paths::from_env() {
            Some(p) => approve::main(&p, &args[1..]),
            None => fail(cmd, "no home folder: set SEKIMORE_VM_HOME"),
        };
    }
    if cmd == "up" && args.iter().any(|a| a == "--gateway") {
        return gateway_only::main(&args[1..]);
    }
    let mut rest = &args[1..];
    let mut zone = DEFAULT_VM;
    if cmd == "suspend" {
        if let Some(z) = rest.first().filter(|a| !a.starts_with('-')) {
            zone = z;
            rest = &rest[1..];
        }
    }
    // a named zone VM; `zone` is the default one, as without a name
    if matches!(cmd, "up" | "down") {
        if let Some(name) = rest.iter().find(|a| !a.starts_with('-')) {
            let others: Vec<&String> = rest.iter().filter(|a| *a != name).collect();
            if others.iter().any(|a| *a != "--json")
                || rest.iter().filter(|a| !a.starts_with('-')).count() > 1
            {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
            if name != sekimore_vm_api::DEFAULT_VM {
                let Some(paths) = Paths::from_env() else {
                    return fail(cmd, "no home folder: set SEKIMORE_VM_HOME");
                };
                if cmd == "up" {
                    if let Err(e) =
                        fetch::before_up(&paths, sekimore_vm_service::images::Need::Named, false)
                    {
                        return fail(cmd, e);
                    }
                }
                return named(&paths, cmd, name, !others.is_empty());
            }
            rest = &[];
        }
    }
    if cmd == "restart" {
        // only the gw VM restarts on its own: the zone VM's wires end at the gateway
        if rest.first().map(String::as_str) != Some("gw") {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
        rest = &rest[1..];
    }
    let mut o = Opts {
        verbose: false,
        json: false,
        fresh: false,
    };
    for a in rest {
        match a.as_str() {
            "-v" | "--verbose" => o.verbose = true,
            "--json" => o.json = true,
            "--fresh" if cmd == "up" => o.fresh = true,
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    if matches!(cmd, "--version" | "version") {
        println!("sekimore-vm {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if matches!(cmd, "-h" | "--help" | "help") {
        println!(
            "{USAGE}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            fetch::USAGE,
            vms::USAGE,
            config::USAGE,
            login::USAGE,
            credentials::USAGE,
            proxy::USAGE,
            enter::USAGE,
            build::USAGE,
            ssh::USAGE,
            folders::USAGE
        );
        return ExitCode::SUCCESS;
    }
    let Some(paths) = Paths::from_env() else {
        return fail(cmd, "no home folder: set SEKIMORE_VM_HOME");
    };
    match cmd {
        "daemon" => match daemon::run(paths) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail("daemon", e),
        },
        "up" => up(&paths, &o),
        "status" => status(&paths, &o),
        "down" => down(&paths, &o),
        "suspend" => suspend(&paths, zone, &o),
        "restart" => restart_gw(&paths, &o),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// The approved rules again. What they newly let git sign is said at once, not after a wait that a
/// person may interrupt; and not into the JSON.
fn rules_again(paths: &Paths, o: &Opts) -> Result<Option<String>, String> {
    approve::again(paths, |l| {
        if o.json {
            eprintln!("{l}")
        } else {
            println!("{l}")
        }
    })
}

fn print(st: &Status, rules: Option<&approve::Rules>, o: &Opts) {
    let mut st = st.clone();
    if let Some(r) = rules {
        approve::signing(&mut st, r);
        approve::proxy(&mut st, r);
    }
    let st = &st;
    if o.json {
        let mut v = serde_json::to_value(st).unwrap_or_default();
        if let Some(r) = rules {
            v["rules"] = serde_json::to_value(r).unwrap_or_default();
        }
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        print!("{}", render::render(st, o.verbose));
        if let Some(r) = rules {
            print!("{}", approve::render(r, o.verbose));
        }
    }
}

/// The gateway has just started or was running: the approved rules again, then the wait at `path`,
/// then the status. The rules first: nobody in a container can delay them, and an interrupted wait
/// leaves them in force. The VMs run also when the rules do not get there; the exit code says so.
fn rules_then_wait(
    cmd: &str,
    paths: &Paths,
    st: Status,
    path: &str,
    o: &Opts,
) -> (ExitCode, Status) {
    let rules = rules_again(paths, o);
    // before the wait: trusted may be held until the zone VM is told what is approved. Not a
    // failure of the start: the wait says whether trusted runs
    // of the default zone VM, and only when it runs (a restart of the gw VM alone may leave it down)
    let zone = st
        .vms
        .iter()
        .any(|v| v.name == "zone" && v.state == sekimore_vm_api::VmState::Running);
    let said = match zone {
        true => approve::trusted_start(paths),
        false => None,
    };
    match said {
        Some(Ok(said)) => eprintln!("sekimore-vm: {cmd}: {said}"),
        Some(Err(e)) => eprintln!("sekimore-vm: {cmd}: {e}"),
        None => {}
    }
    let wait = Wait {
        closed: rules.is_ok() && approve::closed(paths),
    };
    let body = serde_json::to_vec(&wait).unwrap_or_default();
    // the daemon's limits: 20s for the wires, 180s for the containers
    let (st, late) = match call_with(paths, "POST", path, &body, Duration::from_secs(220)) {
        Ok(Some(now)) => (with_told_once(now, &st), None),
        Ok(None) => (st, Some("the daemon went away".to_string())),
        Err(e) => (st, Some(e)),
    };
    let rules = approve::files(paths, rules);
    print(&st, Some(&approve::look(paths, Some(&st))), o);
    let mut code = match rules {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(cmd, e),
    };
    if let Some(e) = late {
        code = fail(
            cmd,
            format!("whether the zones can be used is not known: {e}"),
        );
    }
    (code, st)
}

/// `now`, with what the answer before it said of a VM's last end and of the zone VM's saved state:
/// the daemon tells those once.
fn with_told_once(mut now: Status, before: &Status) -> Status {
    for v in &mut now.vms {
        let b = before.vms.iter().find(|b| b.name == v.name);
        if v.error.is_none() {
            v.error = b.and_then(|b| b.error.clone());
        }
        if v.resumed.is_none() {
            v.resumed = b.and_then(|b| b.resumed.clone());
        }
    }
    now
}

/// What `up` does unless [`all_run`]; then it only waits.
const STARTS_BOTH: &str = "it starts both VMs again, what runs in the containers ends";

/// Both VMs and both relays: what is missing may still come.
fn all_run(st: &Status) -> bool {
    st.vms.iter().all(|v| v.state == VmState::Running) && st.wires.iter().all(|w| w.relay)
}

/// What `status` shows when no daemon runs: everything stopped.
fn stopped(paths: &Paths) -> Status {
    let (sizes, mut notes) = match sizes::wanted(paths) {
        Ok(s) => (Some(s), vec![]),
        Err(e) => (
            None,
            vec![format!("the next up will refuse the settings: {e}")],
        ),
    };
    notes.extend(
        sizes
            .as_ref()
            .and_then(|s| sizes::host_note(paths, s.disk_mib)),
    );
    let mut vms: Vec<VmStatus> = VMS
        .iter()
        .map(|d| VmStatus {
            name: d.name.into(),
            state: VmState::Stopped,
            pid: None,
            ctl: false,
            boot: None,
            kernel: None,
            newer_kernel: None,
            kernel_checked: None,
            error: None,
            disk: paths.disk(d.name).display().to_string(),
            console: paths.console(d.name).display().to_string(),
            saved: None,
            resumed: None,
        })
        .collect();
    sekimore_vm_service::runtime::suspended(paths, &mut vms);
    Status {
        daemon: None,
        vms,
        wires: WIRES
            .iter()
            .map(|w| relay::wire_status(w.name, w.port, false, None))
            .collect(),
        folders: folders::stopped(paths),
        sizes,
        notes,
        not_ready: vec![],
    }
}

/// Sends a request; `Ok(None)` when no daemon runs.
fn call(
    paths: &Paths,
    method: &str,
    path: &str,
    timeout: Duration,
) -> Result<Option<Status>, String> {
    call_with(paths, method, path, b"", timeout)
}

fn call_with(
    paths: &Paths,
    method: &str,
    path: &str,
    body: &[u8],
    timeout: Duration,
) -> Result<Option<Status>, String> {
    let (code, body) = match daemon::request(paths, method, path, body, timeout) {
        Ok(r) => r,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e.to_string()),
    };
    if code == 200 {
        return serde_json::from_slice(&body)
            .map(Some)
            .map_err(|e| format!("bad answer from the daemon: {e}"));
    }
    let e = serde_json::from_slice::<ErrorBody>(&body)
        .map(|b| b.error)
        .unwrap_or_else(|_| format!("the daemon answered {code}"));
    Err(e)
}

/// What of the environment the daemon gets: what finds the person's folders and programs, the
/// agent that signs, and the system's own.
fn daemon_keeps(k: &str) -> bool {
    const KEEP: &[&str] = &[
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "PATH",
        "TMPDIR",
        "SSH_AUTH_SOCK",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "AWS_CONFIG_FILE",
        "AWS_SHARED_CREDENTIALS_FILE",
        "AWS_CA_BUNDLE",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "NO_PROXY",
        "no_proxy",
        "RUST_BACKTRACE",
        "USERPROFILE",
        "USERNAME",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "SystemRoot",
        "SystemDrive",
        "windir",
        "TEMP",
        "TMP",
        "ComSpec",
        "PATHEXT",
        "NUMBER_OF_PROCESSORS",
    ];
    let windows = cfg!(windows);
    KEEP.iter().any(|w| {
        if windows {
            w.eq_ignore_ascii_case(k)
        } else {
            *w == k
        }
    }) || k.starts_with("SEKIMORE_VM_")
        || k.starts_with("SVM_")
}

fn start_daemon(paths: &Paths) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    sys::private_dir(&paths.log_dir())
        .map_err(|e| format!("{}: {e}", paths.log_dir().display()))?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(paths.log_dir().join("daemon.log"))
        .map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    // not the whole environment of this shell, which a folder's tools (mise, direnv) may have set
    // from files a zone writes. The daemon leaves this folder itself, once it has its paths
    cmd.env_clear();
    for (k, v) in std::env::vars_os() {
        if k.to_str().is_some_and(daemon_keeps) {
            cmd.env(k, v);
        }
    }
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    let mut child =
        sys::spawn_detached(&mut cmd).map_err(|e| format!("starting the daemon: {e}"))?;
    let end = Instant::now() + Duration::from_secs(15);
    while Instant::now() < end {
        if daemon::running(paths) {
            return Ok(());
        }
        if let Ok(Some(s)) = child.try_wait() {
            return Err(format!(
                "the daemon exited ({s}); see {}",
                paths.log_dir().join("daemon.log").display()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("the daemon did not answer within 15s".into())
}

fn up(paths: &Paths, o: &Opts) -> ExitCode {
    // the pinned images, when a disk is missing (Issue #240)
    if let Err(e) = fetch::before_up(paths, sekimore_vm_service::images::Need::Up, o.verbose) {
        return fail("up", e);
    }
    if !daemon::running(paths) {
        if let Err(e) = start_daemon(paths) {
            return fail("up", e);
        }
    }
    let body = serde_json::to_vec(&Up { fresh: o.fresh }).unwrap_or_default();
    // up to 40s for a VM that is ending; the boot waits up to 300s for the control channels, 240s
    // for the sizes; a failed one adds the shutdown; a restore that fails, 120s more
    match call_with(paths, "POST", PATH_UP, &body, Duration::from_secs(820)) {
        Ok(Some(st)) => {
            let lost = not_restored(&st);
            let (mut code, st) = rules_then_wait("up", paths, st, PATH_READY, o);
            if let Some(why) = lost {
                code = fail(
                    "up",
                    format!("the saved state of the zone VM was not used ({why}): it booted from its disk; what was in its memory is lost, its files are kept"),
                );
            }
            if st.not_ready.is_empty() {
                return code;
            }
            let but = st.not_ready.join("; ");
            fail(
                "up",
                if all_run(&st) {
                    format!("the VMs run, but not all in them does: {but}. Run up again to wait longer, or down and up")
                } else {
                    format!("{but}. Run up again: {STARTS_BOTH}")
                },
            )
        }
        Ok(None) => fail("up", "the daemon went away"),
        Err(e) => fail("up", e),
    }
}

/// Why `up` could not restore the zone VM's saved state, when it could not; not when it was told
/// to boot it from its disk.
fn not_restored(st: &Status) -> Option<String> {
    let r = st.vms.iter().find_map(|v| v.resumed.as_ref())?;
    (!r.restored).then(|| r.why.clone()).flatten()
}

fn suspend(paths: &Paths, zone: &str, o: &Opts) -> ExitCode {
    let path = sekimore_vm_api::suspend_path(zone);
    // the guest's page cache dropped (60s), the save (600s), the gw VM's poweroff and the rest's
    // down (180s)
    match call(paths, "POST", &path, Duration::from_secs(900)) {
        Ok(Some(st)) => {
            print(&st, None, o);
            ExitCode::SUCCESS
        }
        Ok(None) => {
            let st = stopped(paths);
            let saved = st.vms.iter().any(|v| v.state == VmState::Suspended);
            if saved && zone == DEFAULT_VM {
                print(&st, None, o);
                return ExitCode::SUCCESS;
            }
            fail("suspend", "nothing runs: there is nothing to suspend")
        }
        Err(e) => fail("suspend", e),
    }
}

/// `up <name>` and `down <name>`: one named zone VM, through the daemon (started for `up`).
fn named(paths: &Paths, cmd: &str, name: &str, json: bool) -> ExitCode {
    // it goes into the request's path: only a name that can be one
    if !sekimore_vm_service::vms::valid_name(name) {
        return fail(cmd, format!("{name:?}: no zone VM of that name"));
    }
    if cmd == "up" {
        if let Err(e) = sekimore_vm_service::hostconfig::text(paths) {
            return fail(cmd, e);
        }
        if !daemon::running(paths) {
            if let Err(e) = start_daemon(paths) {
                return fail(cmd, e);
            }
        }
    } else if !daemon::running(paths) {
        // nothing runs without the daemon; an unknown name is still said
        return match sekimore_vm_service::vms::find(paths, name) {
            Ok(_) if json => ExitCode::SUCCESS,
            Ok(_) => {
                println!("{name} stopped");
                ExitCode::SUCCESS
            }
            Err(e) => fail(cmd, e),
        };
    }
    let path = format!("{}/{name}/{cmd}", sekimore_vm_api::PATH_VMS);
    // up: a gw VM that starts (300 s for its control channel), then the zone VM's copy and boot
    let r = daemon::request(paths, "POST", &path, b"", Duration::from_secs(900));
    let (code, body) = match r {
        Ok(r) => r,
        Err(e) => return fail(cmd, e),
    };
    if code != 200 {
        let e = serde_json::from_slice::<ErrorBody>(&body)
            .map(|b| b.error)
            .unwrap_or_else(|_| format!("the daemon answered {code}"));
        return fail(cmd, e);
    }
    let v: sekimore_vm_api::ZoneVm = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return fail(cmd, format!("bad answer from the daemon: {e}")),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        println!("{} {}", v.name, v.state.as_str());
    }
    ExitCode::SUCCESS
}

fn status(paths: &Paths, o: &Opts) -> ExitCode {
    match call(paths, "GET", PATH_STATUS, Duration::from_secs(30)) {
        Ok(st) => {
            let running = st.is_some();
            let st = st.unwrap_or_else(|| stopped(paths));
            let rules = approve::look(paths, Some(&st));
            // the named zone VMs that do not just sit stopped, as ls has them
            let named: Vec<sekimore_vm_api::ZoneVm> = match running {
                true => named_states(paths),
                false => Vec::new(),
            };
            if o.json && !named.is_empty() {
                let mut st = st.clone();
                approve::signing(&mut st, &rules);
                approve::proxy(&mut st, &rules);
                let mut v = serde_json::to_value(&st).unwrap_or_default();
                v["rules"] = serde_json::to_value(&rules).unwrap_or_default();
                v["zone_vms"] = serde_json::to_value(&named).unwrap_or_default();
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                return ExitCode::SUCCESS;
            }
            print(&st, Some(&rules), o);
            if !o.json {
                for v in &named {
                    println!("vm {} {}", v.name, v.state.as_str());
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail("status", e),
    }
}

/// The named zone VMs that are not stopped, from the daemon; none when it cannot say.
fn named_states(paths: &Paths) -> Vec<sekimore_vm_api::ZoneVm> {
    let Ok((200, b)) = daemon::request(
        paths,
        "GET",
        sekimore_vm_api::PATH_VMS,
        b"",
        Duration::from_secs(30),
    ) else {
        return Vec::new();
    };
    serde_json::from_slice::<sekimore_vm_api::ZoneVms>(&b)
        .map(|l| {
            l.vms
                .into_iter()
                .filter(|v| !v.default && v.state != VmState::Stopped)
                .collect()
        })
        .unwrap_or_default()
}

fn restart_gw(paths: &Paths, o: &Opts) -> ExitCode {
    // a poweroff (up to 60s; by force and until the disk is free, 60s more), then a boot (up to
    // 300s for the control channel)
    match call(paths, "POST", PATH_RESTART_GW, Duration::from_secs(450)) {
        Ok(Some(st)) => {
            let (code, st) = rules_then_wait("restart", paths, st, PATH_WIRES, o);
            if st.not_ready.is_empty() {
                return code;
            }
            let but = st.not_ready.join("; ");
            fail(
                "restart",
                if all_run(&st) {
                    format!("{but}. Run sekimore-vm up to wait once more")
                } else {
                    format!("{but}. Run sekimore-vm up: {STARTS_BOTH}")
                },
            )
        }
        Ok(None) => fail("restart", "no daemon runs: run up"),
        Err(e) => fail("restart", e),
    }
}

/// `--allow sandbox=github.com,.pythonhosted.org --allow-tcp trusted=github.com:22`, each
/// repeatable; a tenant not named gets an empty list.
fn gw_config(args: &[String]) -> ExitCode {
    let mut allow: Vec<(String, Allow)> = WIRES
        .iter()
        .map(|w| (w.tenant.to_string(), Allow::default()))
        .collect();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let tcp = match flag.as_str() {
            "--allow" => false,
            "--allow-tcp" => true,
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        };
        let Some((tenant, names)) = it.next().and_then(|v| v.split_once('=')) else {
            return fail("gw-config", format!("{flag} takes <tenant>=<name>,..."));
        };
        let Some((_, a)) = allow.iter_mut().find(|(t, _)| t == tenant) else {
            return fail("gw-config", format!("no tenant {tenant}"));
        };
        for n in names.split(',').filter(|n| !n.is_empty()) {
            let ok = if tcp {
                gwconf::valid_host_port(n)
            } else {
                gwconf::valid_domain(n)
            };
            if !ok {
                return fail("gw-config", format!("{flag}: not a valid name: {n:?}"));
            }
            // sekimore-gw refuses a duplicate in allow_tcp; one is enough in either list
            let list = if tcp { &mut a.tcp } else { &mut a.domains };
            if !list.iter().any(|x| x == n) {
                list.push(n.to_string());
            }
        }
    }
    print!(
        "{}",
        gwconf::gateway_yml(|t| allow
            .iter()
            .find(|(n, _)| n == t)
            .map(|(_, a)| a.clone())
            .unwrap_or_default())
    );
    ExitCode::SUCCESS
}

/// Writes `boot.json` for the kernel and initrd an image's build took from the VM. The hashes are
/// the VM's own of the same files: a transfer cut short is refused.
fn boot_files(args: &[String]) -> ExitCode {
    let get = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(String::as_str)
    };
    let (Some(dir), Some(release), Some(root), Some(kernel), Some(initrd), 9) = (
        args.first().filter(|d| !d.starts_with('-')),
        get("--release"),
        get("--root"),
        get("--kernel-sha256"),
        get("--initrd-sha256"),
        args.len(),
    ) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let taken = Taken {
        release,
        root_partuuid: root,
        kernel_sha256: kernel,
        initrd_sha256: initrd,
    };
    // the guest has the host's architecture
    match boot::pin_files(std::path::Path::new(dir), &taken, std::env::consts::ARCH) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail("boot-files", e),
    }
}

fn down(paths: &Paths, o: &Opts) -> ExitCode {
    match call(paths, "POST", PATH_DOWN, Duration::from_secs(180)) {
        Ok(st) => {
            print(&st.unwrap_or_else(|| stopped(paths)), None, o);
            ExitCode::SUCCESS
        }
        Err(e) => fail("down", e),
    }
}
