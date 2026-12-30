//! Signatures of git with the person's ssh-agent, for a zone: the daemon opens a stream to
//! sekimore-gw in the gw VM ([`sekimore_vm_proto::signing`]) and answers what comes over it.
//!
//! Off unless the person's settings name the one key to sign with, looked up for each request:
//!
//! ```toml
//! [git_signing]
//! key = "SHA256:..."      # as ssh-keygen -l prints it
//! ```
//!
//! The gateway filters what a zone asks. The host trusts neither VM, so the same filter
//! ([`sekimore_gw_signing`]) stands here again, with the key from the host's own settings. A gw VM
//! that was taken over gets what a hostile zone gets, and no more: signatures of git with that key,
//! of a content nobody here can see. It gets no login, no other key and no list of them. What it
//! does take away is which zone asks and whether that zone's rules allow it: this side cannot tell.
//! Hence a line in the daemon's log for each signature, which no VM can change. Without the line
//! there is no signature, and what a VM can have written has a bound ([`DAY_MAX`]), so it can
//! neither fill the disk nor need the log be cut.
//!
//! The agent also serves the person's other programs:
//!
//! - one request at a time, each on a connection of its own, and none while the agent still works
//!   on one that was given up
//! - after [`BURST`] requests at once no more than [`RATE`] a second; more have to wait
//! - an answer has to come within [`ANSWER`]. A refusal, or no answer, may be a person at a
//!   dialog: the next one is asked for only after a pause that doubles each time
//!
//! There is one stream, so one rate, one pause and one day's number for all zones. That a zone does
//! not use up another's share is for the gateway to see to, which knows them apart.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sekimore_gw_signing::{
    frame_len, framed, Failed, Filter, Fingerprint, Request, MAX_REPLY, MAX_REQUEST, REFUSAL,
};
use sekimore_vm_proto::signing;
use serde::Deserialize;

use crate::host::{tolerate_closed, Deadline};
use crate::runtime::{Api, ApiError};
use crate::term::one_line;

/// How long the agent has for an answer: the person may have to confirm or to touch a key.
pub const ANSWER: Duration = Duration::from_secs(30);
/// Requests at once, and a second after that. A signed commit is two: git's ssh-keygen lists the
/// keys first.
pub const BURST: u32 = 400;
pub const RATE: u32 = 10;
/// Signatures in [`DAY`], which begins with the first after the one before it ended. Far more than a person's work needs; their
/// lines take 1.7 MB.
pub const DAY_MAX: u32 = 10_000;
const DAY: Duration = Duration::from_secs(24 * 3600);
const PAUSE_MAX: Duration = Duration::from_secs(60);
/// Between two tries to open the stream, at most.
const RETRY_MAX: Duration = Duration::from_secs(30);
/// For the gw VM to take the stream.
const START: Duration = Duration::from_secs(15);
/// For the agent to list its keys for `status`.
const CHECK: Duration = Duration::from_secs(1);

type Log = Box<dyn FnMut(&str) -> io::Result<()> + Send>;

/// The daemon's log. Not eprintln!, which panics when it cannot write.
fn to_stderr() -> Log {
    Box::new(|m| line(&mut io::stderr(), m))
}

fn line(w: &mut impl Write, m: &str) -> io::Result<()> {
    w.write_all(format!("signing: {m}\n").as_bytes())?;
    w.flush()
}

/// Whether what is written there is lost: closed (on unix the standard library then opens /dev/null
/// in its place), or /dev/null itself.
#[cfg(unix)]
fn nowhere(e: &impl std::os::fd::AsFd) -> bool {
    use std::os::unix::fs::MetadataExt;
    let to = e.as_fd().try_clone_to_owned();
    let to = to.and_then(|f| std::fs::File::from(f).metadata());
    let null = std::fs::metadata("/dev/null").map(|m| m.rdev());
    to.map_or(true, |m| null.is_ok_and(|n| n == m.rdev()))
}

