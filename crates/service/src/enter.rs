//! Sessions in the zone VM's containers: the daemon between a client's connection and the guest
//! agent's. It takes the records of both sides apart: nothing the zone sends reaches the client
//! that is not a record within its bounds, and outputs are cleaned ([`crate::term`]) unless the
//! client asked for the bytes. It opens the connection; a zone has no way to ask for one.

use std::io::{self, Write};
use std::net::Shutdown;
use std::time::{Duration, Instant};

use sekimore_vm_api::enter::{BuildRequest, ExecRequest, Raw, UPGRADE};
use sekimore_vm_api::ErrorBody;
use sekimore_vm_proto::enter::{Size, Start, ToGuest, ToHost, Tty, Work, Zone, RECORD_MAX};

use crate::host::{tolerate_closed, Deadline};
use crate::http::write_response;
use crate::runtime::{Api, ApiError};
use crate::sock::Stream;
use crate::term::{one_line, Clean, Cleaner};

/// For the guest agent's first answer, however it comes in.
const START: Duration = Duration::from_secs(15);

/// Answers one exec request and, when it runs, carries the session until it ends.
pub fn serve(api: &dyn Api, client: Stream, method: &str, zone: &str, body: &[u8]) {
    // the client's own pace from here on
    let _ = client.set_read_timeout(None);
    let asked = start_of(method, zone, body);
    carry(client, asked.and_then(|(s, raw)| open(api, s, raw)));
}

/// Answers one build request; the Dockerfile comes on the connection, as a command's stdin.
pub fn serve_build(api: &dyn Api, client: Stream, method: &str, zone: &str, body: &[u8]) {
    let _ = client.set_read_timeout(None);
    let asked = build_of(method, zone, body);
    carry(client, asked.and_then(|s| open(api, s, Raw::default())));
}

/// A session that runs: the guest's connection, whether it has a terminal, the outputs not cleaned.
struct Session {
    guest: Stream,
    tty: bool,
    raw: Raw,
}

fn carry(client: Stream, session: Result<Session, Refusal>) {
    match session {
        Ok(s) => {
            let head = format!(
                "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: {UPGRADE}\r\n\r\n"
            );
            if (&client).write_all(head.as_bytes()).is_ok() {
                let _ = relay(&client, &s);
            }
            let _ = client.shutdown(Shutdown::Write);
            let _ = s.guest.shutdown(Shutdown::Both);
        }
        Err((code, error)) => {
            let b = serde_json::to_vec(&ErrorBody { error }).unwrap_or_default();
            let _ = write_response(&mut &client, code, &b);
        }
    }
}

type Refusal = (u16, String);

fn zone_of(method: &str, zone: &str) -> Result<Zone, Refusal> {
    if method != "POST" {
        return Err((405, "exec and build take POST".into()));
    }
    Zone::from_name(zone).ok_or((404, "no such zone: sandbox or trusted".into()))
}

/// A build in trusted is of the Dockerfile the person approved, which the client (the
/// orchestrator's part, which keeps the approvals) sends; so it takes no build arguments, which
/// nobody approved. It runs in trusted's own dockerd, with trusted's network and limits.
fn build_of(method: &str, zone: &str, body: &[u8]) -> Result<Start, Refusal> {
    let zone = zone_of(method, zone)?;
    let req: BuildRequest = serde_json::from_slice(body).map_err(|e| (400, e.to_string()))?;
    if zone == Zone::Trusted && !req.args.is_empty() {
        return Err((
            400,
            "trusted is built from its approved Dockerfile alone, without build arguments".into(),
        ));
    }
    let others = req.log || !req.args.is_empty();
    if (req.image && (others || req.start)) || (req.start && others) {
        return Err((
            400,
            "the image's own container and a start take nothing else".into(),
        ));
    }
    // a start weighs trusted against its approved Dockerfile: sandbox's are not approved
    if req.start && zone != Zone::Trusted {
        return Err((
            400,
            "only trusted is started against its approved Dockerfile".into(),
        ));
    }
    if req.approved.is_some() && !req.start {
        return Err((400, "approved goes with start".into()));
    }
    let (work, argv) = match (req.start, req.image, req.log) {
        (true, _, _) => (Work::BuildStart, req.approved.into_iter().collect()),
        (_, true, _) => (Work::BuildImage, req.args),
        (_, _, true) => (Work::BuildLog, req.args),
        _ => (Work::Build, req.args),
    };
    Ok(Start {
        work,
        zone,
        root: false,
        tty: None,
        argv,
    })
}

fn start_of(method: &str, zone: &str, body: &[u8]) -> Result<(Start, Raw), Refusal> {
    let zone = zone_of(method, zone)?;
    let req: ExecRequest = serde_json::from_slice(body).map_err(|e| (400, e.to_string()))?;
    let start = Start {
        work: Work::Exec,
        zone,
        root: req.root,
        tty: req.tty.as_ref().map(|t| Tty {
            size: Size {
                rows: t.rows,
                cols: t.cols,
            },
            term: t.term.clone(),
        }),
        argv: req.command,
    };
    Ok((start, req.raw))
}

