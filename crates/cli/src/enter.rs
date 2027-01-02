//! `shell` and `exec`: the person's end of a session in a zone's container. The daemon has taken
//! the zone's output apart and cleaned it (`sekimore_vm_service::enter`); here it is written out,
//! and stdin, the window's size and the exit code go their ways.

use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use sekimore_vm_api::enter::{exec_path, ExecRequest, Raw, TtyRequest, UPGRADE};
use sekimore_vm_api::ErrorBody;
use sekimore_vm_proto::enter::{EnterError, ToGuest, ToHost, Zone, RECORD_MAX, START_MAX, WINDOW};
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::sock::Stream;

use crate::tty;

/// The exit code when it is not the command's: as docker's.
pub const FAILED: u8 = 125;
/// A command whose reader went away (`exec ... | head`): as if SIGPIPE had ended it.
const PIPE_CLOSED: u8 = 141;
/// How often the window's size is looked at. Windows has no signal for it.
const RESIZE_POLL: Duration = Duration::from_millis(200);

pub const USAGE: &str = "       sekimore-vm shell sandbox|trusted [--root]
       sekimore-vm exec sandbox|trusted [--root] [--raw] [--] <command> [<argument>...]";

#[derive(Debug, PartialEq, Eq)]
struct Args {
    zone: Zone,
    root: bool,
    raw: bool,
    command: Vec<String>,
}

/// `None`: not a use of the command.
fn parse(shell: bool, args: &[String]) -> Option<Args> {
    let (mut zone, mut root, mut raw) = (None, false, false);
    let mut it = args.iter();
    let mut command = Vec::new();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--root" => root = true,
            "--raw" if !shell => raw = true,
            "--" if !shell => {
                command.extend(it.cloned());
                break;
            }
            a if a.starts_with('-') => return None,
            a if zone.is_none() => zone = Some(Zone::from_name(a)?),
            _ if shell => return None,
            first => {
                command.push(first.to_string());
                command.extend(it.cloned());
                break;
            }
        }
    }
    (shell == command.is_empty()).then_some(Args {
        zone: zone?,
        root,
        raw,
        command,
    })
}

pub fn main(cmd: &str, args: &[String]) -> ExitCode {
    let shell = cmd == "shell";
    let Some(a) = parse(shell, args) else {
        eprintln!("usage:\n{USAGE}");
        return ExitCode::from(2);
    };
    let r = match Paths::from_env() {
        Some(p) => run(&p, shell, a),
        None => Err("no home folder: set SEKIMORE_VM_HOME".into()),
    };
    r.unwrap_or_else(|e| {
        eprintln!("sekimore-vm: {cmd}: {e}");
        ExitCode::from(FAILED)
    })
}

/// A shell with nothing to run: without a terminal it prints no prompt and waits for its stdin.
fn shell_alone(command: &[String]) -> bool {
    let Some((program, args)) = command.split_first() else {
        return false;
    };
    let name = program.rsplit('/').next().unwrap_or_default();
    ["sh", "bash", "zsh", "dash", "fish"].contains(&name)
        && args
            .iter()
            .all(|a| matches!(a.as_str(), "-l" | "-i" | "-li" | "-il" | "--login"))
}

fn run(paths: &Paths, shell: bool, a: Args) -> Result<ExitCode, String> {
    let tty = if shell {
        let size = tty::size().filter(|_| tty::is_terminal());
        let size = size.ok_or("stdin and stdout are not a terminal: use exec")?;
        Some(TtyRequest {
            rows: size.rows,
            cols: size.cols,
            term: tty::term(std::env::var("TERM").ok().as_deref()).into(),
        })
    } else {
        None
    };
    let waits = !shell && tty::is_terminal() && shell_alone(&a.command);
    let req = ExecRequest {
        command: a.command,
        root: a.root,
        raw: Raw {
            // into a pipe or a file the bytes go as they are
            stdout: !shell && (a.raw || !tty::stdout_is_terminal()),
            stderr: !shell && (a.raw || !tty::stderr_is_terminal()),
        },
        tty,
    };
    let conn = connect(paths, a.zone.as_str(), &req)?;
    let zone = a.zone.as_str();
    if shell {
        // a container can make its prompt look like the host's
        eprintln!("sekimore-vm: a shell in {zone}");
    }
    if waits {
        let root = if a.root { " --root" } else { "" };
        eprintln!("no terminal in exec: for a shell use sekimore-vm shell {zone}{root}");
    }
    // for exec's colours on a Windows console
    let _colours = tty::Colours::on();
    let raw_mode = match shell {
        true => Some(tty::RawMode::enter().map_err(|e| format!("the terminal: {e}"))?),
        false => None,
    };
    let end = session(conn, shell, None, |b| tty::write(&mut io::stdout(), b));
    if let Some(m) = raw_mode {
        // cut off, the daemon did not put the terminal back
        m.leave(end.is_err());
        eprintln!("sekimore-vm: the shell in {zone} ended");
    }
    end.map(ExitCode::from)
}

