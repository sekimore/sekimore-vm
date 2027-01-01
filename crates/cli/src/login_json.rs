//! `login --json` and `logout --json`: the same as for a person, for a client without a terminal.
//! One JSON object on a line for each step, on stdout, and nothing else; an error is a line too.
//!
//! - `{"step":"code",...}`: the page, the code, and what the page has to show (`app`, `scopes`).
//! - `{"step":"done",...}`: the token is kept. Exit 0.
//! - `{"step":"error","reason":"failed"|"expired",...}`: not signed in. Exit 1.
//! - `{"step":"cancelled","by":"SIGTERM"|"SIGINT"|"SIGHUP"|"stdin",...}`: stopped. Exit 1.
//!
//! The app and the scopes come from the host config, as for the terminal: a client cannot pick
//! them. The token is in no line.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use sekimore_vm_api::{ErrorBody, LoggedOut, Login, LoginEvent, SecretId, PATH_LOGIN, PATH_LOGOUT};
use sekimore_vm_approve::review::safe;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::secrets::login::{left, revoke_page};
use sekimore_vm_service::{http, sock};

use crate::approve::Rest;
use crate::login::{forge_of, request, GITHUB_CLIENT_ID};

/// How long after the code's end `login` waits for the gateway to say so, before it stops itself.
const GRACE: Duration = Duration::from_secs(10);
/// How long before the code's end, as seen here, a failure is taken for its end.
const EARLY: Duration = Duration::from_secs(5);

/// Why it was stopped: 0 not, a signal's number, or [`BY_STDIN`].
static WHY: AtomicI32 = AtomicI32::new(0);
const BY_STDIN: i32 = -1;
/// The connection to the daemon, for the stops: closing it stops the sign-in at once.
static DAEMON: OnceLock<sock::Stream> = OnceLock::new();
#[cfg(unix)]
static DAEMON_FD: AtomicI32 = AtomicI32::new(-1);

pub fn main(paths: Option<&Paths>, cmd: &str, name: &str, host: Option<String>) -> ExitCode {
    let mut out = Out::default();
    let Some(paths) = paths else {
        return out.error("failed", "no home folder: set SEKIMORE_VM_HOME");
    };
    let id = match forge_of(paths, name, host) {
        Ok(id) => id,
        Err(e) => return out.error("failed", &e),
    };
    match cmd {
        "login" => login(paths, id, &mut out),
        _ => logout(paths, id, &mut out),
    }
}

/// Stdout, a line at a time. Once it cannot be written to, nothing more is tried.
#[derive(Default)]
struct Out {
    gone: bool,
}

impl Out {
    fn line(&mut self, v: &impl Serialize) -> bool {
        let Ok(v) = serde_json::to_string(v) else {
            return false;
        };
        let mut o = std::io::stdout().lock();
        self.gone = self.gone || writeln!(o, "{v}").and_then(|()| o.flush()).is_err();
        !self.gone
    }

    fn error(&mut self, reason: &str, error: &str) -> ExitCode {
        self.line(&Step::Error { reason, error });
        ExitCode::FAILURE
    }
}

/// A line of `login --json`; `step` comes first.
#[derive(Serialize)]
#[serde(tag = "step", rename_all = "lowercase")]
enum Step<'a> {
    Code {
        host: &'a str,
        user_code: &'a str,
        verification_uri: &'a str,
        expires_in: u64,
        app: Option<&'a str>,
        client_id: &'a str,
        scopes: &'a [String],
    },
    Done {
        login: Option<&'a str>,
        missing_scopes: &'a [String],
        extra_scopes: &'a [String],
        note: Option<&'a str>,
        host: &'a str,
        kept_in: &'a str,
        login_note: Option<&'a str>,
    },
    Error {
        reason: &'a str,
        error: &'a str,
    },
    Cancelled {
        by: &'a str,
        kept: bool,
        note: Option<&'a str>,
    },
}

/// What the daemon said when it kept the token.
#[derive(Default)]
struct Stored {
    place: String,
    missing_scopes: Vec<String>,
    extra_scopes: Vec<String>,
    note: Option<String>,
}

enum Ev {
    Line(String),
    /// The connection ended, or could not be read
    End(Option<String>),
}

