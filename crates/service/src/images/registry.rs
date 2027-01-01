//! An OCI distribution client that pulls by digest, anonymously: the manifest and the blobs
//! (distribution spec v1.1, "Pull"). ghcr asks for a token first (`401` with a `Bearer`
//! challenge), and sends a blob from another host (a redirect), which gets no `Authorization`.

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use ureq::config::RedirectAuthHeaders;
use ureq::http::Response;
use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, Body, Proxy};

use super::pin::{File, Pin};

const MANIFEST_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";
/// The `artifactType` of our manifests.
pub const ARTIFACT_TYPE: &str = "application/vnd.sekimore.vm-image.v1";
const MANIFEST_MAX: u64 = 1 << 20;
const TOKEN_MAX: u64 = 64 << 10;
/// Tries of one blob within one fetch; each goes on from what the last one got.
const TRIES: u32 = 3;

/// The upstream proxy of the host config, with its password.
#[derive(Default)]
pub struct ProxyConf {
    pub url: String,
    pub user: Option<String>,
    pub password: Option<String>,
    /// PEM certificates: the trust for TLS is then these and the public CAs'.
    pub ca_pem: Option<String>,
}

pub struct Client {
    agent: Agent,
    base: String,
    repo: String,
    host: String,
    token: Option<String>,
    verbose: bool,
}

/// One line, with the host, for a person.
fn net(host: &str, e: ureq::Error) -> String {
    crate::term::one_line(&format!("{host}: {e}"))
}

fn proxy(p: &ProxyConf) -> Result<Proxy, String> {
    let bad = || format!("proxy.url {}: not a proxy URL", p.url);
    let (proto, rest) = match p.url.split_once("://") {
        Some(("http", r)) => (ureq::ProxyProtocol::Http, r),
        Some(("https", r)) => (ureq::ProxyProtocol::Https, r),
        _ => return Err(bad()),
    };
    let hostport = rest.trim_end_matches('/');
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => {
            (h, p.parse::<u16>().map_err(|_| bad())?)
        }
        _ => (hostport, if p.url.starts_with("https") { 443 } else { 80 }),
    };
    if host.is_empty() || host.contains(['/', '@']) {
        return Err(bad());
    }
    let mut b = Proxy::builder(proto).host(host).port(port);
    if let Some(u) = &p.user {
        b = b.username(u);
    }
    if let Some(pw) = &p.password {
        b = b.password(pw);
    }
    b.build().map_err(|e| format!("proxy.url: {e}"))
}

fn tls(p: Option<&ProxyConf>) -> Result<TlsConfig, String> {
    // ring, not aws-lc-rs: no C toolchain beyond what ring needs (the Windows build is -gnu).
    // Deprecated for want of post-quantum key exchange; what is fetched is checked by digest.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let roots = match p.and_then(|p| p.ca_pem.as_deref()) {
        None => RootCerts::PlatformVerifier,
        Some(pem) => {
            let mut v: Vec<Certificate<'static>> = ureq::tls::parse_pem(pem.as_bytes())
                .filter_map(|i| match i {
                    Ok(ureq::tls::PemItem::Certificate(c)) => Some(c),
                    _ => None,
                })
                .collect();
            if v.is_empty() {
                return Err("proxy.ca: no certificate in it".into());
            }
            v.extend(webpki_public_roots().into_iter().map(Certificate::from_der));
            RootCerts::new_with_certs(&v)
        }
    };
    Ok(TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(provider)
        .root_certs(roots)
        .build())
}

/// The public CAs, beside a `proxy.ca`: those of the platform's verifier cannot be combined with
/// other roots, so here they are Mozilla's.
fn webpki_public_roots() -> Vec<&'static [u8]> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|c| c.as_ref())
        .collect()
}

/// The parameters of a `Bearer` challenge: `realm`, `service`, `scope`.
pub fn challenge(h: &str) -> Option<Vec<(String, String)>> {
    let rest = h.trim_start();
    let (scheme, rest) = rest.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let mut out = Vec::new();
    let mut s = rest.trim();
    while !s.is_empty() {
        let (k, v) = s.split_once('=')?;
        let k = k.trim().to_ascii_lowercase();
        let v = v.trim_start();
        let (val, tail) = if let Some(q) = v.strip_prefix('"') {
            let end = q.find('"')?;
            (&q[..end], &q[end + 1..])
        } else {
            let end = v.find(',').unwrap_or(v.len());
            (v[..end].trim(), &v[end..])
        };
        out.push((k, val.to_string()));
        s = tail.trim_start().trim_start_matches(',').trim_start();
    }
    Some(out)
}

fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

impl Client {
    pub fn new(pin: &Pin, proxy_conf: Option<&ProxyConf>, verbose: bool) -> Result<Client, String> {
        let base = super::pin::base_url(&pin.registry)?;
        let host = base
            .split_once("://")
            .map_or(&*base, |(_, h)| h)
            .to_string();
        let mut c = Agent::config_builder()
            .http_status_as_error(false)
            .redirect_auth_headers(RedirectAuthHeaders::Never)
            .max_redirects(5)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .user_agent(format!("sekimore-vm/{}", env!("CARGO_PKG_VERSION")))
            .tls_config(tls(proxy_conf)?);
        c = c.proxy(proxy_conf.map(proxy).transpose()?);
        Ok(Client {
            agent: c.build().into(),
            base,
            repo: pin.repository.clone(),
            host,
            token: None,
            verbose,
        })
    }

