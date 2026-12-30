//! Signatures of git with the person's ssh-agent, for a zone: the daemon opens a stream to
//! sekimore-gw in the gw VM ([`sekimore_vm_proto::signing`]) and answers what comes over it.
//!
//! Off unless [`KEY_VAR`] names the one key to sign with.
//!
//! The gateway filters what a zone asks. The host trusts neither VM, so the same filter
//! ([`sekimore_gw_signing`]) stands here again, with the key from the host's own settings. A gw VM
//! that was taken over gets what a hostile zone gets, and no more: signatures of git with that key,
//! of a content nobody here can see. It gets no login, no other key and no list of them. What it
//! does take away is which zone asks and whether that zone's rules allow it: this side cannot tell.
//! Hence a line in the daemon's log for each signature, which no VM can change.
//!
//! The agent also serves the person's other programs:
//!
//! - one request at a time, each on a connection of its own, and none while the agent still works
//!   on one that was given up
//! - after [`BURST`] requests at once no more than [`RATE`] a second; more have to wait
//! - an answer has to come within [`ANSWER`]. A refusal, or no answer, may be a person at a
//!   dialog: the next one is asked for only after a pause that doubles each time

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sekimore_gw_signing::{
    frame_len, framed, Failed, Filter, Fingerprint, Request, MAX_REPLY, MAX_REQUEST, REFUSAL,
};
use sekimore_vm_proto::signing;

use crate::runtime::{Api, ApiError};
use crate::term::one_line;

/// The fingerprint of the key to sign with, as `ssh-keygen -l` prints it, when the daemon starts.
pub const KEY_VAR: &str = "SEKIMORE_VM_SIGNING_KEY";
/// How long the agent has for an answer: the person may have to confirm or to touch a key.
pub const ANSWER: Duration = Duration::from_secs(30);
/// Requests at once, and a second after that. A signed commit is two: git's ssh-keygen lists the
/// keys first.
pub const BURST: u32 = 400;
pub const RATE: u32 = 10;
const PAUSE_MAX: Duration = Duration::from_secs(60);
/// Between two tries to open the stream, at most.
const RETRY_MAX: Duration = Duration::from_secs(30);
/// For the gw VM to take the stream.
const START: Duration = Duration::from_secs(15);

fn log(m: &str) {
    // not eprintln!, which panics when stderr is gone
    let _ = writeln!(io::stderr(), "signing: {m}");
}

/// Keeps the stream open in a thread of its own, if signing is on.
pub fn start(api: Arc<dyn Api>) {
    let Some(key) = std::env::var(KEY_VAR).ok().filter(|k| !k.is_empty()) else {
        return;
    };
    let key = match Fingerprint::parse(&key) {
        Ok(k) => k,
        Err(e) => return log(&format!("off: {KEY_VAR} {e}")),
    };
    let agent = agent_path(std::env::var_os("SSH_AUTH_SOCK").map(PathBuf::from));
    match &agent {
        Some(a) => log(&format!("with {key} in the agent at {}", a.display())),
        None => log("SSH_AUTH_SOCK names no agent: every signature is refused"),
    }
    std::thread::spawn(move || run(&*api, key, agent));
}