fn login(paths: &Paths, id: SecretId, out: &mut Out) -> ExitCode {
    let settings = match crate::approve::host_settings(paths) {
        Ok(s) => s,
        Err(e) => return out.error("failed", &e),
    };
    let l = match request(id, &settings) {
        Ok(l) => l,
        Err(e) => return out.error("failed", &e),
    };
    let Ok(mut s) = sock::Stream::connect(paths.api_socket()) else {
        return out.error("failed", "no daemon runs: sekimore-vm up");
    };
    // a line comes every 15 s, and the gateway may need as long to begin
    if let Err(e) = s.set_read_timeout(Some(Duration::from_secs(90))) {
        return out.error("failed", &e.to_string());
    }
    // the stops close the connection, also while the daemon has not answered yet
    match s.try_clone() {
        Ok(c) => {
            #[cfg(unix)]
            DAEMON_FD.store(std::os::fd::AsRawFd::as_raw_fd(&c), Ordering::SeqCst);
            let _ = DAEMON.set(c);
        }
        Err(e) => return out.error("failed", &e.to_string()),
    }
    stops();
    let stopped =
        |out: &mut Out| by(WHY.load(Ordering::SeqCst)).map(|why| cancelled(out, false, why));
    let body = serde_json::to_vec(&l).unwrap_or_default();
    let (code, len, rest) = match http::ask(&mut s, "POST", PATH_LOGIN, &body) {
        Ok(a) => a,
        Err(e) => {
            return stopped(out).unwrap_or_else(|| out.error("failed", &format!("the daemon: {e}")))
        }
    };
    if code != 200 {
        let mut b = Vec::new();
        let _ = rest
            .as_slice()
            .chain(&s)
            .take(len.min(1 << 16) as u64)
            .read_to_end(&mut b);
        let e = match serde_json::from_slice::<ErrorBody>(&b) {
            Ok(e) => safe(&e.error),
            Err(_) => format!("the daemon answered {code}"),
        };
        return stopped(out).unwrap_or_else(|| out.error("failed", &e));
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let r = BufReader::new(rest.as_slice().chain(s));
        for line in r.lines() {
            let ev = match line {
                Ok(l) => Ev::Line(l),
                Err(e) => Ev::End(Some(e.to_string())),
            };
            let end = matches!(ev, Ev::End(_));
            if tx.send(ev).is_err() || end {
                return;
            }
        }
        let _ = tx.send(Ev::End(None));
    });
    let code = follow(&l, &rx, out);
    close();
    code
}

/// SIGTERM, SIGINT and SIGHUP, Ctrl-C and Ctrl-Break on Windows, and the end of stdin stop it.
fn stops() {
    #[cfg(unix)]
    {
        extern "C" fn on(sig: libc::c_int) {
            let _ = WHY.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
            let fd = DAEMON_FD.load(Ordering::SeqCst);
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
        // handled: the process is not ended, the last line is written
        unsafe extern "system" fn on(_: u32) -> i32 {
            // as SIGINT
            let _ = WHY.compare_exchange(0, 2, Ordering::SeqCst, Ordering::SeqCst);
            close();
            1
        }
        unsafe { SetConsoleCtrlHandler(Some(on), 1) };
    }
    std::thread::spawn(|| {
        // what comes is not read: only its end counts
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
        let _ = WHY.compare_exchange(0, BY_STDIN, Ordering::SeqCst, Ordering::SeqCst);
        close();
    });
}

/// Ends the connection to the daemon, which closes the gateway's request.
fn close() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if let Some(s) = DAEMON.get() {
        if !DONE.swap(true, Ordering::SeqCst) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn by(why: i32) -> Option<&'static str> {
    match why {
        0 => None,
        BY_STDIN => Some("stdin"),
        #[cfg(unix)]
        libc::SIGTERM => Some("SIGTERM"),
        #[cfg(unix)]
        libc::SIGHUP => Some("SIGHUP"),
        _ => Some("SIGINT"),
    }
}

fn app(l: &Login) -> Option<&'static str> {
    (l.client_id == GITHUB_CLIENT_ID).then_some("GitHub CLI")
}

const MAYBE_KEPT: &str =
    "a token may still be kept if the page was approved just before: read sekimore-vm status";

/// The last line of a sign-in that was stopped; `kept`: the token was kept before.
fn cancelled(out: &mut Out, kept: bool, why: &str) -> ExitCode {
    let note = match kept {
        true => None,
        false => Some(MAYBE_KEPT),
    };
    out.line(&Step::Cancelled {
        by: why,
        kept,
        note,
    });
    ExitCode::FAILURE
}

