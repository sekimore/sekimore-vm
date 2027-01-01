//! A sign-in to a forge: OAuth's device flow. sekimore-gw talks to the forge, as the only one with
//! a way there that is checked; this side checks what the person is shown, and keeps the token.
//!
//! The token goes from the gateway into the key store. The client of this API never sees it.

use std::io::{BufReader, ErrorKind, Read, Write};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use base64::prelude::{Engine, BASE64_STANDARD};
use sekimore_vm_api::{ErrorBody, Login, LoginEvent, SecretId};
use serde::Deserialize;
use zeroize::Zeroizing;

use super::store::{Value, MAX};
use super::{is_id, key, open, Kept, Lines, Secrets, SILENT, START};
use crate::http::ask;
use crate::runtime::Api;
use crate::sock::Stream;
use crate::term::one_line;

/// What the gateway writes, one of these to a line.
#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Said {
    Device {
        url: String,
        code: String,
        expires_secs: u64,
    },
    Value {
        value_base64: Zeroizing<String>,
        missing_scopes: Vec<String>,
        #[serde(default)]
        extra_scopes: Vec<String>,
    },
    Who {
        login: Option<String>,
        note: Option<String>,
    },
    Failed {
        why: String,
    },
    /// `alive`, and what a later version adds
    #[serde(other)]
    Other,
}

fn is(s: &str, max: usize, more: &[u8]) -> bool {
    (1..=max).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || more.contains(&b))
}

/// The page is the one where GitHub takes a code, on github.com and on a server of one's own: no
/// other of the forge's, where the person would be asked for something else.
fn shows(host: &str, url: &str, code: &str) -> bool {
    url == format!("https://{host}/login/device") && is(code, 32, b"-")
}

/// For the end of a sign-in of which it is not known whether the forge issued a token.
pub fn left(host: &str) -> String {
    format!(
        "An unused token may be left: see the applications at {}",
        revoke_page(host)
    )
}

fn scopes(v: Vec<String>) -> Vec<String> {
    v.into_iter()
        .filter(|s| is(s, 64, b"_:-"))
        .take(32)
        .collect()
}

/// Where a person ends a token by hand.
pub fn revoke_page(host: &str) -> String {
    format!("https://{host}/settings/applications")
}

/// The watch of a client's connection.
struct Watch {
    /// The client's connection
    client: Stream,
    /// Set when the sign-in is over: the watch ends at the daemon's next time limit for a read
    over: Arc<AtomicBool>,
    /// Set by the watch: the client closed the connection
    gone: Arc<AtomicBool>,
}