fn open(api: &dyn Api, start: Start, raw: Raw) -> Result<Session, Refusal> {
    let tty = start.tty.is_some();
    let start = start.encode().map_err(|e| (400, e.to_string()))?;
    let mut guest = api.open_zone().map_err(|e| match e {
        ApiError::Busy(m) => (409, m),
        ApiError::Bad(m) => (400, m),
        ApiError::Failed(m) => (500, m),
    })?;
    let silent = |e: String| (500, format!("the zone VM does not answer: {e}"));
    (&guest)
        .write_all(&start)
        .map_err(|e| silent(e.to_string()))?;
    let mut answer = Deadline {
        s: &mut guest,
        end: Instant::now() + START,
    };
    match ToHost::read(&mut answer) {
        Ok(Some(ToHost::Started)) => {}
        Ok(Some(ToHost::Failed(m))) => return Err((500, one_line(&m))),
        // the control channel's own server takes the request for a command and answers with output
        Ok(Some(_)) => {
            return Err((
                500,
                "the zone VM's image is too old for this: build it again".into(),
            ))
        }
        Ok(None) => return Err(silent("it closed the connection".into())),
        Err(e) => return Err(silent(e.to_string())),
    }
    tolerate_closed(guest.set_read_timeout(None)).map_err(|e| silent(e.to_string()))?;
    Ok(Session { guest, tty, raw })
}

/// One output on its way to the client.
struct Output {
    wrap: fn(Vec<u8>) -> ToHost,
    clean: Option<Cleaner>,
}

impl Output {
    fn send(&mut self, b: Vec<u8>, to: &Stream) -> io::Result<()> {
        match &mut self.clean {
            None => (self.wrap)(b).write(&mut &*to),
            Some(c) => {
                let b = c.clean(&b);
                self.send_clean(b, to)
            }
        }
    }

    fn finish(&mut self, to: &Stream) -> io::Result<()> {
        let end = self.clean.as_mut().map(Cleaner::finish).unwrap_or_default();
        self.send_clean(end, to)
    }

    /// Cleaned output may be longer than what came; no character is cut.
    fn send_clean(&self, mut b: Vec<u8>, to: &Stream) -> io::Result<()> {
        while !b.is_empty() {
            let mut n = b.len().min(RECORD_MAX);
            while n < b.len() && b[n] & 0xc0 == 0x80 {
                n -= 1;
            }
            let rest = b.split_off(n);
            (self.wrap)(b).write(&mut &*to)?;
            b = rest;
        }
        Ok(())
    }
}

fn relay(client: &Stream, s: &Session) -> io::Result<()> {
    let guest = &s.guest;
    let (mut from, mut to) = (client.try_clone()?, guest.try_clone()?);
    // ends with the client's connection, which may be after this function
    std::thread::spawn(move || {
        while let Ok(Some(m)) = ToGuest::read(&mut from) {
            if m.write(&mut to).is_err() {
                // the guest is gone, which the other side reads after what came before it: closing
                // here would lose an exit code that waits to be read (macOS discards it)
                return;
            }
        }
        let _ = to.shutdown(Shutdown::Both);
    });
    let kind = match s.tty {
        true => Clean::Screen,
        false => Clean::Text,
    };
    let clean = |raw: bool| (!raw).then(|| Cleaner::new(kind));
    let mut out = Output {
        wrap: ToHost::Stdout,
        clean: clean(s.raw.stdout),
    };
    let mut err = Output {
        wrap: ToHost::Stderr,
        clean: clean(s.raw.stderr),
    };
    let last = loop {
        match ToHost::read(&mut &*guest) {
            Ok(Some(ToHost::Stdout(b))) => out.send(b, client)?,
            Ok(Some(ToHost::Stderr(b))) => err.send(b, client)?,
            Ok(Some(ToHost::ALIVE)) => {}
            Ok(Some(m @ ToHost::Taken(_))) => m.write(&mut &*client)?,
            Ok(Some(m @ ToHost::Exit(_))) => break m,
            Ok(Some(ToHost::Failed(m))) => break ToHost::Failed(one_line(&m)),
            Ok(Some(ToHost::Started)) => break ToHost::Failed("the zone VM started twice".into()),
            Ok(None) => break ToHost::Failed("the connection to the zone VM ended".into()),
            Err(e) => break ToHost::Failed(one_line(&format!("the zone VM: {e}"))),
        }
    };
    out.finish(client)?;
    if !s.tty {
        err.finish(client)?;
    }
    last.write(&mut &*client)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_is_built_without_arguments_and_its_own_container_with_nothing_else() {
        let b = |s: &str| build_of("POST", "trusted", s.as_bytes());
        assert_eq!(b("{}").unwrap().work, Work::Build);
        assert_eq!(b(r#"{"log": true}"#).unwrap().work, Work::BuildLog);
        assert_eq!(b(r#"{"image": true}"#).unwrap().work, Work::BuildImage);
        let e = b(r#"{"args": ["A=b"]}"#).unwrap_err();
        assert_eq!(e.0, 400);
        assert!(e.1.contains("without build arguments"), "{e:?}");
        assert_eq!(b(r#"{"image": true, "log": true}"#).unwrap_err().0, 400);
        let sha = "0123456789abcdef".repeat(4);
        let s = b(&format!(r#"{{"start": true, "approved": "{sha}"}}"#)).unwrap();
        assert_eq!((s.work, s.argv), (Work::BuildStart, vec![sha.clone()]));
        assert!(b(r#"{"start": true}"#).unwrap().argv.is_empty());
        assert_eq!(
            b(&format!(r#"{{"approved": "{sha}"}}"#)).unwrap_err().0,
            400
        );
        assert_eq!(b(r#"{"start": true, "image": true}"#).unwrap_err().0, 400);
        let sb = build_of("POST", "sandbox", br#"{"start": true}"#);
        assert_eq!(
            sb.unwrap_err().0,
            400,
            "sandbox is not started against anything"
        );
        let s = build_of("POST", "sandbox", br#"{"args": ["A=b"]}"#).unwrap();
        assert_eq!((s.zone, s.argv), (Zone::Sandbox, vec!["A=b".to_string()]));
    }
}
