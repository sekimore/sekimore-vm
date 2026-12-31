//! The guard signals only a process that is shown to be its own: a pid that is free may be
//! another process's by then.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sekimore_vm_vmm::guard::{self, Guarded};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("svg-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn start(d: &Path, console: Option<&Path>, script: &str) -> Guarded {
    let exe = Path::new(env!("CARGO_BIN_EXE_sekimore-vm"));
    start_by(exe, d, console, script)
}

fn start_by(exe: &Path, d: &Path, console: Option<&Path>, script: &str) -> Guarded {
    guard::spawn(
        exe,
        &d.join("out"),
        &d.join("err"),
        Some(&d.join("lock")),
        console,
        Path::new("/bin/sh"),
        &["-c".into(), script.into(), guard::CONSOLE.into()],
    )
    .unwrap()
}

fn ps(pid: u32, what: &str) -> String {
    let o = Command::new("ps")
        .args(["-o", what, "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

fn kill(sig: &str, pid: &str) {
    let _ = Command::new("kill").args([sig, pid]).status();
}

/// Runs `script` and kills its guard.
fn orphan(d: &Path, script: &str) -> Guarded {
    let g = start(d, None, script);
    std::thread::sleep(Duration::from_millis(500));
    kill("-9", &ps(g.pid(), "ppid="));
    g
}

// the last lines come after the process's end, and the guard waits for them
#[test]
fn a_pid_stays_the_childs_while_the_guard_waits_for_the_last_lines() {
    let d = dir("reap");
    let log = d.join("com1.log");
    let mut g = start(
        &d,
        Some(&log),
        "{ sleep 0.8; echo last; } > \"$0\" & exit 7",
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(g.try_wait().unwrap(), None);
    let stat = ps(g.pid(), "stat=");
    assert!(
        stat.starts_with('Z'),
        "reaped, and the guard runs: {stat:?}"
    );
    // a signal now meets nobody else, and the end is told as it was
    let _ = g.terminate();
    assert!(g.wait_for(Duration::from_secs(5)));
    assert_eq!(g.try_wait().unwrap(), Some(7));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "last\n");
    std::fs::remove_dir_all(&d).unwrap();
}

// the pid in the lock file is another's: the lock is held, and not by the process we know
#[test]
fn the_child_of_a_killed_guard_is_left_alone_unless_the_lock_names_it() {
    let d = dir("named");
    let mut g = orphan(&d, "exec sleep 60");
    let pid = g.pid();
    std::fs::write(d.join("lock"), "1\n").unwrap();
    assert!(g.wait_for(Duration::from_secs(5)));
    std::thread::sleep(Duration::from_secs(1));
    let state = ps(pid, "stat=");
    kill("-9", &pid.to_string());
    assert!(!state.is_empty() && !state.starts_with('Z'), "{state:?}");
    std::fs::remove_dir_all(&d).unwrap();
}

#[test]
fn the_lock_is_asked_again_before_the_second_signal() {
    let d = dir("again");
    let mut g = orphan(&d, "trap '' TERM; exec sleep 60");
    let pid = g.pid();
    assert!(g.wait_for(Duration::from_secs(5)));
    std::thread::sleep(Duration::from_secs(1));
    std::fs::write(d.join("lock"), "1\n").unwrap();
    std::thread::sleep(guard::GRACE + Duration::from_secs(1));
    let state = ps(pid, "stat=");
    kill("-9", &pid.to_string());
    assert!(!state.is_empty() && !state.starts_with('Z'), "{state:?}");
    std::fs::remove_dir_all(&d).unwrap();
}

// it takes the 10 s that kill() gives the guard. The guard is a stand-in: one stopped by SIGSTOP
// does as well, but then GitHub's macOS machine hung as a whole when these ran with their neighbours
#[test]
fn a_guard_that_hangs_is_killed_and_its_child_too() {
    let python = Command::new("python3").args(["-c", "1"]).status();
    if !python.is_ok_and(|s| s.success()) {
        eprintln!("skipped: no python3 for the stand-in");
        return;
    }
    let d = dir("stuck");
    let deaf = d.join("guard.py");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake/guard.py"),
        &deaf,
    )
    .unwrap();
    std::fs::set_permissions(&deaf, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut g = start_by(&deaf, &d, None, "exec sleep 60");
    let pid = g.pid();
    let guard = ps(pid, "ppid=").parse().unwrap();
    g.kill().unwrap();
    std::thread::sleep(Duration::from_secs(1));
    for p in [pid, guard] {
        let state = ps(p, "stat=");
        assert!(state.is_empty() || state.starts_with('Z'), "{p}: {state:?}");
    }
    std::fs::remove_dir_all(&d).unwrap();
}
