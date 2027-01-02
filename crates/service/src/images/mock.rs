//! A mock OCI registry on 127.0.0.1 for the tests, in the shape of the distribution spec v1.1
//! and of ghcr as far as it is known here (from memory, not from a capture; see Issue #240):
//!
//! - `GET /v2/<repo>/manifests/<digest>` and `/blobs/<digest>` without a token: `401` with
//!   `WWW-Authenticate: Bearer realm="<url>/token",service="<host>",scope="repository:<repo>:pull"`
//!   and a JSON `errors` body.
//! - `GET /token?service=..&scope=..`: `{"token": ..., "access_token": ...}`.
//! - a manifest: `200`, `Content-Type` of an OCI manifest, `Docker-Content-Digest`.
//! - a blob: `307` to a second server (the CDN) with a signed-looking query; the CDN answers a
//!   `Range: bytes=<n>-` with `206` and `Content-Range: bytes <n>-<last>/<size>`.
//! - an unknown digest: `404` with `MANIFEST_UNKNOWN` / `BLOB_UNKNOWN`.
//!
//! Also a mock HTTP proxy (absolute-form requests, `Proxy-Authorization: Basic`).
//! And [`images`], a small set of images with its manifest and pin. The CLI's tests include this
//! file too: std, sha2, ruzstd and serde_json only.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Default, Clone)]
pub struct Opts {
    /// The CDN sends at most this many bytes of each answer, then closes (the length says more).
    pub cut_each: Option<usize>,
    /// The CDN ignores `Range` and always sends the whole blob with `200`.
    pub no_range: bool,
    /// The CDN sends other bytes than the blob's.
    pub corrupt: bool,
    /// The CDN sends this many bytes of each answer, then keeps the connection open for a minute
    /// without sending more: a fetch that hangs, to be stopped.
    pub stall: Option<usize>,
}

pub type Log = Arc<Mutex<Vec<String>>>;

pub struct Server {
    /// `http://127.0.0.1:<port>`
    pub url: String,
    pub log: Log,
}

