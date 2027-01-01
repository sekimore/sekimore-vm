//! The upstream proxy that all of the gateway's connections go through: which one it is comes from
//! the host config, its password from the key store.
//!
//! ```text
//! sekimore-vm config proxy.url http://proxy.example:8080   # https:// for one spoken to over TLS
//! sekimore-vm config proxy.user gateway                    # if it wants a name and a password
//! sekimore-vm config proxy.ca /path/to/ca.pem              # with https://, if no public CA signed it
//! ```
//!
//! The gateway keeps nothing of it over a restart, and until it was told nothing goes out. The
//! password goes only to a question about the very proxy and user it was told of, and is kept by
//! both: the one for another proxy is another one.

use std::path::{Path, PathBuf};

use base64::prelude::{Engine, BASE64_STANDARD};
use sekimore_gw_config::is_proxy_user;
use sekimore_gw_core::ProxyUrl;
use sekimore_vm_api::{
    GatewayAnswer, GatewayCall, ProxyPassword, ProxyPasswordKept, ProxyStatus, ProxyTold,
};
use serde::Deserialize;
use serde_json::{json, Value as Json};
use toml::Spanned;

use super::store::Value;
use super::{Asked, Inner, Secrets, CANNOT_READ, NOT_RUNNING, STORE_PAUSE};
use crate::config::Paths;
use crate::runtime::Api;
use crate::settings;
use crate::term::one_line;

/// The gateway's question for the password.
pub(super) const EVENT: &str = "proxy_password";
pub(super) const NOT_THIS: &str = "the host config has another proxy: sekimore-vm up";
const COMMAND: &str = "sekimore-vm proxy password";
const TOO_OLD: &str =
    "the gw VM's sekimore-gw knows no upstream proxy: build the gw image again, or take it out of the host config: sekimore-vm config proxy.url --unset";
/// The gateway takes no longer one.
const MAX_PASSWORD: usize = 1024;
const MAX_CA: u64 = 256 * 1024;

/// The host config has other parts too, which are not this program's to judge.
#[derive(Deserialize, Default)]
struct File {
    proxy: Option<Section>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Section {
    url: Option<Spanned<String>>,
    user: Option<Spanned<String>>,
    ca: Option<Spanned<String>>,
}

/// For any other form of the section: what serde says of one has the values and the keys in it.
const FORM: &str =
    "[proxy] is a section with url, and user and ca if they are needed, each a text in quotes; the password has a place of its own: sekimore-vm proxy password";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    /// As the gateway writes it
    pub url: String,
    pub user: Option<String>,
    ca: Option<PathBuf>,
}

/// The proxy as the host config has it now.
pub fn read(config: &Paths) -> Result<Option<Proxy>, String> {
    match crate::hostconfig::text(config)? {
        Some(t) => parse(&t),
        None => Ok(None),
    }
}

/// The proxy of a settings document. An error does not quote it: people write passwords in a URL.
pub fn parse(text: &str) -> Result<Option<Proxy>, String> {
    let at = |e: String| one_line(&e);
    let in_line = |s: std::ops::Range<usize>, why: &str| {
        at(format!("line {}: {why}", settings::line(text, s.start)))
    };
    let f: File = toml::from_str(text).map_err(|e| {
        let span = e.span().unwrap_or_default();
        match toml::from_str::<toml::Table>(text) {
            Ok(_) => in_line(span, FORM),
            Err(_) => in_line(span, "this is not TOML"),
        }
    })?;
    let Some(s) = f.proxy else { return Ok(None) };
    let Some(url_of) = &s.url else {
        let why = "it goes with a proxy.url, which is not set: set that first (sekimore-vm config proxy.url http://proxy.example:8080)";
        let first = s.user.as_ref().or(s.ca.as_ref()).map(Spanned::span);
        return Err(match first {
            Some(span) => in_line(span, why),
            None => at(format!("[proxy] has no url: {FORM}")),
        });
    };
    let url = ProxyUrl::parse(url_of.as_ref()).map_err(|why| in_line(url_of.span(), why))?;
    if let Some(u) = s.user.as_ref().filter(|u| !is_proxy_user(u.as_ref())) {
        let why = "user: 1 to 256 bytes without `:`; the password has a place of its own";
        return Err(in_line(u.span(), why));
    }
    if let Some(ca) = &s.ca {
        let path = Path::new(ca.get_ref());
        if !url.tls {
            return Err(in_line(ca.span(), "only for a proxy at https://"));
        }
        if !path.is_absolute() {
            return Err(in_line(ca.span(), "a whole path, from the root on"));
        }
    }
    Ok(Some(Proxy {
        url: url.to_string(),
        user: s.user.map(Spanned::into_inner),
        ca: s.ca.map(|c| PathBuf::from(c.into_inner())),
    }))
}