/// Closes `gw` once the client closes `c`.
fn watch(mut c: Stream, gw: &Stream) -> Option<Watch> {
    let (client, gw) = (c.try_clone().ok()?, gw.try_clone().ok()?);
    let (over, gone) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (o, g) = (over.clone(), gone.clone());
    std::thread::spawn(move || {
        let mut b = [0u8; 64];
        loop {
            match c.read(&mut b) {
                Ok(0) => break,
                Ok(_) => {}
                // the daemon's time limit for a request, not an end
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    if o.load(Ordering::Relaxed) {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        g.store(true, Ordering::SeqCst);
        let _ = gw.shutdown(Shutdown::Both);
    });
    Some(Watch { client, over, gone })
}

impl Secrets {
    /// Whether a token could be kept, before the person goes and gets one.
    pub(super) fn try_store(&self) -> Result<(), String> {
        // its own for each: two can run at once, also in the daemons of two folders
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let k = &format!("try-{}-{n}@sekimore-vm", std::process::id());
        let v = Value::new(vec![b'x'; 64]);
        let same = self.store.put(k, &v).and_then(|()| self.store.get(k));
        let gone = self.store.remove(k);
        if same?.as_ref() != Some(&v) {
            return Err(format!(
                "{} does not give back what it got",
                self.store.place()
            ));
        }
        gone
    }

    fn keep(&self, id: &SecretId, v: &Value) -> Result<(), String> {
        self.keep_as(key(id), v)
    }

    pub(super) fn keep_as(&self, entry: String, v: &Value) -> Result<(), String> {
        if v.is_empty() || v.len() > MAX {
            return Err(format!(
                "a token has 1 to {MAX} bytes, this one {}",
                v.len()
            ));
        }
        self.store.put(&entry, v)?;
        let mut g = self.lock();
        g.last += 1;
        let new = Kept {
            number: g.last,
            ..Kept::default()
        };
        g.kept.insert(entry, new);
        // without the note it is not known after the next start, but it works until then
        if let Err(e) = self.note(&g) {
            (self.log)(&e);
        }
        Ok(())
    }

    /// Runs one, and tells it to `client` line by line. `Err`: it did not begin, and nothing was
    /// written. `gone` is the client's connection, read for its end: once the client closes it,
    /// the gateway's request is closed at once, not at the next line.
    pub fn login(
        &self,
        api: &dyn Api,
        l: &Login,
        client: &mut dyn Write,
        gone: Option<Stream>,
    ) -> Result<(), (u16, String)> {
        let id = &l.id;
        if !is_id(id) {
            return Err((400, "not the name of a secret and a host".into()));
        }
        self.try_store()
            .map_err(|e| (500, format!("no token could be kept: {}", one_line(&e))))?;
        let failed = |e: String| (500, one_line(&e));
        let mut gw = open(api, START).map_err(failed)?;
        gw.set_read_timeout(Some(SILENT))
            .map_err(|e| failed(e.to_string()))?;
        let body = serde_json::to_vec(l).unwrap_or_default();
        let (code, len, rest) = ask(&mut gw, "POST", "/v1/logins", &body)
            .map_err(|e| failed(format!("the gateway: {e}")))?;
        if code != 200 {
            let mut b = Vec::new();
            let left = (len as u64).min(4096).saturating_sub(rest.len() as u64);
            let _ = rest.as_slice().chain((&gw).take(left)).read_to_end(&mut b);
            let why = serde_json::from_slice::<ErrorBody>(&b).map(|e| one_line(&e.error));
            return Err(match code {
                404 => (500, super::TOO_OLD.into()),
                409 => (
                    409,
                    "the gateway has no approved rules yet: sekimore-vm approve".into(),
                ),
                _ => (500, why.unwrap_or(format!("the gateway answered {code}"))),
            });
        }
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n";
        let watched = gone.and_then(|c| watch(c, &gw));
        let mut there = client.write_all(head.as_bytes()).is_ok();
        let mut tell = |e: LoginEvent| {
            let line = serde_json::to_string(&e).unwrap_or_default();
            there = there
                && writeln!(client, "{line}")
                    .and_then(|()| client.flush())
                    .is_ok();
            there
        };
        let mut lines = Lines(BufReader::new(rest.as_slice().chain(&gw)));
        let why = self.follow(api, id, &mut lines, &mut tell);
        // the gateway stops asking the forge
        let _ = gw.shutdown(Shutdown::Both);
        let gone = watched
            .as_ref()
            .is_some_and(|w| w.gone.load(Ordering::SeqCst));
        let why = match why {
            // not the gateway: the watch closed its request
            Err(why) if gone => {
                let more = why.contains(&left(&id.host));
                Err(match more {
                    true => format!("the command that asked is gone. {}", left(&id.host)),
                    false => "the command that asked is gone".into(),
                })
            }
            w => w,
        };
        let end = match why {
            Ok(()) => "signed in".to_string(),
            Err(why) => {
                let end = format!("not signed in: {why}");
                tell(LoginEvent::Failed { why });
                end
            }
        };
        (self.log)(&format!("{} for {}: {end}", id.name, id.host));
        // the last line is written: the client reads the end, and the watch ends
        if let Some(w) = watched {
            w.over.store(true, Ordering::Relaxed);
            let _ = w.client.shutdown(Shutdown::Write);
        }
        Ok(())
    }

    /// `tell` is false once the client is gone.
    fn follow<R: std::io::BufRead>(
        &self,
        api: &dyn Api,
        id: &SecretId,
        lines: &mut Lines<R>,
        tell: &mut dyn FnMut(LoginEvent) -> bool,
    ) -> Result<(), String> {
        let (mut shown, mut kept) = (false, false);
        // a line that was cut is not read, and it can have been the token
        let lost = |shown: bool, why: String| match shown {
            true => format!("{why}. {}", left(&id.host)),
            false => why,
        };
        loop {
            let l = match lines.next() {
                Ok(Some(l)) => l,
                // only whose it is was not said
                _ if kept => return Ok(()),
                Ok(None) => return Err(lost(shown, "the gateway ended it".into())),
                Err(e) => return Err(lost(shown, one_line(&format!("the gateway: {e}")))),
            };
            let said = match serde_json::from_slice(&l) {
                Ok(s) => s,
                Err(_) if kept => return Ok(()),
                // not the error itself: it could quote the value
                Err(_) => {
                    let why = "the gateway wrote something that is no sign-in";
                    return Err(lost(shown, why.into()));
                }
            };
            let there = match said {
                // it is signed in, whatever else comes than whose it is
                Said::Device { .. } | Said::Value { .. } | Said::Failed { .. } if kept => {
                    return Ok(())
                }
                Said::Device { .. } if shown => {
                    let why = "the gateway gave a second page to open";
                    return Err(lost(shown, why.into()));
                }
                Said::Value { .. } if !shown => {
                    return Err("the gateway gave a token before you were asked".into())
                }
                Said::Device {
                    url,
                    code,
                    expires_secs,
                } => {
                    if !shows(&id.host, &url, &code) {
                        return Err(format!(
                            "the gateway gave another page than https://{}/login/device",
                            id.host
                        ));
                    }
                    shown = true;
                    tell(LoginEvent::Device {
                        url,
                        code,
                        // what GitHub gives, and the gateway at most
                        expires_secs: expires_secs.min(15 * 60),
                    })
                }
                Said::Value {
                    value_base64,
                    missing_scopes,
                    extra_scopes,
                } => {
                    let v = BASE64_STANDARD.decode(value_base64.as_bytes());
                    let v = v.map_err(|_| lost(shown, "the gateway gave no token".into()))?;
                    let v = Value::new(v);
                    // also when the client is gone: the person said yes in the browser
                    self.keep(id, &v).map_err(|e| {
                        format!(
                            "{} issued a token, but it cannot be kept ({}): revoke it at {}",
                            id.host,
                            one_line(&e),
                            revoke_page(&id.host)
                        )
                    })?;
                    kept = true;
                    let note = self.forget(api, &id.name).err();
                    tell(LoginEvent::Stored {
                        place: self.store.place().into(),
                        missing_scopes: scopes(missing_scopes),
                        extra_scopes: scopes(extra_scopes),
                        note,
                    });
                    true
                }
                Said::Who { login, note } => {
                    let login = login.filter(|l| is(l, 100, b"-_"));
                    let mut g = self.lock();
                    if let Some(k) = g.kept.get_mut(&key(id)) {
                        k.login = login.clone();
                    }
                    if let Err(e) = self.note(&g) {
                        (self.log)(&e);
                    }
                    drop(g);
                    tell(LoginEvent::Who {
                        login,
                        note: note.map(|n| one_line(&n)),
                    });
                    return Ok(());
                }
                Said::Failed { why } => return Err(one_line(&why)),
                Said::Other => tell(LoginEvent::Alive),
            };
            if !there {
                return Err(lost(shown, "the command that asked is gone".into()));
            }
        }
    }
}
