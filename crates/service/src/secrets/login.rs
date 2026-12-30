//! A sign-in to a forge: OAuth's device flow. sekimore-gw talks to the forge, as the only one with
//! a way there that is checked; this side checks what the person is shown, and keeps the token.
//!
//! The token goes from the gateway into the key store. The client of this API never sees it.

use std::io::{BufReader, Read, Write};
use std::net::Shutdown;

use base64::prelude::{Engine, BASE64_STANDARD};
use sekimore_vm_api::{ErrorBody, Login, LoginEvent, SecretId};
use serde::Deserialize;
use zeroize::Zeroizing;

use super::store::{Value, MAX};
use super::{is_id, key, open, Kept, Lines, Secrets, SILENT};
use crate::http::ask;
use crate::runtime::Api;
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

/// The page is the forge's own, and neither it nor the code has anything a terminal obeys.
fn shows(host: &str, url: &str, code: &str) -> bool {
    let path = url
        .strip_prefix("https://")
        .and_then(|r| r.strip_prefix(host));
    path.is_some_and(|p| p.starts_with('/') && is(p, 200, b"/-_")) && is(code, 32, b"-")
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

impl Secrets {
    /// Whether a token could be kept, before the person goes and gets one.
    fn try_store(&self) -> Result<(), String> {
        let k = "try@sekimore-vm";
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
        if v.is_empty() || v.len() > MAX {
            return Err(format!(
                "a token has 1 to {MAX} bytes, this one {}",
                v.len()
            ));
        }
        self.store.put(&key(id), v)?;
        let mut g = self.lock();
        g.kept.insert(key(id), Kept::default());
        // without the note it is not known after the next start, but it works until then
        if let Err(e) = self.note(&g) {
            (self.log)(&e);
        }
        Ok(())
    }

    /// Runs one, and tells it to `client` line by line. `Err`: it did not begin, and nothing was
    /// written.
    pub fn login(
        &self,
        api: &dyn Api,
        l: &Login,
        client: &mut dyn Write,
    ) -> Result<(), (u16, String)> {
        let id = &l.id;
        if !is_id(id) {
            return Err((400, "not the name of a secret and a host".into()));
        }
        self.try_store()
            .map_err(|e| (500, format!("no token could be kept: {}", one_line(&e))))?;
        let failed = |e: String| (500, one_line(&e));
        let mut gw = open(api).map_err(failed)?;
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
        let end = match why {
            Ok(()) => "signed in".to_string(),
            Err(why) => {
                let end = format!("not signed in: {why}");
                tell(LoginEvent::Failed { why });
                end
            }
        };
        (self.log)(&format!("{} for {}: {end}", id.name, id.host));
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
        let mut kept = false;
        loop {
            let l = match lines.next() {
                Ok(Some(l)) => l,
                // only whose it is was not said
                _ if kept => return Ok(()),
                Ok(None) => return Err("the gateway ended it".into()),
                Err(e) => return Err(one_line(&format!("the gateway: {e}"))),
            };
            // not the error itself: it could quote the value
            let said = serde_json::from_slice(&l)
                .map_err(|_| "the gateway wrote something that is no sign-in".to_string())?;
            let there = match said {
                Said::Device {
                    url,
                    code,
                    expires_secs,
                } => {
                    if !shows(&id.host, &url, &code) {
                        return Err(format!("the page to open is not one of {}", id.host));
                    }
                    tell(LoginEvent::Device {
                        url,
                        code,
                        expires_secs,
                    })
                }
                Said::Value {
                    value_base64,
                    missing_scopes,
                    extra_scopes,
                } => {
                    let v = BASE64_STANDARD.decode(value_base64.as_bytes());
                    let v = Value::new(v.map_err(|_| "the gateway gave no token".to_string())?);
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
                return Err("the command that asked is gone".into());
            }
        }
    }
}