/// Whether what is written there is lost: no handle, or NUL, the one character device that is no
/// console.
#[cfg(windows)]
fn nowhere(e: &(impl std::os::windows::io::AsHandle + io::IsTerminal)) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_CHAR, FILE_TYPE_UNKNOWN};
    // SAFETY: only asks about the handle, which may also be none.
    match unsafe { GetFileType(e.as_handle().as_raw_handle()) } {
        FILE_TYPE_UNKNOWN => true,
        FILE_TYPE_CHAR => !e.is_terminal(),
        _ => false,
    }
}

/// The agent's socket; on Windows the pipe of its OpenSSH, unless SSH_AUTH_SOCK names another pipe
/// (Git for Windows sets it to a path of its own that is none).
fn agent_path(var: Option<PathBuf>) -> Option<PathBuf> {
    let var = var.filter(|p| !p.as_os_str().is_empty());
    if cfg!(windows) {
        let pipe = |p: &PathBuf| p.to_string_lossy().starts_with(r"\\.\pipe\");
        return Some(
            var.filter(pipe)
                .unwrap_or_else(|| r"\\.\pipe\openssh-ssh-agent".into()),
        );
    }
    var
}

/// The settings file has other parts too, which are not this program's to judge.
#[derive(Deserialize, Default)]
struct File {
    git_signing: Option<Section>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Section {
    key: Key,
}

/// Read here, so that a mistake is reported with its line.
#[derive(Deserialize)]
#[serde(try_from = "String")]
struct Key(Fingerprint);

impl TryFrom<String> for Key {
    type Error = String;
    fn try_from(s: String) -> Result<Key, String> {
        Fingerprint::parse(&s).map(Key).map_err(|e| e.to_string())
    }
}

/// Where the key is named.
#[derive(Clone, Default)]
struct Settings {
    file: Option<PathBuf>,
    /// There is no log for the lines of the signatures.
    no_log: bool,
}

impl Settings {
    /// The key as the file has it now; none: signing is off.
    fn key(&self) -> Result<Option<Fingerprint>, String> {
        let Some(file) = &self.file else {
            return Ok(None);
        };
        // of several lines the first says where, the last what
        let at = |e: String| {
            let mut l = e.trim_end().lines();
            let first = l.next().unwrap_or_default();
            let last = l.next_back().map(|l| format!(": {l}")).unwrap_or_default();
            one_line(&format!("{}: {first}{last}", file.display()))
        };
        let text = match std::fs::read_to_string(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            r => r.map_err(|e| at(e.to_string()))?,
        };
        let f: File = toml::from_str(&text).map_err(|e| at(e.to_string()))?;
        match f.git_signing {
            Some(_) if self.no_log => {
                Err("the daemon has no log: its stderr is closed or goes nowhere".into())
            }
            k => Ok(k.map(|s| s.key.0)),
        }
    }
}

/// What the person set, and what `status` says of it.
#[derive(Default)]
pub struct Signing {
    settings: Settings,
    /// For `status` alone: it does not wait for a request of a zone.
    agent: Agent,
    now: Arc<Mutex<Now>>,
}

/// Why no signature is given now.
#[derive(Default)]
struct Now {
    /// The day's number is reached, or the log cannot be written.
    stopped: Option<String>,
    stream: Option<String>,
}

fn lock(m: &Mutex<Now>) -> MutexGuard<'_, Now> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Signing {
    /// With the agent of the environment.
    pub fn from_env(settings: PathBuf) -> Signing {
        let agent = std::env::var_os("SSH_AUTH_SOCK").map(PathBuf::from);
        let mut s = Signing::new(settings, agent_path(agent));
        s.settings.no_log = nowhere(&io::stderr());
        s
    }

    pub fn new(settings: PathBuf, agent: Option<PathBuf>) -> Signing {
        let now = Now {
            stopped: None,
            stream: Some("no stream to the gateway yet".into()),
        };
        Signing {
            settings: Settings {
                file: Some(settings),
                no_log: false,
            },
            agent: Agent::new(agent),
            now: Arc::new(Mutex::new(now)),
        }
    }

    /// Reads the settings and asks the agent, so it knows of a change and of an `ssh-add` at once.
    pub fn status(&self) -> sekimore_vm_api::Signing {
        let key = match self.settings.key() {
            Ok(Some(k)) => k,
            r => {
                return sekimore_vm_api::Signing {
                    on: false,
                    why: r.err(),
                }
            }
        };
        let agent = check(&self.agent, key).err();
        let now = lock(&self.now);
        sekimore_vm_api::Signing {
            on: true,
            why: now.stopped.clone().or(agent).or(now.stream.clone()),
        }
    }

    /// Keeps the stream open while a key is named, and answers what comes over it, for good.
    pub fn run(&self, api: &dyn Api) {
        let agent = Agent::new(self.agent.path.clone());
        let mut signer = Signer::new(self.settings.clone(), agent, ANSWER, to_stderr());
        signer.now = self.now.clone();
        keep_open(api, signer, START);
    }
}

/// Whether the agent has the key.
fn check(agent: &Agent, key: Fingerprint) -> Result<(), String> {
    let m = agent.ask(&Request::List, CHECK)?;
    let r = Filter::new(key).reply(&Request::List, &m);
    match r.map_err(|e| e.to_string())?.has_key {
        true => Ok(()),
        false => Err(missing(key)),
    }
}

fn missing(key: Fingerprint) -> String {
    format!("the agent does not show {key}: it is locked, or ssh-add has not added it")
}

fn keep_open(api: &dyn Api, mut signer: Signer, start: Duration) {
    let mut wait = Duration::from_secs(1);
    let mut said = String::new();
    let mut setting = Ok(None);
    loop {
        let key = signer.settings.key();
        if key != setting {
            let _ = (signer.log)(&match &key {
                Ok(Some(k)) => match check(&signer.agent, *k) {
                    Ok(()) => format!("with {k}, which the agent has"),
                    Err(e) => format!("none yet: {e}"),
                },
                Ok(None) => "off".into(),
                Err(e) => format!("off: {e}"),
            });
            setting = key.clone();
        }
        if !matches!(key, Ok(Some(_))) {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let why = match open(api, start) {
            Ok(stream) => {
                let _ = (signer.log)("the stream to the gateway is open");
                lock(&signer.now).stream = None;
                let since = Instant::now();
                let e = signer.serve(&stream);
                // one that breaks at once each time is not tried every second for good
                if since.elapsed() > RETRY_MAX {
                    wait = Duration::from_secs(1);
                }
                let _ = stream.shutdown(std::net::Shutdown::Both);
                format!("the stream to the gateway ended: {e}")
            }
            // the VM does not run: look again soon, and there is nothing to log
            Err(None) => {
                lock(&signer.now).stream = Some("the gw VM does not run".into());
                wait = Duration::from_secs(1);
                std::thread::sleep(wait);
                continue;
            }
            Err(Some(e)) => format!("no stream to the gateway: {e}"),
        };
        lock(&signer.now).stream = Some(why.clone());
        if why != said {
            let _ = (signer.log)(&why);
            said = why;
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(RETRY_MAX);
    }
}

fn open(api: &dyn Api, start: Duration) -> Result<crate::sock::Stream, Option<String>> {
    open_kind(api, start, signing::KIND_SIGNING)
}

/// `start` is all the time the gw VM has to take the stream; an open one may be silent as long as it
/// likes.
/// `Err(None)`: the VM does not run.
pub(crate) fn open_kind(
    api: &dyn Api,
    start: Duration,
    kind: u8,
) -> Result<crate::sock::Stream, Option<String>> {
    let mut s = api.open_gw().map_err(|e| match e {
        ApiError::Busy(_) => None,
        ApiError::Failed(m) => Some(one_line(&m)),
    })?;
    let failed = |e: String| Some(one_line(&e));
    let mut d = Deadline {
        s: &mut s,
        end: Instant::now() + start,
    };
    signing::start(&mut d, kind)
        .map_err(|e| failed(e.to_string()))?
        .map_err(failed)?;
    tolerate_closed(s.set_read_timeout(None))
        .and_then(|()| tolerate_closed(s.set_write_timeout(None)))
        .map_err(|e| failed(e.to_string()))?;
    Ok(s)
}

fn receive(r: &mut impl Read, max: usize) -> io::Result<Vec<u8>> {
    let mut header = [0; 4];
    r.read_exact(&mut header)?;
    let n = frame_len(header, max).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "a message of no valid length")
    })?;
    let mut m = vec![0; n];
    r.read_exact(&mut m)?;
    Ok(m)
}