impl Proxy {
    /// The name of its password in the store. The space keeps it apart from those of tokens.
    fn entry(&self, user: &str) -> String {
        format!("upstream-proxy {user}@{}", self.url)
    }

    /// For a fetch by the host itself ([`crate::images`]): the URL, the user, the password from
    /// the store (none when it has none) and the certificates of `proxy.ca`.
    pub fn for_host(&self) -> Result<crate::images::registry::ProxyConf, String> {
        let password = match &self.user {
            Some(u) => match super::store::system().get(&self.entry(u)) {
                Ok(v) => v.map(|v| String::from_utf8_lossy(&v).into_owned()),
                Err(e) => return Err(one_line(&format!("the proxy's password: {e}"))),
            },
            None => None,
        };
        let ca_pem = self.body()?["ca_pem"].as_str().map(str::to_string);
        Ok(crate::images::registry::ProxyConf {
            url: self.url.clone(),
            user: self.user.clone(),
            password,
            ca_pem,
        })
    }

    fn body(&self) -> Result<Json, String> {
        let mut p = json!({"url": self.url});
        if let Some(u) = &self.user {
            p["user"] = u.as_str().into();
        }
        if let Some(f) = &self.ca {
            let at = |e: String| one_line(&format!("proxy.ca: {}: {e}", f.display()));
            let size = std::fs::metadata(f).map_err(|e| at(e.to_string()))?.len();
            if size > MAX_CA {
                return Err(at(format!("over {} KiB", MAX_CA / 1024)));
            }
            let pem = std::fs::read_to_string(f).map_err(|e| at(e.to_string()))?;
            // the file goes into the VM: never a key that lies in it
            if pem.contains("PRIVATE KEY") {
                return Err(at(
                    "it has a private key, only certificates belong there".into()
                ));
            }
            p["ca_pem"] = pem.into();
        }
        Ok(p)
    }
}

impl Inner {
    pub(super) fn wants_password(&self) -> bool {
        self.proxy.as_ref().is_some_and(|p| p.user.is_some())
    }

    /// As `Secrets::find`, for the password of the proxy.
    pub(super) fn find_proxy(&self, q: &Asked) -> Result<(String, u64), String> {
        let p = self.proxy.as_ref().filter(|p| p.url == q.proxy);
        let entry = p
            .filter(|p| p.user.as_ref() == Some(&q.user))
            .map(|p| p.entry(&q.user));
        let entry = entry.ok_or(NOT_THIS)?;
        let Some(k) = self.kept.get(&entry) else {
            return Err(format!("on the host, run {COMMAND}"));
        };
        if (k.error.as_ref()).is_some_and(|(_, at)| at.elapsed() < STORE_PAUSE) {
            return Err(CANNOT_READ.into());
        }
        Ok((entry, k.number))
    }
}

/// What the gateway said, for a person.
fn refused(a: &GatewayAnswer) -> String {
    match a.body["error"].as_str() {
        Some(e) => one_line(&format!("the upstream proxy: {e}")),
        None => format!("the upstream proxy: the gateway answered {}", a.code),
    }
}

