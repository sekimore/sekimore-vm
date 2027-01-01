use std::net::Shutdown;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;

use ring::signature::{Ed25519KeyPair, KeyPair};
use sekimore_vm_api::Status;
use sekimore_vm_proto::enter::ToHost;

use super::*;
use crate::sock::{Listener, Stream};

const LIST: &[u8] = &[11];

fn pair() -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[5; 32]).unwrap()
}

fn key() -> Vec<u8> {
    [framed(b"ssh-ed25519"), framed(pair().public_key().as_ref())].concat()
}

/// A request to sign a git object whose hash is `n` over and over.
fn sign(n: u8) -> Vec<u8> {
    let data = [
        b"SSHSIG".to_vec(),
        framed(b"git"),
        framed(b""),
        framed(b"sha512"),
        framed(&[n; 64]),
    ]
    .concat();
    [vec![13], framed(&key()), framed(&data), vec![0; 4]].concat()
}

/// What an honest agent answers to it.
fn signature(request: &[u8]) -> Vec<u8> {
    let data = &request[1 + 4 + key().len() + 4..request.len() - 4];
    let s = [framed(b"ssh-ed25519"), framed(pair().sign(data).as_ref())].concat();
    [vec![14], framed(&s)].concat()
}

/// A short name: a socket's path has little room.
fn name() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("svm-sg-{}-{n}", std::process::id()))
}

/// The two ends of a connection.
pub(crate) fn connection() -> (Stream, Stream) {
    let p = name();
    let l = Listener::bind(&p).unwrap();
    let a = Stream::connect(&p).unwrap();
    let b = l.accept().unwrap().0;
    let _ = std::fs::remove_file(&p);
    (a, b)
}