/// Keeps the stream open and answers what comes over it, for good.
pub fn run(api: &dyn Api, key: Fingerprint, agent: Option<PathBuf>) {
    keep_open(api, Signer::new(key, agent, ANSWER));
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

fn keep_open(api: &dyn Api, mut signer: Signer) {
    let mut wait = Duration::from_secs(1);
    let mut said = String::new();
    loop {
        let why = match open(api) {
            Ok(stream) => {
                log("the stream to the gateway is open");
                let since = Instant::now();
                let e = signer.serve(&stream);
                // one that breaks at once each time is not tried every second for good
                if since.elapsed() > RETRY_MAX {
                    wait = Duration::from_secs(1);
                }
                let _ = stream.shutdown(std::net::Shutdown::Both);
                format!("the stream to the gateway ended: {e}")
            }
            // the VM does not run: look again soon, and there is nothing to say
            Err(None) => {
                wait = Duration::from_secs(1);
                std::thread::sleep(wait);
                continue;
            }
            Err(Some(e)) => format!("no stream to the gateway: {e}"),
        };
        if why != said {
            log(&why);
            said = why;
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(RETRY_MAX);
    }
}

fn open(api: &dyn Api) -> Result<crate::sock::Stream, Option<String>> {
    let mut s = api.open_gw().map_err(|e| match e {
        ApiError::Busy(_) => None,
        ApiError::Failed(m) => Some(m),
    })?;
    let failed = |e: String| Some(one_line(&e));
    s.set_read_timeout(Some(START))
        .map_err(|e| failed(e.to_string()))?;
    signing::start(&mut s)
        .map_err(|e| failed(e.to_string()))?
        .map_err(failed)?;
    s.set_read_timeout(None)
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

struct Signer {
    filter: Filter,
    agent: Option<PathBuf>,
    answer: Duration,
    /// The agent works on a request, perhaps one that was given up.
    asking: Arc<AtomicBool>,
    pace: Pace,
    pause: Duration,
    /// No signature is asked for before this.
    resume: Instant,
    refused: u64,
    next_line: Instant,
}

impl Signer {
    fn new(key: Fingerprint, agent: Option<PathBuf>, answer: Duration) -> Signer {
        let now = Instant::now();
        Signer {
            filter: Filter::new(key),
            agent,
            answer,
            asking: Arc::default(),
            pace: Pace { full: now },
            pause: Duration::ZERO,
            resume: now,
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
        let request = self
            .filter
            .request(m)
            .map_err(|e| format!("not permitted: {e}"))?;
        let Request::Sign(s) = &request else {
            let m = self.ask(&request)?;
            let r = self.filter.reply(&request, &m).map_err(|e| e.to_string())?;
            if !r.has_key {
                let key = self.filter.key();
                log_missing(&mut self.next_line, key);
            }
            return Ok(r.message);
        };
        if Instant::now() < self.resume {
            return Err("a pause after the agent declined or did not answer".into());
        }
        let r = self.ask(&request).and_then(|m| {
            self.filter
                .reply(&request, &m)
                .map_err(|e: Failed| e.to_string())
        });
        match r {
            Ok(r) => {
                self.pause = Duration::ZERO;
                let at = SystemTime::now().duration_since(UNIX_EPOCH);
                let hash: String = s.digest().iter().map(|b| format!("{b:02x}")).collect();
                log(&format!(
                    "signed {}:{hash} at {}",
                    s.hash().name(),
                    at.unwrap_or_default().as_secs()
                ));
                Ok(r.message)
            }
            Err(e) => {
                self.pause = (self.pause * 2).clamp(Duration::from_secs(1), PAUSE_MAX);
                self.resume = Instant::now() + self.pause;
                Err(e)
            }
        }
    }

    /// Has the agent answer, in a thread: a read from a named pipe has no time limit.
    fn ask(&self, request: &Request) -> Result<Vec<u8>, String> {
        let agent = self.agent.clone().ok_or("SSH_AUTH_SOCK names no agent")?;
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
            let r = exchange(&agent, &message).map_err(|e| format!("{}: {e}", agent.display()));
            drop(done);
            let _ = tx.send(r);
        });
        rx.recv_timeout(self.answer)
            .unwrap_or_else(|_| Err("no answer from the agent in time".into()))
    }

    /// One line a minute at most: a VM can send as many as it likes.
    fn note_refusal(&mut self, why: &str) {
        self.refused += 1;
        if Instant::now() >= self.next_line {
            log(&format!("refused {} so far, last: {why}", self.refused));
            self.next_line = Instant::now() + Duration::from_secs(60);
        }
    }
}

fn log_missing(next: &mut Instant, key: Fingerprint) {
    if Instant::now() >= *next {
        log(&format!(
            "the agent does not show {key}: it is locked, or ssh-add has not added it"
        ));
        *next = Instant::now() + Duration::from_secs(60);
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
mod tests;
