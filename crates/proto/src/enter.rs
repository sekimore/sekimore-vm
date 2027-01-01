//! A session in a container of the zone VM (`exec`, `shell`), over the zone VM's control port.
//!
//! The host opens the connection and sends a [`Start`]: [`MAGIC`], the protocol's number, the kind
//! and the body. The first four bytes of a [`crate::ctl`] request are its timeout in seconds, which
//! is never as large as the magic, so both live on one port.
//!
//! Then both sides send records: `type | u32 len | bytes`.
//!
//! ```text
//! host to guest:  'i' stdin   'c' stdin ends (0)   'w' window size (u16 rows, u16 columns)
//! guest to host:  's' started (0)   'o' stdout   'e' stderr   'a' stdin taken (u32 bytes)
//!                 'x' exit code (i32)   'f' could not run it (text)
//! ```
//!
//! The host sends at most [`WINDOW`] bytes of stdin that the guest has not taken yet. So neither
//! side ever stops reading records, and each notices at once when the other is gone.
//! Another kind of stream is the folder sync's: after [`ASK_SYNC`] the guest answers with one record,
//! started or failed, and from then on the bytes are those of `crates/sync`.
//!
//! The CLI and the daemon speak the same records after the HTTP upgrade. All integers are big-endian.

use std::fmt;
use std::io::{self, Read, Write};
use std::time::Duration;

use crate::files::{Set, KIND_FILES};

/// How often the guest shows that it is there ([`ToHost::ALIVE`]).
pub const KEEPALIVE: Duration = Duration::from_secs(1);
pub const MAGIC: [u8; 4] = *b"SKVM";
pub const PROTOCOL: u32 = 1;
/// The kind of stream asked for: a command or a shell in a container.
pub const KIND_EXEC: u8 = 1;
/// The kind of stream asked for: the guest's half of the folder sync, for `/work`. A number is
/// given once; 2 is [`crate::signing::KIND_SIGNING`], 3 is the API of the control channel, 4 is for
/// the files of the gateway.
pub const KIND_SYNC: u8 = 5;
/// The whole request for it.
pub const ASK_SYNC: [u8; 13] = [
    b'S',
    b'K',
    b'V',
    b'M',
    0,
    0,
    0,
    PROTOCOL as u8,
    KIND_SYNC,
    0,
    0,
    0,
    0,
];
/// A build of a new container.
pub const KIND_BUILD: u8 = 6;
/// The longest record either side sends or takes.
pub const RECORD_MAX: usize = 32 * 1024;
/// The most stdin on its way: sent by the host, not yet taken by the command.
pub const WINDOW: usize = 256 * 1024;
/// The longest body of a [`Start`].
pub const START_MAX: usize = 128 * 1024;

/// Settings for git, as `git -c` hands them to its own children: `'name=value'`, separated by spaces.
/// All of them hold, and the last one wins.
pub const GIT_VAR: &str = "GIT_CONFIG_PARAMETERS";
/// The variables for a credential of a model provider: the gateway's placeholders and the provider's
/// settings. The host adds them, for the zones whose approved rules have the credential; the
/// gateway's own bundle may not set them.
pub const MODEL_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_REGION",
    "AWS_BEARER_TOKEN_BEDROCK",
    "CLAUDE_CODE_USE_BEDROCK",
];
/// The variables set for all programs of a zone: [`GIT_VAR`] from the gateway, then [`MODEL_VARS`].
/// Who writes them and who reads them take no other. `image/zone/provision.sh` has the list again,
/// for the container's services.
pub const GATEWAY_VARS: &[&str] = &[
    GIT_VAR,
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_REGION",
    "AWS_BEARER_TOKEN_BEDROCK",
    "CLAUDE_CODE_USE_BEDROCK",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Sandbox,
    Trusted,
}

impl Zone {
    pub const ALL: [Zone; 2] = [Zone::Sandbox, Zone::Trusted];