/// Lets [`BURST`] through at once and [`RATE`] a second after that.
struct Pace {
    /// When all of the burst is there again.
    full: Instant,
}

impl Pace {
    /// Takes one; how long to wait before it is used.
    fn take(&mut self, now: Instant) -> Duration {
        let one = Duration::from_secs(1) / RATE;
        self.full = self.full.max(now) + one;
        (self.full - now).saturating_sub(one * BURST)
    }
}

/// The way to the agent, for one request at a time.
#[derive(Default)]
struct Agent {
    path: Option<PathBuf>,
    /// The agent works on a request, perhaps one that was given up.
    asking: Arc<AtomicBool>,
}

impl Agent {
    fn new(path: Option<PathBuf>) -> Agent {
        Agent {
            path,
            asking: Arc::default(),
        }
    }

    /// Has the agent answer, in a thread: a read from a named pipe has no time limit.
    fn ask(&self, request: &Request, limit: Duration) -> Result<Vec<u8>, String> {
        let path = self.path.clone().ok_or("SSH_AUTH_SOCK names no agent")?;
        if self.asking.swap(true, Ordering::SeqCst) {
            return Err("the agent still works on an earlier request".into());
        }
        struct Done(Arc<AtomicBool>);
        impl Drop for Done {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let done = Done(self.asking.clone());
        let message = framed(&request.to_agent());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = exchange(&path, &message).map_err(|e| format!("{}: {e}", path.display()));
            drop(done);
            let _ = tx.send(r);
        });
        rx.recv_timeout(limit)
            .unwrap_or_else(|_| Err("no answer from the agent in time".into()))
    }
}