impl Server {
    pub fn lines(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

struct Req {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

impl Req {
    fn header(&self, n: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.as_str())
    }
}

fn read_req(s: &mut TcpStream) -> Option<Req> {
    let mut b = Vec::new();
    let mut one = [0u8; 1];
    while !b.ends_with(b"\r\n\r\n") {
        if s.read(&mut one).ok()? == 0 || b.len() > 64 << 10 {
            return None;
        }
        b.push(one[0]);
    }
    let text = String::from_utf8_lossy(&b).into_owned();
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    Some(Req {
        method,
        target,
        headers,
    })
}

fn answer(s: &mut TcpStream, status: &str, headers: &[(&str, String)], body: &[u8], send: usize) {
    let mut h = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    let _ = s.write_all(h.as_bytes());
    let _ = s.write_all(&body[..send.min(body.len())]);
    let _ = s.flush();
}

fn serve(l: TcpListener, f: impl Fn(Req, &mut TcpStream) + Send + Sync + 'static) {
    let f = Arc::new(f);
    thread::spawn(move || {
        for s in l.incoming().flatten() {
            let f = f.clone();
            thread::spawn(move || {
                let mut s = s;
                if let Some(r) = read_req(&mut s) {
                    f(r, &mut s);
                }
            });
        }
    });
}

fn listen() -> (TcpListener, String) {
    listen_at("127.0.0.1")
}

fn listen_at(ip: &str) -> (TcpListener, String) {
    let l = TcpListener::bind((ip, 0)).unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    (l, url)
}

const TOKEN: &str = "mock-token-1";
/// A token the registry no longer takes, as one that expired.
pub const OLD_TOKEN: &str = "mock-token-0";

/// A registry with these manifests and blobs, each under its digest (`sha256:<hex>`).
pub fn registry(
    repo: &str,
    manifests: Vec<(String, Vec<u8>)>,
    blobs: Vec<(String, Vec<u8>)>,
    o: Opts,
) -> Server {
    let log: Log = Arc::default();
    let (cdn_l, cdn_url) = listen();
    let blobs = Arc::new(blobs);
    {
        let (log, blobs, o) = (log.clone(), blobs.clone(), o.clone());
        serve(cdn_l, move |r, s| {
            let range = r.header("range").map(str::to_string);
            log.lock().unwrap().push(format!(
                "cdn {} {} auth={} range={}",
                r.method,
                r.target,
                r.header("authorization").is_some(),
                range.as_deref().unwrap_or("-")
            ));
            let hexd = r
                .target
                .trim_start_matches("/blob/")
                .split('?')
                .next()
                .unwrap_or("");
            let Some((_, b)) = blobs.iter().find(|(d, _)| d == &format!("sha256:{hexd}")) else {
                return answer(s, "404 Not Found", &[], b"", 0);
            };
            let mut b = b.clone();
            if o.corrupt {
                b[0] ^= 0xff;
            }
            let from = range
                .as_deref()
                .and_then(|v| v.strip_prefix("bytes="))
                .and_then(|v| v.strip_suffix('-'))
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|_| !o.no_range);
            let send = o.stall.or(o.cut_each).unwrap_or(usize::MAX);
            match from {
                Some(n) if n < b.len() => {
                    let cr = format!("bytes {n}-{}/{}", b.len() - 1, b.len());
                    answer(
                        s,
                        "206 Partial Content",
                        &[("Content-Range", cr)],
                        &b[n..],
                        send,
                    )
                }
                Some(_) => answer(s, "416 Range Not Satisfiable", &[], b"", 0),
                None => answer(s, "200 OK", &[], &b, send),
            }
            if o.stall.is_some() {
                thread::sleep(std::time::Duration::from_secs(60));
            }
        });
    }
    let (l, url) = listen();
    let host = url.trim_start_matches("http://").to_string();
    let repo = repo.to_string();
    {
        let (log, url) = (log.clone(), url.clone());
        serve(l, move |r, s| {
            let auth = r.header("authorization").map(str::to_string);
            log.lock().unwrap().push(format!(
                "registry {} {} auth={}",
                r.method,
                r.target,
                auth.as_deref().unwrap_or("-")
            ));
            if r.target.starts_with("/token?") {
                let body = format!(r#"{{"token":"{TOKEN}","access_token":"{TOKEN}"}}"#);
                return answer(
                    s,
                    "200 OK",
                    &[("Content-Type", "application/json".into())],
                    body.as_bytes(),
                    usize::MAX,
                );
            }
            let prefix = format!("/v2/{repo}/");
            let Some(rest) = r.target.strip_prefix(&prefix) else {
                return answer(s, "404 Not Found", &[], b"", 0);
            };
            if auth.as_deref() != Some(&format!("Bearer {TOKEN}")) {
                let ch = format!(
                    r#"Bearer realm="{url}/token",service="{host}",scope="repository:{repo}:pull""#
                );
                let body =
                    br#"{"errors":[{"code":"UNAUTHORIZED","message":"authentication required"}]}"#;
                return answer(
                    s,
                    "401 Unauthorized",
                    &[
                        ("WWW-Authenticate", ch),
                        ("Content-Type", "application/json".into()),
                    ],
                    body,
                    usize::MAX,
                );
            }
            if let Some(d) = rest.strip_prefix("manifests/") {
                return match manifests.iter().find(|(m, _)| m == d) {
                    Some((_, b)) => answer(
                        s,
                        "200 OK",
                        &[
                            (
                                "Content-Type",
                                "application/vnd.oci.image.manifest.v1+json".into(),
                            ),
                            ("Docker-Content-Digest", d.to_string()),
                        ],
                        b,
                        usize::MAX,
                    ),
                    None => answer(
                        s,
                        "404 Not Found",
                        &[],
                        br#"{"errors":[{"code":"MANIFEST_UNKNOWN","message":"manifest unknown"}]}"#,
                        usize::MAX,
                    ),
                };
            }
            if let Some(d) = rest.strip_prefix("blobs/") {
                if !blobs.iter().any(|(b, _)| b == d) {
                    return answer(
                        s,
                        "404 Not Found",
                        &[],
                        br#"{"errors":[{"code":"BLOB_UNKNOWN","message":"blob unknown"}]}"#,
                        usize::MAX,
                    );
                }
                let to = format!("{cdn_url}/blob/{}?sig=abc&exp=1", &d["sha256:".len()..]);
                return answer(s, "307 Temporary Redirect", &[("Location", to)], b"", 0);
            }
            answer(s, "404 Not Found", &[], b"", 0)
        });
    }
    Server { url, log }
}

/// An HTTP proxy that wants `Proxy-Authorization: Basic <creds>` when `creds` is given.
pub fn proxy(creds: Option<&str>) -> Server {
    proxy_at("127.0.0.1", creds)
}

/// This computer's address towards the outside: the host config takes no proxy on loopback.
/// No packet is sent.
pub fn outside_ip() -> String {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    s.connect("192.0.2.1:9").unwrap();
    s.local_addr().unwrap().ip().to_string()
}

/// As [`proxy`], listening on `ip`.
pub fn proxy_at(ip: &str, creds: Option<&str>) -> Server {
    let log: Log = Arc::default();
    let (l, url) = listen_at(ip);
    let want = creds.map(|c| format!("Basic {}", base64(c.as_bytes())));
    {
        let log = log.clone();
        serve(l, move |r, s| {
            let pa = r.header("proxy-authorization").map(str::to_string);
            log.lock().unwrap().push(format!(
                "proxy {} {} proxy-auth={}",
                r.method,
                r.target,
                pa.as_deref().unwrap_or("-")
            ));
            if want.is_some() && pa != want {
                return answer(
                    s,
                    "407 Proxy Authentication Required",
                    &[("Proxy-Authenticate", "Basic realm=\"mock\"".into())],
                    b"",
                    0,
                );
            }
            let Some(rest) = r.target.strip_prefix("http://") else {
                return answer(s, "400 Bad Request", &[], b"", 0);
            };
            let (hostport, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let Ok(mut up) = TcpStream::connect(hostport) else {
                return answer(s, "502 Bad Gateway", &[], b"", 0);
            };
            let mut h = format!(
                "{} {} HTTP/1.1\r\n",
                r.method,
                if path.is_empty() { "/" } else { path }
            );
            for (k, v) in &r.headers {
                if !k.eq_ignore_ascii_case("proxy-authorization")
                    && !k.eq_ignore_ascii_case("proxy-connection")
                {
                    h.push_str(&format!("{k}: {v}\r\n"));
                }
            }
            h.push_str("\r\n");
            let _ = up.write_all(h.as_bytes());
            let _ = std::io::copy(&mut up, s);
        });
    }
    Server { url, log }
}

fn base64(b: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                o.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                o.push('=');
            }
        }
    }
    o
}

