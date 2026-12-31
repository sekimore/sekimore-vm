//! Sessions in the zone VM's containers: the daemon between a client's connection and the guest
//! agent's. It takes the records of both sides apart: nothing the zone sends reaches the client
//! that is not a record within its bounds, and outputs are cleaned ([`crate::term`]) unless the
//! client asked for the bytes. It opens the connection; a zone has no way to ask for one.

use std::io::{self, Write};
use std::net::Shutdown;
use std::time::{Duration, Instant};

use sekimore_vm_api::enter::{ExecRequest, UPGRADE};
use sekimore_vm_api::ErrorBody;
use sekimore_vm_proto::enter::{Size, Start, ToGuest, ToHost, Tty, Zone, RECORD_MAX};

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
    match begin(api, method, zone, body) {
        Ok((guest, req)) => {
            let head = format!(
                "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: {UPGRADE}\r\n\r\n"
            );
            if (&client).write_all(head.as_bytes()).is_ok() {
                let _ = relay(&client, &guest, &req);
            }
            let _ = client.shutdown(Shutdown::Write);
            let _ = guest.shutdown(Shutdown::Both);
        }
        Err((code, error)) => {
            let b = serde_json::to_vec(&ErrorBody { error }).unwrap_or_default();
            let _ = write_response(&mut &client, code, &b);
        }
    }
}

type Refusal = (u16, String);

fn begin(
    api: &dyn Api,
    method: &str,
    zone: &str,
    body: &[u8],
) -> Result<(Stream, ExecRequest), Refusal> {
    if method != "POST" {
        return Err((405, "exec takes POST".into()));
    }
    let zone = Zone::from_name(zone).ok_or((404, "no such zone: sandbox or trusted".into()))?;
    let req: ExecRequest = serde_json::from_slice(body).map_err(|e| (400, e.to_string()))?;
    let start = Start {
        zone,
        root: req.root,
        tty: req.tty.as_ref().map(|t| Tty {
            size: Size {
                rows: t.rows,
                cols: t.cols,
            },
            term: t.term.clone(),
        }),
        argv: req.command.clone(),
    }
    .encode()
    .map_err(|e| (400, e.to_string()))?;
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
    Ok((guest, req))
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

fn relay(client: &Stream, guest: &Stream, req: &ExecRequest) -> io::Result<()> {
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
    let kind = match req.tty {
        Some(_) => Clean::Screen,
        None => Clean::Text,
    };
    let clean = |raw: bool| (!raw).then(|| Cleaner::new(kind));
    let mut out = Output {
        wrap: ToHost::Stdout,
        clean: clean(req.raw.stdout),
    };
    let mut err = Output {
        wrap: ToHost::Stderr,
        clean: clean(req.raw.stderr),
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
    if req.tty.is_none() {
        err.finish(client)?;
    }
    last.write(&mut &*client)
}