/// Asks the daemon for the session; the connection carries records from here on.
pub fn connect(paths: &Paths, zone: &str, req: &ExecRequest) -> Result<Stream, String> {
    // said here: a request too long for the daemon to read would only break the connection
    let len: usize = req.command.iter().map(|a| a.len() + 4).sum();
    if len > START_MAX {
        return Err(EnterError::Command(len).to_string());
    }
    let body = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    ask(paths, &exec_path(zone), &body)
}

/// A request that is answered with a session.
pub fn ask(paths: &Paths, path: &str, body: &[u8]) -> Result<Stream, String> {
    let mut s = Stream::connect(paths.api_socket()).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            "the VMs do not run: sekimore-vm up starts them".to_string()
        }
        _ => e.to_string(),
    })?;
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: {UPGRADE}\r\nContent-Length: {}\r\n\r\n",
        path,
        body.len()
    );
    s.set_read_timeout(Some(Duration::from_secs(60)))
        .and_then(|_| s.write_all(&[head.as_bytes(), body].concat()))
        .map_err(|e| format!("the daemon: {e}"))?;
    let head = read_head(&mut s).map_err(|e| format!("the daemon: {e}"))?;
    if head.split(' ').nth(1) == Some("101") {
        // macOS says EINVAL when the other end has closed already, as after a session that
        // ended at once: what it sent is still there to read
        match s.set_read_timeout(None) {
            Err(e) if e.kind() != io::ErrorKind::InvalidInput => {
                return Err(format!("the daemon: {e}"));
            }
            _ => {}
        }
        return Ok(s);
    }
    let mut b = Vec::new();
    let _ = s.take(64 * 1024).read_to_end(&mut b);
    Err(serde_json::from_slice::<ErrorBody>(&b)
        .map(|b| b.error)
        .unwrap_or_else(|_| {
            format!(
                "the daemon answered {}",
                head.lines().next().unwrap_or_default()
            )
        }))
}

