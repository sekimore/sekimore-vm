//! `sekimore-vm`: the CLI and the daemon, one binary.
//!
//! ```text
//! sekimore-vm up [-v]              start the daemon if needed, boot the gw VM and the zone VM
//! sekimore-vm status [-v] [--json] one line per VM and per wire
//! sekimore-vm down [-v]            power the guests off; the daemon exits; disks stay
//! ```

use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

use sekimore_vm_api::{ErrorBody, Status, VmState, VmStatus, PATH_DOWN, PATH_STATUS, PATH_UP};
use sekimore_vm_service::config::{Paths, VMS, WIRES};
use sekimore_vm_service::{daemon, relay, sys};

mod render;

const USAGE: &str = "usage: sekimore-vm up|status|down [-v] [--json]";

struct Opts {
    verbose: bool,
    json: bool,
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
    let mut o = Opts {
        verbose: false,
        json: false,
    };
    for a in &args[1..] {
        match a.as_str() {
            "-v" | "--verbose" => o.verbose = true,
            "--json" => o.json = true,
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
        println!("{USAGE}");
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
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn print(st: &Status, o: &Opts) {
    if o.json {
        println!("{}", serde_json::to_string_pretty(st).unwrap_or_default());
    } else {
        print!("{}", render::render(st, o.verbose));
    }
}

/// What `status` shows when no daemon runs: everything stopped.
fn stopped(paths: &Paths) -> Status {
    Status {
        daemon: None,
        vms: VMS
            .iter()
            .map(|d| VmStatus {
                name: d.name.into(),
                state: VmState::Stopped,
                pid: None,
                ctl: false,
                error: None,
                disk: paths.disk(d.name).display().to_string(),
                console: paths.console(d.name).display().to_string(),
            })
            .collect(),
        wires: WIRES
            .iter()
            .map(|w| relay::wire_status(w.name, w.port, false, None))
            .collect(),
    }
}

/// Sends a request; `Ok(None)` when no daemon runs.
fn call(
    paths: &Paths,
    method: &str,
    path: &str,
    timeout: Duration,
) -> Result<Option<Status>, String> {
    let (code, body) = match daemon::request(paths, method, path, timeout) {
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
    Err(serde_json::from_slice::<ErrorBody>(&body)
        .map(|b| b.error)
        .unwrap_or_else(|_| format!("the daemon answered {code}")))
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
    if !daemon::running(paths) {
        if let Err(e) = start_daemon(paths) {
            return fail("up", e);
        }
    }
    // the boot waits up to 300s for the control channels, a failed one adds the shutdown
    match call(paths, "POST", PATH_UP, Duration::from_secs(480)) {
        Ok(Some(st)) => {
            print(&st, o);
            ExitCode::SUCCESS
        }
        Ok(None) => fail("up", "the daemon went away"),
        Err(e) => fail("up", e),
    }
}

fn status(paths: &Paths, o: &Opts) -> ExitCode {
    match call(paths, "GET", PATH_STATUS, Duration::from_secs(30)) {
        Ok(st) => {
            print(&st.unwrap_or_else(|| stopped(paths)), o);
            ExitCode::SUCCESS
        }
        Err(e) => fail("status", e),
    }
}

fn down(paths: &Paths, o: &Opts) -> ExitCode {
    match call(paths, "POST", PATH_DOWN, Duration::from_secs(180)) {
        Ok(st) => {
            print(&st.unwrap_or_else(|| stopped(paths)), o);
            ExitCode::SUCCESS
        }
        Err(e) => fail("down", e),
    }
}