/// The lines of the daemon, into steps. Exactly one last line: done, error or cancelled.
fn follow(l: &Login, rx: &mpsc::Receiver<Ev>, out: &mut Out) -> ExitCode {
    let host = &l.id.host;
    let (mut stored, mut shown): (Option<Stored>, bool) = (None, false);
    // the code's end, once the page is shown and until the token is kept
    let mut ends: Option<Instant> = None;
    let done = |out: &mut Out, s: &Stored, login: Option<String>, note: Option<String>| {
        out.line(&Step::Done {
            login: login.as_deref(),
            missing_scopes: &s.missing_scopes,
            extra_scopes: &s.extra_scopes,
            note: s.note.as_deref(),
            host,
            kept_in: &s.place,
            login_note: note.as_deref(),
        });
        ExitCode::SUCCESS
    };
    loop {
        let ev = match ends {
            Some(t) => match rx.recv_timeout((t + GRACE).saturating_duration_since(Instant::now()))
            {
                Ok(ev) => ev,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    close();
                    let e = format!("the code expired: sekimore-vm login {}", l.id.name);
                    return out.error("expired", &e);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => Ev::End(None),
            },
            None => rx.recv().unwrap_or(Ev::End(None)),
        };
        let line = match ev {
            Ev::Line(line) => line,
            Ev::End(e) => {
                if let Some(why) = by(WHY.load(Ordering::SeqCst)) {
                    return cancelled(out, stored.is_some(), why);
                }
                if let Some(s) = &stored {
                    return done(out, s, None, None);
                }
                let e = e.map_or("the daemon went away".to_string(), |e| {
                    format!("the daemon: {}", safe(&e))
                });
                let e = match shown {
                    true => format!("{e}. {}", left(host)),
                    false => e,
                };
                return out.error("failed", &e);
            }
        };
        let ev = match serde_json::from_str::<LoginEvent>(&line) {
            Ok(ev) => ev,
            Err(e) => {
                close();
                return out.error("failed", &format!("bad answer from the daemon: {e}"));
            }
        };
        let told = match ev {
            LoginEvent::Device {
                url,
                code,
                expires_secs,
            } => {
                shown = true;
                ends = Some(Instant::now() + Duration::from_secs(expires_secs));
                out.line(&Step::Code {
                    host,
                    user_code: &code,
                    verification_uri: &url,
                    expires_in: expires_secs,
                    app: app(l),
                    client_id: &l.client_id,
                    scopes: &l.scopes,
                })
            }
            LoginEvent::Alive => true,
            LoginEvent::Stored {
                place,
                missing_scopes,
                extra_scopes,
                note,
            } => {
                ends = None;
                stored = Some(Stored {
                    place: safe(&place),
                    missing_scopes,
                    extra_scopes,
                    note: note.map(|n| safe(&n)),
                });
                true
            }
            LoginEvent::Who { login, note } => {
                let s = stored.unwrap_or_default();
                return done(out, &s, login.map(|l| safe(&l)), note.map(|n| safe(&n)));
            }
            LoginEvent::Failed { why } => {
                // the gateway's clock began before the page came here: a little before counts
                let late = |t: Instant| Instant::now() + EARLY >= t;
                let reason = match ends.is_some_and(late) {
                    true => "expired",
                    false => "failed",
                };
                return out.error(reason, &safe(&why));
            }
        };
        if !told {
            // stdout is closed: stop as for a signal
            close();
            return ExitCode::FAILURE;
        }
    }
}

/// What `logout --json` writes: every field, also when it is null.
#[derive(Serialize)]
struct LogoutLine<'a> {
    kept: bool,
    revoke_url: String,
    gateway: Option<&'a str>,
    store: Option<&'a str>,
}

fn logout(paths: &Paths, id: SecretId, out: &mut Out) -> ExitCode {
    let r: LoggedOut = match Rest(paths).post(PATH_LOGOUT, &id) {
        Ok(r) => r,
        Err(e) => return out.error("failed", &e),
    };
    let (gateway, store) = (r.gateway.map(|e| safe(&e)), r.store.map(|e| safe(&e)));
    let line = LogoutLine {
        kept: r.kept,
        revoke_url: revoke_page(&id.host),
        gateway: gateway.as_deref(),
        store: store.as_deref(),
    };
    out.line(&line);
    match store {
        Some(_) => ExitCode::FAILURE,
        None => ExitCode::SUCCESS,
    }
}