    fn say(&self, what: &str) {
        if self.verbose {
            eprintln!("{what}");
        }
    }

    fn send(&self, url: &str, accept: &str, range: Option<u64>) -> Result<Response<Body>, String> {
        let mut r = self.agent.get(url).header("Accept", accept);
        if let Some(t) = &self.token {
            r = r.header("Authorization", &format!("Bearer {t}"));
        }
        if let Some(n) = range {
            r = r.header("Range", &format!("bytes={n}-"));
        }
        r.call().map_err(|e| net(&self.host, e))
    }

    /// A `GET` of the registry; a `401` with a challenge is answered once with a new token (the
    /// first, or one for a token that expired during a long fetch).
    fn get(
        &mut self,
        path: &str,
        accept: &str,
        range: Option<u64>,
    ) -> Result<Response<Body>, String> {
        let url = format!("{}/v2/{}/{path}", self.base, self.repo);
        self.say(&format!("GET {url}"));
        let r = self.send(&url, accept, range)?;
        if r.status() != 401 {
            return Ok(r);
        }
        let h = r
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let Some(params) = challenge(h) else {
            return Err(format!(
                "{}: HTTP 401 without a Bearer challenge",
                self.host
            ));
        };
        self.token = Some(self.token_for(&params)?);
        self.send(&url, accept, range)
    }

    fn token_for(&self, params: &[(String, String)]) -> Result<String, String> {
        let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        let Some(realm) = get("realm") else {
            return Err(format!("{}: a Bearer challenge without a realm", self.host));
        };
        // the token comes from the registry's own realm: https, or this computer in the tests
        let realm_ok = realm.starts_with("https://")
            || (self.base.starts_with("http://")
                && super::pin::base_url(
                    realm
                        .split('/')
                        .take(3)
                        .collect::<Vec<_>>()
                        .join("/")
                        .as_str(),
                )
                .is_ok());
        if !realm_ok {
            return Err(format!("{}: token realm {realm}: not https", self.host));
        }
        let mut q = Vec::new();
        for k in ["service", "scope"] {
            if let Some(v) = get(k) {
                q.push(format!("{k}={}", enc(v)));
            }
        }
        let url = match q.is_empty() {
            true => realm.to_string(),
            false => format!(
                "{realm}{}{}",
                if realm.contains('?') { '&' } else { '?' },
                q.join("&")
            ),
        };
        self.say(&format!("GET {url}"));
        let r = self
            .agent
            .get(&url)
            .call()
            .map_err(|e| net(&self.host, e))?;
        if r.status() != 200 {
            return Err(format!(
                "{}: the token: HTTP {}",
                self.host,
                r.status().as_u16()
            ));
        }
        let mut b = Vec::new();
        r.into_body()
            .into_reader()
            .take(TOKEN_MAX)
            .read_to_end(&mut b)
            .map_err(|e| format!("{}: the token: {e}", self.host))?;
        let v: serde_json::Value = serde_json::from_slice(&b)
            .map_err(|_| format!("{}: the token: not JSON", self.host))?;
        let t = v["token"]
            .as_str()
            .or(v["access_token"].as_str())
            .unwrap_or("");
        if t.is_empty() || !t.bytes().all(|c| c.is_ascii_graphic()) {
            return Err(format!("{}: the token: none in the answer", self.host));
        }
        Ok(t.to_string())
    }

    /// The manifest, as the bytes whose sha256 is `digest`.
    pub fn manifest(&mut self, digest: &str) -> Result<Vec<u8>, String> {
        let r = self.get(&format!("manifests/{digest}"), MANIFEST_TYPE, None)?;
        if r.status() != 200 {
            return Err(format!(
                "{}: HTTP {} for manifest {digest}",
                self.host,
                r.status().as_u16()
            ));
        }
        let mut b = Vec::new();
        r.into_body()
            .into_reader()
            .take(MANIFEST_MAX + 1)
            .read_to_end(&mut b)
            .map_err(|e| format!("{}: manifest {digest}: {e}", self.host))?;
        if b.len() as u64 > MANIFEST_MAX {
            return Err(format!("{}: manifest {digest}: over 1 MiB", self.host));
        }
        if format!("sha256:{}", hex(&Sha256::digest(&b))) != digest {
            return Err(format!(
                "{}: manifest {digest}: the bytes have another digest",
                self.host
            ));
        }
        Ok(b)
    }