    /// The zone's name, which is also its container's.
    pub fn as_str(self) -> &'static str {
        match self {
            Zone::Sandbox => "sandbox",
            Zone::Trusted => "trusted",
        }
    }

    pub fn from_name(s: &str) -> Option<Zone> {
        Self::ALL.into_iter().find(|z| z.as_str() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub rows: u16,
    pub cols: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tty {
    pub size: Size,
    /// `TERM` in the container.
    pub term: String,
}

/// What a session runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    /// A command in the zone's container, `argv`.
    Exec,
    /// The zone's next container from a Dockerfile, which is the session's stdin; `argv` are the
    /// build's arguments. A host that goes away cancels it.
    Build,
    /// What the last build, or the one that runs, has printed.
    BuildLog,
    /// The zone's next container from the image's own, with nothing built: what was built before
    /// is not taken any more. No arguments, no stdin.
    BuildImage,
    /// The zone's container before its first start, against the sha256 of the Dockerfile that is
    /// approved for it (`argv`: that, or nothing when none is): one built from another is not
    /// started, the image's own is in its place. No stdin.
    BuildStart,
}

/// What to run, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    pub work: Work,
    pub zone: Zone,
    /// As the container's root, not its ordinary user.
    pub root: bool,
    /// With a terminal; without one stdout and stderr stay apart.
    pub tty: Option<Tty>,
    /// The program and its arguments; empty: the user's login shell.
    pub argv: Vec<String>,
}

#[derive(Debug)]
pub enum EnterError {
    Io(io::Error),
    Malformed(&'static str),
    TooLong(usize),
    /// A command that a [`Start`] cannot hold.
    Command(usize),
}

impl fmt::Display for EnterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnterError::Io(e) => e.fmt(f),
            EnterError::Malformed(s) => write!(f, "malformed session stream: {s}"),
            EnterError::TooLong(n) => write!(f, "session stream: {n} bytes are too many"),
            EnterError::Command(n) => write!(
                f,
                "the command and its arguments are {n} bytes, {START_MAX} at most"
            ),
        }
    }
}

impl From<io::Error> for EnterError {
    fn from(e: io::Error) -> Self {
        EnterError::Io(e)
    }
}

/// Whether `s` can be a `TERM` (it names a file in the container's terminfo).
pub fn valid_term(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
}

/// `NAME=value`, as docker's `--build-arg`.
pub fn is_build_arg(a: &str) -> bool {
    a.split_once('=').is_some_and(|(n, v)| {
        n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !v.contains(char::is_control)
    })
}

/// What the host asks for on a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Exec(Start),
    Sync,
    Files(Set),
}

impl Ask {
    /// The guest's side, after it read [`MAGIC`].
    pub fn read_after_magic<R: Read>(r: &mut R) -> Result<Ask, EnterError> {
        let mut h = [0u8; 5];
        r.read_exact(&mut h)?;
        if h[..4] != PROTOCOL.to_be_bytes() {
            return Err(EnterError::Malformed("another protocol number"));
        }
        match h[4] {
            KIND_EXEC => Start::decode(false, &read_body(r)?).map(Ask::Exec),
            KIND_BUILD => Start::decode(true, &read_body(r)?).map(Ask::Exec),
            KIND_SYNC if read_body(r)?.is_empty() => Ok(Ask::Sync),
            // longer, with bounds of its own
            KIND_FILES => Set::read_after_kind(r).map(Ask::Files),
            _ => Err(EnterError::Malformed("unknown kind")),
        }
    }
}

fn read_body<R: Read>(r: &mut R) -> Result<Vec<u8>, EnterError> {
    let mut n = [0u8; 4];
    r.read_exact(&mut n)?;
    let n = u32::from_be_bytes(n) as usize;
    if n > START_MAX {
        return Err(EnterError::TooLong(n));
    }
    let mut b = vec![0u8; n];
    r.read_exact(&mut b)?;
    Ok(b)
}

const ROOT: u8 = 1;
const TTY: u8 = 2;
const LOG: u8 = 4;
const IMAGE: u8 = 8;
const START: u8 = 16;