/// A small image set: its files, blobs, manifest and the pin of it for this computer.
pub struct Images {
    pub manifest: Vec<u8>,
    pub manifest_digest: String,
    pub blobs: Vec<(String, Vec<u8>)>,
    /// path after decompression, bytes
    pub files: Vec<(String, Vec<u8>)>,
    pub repo: String,
}

fn sha(b: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// A disk of `mib` MiB: data at the start and at the end, zeros between.
pub fn disk(mib: usize, seed: u8) -> Vec<u8> {
    let mut d = vec![0u8; mib << 20];
    for (i, x) in d.iter_mut().take(300_000).enumerate() {
        *x = (i as u8).wrapping_mul(31).wrapping_add(seed);
    }
    let n = d.len();
    for (i, x) in d[n - 70_000..].iter_mut().enumerate() {
        *x = (i as u8) ^ seed;
    }
    d
}

pub fn images() -> Images {
    let repo = "sekimore/vm-images".to_string();
    let files: Vec<(String, Vec<u8>)> = vec![
        ("gw/disk.raw".into(), disk(3, 1)),
        ("gw/boot/vmlinuz".into(), b"kernel".repeat(1000)),
        ("gw/boot/initrd.img".into(), b"initrd".repeat(1000)),
        ("gw/boot/boot.json".into(), br#"{"format":1}"#.to_vec()),
        ("zone/disk.raw".into(), disk(4, 2)),
        ("licences.tsv".into(), b"place\tpackage\n".to_vec()),
    ];
    let mut blobs = Vec::new();
    let mut layers = Vec::new();
    for (p, b) in &files {
        let (title, mt, blob) = if p.ends_with("disk.raw") {
            let z = ruzstd::encoding::compress_to_vec(
                &b[..],
                ruzstd::encoding::CompressionLevel::Fastest,
            );
            (
                format!("{p}.zst"),
                "application/vnd.sekimore.vm-image.disk.v1+zstd",
                z,
            )
        } else {
            (p.clone(), "application/octet-stream", b.clone())
        };
        let d = format!("sha256:{}", sha(&blob));
        layers.push(serde_json::json!({
            "mediaType": mt, "digest": d, "size": blob.len(),
            "annotations": {"org.opencontainers.image.title": title}
        }));
        blobs.push((d, blob));
    }
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "artifactType": "application/vnd.sekimore.vm-image.v1",
        "config": {"mediaType": "application/vnd.oci.empty.v1+json",
            "digest": "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a", "size": 2, "data": "e30="},
        "layers": layers,
        "annotations": {"org.opencontainers.image.version": "0.0.1"}
    }))
    .unwrap();
    let manifest_digest = format!("sha256:{}", sha(&manifest));
    Images {
        manifest,
        manifest_digest,
        blobs,
        files,
        repo,
    }
}

impl Images {
    /// The pin of these images for `target` at `registry`.
    pub fn pin(&self, registry: &str, target: &str) -> String {
        let m: serde_json::Value = serde_json::from_slice(&self.manifest).unwrap();
        let files: Vec<serde_json::Value> = m["layers"]
            .as_array()
            .unwrap()
            .iter()
            .zip(&self.files)
            .map(|(l, (_, raw))| {
                let title = l["annotations"]["org.opencontainers.image.title"].as_str().unwrap();
                let zst = title.ends_with(".zst");
                let data: usize = raw.chunks(64 << 10).filter(|c| c.iter().any(|&x| x != 0)).map(|c| c.len()).sum();
                let mut f = serde_json::json!({
                    "title": title, "media_type": l["mediaType"], "blob": l["digest"], "size": l["size"],
                    "sha256": sha(raw), "raw_size": raw.len(), "data_size": data
                });
                if zst {
                    f["compression"] = "zstd".into();
                }
                f
            })
            .collect();
        serde_json::to_string_pretty(&serde_json::json!({
            "registry": registry, "repository": self.repo, "version": "0.0.1", "made_from": "0000000",
            "targets": [{"target": target, "tag": "0.0.1-test", "manifest": self.manifest_digest, "files": files}]
        }))
        .unwrap()
    }

    pub fn serve(&self, o: Opts) -> Server {
        registry(
            &self.repo,
            vec![(self.manifest_digest.clone(), self.manifest.clone())],
            self.blobs.clone(),
            o,
        )
    }
}