    /// The blob of `f` into `part`, going on from what `part` has. Done when `part` has all of
    /// it with the pinned digest; a wrong digest deletes `part`.
    pub fn blob(&mut self, f: &File, part: &Path, tick: &mut dyn FnMut(u64)) -> Result<(), String> {
        let mut last = String::new();
        for _ in 0..TRIES {
            match self.blob_once(f, part, tick) {
                Ok(()) => return Ok(()),
                Err((e, again)) => {
                    if !again {
                        return Err(e);
                    }
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn blob_once(
        &mut self,
        f: &File,
        part: &Path,
        tick: &mut dyn FnMut(u64),
    ) -> Result<(), (String, bool)> {
        let at = |e: std::io::Error| (format!("{}: {e}", part.display()), false);
        let mut out = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(part)
            .map_err(at)?;
        let mut have = out.metadata().map_err(at)?.len();
        if have > f.size {
            out.set_len(0).map_err(at)?;
            have = 0;
        }
        let mut h = Sha256::new();
        if have > 0 {
            out.seek(SeekFrom::Start(0)).map_err(at)?;
            let mut r = (&out).take(have);
            std::io::copy(&mut r, &mut HashWriter(&mut h)).map_err(at)?;
        }
        let r = match have < f.size {
            true => self
                .get(
                    &format!("blobs/{}", f.blob),
                    "*/*",
                    (have > 0).then_some(have),
                )
                .map_err(|e| (e, true))?,
            false => return finish(f, part, h, have),
        };
        let status = r.status().as_u16();
        match status {
            206 if have > 0 => {
                let cr = r
                    .headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if !cr.starts_with(&format!("bytes {have}-")) {
                    // not where it was cut: from the start
                    out.set_len(0).map_err(at)?;
                    return Err((
                        format!("{}: blob {}: Content-Range {cr}", self.host, f.blob),
                        true,
                    ));
                }
            }
            200 => {
                if have > 0 {
                    out.set_len(0).map_err(at)?;
                    h = Sha256::new();
                    have = 0;
                }
            }
            _ => {
                let again = status >= 500 || status == 429;
                return Err((
                    format!("{}: HTTP {status} for blob {}", self.host, f.blob),
                    again,
                ));
            }
        }
        out.seek(SeekFrom::Start(have)).map_err(at)?;
        tick(have);
        let mut body = r.into_body().into_reader();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = match body.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    let _ = out.sync_all();
                    let why = format!(
                        "{}: blob {}: cut short at {have} of {} bytes ({e})",
                        self.host, f.blob, f.size
                    );
                    return Err((crate::term::one_line(&why), true));
                }
            };
            if have + n as u64 > f.size {
                drop(out);
                let _ = fs::remove_file(part);
                return Err((
                    format!(
                        "{}: blob {}: longer than its {} bytes",
                        self.host, f.blob, f.size
                    ),
                    false,
                ));
            }
            out.write_all(&buf[..n]).map_err(at)?;
            h.update(&buf[..n]);
            have += n as u64;
            tick(have);
        }
        out.sync_all().map_err(at)?;
        if have < f.size {
            return Err((
                format!(
                    "{}: blob {}: cut short at {have} of {} bytes",
                    self.host, f.blob, f.size
                ),
                true,
            ));
        }
        finish(f, part, h, have)
    }
}

fn finish(f: &File, part: &Path, h: Sha256, have: u64) -> Result<(), (String, bool)> {
    let got = format!("sha256:{}", hex(&h.finalize()));
    if have != f.size || got != f.blob {
        let _ = fs::remove_file(part);
        return Err((
            format!(
                "{}: the blob has digest {got}, not the pinned {}",
                f.title, f.blob
            ),
            false,
        ));
    }
    Ok(())
}

struct HashWriter<'a>(&'a mut Sha256);

impl Write for HashWriter<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenges() {
        let c = challenge(r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:sekimore/vm-images:pull""#).unwrap();
        assert_eq!(
            c,
            [
                ("realm".to_string(), "https://ghcr.io/token".to_string()),
                ("service".into(), "ghcr.io".into()),
                ("scope".into(), "repository:sekimore/vm-images:pull".into())
            ]
        );
        assert!(challenge("Basic realm=\"x\"").is_none());
        assert_eq!(challenge("bearer realm=x, service=y").unwrap().len(), 2);
    }

    #[test]
    fn an_expired_token_is_replaced() {
        use crate::images::mock;
        let i = mock::images();
        let s = i.serve(mock::Opts::default());
        let pin = crate::images::pin::parse(&i.pin(&s.url, "any-os")).unwrap();
        let mut c = Client::new(&pin, None, false).unwrap();
        c.token = Some(mock::OLD_TOKEN.into());
        assert_eq!(c.manifest(&i.manifest_digest).unwrap(), i.manifest);
        let log = s.lines();
        assert!(log[0].ends_with("auth=Bearer mock-token-0"), "{log:?}");
        assert!(log[1].starts_with("registry GET /token?"), "{log:?}");
        assert!(log[2].ends_with("auth=Bearer mock-token-1"), "{log:?}");
    }

    #[test]
    fn proxies() {
        let p = |u: &str| {
            proxy(&ProxyConf {
                url: u.into(),
                ..Default::default()
            })
        };
        assert_eq!(p("http://proxy.example:8080").unwrap().port(), 8080);
        assert_eq!(p("https://proxy.example").unwrap().port(), 443);
        assert!(p("socks5://x:1").is_err());
        assert!(p("http://u:p@x:1").is_err());
    }
}