/// A sha256 as hex, as [`Work::BuildStart`] takes it.
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Start {
    /// Why it cannot be asked for, if so.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.argv.iter().any(|a| a.contains('\0')) {
            return Err("a NUL in an argument");
        }
        if self.argv.first().is_some_and(|a| a.is_empty()) {
            return Err("the command is empty");
        }
        if self.tty.as_ref().is_some_and(|t| !valid_term(&t.term)) {
            return Err("not a terminal type");
        }
        match self.work {
            Work::Exec => {}
            _ if self.root || self.tty.is_some() => return Err("a build as root or on a terminal"),
            Work::BuildLog if !self.argv.is_empty() => return Err("a log with arguments"),
            Work::BuildImage if !self.argv.is_empty() => {
                return Err("the image's own container with arguments")
            }
            Work::BuildStart if self.argv.len() > 1 || !self.argv.iter().all(|a| is_sha256(a)) => {
                return Err("a start takes one sha256 at most")
            }
            Work::BuildStart => {}
            _ if !self.argv.iter().all(|a| is_build_arg(a)) => {
                return Err("a build argument is NAME=value, in one line")
            }
            _ => {}
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, EnterError> {
        self.check().map_err(EnterError::Malformed)?;
        let mut b = vec![match self.zone {
            Zone::Sandbox => 0,
            Zone::Trusted => 1,
        }];
        let flag = |on: bool, f: u8| if on { f } else { 0 };
        b.push(
            flag(self.root, ROOT)
                | flag(self.tty.is_some(), TTY)
                | flag(self.work == Work::BuildLog, LOG)
                | flag(self.work == Work::BuildImage, IMAGE)
                | flag(self.work == Work::BuildStart, START),
        );
        if let Some(t) = &self.tty {
            b.extend_from_slice(&size_bytes(t.size));
            b.push(t.term.len() as u8);
            b.extend_from_slice(t.term.as_bytes());
        }
        for a in &self.argv {
            b.extend_from_slice(&(a.len() as u32).to_be_bytes());
            b.extend_from_slice(a.as_bytes());
        }
        if b.len() > START_MAX {
            return Err(EnterError::Command(b.len()));
        }
        let mut v = MAGIC.to_vec();
        v.extend_from_slice(&PROTOCOL.to_be_bytes());
        v.push(match self.work {
            Work::Exec => KIND_EXEC,
            Work::Build | Work::BuildLog | Work::BuildImage | Work::BuildStart => KIND_BUILD,
        });
        v.extend_from_slice(&(b.len() as u32).to_be_bytes());
        v.extend_from_slice(&b);
        Ok(v)
    }

    /// The guest's side, after it read [`MAGIC`].
    pub fn read_after_magic<R: Read>(r: &mut R) -> Result<Start, EnterError> {
        match Ask::read_after_magic(r)? {
            Ask::Exec(s) => Ok(s),
            _ => Err(EnterError::Malformed("not a session")),
        }
    }

    fn decode(build: bool, mut b: &[u8]) -> Result<Start, EnterError> {
        const SHORT: EnterError = EnterError::Malformed("the start is cut short");
        fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8], EnterError> {
            let (a, rest) = b.split_at_checked(n).ok_or(SHORT)?;
            *b = rest;
            Ok(a)
        }
        let text = |b: &[u8]| {
            String::from_utf8(b.to_vec()).map_err(|_| EnterError::Malformed("text not in UTF-8"))
        };
        let zone = match take(&mut b, 1)?[0] {
            0 => Zone::Sandbox,
            1 => Zone::Trusted,
            _ => return Err(EnterError::Malformed("unknown zone")),
        };
        let flags = take(&mut b, 1)?[0];
        let work = match (build, flags & (LOG | IMAGE | START)) {
            (false, 0) => Work::Exec,
            (true, 0) => Work::Build,
            (true, LOG) => Work::BuildLog,
            (true, IMAGE) => Work::BuildImage,
            (true, START) => Work::BuildStart,
            _ => return Err(EnterError::Malformed("unknown flags")),
        };
        if flags & !(ROOT | TTY | LOG | IMAGE | START) != 0 {
            return Err(EnterError::Malformed("unknown flags"));
        }
        let tty = if flags & TTY != 0 {
            let size = parse_size(take(&mut b, 4)?)?;
            let n = take(&mut b, 1)?[0] as usize;
            Some(Tty {
                size,
                term: text(take(&mut b, n)?)?,
            })
        } else {
            None
        };
        let mut argv = Vec::new();
        while !b.is_empty() {
            let n = take(&mut b, 4)?;
            let n = u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize;
            argv.push(text(take(&mut b, n)?)?);
        }
        let s = Start {
            work,
            zone,
            root: flags & ROOT != 0,
            tty,
            argv,
        };
        s.check().map_err(EnterError::Malformed)?;
        Ok(s)
    }
}

fn size_bytes(s: Size) -> [u8; 4] {
    let (r, c) = (s.rows.to_be_bytes(), s.cols.to_be_bytes());
    [r[0], r[1], c[0], c[1]]
}