/// Byte by byte: what follows the head is the session's.
fn read_head(s: &mut Stream) -> io::Result<String> {
    let mut h = Vec::new();
    let mut b = [0u8; 1];
    while !h.ends_with(b"\r\n\r\n") {
        if h.len() > 8 * 1024 || s.read(&mut b)? == 0 {
            return Err(io::Error::other("no HTTP answer"));
        }
        h.push(b[0]);
    }
    Ok(String::from_utf8_lossy(&h).into_owned())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stdin on its way that the command has not taken yet.
#[derive(Default)]
struct Window {
    waiting: Mutex<usize>,
    taken: Condvar,
}

impl Window {
    fn add(&self, n: usize) {
        let g = lock(&self.waiting);
        let mut g = self
            .taken
            .wait_while(g, |w| *w + n > WINDOW)
            .unwrap_or_else(|e| e.into_inner());
        *g += n;
    }
    fn take(&self, n: usize) {
        let mut g = lock(&self.waiting);
        *g = g.saturating_sub(n);
        self.taken.notify_all();
    }
}

/// Runs until the command ends, with `input` or our own stdin for its stdin and its stdout for `out`.
/// The threads for stdin and the size end with the process.
pub fn session(
    conn: Stream,
    shell: bool,
    input: Option<Vec<u8>>,
    out: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<u8, String> {
    let mut err = io::stderr();
    session_with(conn, shell, input, out, |b| tty::write(&mut err, b))
}

/// The same, with its stderr for `err`.
pub fn session_with(
    mut conn: Stream,
    shell: bool,
    input: Option<Vec<u8>>,
    mut out: impl FnMut(&[u8]) -> io::Result<()>,
    mut err: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<u8, String> {
    let to = conn.try_clone().map_err(|e| e.to_string())?;
    let to = Arc::new(Mutex::new(to));
    let window = Arc::new(Window::default());
    {
        let (to, window) = (to.clone(), window.clone());
        std::thread::spawn(move || {
            let mut b = vec![0u8; RECORD_MAX];
            let mut given = input.map(io::Cursor::new);
            // not opened when it is not read
            let mut own = given.is_none().then(|| tty::Input::new(shell));
            let mut read = |b: &mut [u8]| match (&mut given, &mut own) {
                (Some(g), _) => g.read(b),
                (_, Some(o)) => o.read(b),
                _ => Ok(0),
            };
            while let Ok(n @ 1..) = read(&mut b) {
                window.add(n);
                if ToGuest::Stdin(b[..n].to_vec())
                    .write(&mut *lock(&to))
                    .is_err()
                {
                    return;
                }
            }
            let _ = ToGuest::StdinEnd.write(&mut *lock(&to));
        });
    }
    if shell {
        std::thread::spawn(move || {
            let mut last = tty::size();
            loop {
                std::thread::sleep(RESIZE_POLL);
                let now = tty::size();
                if let (true, Some(s)) = (now != last, now) {
                    if ToGuest::Resize(s).write(&mut *lock(&to)).is_err() {
                        return;
                    }
                }
                last = now;
            }
        });
    }
    loop {
        let written = match ToHost::read(&mut conn) {
            Ok(Some(ToHost::Stdout(b))) => out(&b),
            Ok(Some(ToHost::Stderr(b))) => err(&b),
            Ok(Some(ToHost::Taken(n))) => {
                window.take(n as usize);
                Ok(())
            }
            // what a command can end with; anything else is not one
            Ok(Some(ToHost::Exit(c))) => return Ok(u8::try_from(c).unwrap_or(255)),
            Ok(Some(ToHost::Failed(m))) => return Err(m),
            Ok(Some(ToHost::Started)) => Ok(()),
            Ok(None) => return Err("the daemon went away".into()),
            Err(e) => return Err(format!("the daemon: {e}")),
        };
        match written {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(PIPE_CLOSED),
            Err(e) if e.kind() == io::ErrorKind::Other => return Err(e.to_string()),
            Err(e) => return Err(format!("writing the output: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(shell: bool, a: &str) -> Option<Args> {
        let a: Vec<String> = a.split_whitespace().map(String::from).collect();
        parse(shell, &a)
    }

    #[test]
    fn everything_after_the_command_is_the_commands() {
        let a = p(false, "sandbox --root -- ls --raw -- x").unwrap();
        assert!(a.root && !a.raw && a.zone == Zone::Sandbox);
        assert_eq!(a.command, ["ls", "--raw", "--", "x"]);
        let a = p(false, "--raw trusted ls --root").unwrap();
        assert!(a.raw && !a.root && a.zone == Zone::Trusted);
        assert_eq!(a.command, ["ls", "--root"]);
    }

    #[test]
    fn a_shell_with_nothing_to_run_is_told_from_one_that_has_something() {
        let alone = |a: &str| {
            let a: Vec<String> = a.split_whitespace().map(String::from).collect();
            shell_alone(&a)
        };
        for a in [
            "sh",
            "bash -l",
            "zsh -l -i",
            "dash -i",
            "/usr/bin/fish --login",
            "/bin/bash -il",
        ] {
            assert!(alone(a), "{a}");
        }
        for a in [
            "",
            "bash -s",
            "bash -c ls",
            "bash -lc ls",
            "sh x.sh",
            "sh -",
            "zsh --version",
            "ssh",
            "bash/x",
            "env bash",
        ] {
            assert!(!alone(a), "{a}");
        }
    }

    #[test]
    fn wrong_uses() {
        for a in [
            "",
            "sandbox",
            "sandbox --",
            "gw -- ls",
            "zone ls",
            "sandbox -x ls",
            "-- ls",
        ] {
            assert_eq!(p(false, a), None, "{a:?}");
        }
        for a in ["", "gw", "sandbox ls", "sandbox --", "sandbox --raw"] {
            assert_eq!(p(true, a), None, "{a:?}");
        }
        assert!(p(true, "trusted --root").unwrap().root);
    }
}