/// An agent of the person: `answer` gets the number of the request and the request; without an
/// answer it closes the connection. It serves connections side by side.
struct Agent {
    path: PathBuf,
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Agent {
    fn new(answer: impl Fn(usize, &[u8]) -> Option<Vec<u8>> + Send + Sync + 'static) -> Agent {
        let seen: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let (s, answer) = (seen.clone(), Arc::new(answer));
        let path = listen(move |mut c| {
            while let Ok(m) = receive(&mut c, MAX_REQUEST) {
                let n = {
                    let mut s = s.lock().unwrap();
                    s.push(m.clone());
                    s.len()
                };
                let Some(a) = answer(n, &m) else { return };
                let _ = c.write_all(&framed(&a));
            }
        });
        Agent { path, seen }
    }

    fn honest() -> Agent {
        Agent::new(|_, m| Some(signature(m)))
    }

    fn seen(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn signer(&self, answer: Duration) -> Signer {
        self.logging(answer).0
    }

    /// With the lines it logs.
    fn logging(&self, answer: Duration) -> (Signer, Lines) {
        signer(Some(self.path.clone()), answer)
    }
}

type Lines = Arc<Mutex<Vec<String>>>;

/// A home whose host config is `text`.
fn file(text: &str) -> Paths {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("svm-signing-{}-{n}", std::process::id()));
    crate::hostconfig::test_home(&p, text)
}

/// One that names the key of these tests.
fn keyed() -> Paths {
    file(&section(Fingerprint::of(&key())))
}

fn section(k: Fingerprint) -> String {
    format!("[git_signing]\nkey = \"{k}\"\n")
}

fn signer(agent: Option<PathBuf>, answer: Duration) -> (Signer, Lines) {
    let lines = Lines::default();
    let l = lines.clone();
    let log = Box::new(move |m: &str| {
        l.lock().unwrap().push(m.into());
        Ok(())
    });
    let agent = super::Agent::new(agent);
    let settings = Settings {
        config: Some(keyed()),
        no_log: false,
    };
    let s = Signer::new(settings, agent, answer, log);
    (s, lines)
}

/// How many lines have `text`.
fn count(l: &Lines, text: &str) -> usize {
    l.lock()
        .unwrap()
        .iter()
        .filter(|m| m.contains(text))
        .count()
}

trait Both: Read + Write {}
impl<T: Read + Write> Both for T {}

#[cfg(unix)]
fn listen(serve: impl Fn(&mut dyn Both) + Send + Sync + 'static) -> PathBuf {
    let path = name();
    let l = Listener::bind(&path).unwrap();
    let serve = Arc::new(serve);
    std::thread::spawn(move || {
        for c in l.incoming() {
            let serve = serve.clone();
            std::thread::spawn(move || serve(&mut c.unwrap()));
        }
    });
    path
}

/// A named pipe, as the agent of Windows has it.
#[cfg(windows)]
fn listen(serve: impl Fn(&mut dyn Both) + Send + Sync + 'static) -> PathBuf {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW};
    let path = PathBuf::from(format!(
        r"\\.\pipe\{}",
        name().file_name().unwrap().to_string_lossy()
    ));
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` ends with a NUL and lives through the call; no security attributes.
    let create = move || unsafe {
        let h = CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            0,
            255,
            65536,
            65536,
            0,
            std::ptr::null(),
        );
        assert_ne!(h, INVALID_HANDLE_VALUE);
        std::fs::File::from_raw_handle(h)
    };
    let serve = Arc::new(serve);
    let mut next = create();
    std::thread::spawn(move || loop {
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the handle is `next`'s and open. A client that came first is an error here, and
        // connected all the same.
        unsafe { ConnectNamedPipe(next.as_raw_handle(), std::ptr::null_mut()) };
        let mut c = std::mem::replace(&mut next, create());
        let serve = serve.clone();
        std::thread::spawn(move || {
            serve(&mut c);
            // what the client has not read yet would be lost
            let _ = c.sync_all();
        });
    });
    path
}

/// The gateway's end of a stream that `signer` serves. The signer comes back when it ended.
fn served(mut signer: Signer) -> (Stream, std::thread::JoinHandle<(Signer, io::Error)>) {
    let (gateway, host) = connection();
    gateway
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let t = std::thread::spawn(move || {
        let e = signer.serve(&host);
        let _ = host.shutdown(Shutdown::Both);
        (signer, e)
    });
    (gateway, t)
}

fn ask(gateway: &mut Stream, m: &[u8]) -> Vec<u8> {
    gateway.write_all(&framed(m)).unwrap();
    receive(gateway, MAX_REPLY).unwrap()
}

#[test]
fn a_request_in_single_bytes_is_answered() {
    let a = Agent::honest();
    let (mut g, _t) = served(a.signer(ANSWER));
    for b in framed(&sign(1)) {
        g.write_all(&[b]).unwrap();
        g.flush().unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(receive(&mut g, MAX_REPLY).unwrap(), signature(&sign(1)));
}

#[test]
fn requests_sent_at_once_are_answered_one_by_one_in_their_order() {
    let (now, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (n, m) = (now.clone(), most.clone());
    let a = Agent::new(move |_, r| {
        m.fetch_max(n.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(5));
        n.fetch_sub(1, Ordering::SeqCst);
        Some(signature(r))
    });
    let (mut g, _t) = served(a.signer(ANSWER));
    // a refused one among them keeps its place
    let all: Vec<Vec<u8>> = (0..20)
        .map(|n| if n == 7 { vec![19] } else { sign(n) })
        .collect();
    let bytes: Vec<u8> = all.iter().flat_map(|m| framed(m)).collect();
    g.write_all(&bytes).unwrap();
    for (n, m) in all.iter().enumerate() {
        let want = if n == 7 {
            REFUSAL.to_vec()
        } else {
            signature(m)
        };
        assert_eq!(receive(&mut g, MAX_REPLY).unwrap(), want, "request {n}");
    }
    assert_eq!((most.load(Ordering::SeqCst), a.seen()), (1, 19));
}

#[test]
fn what_is_not_permitted_never_reaches_the_agent() {
    let a = Agent::honest();
    let (mut g, _t) = served(a.signer(ANSWER));
    // a login: no SSHSIG in front
    let login = [vec![13], framed(&key()), framed(&[1; 99]), vec![0; 4]].concat();
    let mut file = sign(1);
    let at = file.windows(3).position(|w| w == b"git").unwrap();
    file[at..at + 3].copy_from_slice(b"fil");
    let mut other_key = sign(1);
    other_key[30] ^= 1;
    for m in [&login[..], &file, &other_key, &[19], &[27, 0, 0, 0, 0]] {
        assert_eq!(ask(&mut g, m), REFUSAL);
    }
    assert_eq!(a.seen(), 0);
    assert_eq!(ask(&mut g, &sign(1)), signature(&sign(1)), "control");
}

#[test]
fn a_length_that_cannot_be_ends_the_stream() {
    for bad in [vec![0; 4], vec![255; 4], vec![0, 0, 16, 1]] {
        let a = Agent::honest();
        let (mut g, t) = served(a.signer(ANSWER));
        g.write_all(&bad).unwrap();
        let (_, e) = t.join().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(receive(&mut g, MAX_REPLY).is_err());
    }
}

#[test]
fn the_late_answer_to_a_request_given_up_goes_nowhere() {
    let go = Arc::new(AtomicBool::new(false));
    let g2 = go.clone();
    let a = Agent::new(move |n, m| {
        while n == 1 && !g2.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Some(signature(m))
    });
    let (mut g, _t) = served(a.signer(Duration::from_millis(200)));
    let t = Instant::now();
    assert_eq!(ask(&mut g, &sign(1)), REFUSAL);
    assert!(t.elapsed() < Duration::from_secs(5));
    // no second question while the person may still sit before the first
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(ask(&mut g, &sign(2)), REFUSAL);
    assert_eq!(ask(&mut g, LIST), REFUSAL);
    assert_eq!(a.seen(), 1);
    // the agent answers the first at last
    go.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(2200));
    assert_eq!(ask(&mut g, &sign(3)), signature(&sign(3)));
}

#[test]
fn an_agent_that_answers_something_else_gets_no_signature_out() {
    for (answer, why) in [
        (None, ""),
        (Some(vec![]), "no valid length"),
        (Some(vec![14]), "does not fit"),
        (Some(signature(&sign(9))), "not one of the key"),
        (Some(vec![0; MAX_REPLY + 1]), "no valid length"),
        (Some(vec![0; MAX_REPLY]), "does not fit"),
    ] {
        let a = Agent::new(move |_, _| answer.clone());
        let (signer, lines) = a.logging(ANSWER);
        let (mut g, _t) = served(signer);
        assert_eq!(ask(&mut g, &sign(1)), REFUSAL);
        assert_eq!(count(&lines, why), 1, "{why}: {lines:?}");
        assert_eq!(count(&lines, "signed"), 0);
    }
}

#[test]
fn each_signature_has_its_line_before_it_leaves() {
    let a = Agent::honest();
    let (signer, lines) = a.logging(ANSWER);
    let (mut g, _t) = served(signer);
    for n in 1..=3 {
        assert_eq!(ask(&mut g, &sign(n)), signature(&sign(n)));
        let hash = format!("signed sha512:{} at ", format!("{n:02x}").repeat(64));
        assert_eq!(count(&lines, &hash), 1, "{lines:?}");
    }
    assert_eq!(lines.lock().unwrap().len(), 3);
}

#[test]
fn without_the_line_there_is_no_signature() {
    let a = Agent::honest();
    let (mut signer, _) = a.logging(ANSWER);
    let full = Arc::new(AtomicBool::new(true));
    let f = full.clone();
    signer.log = Box::new(move |_| match f.load(Ordering::SeqCst) {
        true => Err(io::ErrorKind::StorageFull.into()),
        false => Ok(()),
    });
    let now = signer.now.clone();
    let (mut g, _t) = served(signer);
    assert_eq!(ask(&mut g, &sign(1)), REFUSAL);
    let why = lock(&now).stopped.clone().unwrap();
    assert!(why.contains("daemon's log"), "{why}");
    full.store(false, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(ask(&mut g, &sign(1)), signature(&sign(1)));
    assert_eq!(lock(&now).stopped, None);
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_disk_is_an_error_of_the_line() {
    let mut full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    assert!(line(&mut full, "x").is_err());
    let mut v = vec![];
    line(&mut v, "x").unwrap();
    assert_eq!(v, b"signing: x\n");
}

#[test]
fn a_day_has_a_bound_and_says_how_to_lift_it() {
    let a = Agent::honest();
    let (mut signer, lines) = a.logging(ANSWER);
    signer.day.1 = DAY_MAX - 1;
    let now = signer.now.clone();
    let (mut g, t) = served(signer);
    assert_eq!(ask(&mut g, &sign(1)), signature(&sign(1)));
    for _ in 0..20 {
        assert_eq!(ask(&mut g, &sign(2)), REFUSAL);
    }
    assert_eq!(a.seen(), 1, "the agent is not asked for more");
    assert_eq!(count(&lines, "sekimore-vm down and up"), 1, "{lines:?}");
    assert_eq!(lines.lock().unwrap().len(), 3, "and one for the refusals");
    let why = lock(&now).stopped.clone().unwrap();
    assert!(why.contains("10000 signatures in a day"), "{why}");

    // the next day
    drop(g);
    let (mut signer, _) = t.join().unwrap();
    signer.day.0 = SystemTime::now() - DAY;
    assert!(signer.answer(&sign(3)).is_ok());
    assert_eq!((signer.day.1, lock(&now).stopped.clone()), (1, None));
}

#[test]
fn a_day_ends_also_when_its_number_was_not_reached() {
    let a = Agent::honest();
    let mut signer = a.signer(ANSWER);
    signer.day = (SystemTime::now() - DAY, DAY_MAX - 1);
    assert!(signer.answer(&sign(1)).is_ok());
    assert_eq!(signer.day.1, 1);
    // but not before
    signer.day = (SystemTime::now() - DAY / 2, DAY_MAX - 1);
    assert!(signer.answer(&sign(2)).is_ok());
    assert!(signer.answer(&sign(3)).is_err());
}

#[test]
fn a_clock_set_back_does_not_make_the_day_longer() {
    let a = Agent::honest();
    let mut signer = a.signer(ANSWER);
    signer.day = (SystemTime::now() + 30 * DAY, DAY_MAX);
    assert!(signer.answer(&sign(1)).is_err());
    assert!(signer.day.0 <= SystemTime::now());
}

#[test]
fn a_log_that_goes_nowhere_is_seen() {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let open = |p: &Path| std::fs::File::options().append(true).create(true).open(p);
    assert!(nowhere(&open(Path::new(null)).unwrap()));
    let p = std::env::temp_dir().join(format!("signing-log-{}", std::process::id()));
    assert!(!nowhere(&open(&p).unwrap()));
    std::fs::remove_file(p).unwrap();
}

#[test]
fn a_flood_over_the_stream_is_slowed_and_logged_in_one_line() {
    let a = Agent::honest();
    let (signer, lines) = a.logging(ANSWER);
    let (mut g, _t) = served(signer);
    let more = 10;
    let t = Instant::now();
    for _ in 0..BURST + more {
        assert_eq!(ask(&mut g, &[19]), REFUSAL);
    }
    let least = Duration::from_secs(1) / RATE * (more - 1);
    assert!(t.elapsed() >= least, "{:?}", t.elapsed());
    assert_eq!(count(&lines, "refused"), 1, "{lines:?}");
}

#[test]
fn a_later_line_has_the_number_of_all_refusals() {
    let a = Agent::honest();
    let (mut s, lines) = a.logging(ANSWER);
    for _ in 0..5 {
        s.note_refusal("x");
    }
    s.next_line = Instant::now();
    s.note_refusal("x");
    assert_eq!(lines.lock().unwrap().len(), 2);
    assert_eq!(count(&lines, "refused 6 so far"), 1, "{lines:?}");
}

#[test]
fn a_key_the_agent_does_not_have_is_said() {
    let empty = vec![12, 0, 0, 0, 0];
    let e = empty.clone();
    let a = Agent::new(move |_, _| Some(e.clone()));
    let (signer, lines) = a.logging(ANSWER);
    let (mut g, _t) = served(signer);
    for _ in 0..3 {
        assert_eq!(ask(&mut g, LIST), empty);
    }
    assert_eq!(count(&lines, "does not show SHA256:"), 1, "{lines:?}");
}

#[test]
fn status_says_why_no_signature_is_given() {
    let has = Arc::new(AtomicBool::new(false));
    let h = has.clone();
    let a = Agent::new(move |_, _| {
        let list = [vec![12, 0, 0, 0, 1], framed(&key()), framed(b"me@example")].concat();
        Some(match h.load(Ordering::SeqCst) {
            true => list,
            false => vec![12, 0, 0, 0, 0],
        })
    });
    let off = Signing::default().status();
    assert_eq!((off.on, off.why), (false, None));

    let s = Signing::new(keyed(), Some(a.path.clone()));
    let why = |s: &Signing| {
        let st = s.status();
        assert!(st.on);
        st.why.unwrap_or_default()
    };
    assert!(why(&s).contains("does not show"));
    has.store(true, Ordering::SeqCst);
    assert!(why(&s).contains("no stream"));
    lock(&s.now).stream = None;
    assert_eq!(why(&s), "");
    lock(&s.now).stopped = Some("stopped".into());
    assert_eq!(why(&s), "stopped");

    let none = Signing::new(keyed(), None);
    assert!(why(&none).contains("SSH_AUTH_SOCK"));
    let hangs = Agent::new(|_, _| {
        std::thread::sleep(Duration::from_secs(5));
        None
    });
    let s = Signing::new(keyed(), Some(hangs.path.clone()));
    let t = Instant::now();
    assert!(why(&s).contains("in time"));
    assert!(t.elapsed() < Duration::from_secs(4));
}

#[test]
fn a_person_who_says_no_is_not_asked_again_at_once() {
    let a = Agent::new(|n, m| Some(if n == 1 { vec![5] } else { signature(m) }));
    let (mut g, _t) = served(a.signer(ANSWER));
    for _ in 0..50 {
        assert_eq!(ask(&mut g, &sign(1)), REFUSAL);
    }
    assert_eq!(a.seen(), 1, "one question for 50 requests");
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(ask(&mut g, &sign(1)), signature(&sign(1)));
}

#[test]
fn the_pause_doubles_up_to_a_minute_and_ends_with_a_signature() {
    let a = Agent::new(|n, m| Some(if n <= 8 { vec![5] } else { signature(m) }));
    let mut s = a.signer(ANSWER);
    let mut pauses = vec![];
    for _ in 0..8 {
        s.resume = Instant::now();
        assert!(s.answer(&sign(1)).is_err());
        pauses.push(s.pause.as_secs());
    }
    assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 60, 60]);
    s.resume = Instant::now();
    assert!(s.answer(&sign(1)).is_ok());
    assert_eq!(s.pause, Duration::ZERO);
}

#[test]
fn without_an_agent_every_request_is_refused() {
    let nowhere = if cfg!(windows) {
        PathBuf::from(r"\\.\pipe\svm-none")
    } else {
        name()
    };
    for agent in [None, Some(nowhere)] {
        let (mut g, _t) = served(signer(agent, ANSWER).0);
        assert_eq!(ask(&mut g, LIST), REFUSAL);
        assert_eq!(ask(&mut g, &sign(1)), REFUSAL);
    }
}

#[test]
fn a_flood_is_slowed_to_the_rate() {
    let t = Instant::now();
    let mut p = Pace { full: t };
    for n in 0..BURST {
        assert_eq!(p.take(t), Duration::ZERO, "{n}");
    }
    assert_eq!(p.take(t), Duration::from_millis(100));
    assert_eq!(p.take(t), Duration::from_millis(200));
    // a pause gives back what the time is worth, and never more than the burst
    let later = t + Duration::from_secs(3600);
    for _ in 0..BURST {
        assert_eq!(p.take(later), Duration::ZERO);
    }
    assert!(p.take(later) > Duration::ZERO);
}

#[test]
fn only_a_pipe_is_an_agent_on_windows() {
    let var = |s: &str| agent_path(Some(PathBuf::from(s)));
    if cfg!(windows) {
        let default = Some(PathBuf::from(r"\\.\pipe\openssh-ssh-agent"));
        assert_eq!(agent_path(None), default);
        assert_eq!(var("/tmp/ssh-x/agent.1"), default);
        assert_eq!(
            var(r"\\.\pipe\other"),
            Some(PathBuf::from(r"\\.\pipe\other"))
        );
    } else {
        assert_eq!((agent_path(None), var("")), (None, None));
        assert_eq!(var("/a"), Some(PathBuf::from("/a")));
    }
}

type Guest = dyn Fn(usize, Stream) + Send + Sync;

/// A gw VM that hands each connection to `guest` with its number.
struct Vm {
    guest: Arc<Guest>,
    opened: AtomicUsize,
}

impl Api for Vm {
    fn ready(&self, _: sekimore_vm_api::Wait) -> Status {
        unimplemented!()
    }
    fn status(&self) -> Status {
        unimplemented!()
    }
    fn up(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn down(&self) -> Result<Status, ApiError> {
        unimplemented!()
    }
    fn open_gw(&self) -> Result<Stream, ApiError> {
        let n = self.opened.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 1 {
            return Err(ApiError::Busy("not yet up".into()));
        }
        let (host, vm) = connection();
        let g = self.guest.clone();
        std::thread::spawn(move || g(n, vm));
        Ok(host)
    }
}

/// The stream comes with the VM, and again after it broke or the guest refused it.
#[test]
fn the_stream_is_opened_again() {
    let a = Agent::honest();
    let signer = a.signer(ANSWER);
    let (tx, rx) = mpsc::channel();
    let guest = move |n: usize, mut c: Stream| {
        let mut start = [0; 4 + signing::HEADER];
        c.read_exact(&mut start).unwrap();
        assert_eq!(
            signing::asked(start[4..].try_into().unwrap()),
            Some(signing::KIND_SIGNING)
        );
        if n == 2 {
            ToHost::Failed("no gateway\u{1b}[2J".into())
                .write(&mut c)
                .unwrap();
            return;
        }
        ToHost::Started.write(&mut c).unwrap();
        tx.send((n, ask(&mut c, &sign(n as u8)))).unwrap();
    };
    let vm = Vm {
        guest: Arc::new(guest),
        opened: AtomicUsize::new(0),
    };
    std::thread::spawn(move || keep_open(&vm, signer, START));
    for n in [3, 4] {
        let got = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(got, (n, signature(&sign(n as u8))));
    }
}

#[test]
fn a_guests_reason_is_one_clean_line() {
    let vm = Vm {
        guest: Arc::new(|_, mut c: Stream| {
            let _ = c.read_exact(&mut [0; 4 + signing::HEADER]);
            let _ = ToHost::Failed("no\n\u{1b}[2Jgateway".into()).write(&mut c);
        }),
        opened: AtomicUsize::new(1),
    };
    let why = open(&vm, START).err().unwrap().unwrap();
    assert!(!why.contains(char::is_control), "{why:?}");
    assert!(why.contains("gateway"), "{why:?}");
}

#[test]
fn a_guest_that_does_not_answer_the_start_is_given_up_and_an_open_stream_may_be_silent() {
    let start = Duration::from_millis(300);
    let mute = Vm {
        guest: Arc::new(|_, c: Stream| {
            std::thread::sleep(Duration::from_secs(5));
            drop(c);
        }),
        opened: AtomicUsize::new(1),
    };
    let t = Instant::now();
    assert!(matches!(open(&mute, start), Err(Some(_))));
    assert!(t.elapsed() < Duration::from_secs(4));

    let a = Agent::honest();
    let mut signer = a.signer(ANSWER);
    let (tx, rx) = mpsc::channel();
    let slow = Vm {
        guest: Arc::new(move |_, mut c: Stream| {
            c.read_exact(&mut [0; 4 + signing::HEADER]).unwrap();
            ToHost::Started.write(&mut c).unwrap();
            std::thread::sleep(start * 3);
            tx.send(ask(&mut c, &sign(1))).unwrap();
        }),
        opened: AtomicUsize::new(1),
    };
    let s = open(&slow, start).unwrap();
    std::thread::spawn(move || signer.serve(&s));
    let got = rx.recv_timeout(Duration::from_secs(10));
    assert_eq!(got.expect("the stream lives on"), signature(&sign(1)));
}

#[test]
fn a_stream_that_breaks_at_once_is_tried_less_and_less() {
    let a = Agent::honest();
    let (signer, lines) = a.logging(ANSWER);
    let (tx, rx) = mpsc::channel();
    let vm = Vm {
        guest: Arc::new(move |_, mut c: Stream| {
            let _ = tx.send(Instant::now());
            let _ = c.read_exact(&mut [0; 4 + signing::HEADER]);
            let _ = ToHost::Started.write(&mut c);
            // on macOS no option can be set on a socket whose other end is closed already
            std::thread::sleep(Duration::from_millis(200));
        }),
        opened: AtomicUsize::new(1),
    };
    std::thread::spawn(move || keep_open(&vm, signer, START));
    let at: Vec<Instant> = (0..3)
        .map(|_| rx.recv_timeout(Duration::from_secs(20)).unwrap())
        .collect();
    assert!(at[1] - at[0] >= Duration::from_millis(900));
    assert!(at[2] - at[1] >= Duration::from_millis(1900));
    assert_eq!(count(&lines, "ended"), 1, "{lines:?}");
}

#[test]
fn the_key_is_the_one_the_settings_have_now() {
    let a = Agent::honest();
    let mut signer = a.signer(ANSWER);
    let f = signer.settings.config.clone().unwrap();
    let set = |t: &str| crate::hostconfig::import_text(&f, t).unwrap();
    assert!(signer.answer(&sign(1)).is_ok());
    set(&section(Fingerprint::of(b"another")));
    assert!(signer.answer(&sign(2)).is_err());
    set("[ceiling]\ndeny_domains = []\n");
    assert_eq!(signer.answer(&sign(3)).unwrap_err(), "off in the settings");
    set("");
    assert_eq!(signer.answer(&sign(3)).unwrap_err(), "off in the settings");
    assert_eq!(a.seen(), 1);
    set(&section(Fingerprint::of(&key())));
    assert!(signer.answer(&sign(4)).is_ok());
}

/// A key that is not one is refused when it is written, with its line; one changed by hand past
/// that check turns signing off and is named.
#[test]
fn a_mistake_in_the_settings_is_off_and_said_with_its_key() {
    let k = Fingerprint::of(&key());
    let p = file("");
    for bad in [
        "\n[git_signing]\nkey = \"SHA256:x\"\n".into(),
        "\n[git_signing]\nkey = 1\n".into(),
        format!("\n[git_signing]\nkye = \"{k}\"\n"),
        format!("\n[git_signing]\nkey = \"{k}\n"),
    ] {
        let e = crate::hostconfig::import_text(&p, &bad).unwrap_err();
        assert!(e.message().contains("line 3"), "{bad}: {e}");
    }
    let c = rusqlite::Connection::open(p.home.join("state.sqlite3")).unwrap();
    c.execute(
        "INSERT INTO config (key, value, changed) VALUES ('git_signing.key', '\"SHA256:x\"', 0)",
        [],
    )
    .unwrap();
    let s = Signing::new(p, None).status();
    let why = s.why.unwrap();
    assert!(!s.on && why.contains("git_signing.key"), "{why}");
}

#[test]
fn without_a_log_there_is_no_signing() {
    let mut s = Signing::new(keyed(), None);
    s.settings.no_log = true;
    let st = s.status();
    assert!(!st.on && st.why.unwrap().contains("no log"));
    // and nothing to say to who does not use it
    s.settings.config = Some(file(""));
    assert_eq!(s.status(), sekimore_vm_api::Signing::default());
}