fn parse_size(b: &[u8]) -> Result<Size, EnterError> {
    match b {
        [a, b, c, d] => Ok(Size {
            rows: u16::from_be_bytes([*a, *b]),
            cols: u16::from_be_bytes([*c, *d]),
        }),
        _ => Err(EnterError::Malformed("a window size of another length")),
    }
}

/// What the host sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToGuest {
    Stdin(Vec<u8>),
    StdinEnd,
    Resize(Size),
}

/// What the guest sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToHost {
    Started,
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    /// That many bytes of stdin went to the command.
    Taken(u32),
    Exit(i32),
    Failed(String),
}

fn record(t: u8, b: &[u8]) -> Vec<u8> {
    debug_assert!(b.len() <= RECORD_MAX);
    let mut v = Vec::with_capacity(5 + b.len());
    v.push(t);
    v.extend_from_slice(&(b.len() as u32).to_be_bytes());
    v.extend_from_slice(b);
    v
}

/// One record; `None` when the stream ended between two.
fn read_record<R: Read>(r: &mut R) -> Result<Option<(u8, Vec<u8>)>, EnterError> {
    let mut h = [0u8; 5];
    loop {
        match r.read(&mut h[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    r.read_exact(&mut h[1..])?;
    let n = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
    if n > RECORD_MAX {
        return Err(EnterError::TooLong(n));
    }
    let mut b = vec![0u8; n];
    r.read_exact(&mut b)?;
    Ok(Some((h[0], b)))
}

fn four(b: &[u8]) -> Result<[u8; 4], EnterError> {
    b.try_into()
        .map_err(|_| EnterError::Malformed("a number of another length"))
}

fn empty<T>(b: &[u8], v: T) -> Result<T, EnterError> {
    if b.is_empty() {
        Ok(v)
    } else {
        Err(EnterError::Malformed("bytes in an empty record"))
    }
}

impl ToGuest {
    pub fn write<W: Write>(&self, w: &mut W) -> io::Result<()> {
        w.write_all(&match self {
            ToGuest::Stdin(b) => record(b'i', b),
            ToGuest::StdinEnd => record(b'c', b""),
            ToGuest::Resize(s) => record(b'w', &size_bytes(*s)),
        })
    }

    pub fn read<R: Read>(r: &mut R) -> Result<Option<ToGuest>, EnterError> {
        let Some((t, b)) = read_record(r)? else {
            return Ok(None);
        };
        Ok(Some(match t {
            b'i' => ToGuest::Stdin(b),
            b'c' => empty(&b, ToGuest::StdinEnd)?,
            b'w' => ToGuest::Resize(parse_size(&b)?),
            _ => return Err(EnterError::Malformed("unknown record")),
        }))
    }
}

impl ToHost {
    /// Says nothing: the guest sends one each [`KEEPALIVE`], the host drops it. vfkit closes the
    /// guest's end of a connection that the host closed only when a write from the guest fails (a
    /// vsock of Virtualization.framework has no half-close), so without it a command that prints
    /// nothing would outlive its client.
    pub const ALIVE: ToHost = ToHost::Taken(0);

    pub fn write<W: Write>(&self, w: &mut W) -> io::Result<()> {
        w.write_all(&match self {
            ToHost::Started => record(b's', b""),
            ToHost::Stdout(b) => record(b'o', b),
            ToHost::Stderr(b) => record(b'e', b),
            ToHost::Taken(n) => record(b'a', &n.to_be_bytes()),
            ToHost::Exit(c) => record(b'x', &c.to_be_bytes()),
            ToHost::Failed(s) => record(b'f', s.as_bytes()),
        })
    }

    pub fn read<R: Read>(r: &mut R) -> Result<Option<ToHost>, EnterError> {
        let Some((t, b)) = read_record(r)? else {
            return Ok(None);
        };
        Ok(Some(match t {
            b's' => empty(&b, ToHost::Started)?,
            b'o' => ToHost::Stdout(b),
            b'e' => ToHost::Stderr(b),
            b'a' => ToHost::Taken(u32::from_be_bytes(four(&b)?)),
            b'x' => ToHost::Exit(i32::from_be_bytes(four(&b)?)),
            b'f' => ToHost::Failed(String::from_utf8_lossy(&b).into_owned()),
            _ => return Err(EnterError::Malformed("unknown record")),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn the_variables_are_gits_then_those_of_the_models() {
        assert_eq!(GATEWAY_VARS[0], GIT_VAR);
        assert_eq!(&GATEWAY_VARS[1..], MODEL_VARS);
    }

    fn start() -> Start {
        Start {
            work: Work::Exec,
            zone: Zone::Trusted,
            root: true,
            tty: Some(Tty {
                size: Size {
                    rows: 50,
                    cols: 300,
                },
                term: "xterm-256color".into(),
            }),
            argv: vec!["printf".into(), "".into(), "-- \u{65e5}\n".into()],
        }
    }

    fn read_start(b: &[u8]) -> Result<Start, EnterError> {
        assert_eq!(b[..4], MAGIC);
        match Ask::read_after_magic(&mut Cursor::new(&b[4..]))? {
            Ask::Exec(s) => Ok(s),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_start_round_trips() {
        let mut s = start();
        assert_eq!(read_start(&s.encode().unwrap()).unwrap(), s);
        s.tty = None;
        s.zone = Zone::Sandbox;
        s.root = false;
        s.argv.clear();
        assert_eq!(read_start(&s.encode().unwrap()).unwrap(), s);
    }

    #[test]
    fn a_build_round_trips_and_takes_only_its_arguments() {
        let mut s = Start {
            work: Work::Build,
            zone: Zone::Sandbox,
            root: false,
            tty: None,
            argv: vec!["VERSION=3 $x".into(), "_A=".into()],
        };
        assert_eq!(read_start(&s.encode().unwrap()).unwrap(), s);
        for bad in ["--output=/x", "A", "=x", "1A=x", "A-B=x", "A=x\ny", ""] {
            s.argv = vec![bad.into()];
            assert!(s.encode().is_err(), "{bad:?}");
        }
        s.argv.clear();
        s.root = true;
        assert!(s.encode().is_err());
        s.root = false;
        s.work = Work::BuildLog;
        assert_eq!(read_start(&s.encode().unwrap()).unwrap(), s);
        s.argv.push("A=x".into());
        assert!(s.encode().is_err());
        s.work = Work::BuildImage;
        assert!(s.encode().is_err());
        s.argv.clear();
        s.zone = Zone::Trusted;
        assert_eq!(read_start(&s.encode().unwrap()).unwrap(), s);
        // a log of the image's own is nothing
        let mut b = s.encode().unwrap();
        let flags = b.len() - 1;
        b[flags] |= LOG;
        assert!(read_start(&b).is_err());
        s.work = Work::BuildStart;
        assert_eq!(read_start(&s.encode().unwrap()).unwrap(), s);
        s.argv = vec!["0123456789abcdef".repeat(4)];
        assert_eq!(read_start(&s.encode().unwrap()).unwrap(), s);
        for bad in [
            vec!["0123456789ABCDEF".repeat(4)],
            vec!["--image".into()],
            vec!["0".repeat(64), "1".repeat(64)],
        ] {
            s.argv = bad;
            assert!(s.encode().is_err(), "{:?}", s.argv);
        }
    }

    #[test]
    fn the_magic_is_no_timeout_of_a_control_request() {
        // 44 years
        assert!(u32::from_be_bytes(MAGIC) > 1_000_000_000);
    }

    #[test]
    fn a_start_cut_short_or_changed_is_refused() {
        let good = start().encode().unwrap();
        for n in 4..good.len() {
            assert!(read_start(&good[..n]).is_err(), "{n} bytes");
        }
        // protocol, kind, zone, flags
        for (i, v) in [(7, 2), (8, 9), (13, 2), (14, 0x80)] {
            let mut b = good.clone();
            b[i] = v;
            assert!(read_start(&b).is_err(), "byte {i}");
        }
        let mut b = good.clone();
        b[9..13].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(read_start(&b), Err(EnterError::TooLong(_))));
    }

    #[test]
    fn what_cannot_be_asked_for() {
        let bad = |f: fn(&mut Start)| {
            let mut s = start();
            f(&mut s);
            assert!(s.encode().is_err(), "{s:?}");
        };
        bad(|s| s.argv[1] = "a\0b".into());
        bad(|s| s.argv[0].clear());
        bad(|s| s.argv[1] = "x".repeat(START_MAX));
        for t in ["", "../x", "a b", "x\n", ".x"] {
            assert!(!valid_term(t), "{t:?}");
        }
        assert!(valid_term("xterm-256color") && valid_term("rxvt+pcfkeys"));
    }

    #[test]
    fn records_round_trip_and_the_end_is_told_from_a_cut() {
        let to_guest = [
            ToGuest::Stdin(vec![0, 255, b'\n']),
            ToGuest::Resize(Size { rows: 1, cols: 2 }),
            ToGuest::StdinEnd,
        ];
        let mut b = Vec::new();
        for m in &to_guest {
            m.write(&mut b).unwrap();
        }
        let mut r = Cursor::new(&b);
        for m in &to_guest {
            assert_eq!(ToGuest::read(&mut r).unwrap().as_ref(), Some(m));
        }
        assert_eq!(ToGuest::read(&mut r).unwrap(), None);
        let to_host = [
            ToHost::Started,
            ToHost::Stdout(vec![1; RECORD_MAX]),
            ToHost::Stderr(vec![]),
            ToHost::Taken(7),
            ToHost::Exit(-3),
            ToHost::Failed("no".into()),
        ];
        let mut b = Vec::new();
        for m in &to_host {
            m.write(&mut b).unwrap();
        }
        let mut r = Cursor::new(&b);
        for m in &to_host {
            assert_eq!(ToHost::read(&mut r).unwrap().as_ref(), Some(m));
        }
        assert_eq!(ToHost::read(&mut r).unwrap(), None);
        assert!(ToHost::read(&mut Cursor::new(&b[..3])).is_err());
    }

    #[test]
    fn hostile_records_are_refused_before_memory_is_taken() {
        let rec = |t: u8, n: u32| {
            let mut v = vec![t];
            v.extend_from_slice(&n.to_be_bytes());
            v.extend_from_slice(&[0; 8]);
            v
        };
        for (t, n) in [
            (b'o', u32::MAX),
            (b'o', RECORD_MAX as u32 + 1),
            (b'x', 5),
            (b'x', 0),
            (b'a', 3),
            (b's', 1),
            (b'z', 0),
            (b'i', 1),
        ] {
            assert!(
                ToHost::read(&mut Cursor::new(rec(t, n))).is_err(),
                "{} {n}",
                t as char
            );
        }
        for (t, n) in [
            (b'i', RECORD_MAX as u32 + 1),
            (b'w', 3),
            (b'c', 1),
            (b'o', 1),
        ] {
            assert!(
                ToGuest::read(&mut Cursor::new(rec(t, n))).is_err(),
                "{} {n}",
                t as char
            );
        }
    }

    /// Read from the source: two branches that each take the next number merge without a conflict.
    #[test]
    fn no_two_kinds_have_the_same_number() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut kinds: Vec<(u8, String)> = Vec::new();
        for f in std::fs::read_dir(src).unwrap() {
            let text = std::fs::read_to_string(f.unwrap().path()).unwrap();
            for l in text.lines() {
                let Some((name, n)) = l.trim().strip_prefix("pub const KIND_").and_then(|l| {
                    let (name, n) = l.split_once(": u8 = ")?;
                    Some((name, n.strip_suffix(';')?.parse().unwrap()))
                }) else {
                    continue;
                };
                if let Some((_, other)) = kinds.iter().find(|(k, _)| *k == n) {
                    panic!("KIND_{name} and KIND_{other} are both {n}");
                }
                kinds.push((n, name.to_owned()));
            }
        }
        for (n, name) in [
            (KIND_EXEC, "EXEC"),
            (KIND_SYNC, "SYNC"),
            (crate::signing::KIND_SIGNING, "SIGNING"),
            (crate::signing::KIND_API, "API"),
        ] {
            assert!(kinds.contains(&(n, name.to_owned())), "{kinds:?}");
        }
    }

    #[test]
    fn a_sync_is_asked_for_with_no_more_than_its_kind() {
        let read = |b: &[u8]| Ask::read_after_magic(&mut Cursor::new(b));
        assert_eq!(ASK_SYNC[..4], MAGIC);
        assert_eq!(read(&ASK_SYNC[4..]).unwrap(), Ask::Sync);
        let mut b = ASK_SYNC[4..].to_vec();
        b[8] = 1;
        b.push(0);
        assert!(matches!(read(&b), Err(EnterError::Malformed(_))));
        b[4] = 9;
        assert!(matches!(read(&b), Err(EnterError::Malformed(_))));
        assert!(read(&ASK_SYNC[4..12]).is_err());
    }
}