struct Signer {
    settings: Settings,
    agent: Agent,
    answer: Duration,
    log: Log,
    now: Arc<Mutex<Now>>,
    pace: Pace,
    pause: Duration,
    /// No signature is asked for before this.
    resume: Instant,
    /// Signatures since then. By the clock on the wall: the other one stands still while a laptop
    /// sleeps. No VM can set it.
    day: (SystemTime, u32),
    refused: u64,
    next_line: Instant,
}

impl Signer {
    fn new(settings: Settings, agent: Agent, answer: Duration, log: Log) -> Signer {
        let now = Instant::now();
        Signer {
            settings,
            agent,
            answer,
            log,
            now: Arc::default(),
            pace: Pace { full: now },
            pause: Duration::ZERO,
            resume: now,
            day: (SystemTime::now(), 0),
            refused: 0,
            next_line: now,
        }
    }

    /// Answers requests until the stream ends; why it did.
    fn serve<S>(&mut self, stream: &S) -> io::Error
    where
        for<'a> &'a S: Read + Write,
    {
        loop {
            let m = match receive(&mut &*stream, MAX_REQUEST) {
                Ok(m) => m,
                Err(e) => return e,
            };
            std::thread::sleep(self.pace.take(Instant::now()));
            let answer = match self.answer(&m) {
                Ok(a) => a,
                Err(why) => {
                    self.note_refusal(&why);
                    REFUSAL.to_vec()
                }
            };
            if let Err(e) = (&mut &*stream).write_all(&framed(&answer)) {
                return e;
            }
        }
    }