impl Secrets {
    /// Tells the gateway which proxy the settings have, or that there is none.
    pub fn tell_proxy(&self, api: &dyn Api) -> Result<ProxyTold, String> {
        let p = read(&self.config)?;
        let body = p.as_ref().map(Proxy::body).transpose()?;
        let there = p.is_some();
        self.lock().proxy = p;
        self.changed.notify_all();
        self.given();
        let a = api
            .gateway(&GatewayCall {
                method: "PUT".into(),
                path: "/v1/upstream-proxy".into(),
                body: Some(json!({ "proxy": body })),
            })
            .map_err(|e| e.to_string())?;
        match a.code {
            200 => Ok(ProxyTold { taken: true }),
            // it goes out as it always did, or as its own file says
            404 | 409 if !there => Ok(ProxyTold { taken: true }),
            409 => Ok(ProxyTold { taken: false }),
            404 => Err(TOO_OLD.into()),
            _ => Err(refused(&a)),
        }
    }

    /// Keeps the password for the proxy of the settings, in place of the one before; or none.
    pub fn proxy_password(
        &self,
        api: &dyn Api,
        new: ProxyPassword,
    ) -> Result<ProxyPasswordKept, String> {
        let none = || "the host config has no proxy.user".to_owned();
        let p = read(&self.config)?.ok_or_else(none)?;
        let user = p.user.clone().ok_or_else(none)?;
        let entry = p.entry(&user);
        let before = self.lock().kept.contains_key(&entry);
        match new.value_base64 {
            Some(v) => {
                let v = BASE64_STANDARD.decode(v.as_bytes()).map(Value::new);
                let v = v.map_err(|_| "not base64")?;
                let ok = (1..=MAX_PASSWORD).contains(&v.len())
                    && std::str::from_utf8(&v).is_ok_and(|s| !s.contains(char::is_control));
                if !ok {
                    return Err(format!(
                        "a password has 1 to {MAX_PASSWORD} bytes, and no control characters"
                    ));
                }
                self.try_store().map_err(|e| one_line(&e))?;
                self.keep_as(entry, &v).map_err(|e| one_line(&e))?;
            }
            None => {
                // from here on nobody gets it, whatever fails below
                let mut g = self.lock();
                g.kept.remove(&entry);
                if let Err(e) = self.note(&g) {
                    (self.log)(&e);
                }
                drop(g);
                self.store.remove(&entry).map_err(|e| {
                    format!(
                        "it could not be deleted ({}). The gateway does not get it any more; delete the entry {entry} by hand",
                        one_line(&e)
                    )
                })?;
            }
        }
        self.given();
        let gateway = match self.call(api, "/v1/upstream-proxy/forget", b"") {
            // 404: one that knows no proxy
            Ok(200 | 404) => None,
            Ok(code) => Some(format!("the gateway answered {code}")),
            Err(e) if e == NOT_RUNNING => None,
            Err(e) => Some(e),
        };
        (self.log)("the password of the upstream proxy changed");
        Ok(ProxyPasswordKept {
            url: p.url,
            user,
            place: self.store.place().into(),
            before,
            gateway,
        })
    }

    /// The host's side only: what the gateway says of the proxy is asked by who shows it.
    pub fn proxy_status(&self) -> Option<ProxyStatus> {
        let p = match read(&self.config) {
            Ok(p) => p?,
            Err(why) => {
                return Some(ProxyStatus {
                    why: Some(why),
                    ..ProxyStatus::default()
                })
            }
        };
        let g = self.lock();
        let why = p.user.as_ref().and_then(|u| {
            let Some(k) = g.kept.get(&p.entry(u)) else {
                return Some(format!("no password: {COMMAND}"));
            };
            let (e, at) = k.error.as_ref()?;
            let left = STORE_PAUSE.checked_sub(at.elapsed())?;
            let min = left.as_secs().div_ceil(60);
            Some(format!("{e}: asked again in {min} min, or {COMMAND}"))
        });
        Some(ProxyStatus {
            url: p.url,
            user: p.user,
            why,
        })
    }
}