    fn answer(&mut self, m: &[u8]) -> Result<Vec<u8>, String> {
        let key = self.settings.key()?;
        let filter = Filter::new(key.ok_or("off in the settings")?);
        let request = filter
            .request(m)
            .map_err(|e| format!("not permitted: {e}"))?;
        let Request::Sign(s) = &request else {
            let m = self.agent.ask(&request, self.answer)?;
            let r = filter.reply(&request, &m).map_err(|e| e.to_string())?;
            if !r.has_key {
                self.seldom(&missing(filter.key()));
            }
            return Ok(r.message);
        };
        self.day(SystemTime::now())?;
        if Instant::now() < self.resume {
            return Err("a pause after no signature came of a request".into());
        }
        let r = self
            .agent
            .ask(&request, self.answer)
            .and_then(|m| {
                let r = filter.reply(&request, &m);
                r.map_err(|e: Failed| e.to_string())
            })
            .and_then(|r| {
                let hash: String = s.digest().iter().map(|b| format!("{b:02x}")).collect();
                self.record(&format!("signed {}:{hash}", s.hash().name()))?;
                Ok(r.message)
            });
        match r {
            Ok(m) => {
                self.pause = Duration::ZERO;
                if self.day.1 == 0 {
                    self.day.0 = SystemTime::now();
                }
                self.day.1 += 1;
                Ok(m)
            }
            Err(e) => {
                self.pause = (self.pause * 2).clamp(Duration::from_secs(1), PAUSE_MAX);
                self.resume = Instant::now() + self.pause;
                Err(e)
            }
        }
    }

    /// Whether the day has a signature left.
    fn day(&mut self, now: SystemTime) -> Result<(), String> {
        // a clock that was set back: the day begins now, so it does end
        let gone = now.duration_since(self.day.0).unwrap_or_else(|_| {
            self.day.0 = now;
            Duration::ZERO
        });
        let left = DAY.saturating_sub(gone);
        if left.is_zero() {
            if self.day.1 >= DAY_MAX {
                lock(&self.now).stopped = None;
            }
            self.day.1 = 0;
        }
        if self.day.1 < DAY_MAX {
            return Ok(());
        }
        let why = format!("stopped after {DAY_MAX} signatures in a day");
        let mut n = lock(&self.now);
        if n.stopped.is_none() {
            let m = format!(
                "{why}. Look at the lines above: no person makes as many. It goes on in {} h, or after sekimore-vm down and up",
                left.as_secs().div_ceil(3600)
            );
            let _ = (self.log)(&m);
            n.stopped = Some(format!(
                "{why}: see the daemon's log; sekimore-vm down and up lifts it"
            ));
        }
        Err(why)
    }

    /// The line of a signature, which has to be written before the signature leaves.
    fn record(&mut self, m: &str) -> Result<(), String> {
        let at = SystemTime::now().duration_since(UNIX_EPOCH);
        let r = (self.log)(&format!("{m} at {}", at.unwrap_or_default().as_secs()))
            .map_err(|e| format!("no signature without its line in the daemon's log: {e}"));
        lock(&self.now).stopped = r.clone().err();
        r
    }

    fn note_refusal(&mut self, why: &str) {
        self.refused += 1;
        self.seldom(&format!("refused {} so far, last: {why}", self.refused));
    }

    /// One line a minute at most: a VM can send as many requests as it likes.
    fn seldom(&mut self, m: &str) {
        if Instant::now() >= self.next_line {
            let _ = (self.log)(m);
            self.next_line = Instant::now() + Duration::from_secs(60);
        }
    }
}

fn exchange(agent: &Path, message: &[u8]) -> io::Result<Vec<u8>> {
    let mut s = connect(agent)?;
    s.write_all(message)?;
    receive(&mut s, MAX_REPLY)
}

#[cfg(unix)]
fn connect(agent: &Path) -> io::Result<std::os::unix::net::UnixStream> {
    std::os::unix::net::UnixStream::connect(agent)
}

#[cfg(windows)]
fn connect(agent: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
    use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
    let mut left = 20;
    loop {
        // whoever made the pipe may learn who we are, not act as us
        let r = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(agent);
        match r {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && left > 0 => {
                left -= 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
