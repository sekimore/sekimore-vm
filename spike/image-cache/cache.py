#!/usr/bin/env python3
"""Spike: a shared pull-through cache for container images, meant to run in the gw VM.

- Terminates TLS for registry host names (per-host leaf certs signed by a cache CA, chosen by SNI).
- The requesting wire is identified by the source address; each wire has a registry allowlist.
- Non-/v2 paths (token endpoints) and manifests pass through to upstream with the requester's
  Authorization. Nothing but blobs is cached.
- Blobs are stored by digest and shared by every wire, but a stored blob is served only after a
  HEAD upstream with the requester's own credentials says yes (2xx or 3xx).
- A miss is fetched upstream (redirects followed by hand; Authorization dropped when the host
  changes), streamed to the client while it downloads, sha256-verified before it is committed.
  The last chunk is held back until the digest checks, so a corrupt blob never completes.
- Size cap with LRU eviction by last-served time; a blob being served is never evicted.

Usage:
  cache.py make-ca DIR           # DIR/ca.crt, DIR/ca.key
  cache.py serve CONFIG.json
  cache.py issue CA_DIR HOST OUT_DIR   # a leaf cert for HOST (tests use it for stand-in servers)

Config (JSON):
  {"listen": "0.0.0.0:443", "store": "/var/cache/images", "cap_bytes": 10737418240,
   "ca_dir": "/etc/cache-ca", "cert_dir": "/var/cache/certs",
   "wires": [{"name": "a", "net": "10.0.1.0/24", "hosts": ["registry-1.docker.io", "auth.docker.io"]}],
   "upstreams": {"priv.registry.test": "http://registry:5000"},   # optional; default https://<host>
   "upstream_ca": null,                                            # optional extra CA file
   "auth_ttl": 0}       # >0: remember (credential, repo) authorization this many seconds
"""
import hashlib
import http.client
import http.server
import ipaddress
import json
import os
import re
import secrets
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse

CHUNK = 256 * 1024
HOP = {"connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "trailer",
       "transfer-encoding", "upgrade", "host"}
BLOB_RE = re.compile(r"^/v2/(?P<repo>.+)/blobs/(?P<digest>[a-z0-9]+:[A-Za-z0-9_+.=-]+)$")
SHA_RE = re.compile(r"^sha256:([0-9a-f]{64})$")
# Repository name grammar from the distribution spec. Paths outside it (//, /./, %2e, …) are
# refused: an upstream might normalise them with a redirect before it checks authorization.
COMPONENT = r"[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*"
REPO_RE = re.compile(rf"^{COMPONENT}(?:/{COMPONENT})*$")
V2_RE = re.compile(r"^/v2/(?:(?P<repo>.+)/(?:manifests|blobs|tags|referrers)/(?P<ref>[^/]+)(?:/list)?)?$")


def log(**kv):
    kv["t"] = round(time.time(), 3)
    sys.stderr.write(json.dumps(kv, sort_keys=True) + "\n")
    sys.stderr.flush()


# ---------------------------------------------------------------- certificates

def make_ca(d):
    os.makedirs(d, exist_ok=True)
    subprocess.run(["openssl", "req", "-x509", "-new", "-newkey", "ec", "-pkeyopt",
                    "ec_paramgen_curve:prime256v1", "-nodes", "-keyout", os.path.join(d, "ca.key"),
                    "-out", os.path.join(d, "ca.crt"), "-days", "365", "-subj", "/CN=image cache CA",
                    "-addext", "basicConstraints=critical,CA:TRUE",
                    "-addext", "keyUsage=critical,keyCertSign,cRLSign"],
                   check=True, capture_output=True)


class Certs:
    """Per-host leaf certs signed by the cache CA, made on first use."""

    def __init__(self, ca_dir, cert_dir, known_hosts):
        self.ca_crt = os.path.join(ca_dir, "ca.crt")
        self.ca_key = os.path.join(ca_dir, "ca.key")
        self.dir = cert_dir
        self.known = set(known_hosts)
        self.ctx = {}
        self.lock = threading.Lock()
        os.makedirs(cert_dir, exist_ok=True)

    def context(self, host):
        if host not in self.known:
            return None
        with self.lock:
            if host in self.ctx:
                return self.ctx[host]
            crt = os.path.join(self.dir, host + ".crt")
            key = os.path.join(self.dir, host + ".key")
            if not (os.path.exists(crt) and os.path.exists(key)):
                self._issue(host, crt, key)
            c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            c.minimum_version = ssl.TLSVersion.TLSv1_2
            c.load_cert_chain(crt, key)
            self.ctx[host] = c
            return c

    def _issue(self, host, crt, key):
        with tempfile.TemporaryDirectory() as t:
            csr, ext = os.path.join(t, "csr"), os.path.join(t, "ext")
            with open(ext, "w") as f:
                f.write(f"subjectAltName=DNS:{host}\nextendedKeyUsage=serverAuth\n"
                        "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n")
            subprocess.run(["openssl", "req", "-new", "-newkey", "ec", "-pkeyopt",
                            "ec_paramgen_curve:prime256v1", "-nodes", "-keyout", key + ".tmp",
                            "-subj", f"/CN={host}", "-out", csr], check=True, capture_output=True)
            subprocess.run(["openssl", "x509", "-req", "-in", csr, "-CA", self.ca_crt, "-CAkey",
                            self.ca_key, "-set_serial", "0x" + secrets.token_hex(16), "-days", "30",
                            "-sha256", "-extfile", ext, "-out", crt + ".tmp"],
                           check=True, capture_output=True)
            os.replace(key + ".tmp", key)
            os.replace(crt + ".tmp", crt)


# ---------------------------------------------------------------- blob store

class Store:
    """Digest-addressed blobs, LRU by last-served time (file mtime, so it survives a restart)."""

    def __init__(self, root, cap):
        self.root = root
        self.cap = cap
        self.dir = os.path.join(root, "sha256")
        self.tmp = os.path.join(root, "tmp")
        os.makedirs(self.dir, exist_ok=True)
        os.makedirs(self.tmp, exist_ok=True)
        self.lock = threading.Lock()
        self.index = {}      # hex -> [size, last_served]
        self.busy = {}       # hex -> refcount (being served)
        for name in os.listdir(self.dir):
            st = os.stat(os.path.join(self.dir, name))
            self.index[name] = [st.st_size, st.st_mtime]
        for name in os.listdir(self.tmp):
            os.unlink(os.path.join(self.tmp, name))
        self.evicted = []

    def path(self, hexd):
        return os.path.join(self.dir, hexd)

    def total(self):
        with self.lock:
            return sum(v[0] for v in self.index.values())

    def has(self, hexd):
        with self.lock:
            return hexd in self.index

    def acquire(self, hexd):
        """Pin a stored blob for serving; returns its size or None. Touches last-served."""
        with self.lock:
            if hexd not in self.index:
                return None
            now = time.time()
            self.index[hexd][1] = now
            self.busy[hexd] = self.busy.get(hexd, 0) + 1
            try:
                os.utime(self.path(hexd), (now, now))
            except FileNotFoundError:
                pass
            return self.index[hexd][0]

    def release(self, hexd):
        with self.lock:
            n = self.busy.get(hexd, 0) - 1
            if n <= 0:
                self.busy.pop(hexd, None)
            else:
                self.busy[hexd] = n

    def new_tmp(self):
        fd, p = tempfile.mkstemp(dir=self.tmp)
        return os.fdopen(fd, "wb"), p

    def commit(self, hexd, tmp_path, size):
        if size > self.cap:
            os.unlink(tmp_path)
            return False
        os.replace(tmp_path, self.path(hexd))
        now = time.time()
        with self.lock:
            self.index[hexd] = [size, now]
        self.evict(keep=hexd)
        return True

    def evict(self, keep=None):
        with self.lock:
            total = sum(v[0] for v in self.index.values())
            if total <= self.cap:
                return
            for hexd, (size, _) in sorted(self.index.items(), key=lambda kv: kv[1][1]):
                if total <= self.cap:
                    break
                if hexd == keep or self.busy.get(hexd):
                    continue
                try:
                    os.unlink(self.path(hexd))
                except FileNotFoundError:
                    pass
                del self.index[hexd]
                total -= size
                self.evicted.append(hexd)
                log(ev="evict", digest="sha256:" + hexd, size=size)


# ---------------------------------------------------------------- upstream

class Upstreams:
    def __init__(self, mapping, extra_ca=None):
        self.map = {}
        for host, base in (mapping or {}).items():
            u = urllib.parse.urlsplit(base)
            self.map[host] = (u.scheme, u.hostname, u.port)
        self.ctx = ssl.create_default_context(cafile=extra_ca) if extra_ca else ssl.create_default_context()
        if extra_ca:
            self.ctx.load_default_certs()

        self.idle = {}       # (scheme, real host, port) -> [idle keep-alive connections]
        self.lock = threading.Lock()

    def key(self, scheme, host, port=None):
        """Where a URL host really goes; the upstream map overrides it."""
        if host in self.map:
            return self.map[host]
        return (scheme, host, port)

    def _new(self, key):
        scheme, real, port = key
        if scheme == "https":
            return http.client.HTTPSConnection(real, port or 443, timeout=60, context=self.ctx)
        return http.client.HTTPConnection(real, port or 80, timeout=60)

    def request(self, scheme, host, port, method, path, headers, body=None):
        """Send on a pooled keep-alive connection (a new TLS handshake to a far registry costs
        several round trips). Retries once on a fresh connection if an idle one went stale.
        Returns (key, conn, response); hand them back with done()."""
        key = self.key(scheme, host, port)
        with self.lock:
            c = self.idle.get(key, []).pop() if self.idle.get(key) else None
        while True:
            fresh = c is None
            if fresh:
                c = self._new(key)
            try:
                c.request(method, path, body=body, headers=headers)
                return key, c, c.getresponse()
            except (http.client.RemoteDisconnected, http.client.CannotSendRequest,
                    BrokenPipeError, ConnectionResetError):
                c.close()
                if fresh:
                    raise
                c = None

    def done(self, key, c, r):
        """Pool the connection if its response was read to the end and it may be reused."""
        if r is not None and r.isclosed() and not r.will_close:
            with self.lock:
                lst = self.idle.setdefault(key, [])
                if len(lst) < 8:
                    lst.append(c)
                    return
        c.close()


def fwd_headers(src, drop_auth=False):
    """Request headers for upstream. Repeated headers (Go clients send several Accept lines)
    are joined with ", ", not collapsed to the last one."""
    out = {}
    for k, v in src.items():
        lk = k.lower()
        if lk in HOP or (drop_auth and lk == "authorization"):
            continue
        out[k] = out[k] + ", " + v if k in out else v
    return out


# ---------------------------------------------------------------- server

class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "image-cache-spike"

    def setup(self):
        # The TLS handshake runs here, in the worker thread, so a stalled client blocks nobody.
        self.request.settimeout(120)
        self.sni = None
        tls = self.server.tls_ctx.wrap_socket(self.request, server_side=True)
        self.sni = getattr(tls, "sni_name", None)
        self.request = tls
        super().setup()

    def handle(self):
        try:
            super().handle()
        except (ConnectionError, ssl.SSLError, socket.timeout, OSError):
            pass
        except Exception as e:  # keep serving; say what broke
            log(ev="error", src=self.client_address[0], error=repr(e))

    def log_message(self, fmt, *args):
        pass

    # -- helpers
    def ev(self, **kv):
        w = getattr(self, "wire", None)
        if self.headers.get("Range"):
            kv["range"] = self.headers["Range"]
        kv.update(src=self.client_address[0], wire=w["name"] if w else None,
                  host=getattr(self, "host", None), method=self.command, path=self.path)
        log(**kv)

    def reply(self, code, body=b"", headers=None):
        self.send_response(code)
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        if body is None:
            body = b""
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD" and body:
            self.wfile.write(body)

    def refuse(self, code, msg, **kv):
        self.ev(cache="refused", status=code, why=msg, **kv)
        body = json.dumps({"errors": [{"code": "DENIED", "message": msg}]}).encode()
        self.reply(code, body, {"Content-Type": "application/json"})

    def do_GET(self):
        self.dispatch()

    def do_HEAD(self):
        self.dispatch()

    def do_POST(self):
        self.dispatch()

    def do_PUT(self):
        self.dispatch()

    def do_PATCH(self):
        self.dispatch()

    def do_DELETE(self):
        self.dispatch()

    def dispatch(self):
        srv = self.server
        self.wire = srv.wire_of(self.client_address[0])
        self.host = (self.headers.get("Host") or "").split(":")[0].lower()
        if self.wire is None:
            return self.refuse(403, "unknown source address")
        if self.host != (self.sni or "").lower():
            return self.refuse(421, "Host does not match the TLS server name")
        if self.host not in self.wire["hosts"]:
            return self.refuse(403, f"registry {self.host} is not allowed for wire {self.wire['name']}")
        path = self.path.split("?")[0]
        if not path.startswith("/v2/") and path != "/v2":
            return self.passthrough("pass")
        if self.command not in ("GET", "HEAD"):
            return self.refuse(405, "the cache serves pulls only")
        v = V2_RE.match(path)
        if path != "/v2/" and (not v or not v.group("repo") or not REPO_RE.match(v.group("repo"))
                               or "%" in path):
            return self.refuse(400, "not a canonical registry path")
        m = BLOB_RE.match(path)
        if m and SHA_RE.match(m.group("digest")):
            return self.blob(m.group("repo"), SHA_RE.match(m.group("digest")).group(1))
        return self.passthrough("manifest" if "/manifests/" in path else "v2")

    # -- pass-through (token endpoints, /v2/ ping, manifests, tags): never cached
    def passthrough(self, kind):
        body = None
        n = int(self.headers.get("Content-Length") or 0)
        if n:
            body = self.rfile.read(n)
        up = self.server.up
        try:
            key, c, r = up.request("https", self.host, None, self.command, self.path,
                                   fwd_headers(self.headers) | {"Host": self.host}, body)
        except (OSError, http.client.HTTPException) as e:
            return self.refuse(502, f"upstream: {e}")
        self.ev(kind=kind, cache="bypass", status=r.status)
        if kind == "manifest" and 200 <= r.status < 300:
            m = re.match(r"^/v2/(.+)/manifests/[^/?]+", self.path)
            if m:
                self.server.remember_authz(self.host, m.group(1), self.headers.get("Authorization"))
        try:
            self.relay(r)
        finally:
            up.done(key, c, r)

    def relay(self, r):
        self.send_response(r.status, r.reason)
        length = r.getheader("Content-Length")
        for k, v in r.getheaders():
            if k.lower() in HOP or k.lower() == "content-length":
                continue
            self.send_header(k, v)
        if self.command == "HEAD" or r.status in (204, 304) or r.status < 200:
            if length is not None:
                self.send_header("Content-Length", length)
            self.end_headers()
            return
        if length is not None:
            self.send_header("Content-Length", length)
            self.end_headers()
            while True:
                b = r.read(CHUNK)
                if not b:
                    break
                self.wfile.write(b)
        else:
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            while True:
                b = r.read(CHUNK)
                if not b:
                    break
                self.wfile.write(b"%x\r\n%s\r\n" % (len(b), b))
            self.wfile.write(b"0\r\n\r\n")

    # -- blobs
    def upstream(self, method, path, follow=False, max_hops=5):
        """Request upstream with the requester's Authorization; follow redirects by hand,
        dropping Authorization whenever the host changes. Returns (pool key, conn, response, hops)."""
        scheme, host, port, target = "https", self.host, None, path
        headers = {"Host": host, "User-Agent": "image-cache-spike"}
        if self.headers.get("Authorization"):
            headers["Authorization"] = self.headers["Authorization"]
        if self.headers.get_all("Accept"):
            headers["Accept"] = ", ".join(self.headers.get_all("Accept"))
        hops = 0
        up = self.server.up
        while True:
            key, c, r = up.request(scheme, host, port, method, target, headers)
            if follow and r.status in (301, 302, 303, 307, 308) and hops < max_hops:
                loc = urllib.parse.urljoin(f"{scheme}://{host}{target}", r.getheader("Location", ""))
                r.read()
                up.done(key, c, r)
                u = urllib.parse.urlsplit(loc)
                if u.hostname != host:
                    headers.pop("Authorization", None)
                scheme, host, port = u.scheme, u.hostname, u.port
                target = u.path + ("?" + u.query if u.query else "")
                headers["Host"] = host if not port else f"{host}:{port}"
                hops += 1
                continue
            return key, c, r, hops

    def blob(self, repo, hexd):
        srv = self.server
        digest = "sha256:" + hexd
        auth = self.headers.get("Authorization")
        if srv.store.has(hexd):
            if srv.authz_known(self.host, repo, hexd, auth):
                srv.count("authz_remembered")
            else:
                # Authorization for this (registry, repo, digest) with the requester's credentials.
                try:
                    key, c, r, _ = self.upstream("HEAD", self.path)
                    r.read()
                    srv.up.done(key, c, r)
                except (OSError, http.client.HTTPException) as e:
                    return self.refuse(502, f"upstream: {e}")
                srv.count("auth_head")
                if 300 <= r.status < 400 and self.same_host(r.getheader("Location", "")):
                    # A redirect within the registry (path clean-up, a sign-in page) is not an
                    # answer about this blob. Only a redirect to another host (a CDN) counts.
                    return self.refuse(403, "upstream redirected within the registry")
                if not (200 <= r.status < 400):
                    self.ev(kind="blob", cache="refused", status=r.status, repo=repo, digest=digest,
                            why="upstream said no")
                    return self.relay_status(r)
                srv.remember_link(self.host, repo, hexd)
                srv.remember_authz(self.host, repo, auth)
            size = srv.store.acquire(hexd)
            if size is not None:
                try:
                    self.ev(kind="blob", cache="hit", status=200, repo=repo, digest=digest, size=size)
                    srv.count("hit")
                    return self.serve_file(hexd, size, digest)
                finally:
                    srv.store.release(hexd)
            # evicted between has() and acquire(): fall through to a miss
        return self.miss(repo, hexd, digest)

    def same_host(self, location):
        h = urllib.parse.urlsplit(urllib.parse.urljoin(f"https://{self.host}/", location)).hostname
        return (h or "").lower() == self.host

    def relay_status(self, r):
        hdrs = {k: v for k, v in r.getheaders() if k.lower() in ("www-authenticate", "content-type",
                                                                 "docker-distribution-api-version")}
        body = b"" if self.command == "HEAD" else json.dumps(
            {"errors": [{"code": "DENIED", "message": f"upstream answered {r.status}"}]}).encode()
        self.reply(r.status, body, hdrs)

    def serve_file(self, hexd, size, digest):
        start, end, code = 0, size - 1, 200
        rng = self.headers.get("Range")
        m = re.match(r"^bytes=(\d+)-(\d*)$", rng or "")
        if m and size:
            start = int(m.group(1))
            end = min(int(m.group(2)) if m.group(2) else size - 1, size - 1)
            if start > end:
                return self.reply(416, b"", {"Content-Range": f"bytes */{size}"})
            code = 206
        self.send_response(code)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Docker-Content-Digest", digest)
        self.send_header("Content-Length", str(end - start + 1))
        if code == 206:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.end_headers()
        if self.command == "HEAD":
            return
        with open(self.server.store.path(hexd), "rb") as f:
            f.seek(start)
            left = end - start + 1
            while left > 0:
                b = f.read(min(CHUNK, left))
                if not b:
                    break
                self.wfile.write(b)
                left -= len(b)
                if self.server.serve_gate is not None:     # tests: hold a serve in flight
                    self.server.serve_gate.wait(30)

    def miss(self, repo, hexd, digest):
        srv = self.server
        method = self.command
        try:
            # On a miss the upstream GET itself is the authorization: it carries the requester's
            # credentials. HEAD follows redirects too, to learn the size.
            key, c, r, hops = self.upstream(method, self.path, follow=True)
        except (OSError, http.client.HTTPException) as e:
            return self.refuse(502, f"upstream: {e}")
        if not (200 <= r.status < 300):
            r.read()
            srv.up.done(key, c, r)
            self.ev(kind="blob", cache="refused", status=r.status, repo=repo, digest=digest,
                    why="upstream said no")
            return self.relay_status(r)
        length = r.getheader("Content-Length")
        srv.remember_link(self.host, repo, hexd)
        srv.remember_authz(self.host, repo, self.headers.get("Authorization"))
        if method == "HEAD":
            r.read()
            srv.up.done(key, c, r)
            self.ev(kind="blob", cache="miss-head", status=200, repo=repo, digest=digest)
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Docker-Content-Digest", digest)
            if length:
                self.send_header("Content-Length", length)
            self.end_headers()
            return
        srv.count("upstream_get")
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Docker-Content-Digest", digest)
        chunked = length is None
        if chunked:
            self.send_header("Transfer-Encoding", "chunked")
        else:
            self.send_header("Content-Length", length)
        self.end_headers()
        h = hashlib.sha256()
        f, tmp = srv.store.new_tmp()
        size, held, ok = 0, None, False
        try:
            while True:
                b = r.read(CHUNK)
                if not b:
                    break
                h.update(b)
                f.write(b)
                size += len(b)
                if held is not None:
                    self.send_chunk(held, chunked)
                held = b
            f.close()
            ok = h.hexdigest() == hexd and (length is None or int(length) == size)
            if not ok:
                self.ev(kind="blob", cache="corrupt", status=200, repo=repo, digest=digest,
                        got="sha256:" + h.hexdigest(), size=size)
                srv.count("corrupt")
                # Do not send the held-back chunk: the client sees a short body and fails.
                self.close_connection = True
                try:
                    self.request.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
                return
            stored = srv.store.commit(hexd, tmp, size)
            tmp = None
            if held is not None:
                self.send_chunk(held, chunked)
            if chunked:
                self.wfile.write(b"0\r\n\r\n")
            self.ev(kind="blob", cache="miss", status=200, repo=repo, digest=digest, size=size,
                    stored=stored, redirects=hops)
        finally:
            srv.up.done(key, c, r)
            if not f.closed:
                f.close()
            if tmp and os.path.exists(tmp):
                os.unlink(tmp)

    def send_chunk(self, b, chunked):
        if chunked:
            self.wfile.write(b"%x\r\n%s\r\n" % (len(b), b))
        else:
            self.wfile.write(b)


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, cfg):
        host, port = cfg.get("listen", "0.0.0.0:443").rsplit(":", 1)
        self.wires = []
        hosts = set()
        for w in cfg["wires"]:
            self.wires.append({"name": w.get("name", w["net"]), "net": ipaddress.ip_network(w["net"]),
                               "hosts": {h.lower() for h in w["hosts"]}})
            hosts |= {h.lower() for h in w["hosts"]}
        self.certs = Certs(cfg["ca_dir"], cfg.get("cert_dir") or os.path.join(cfg["store"], "certs"), hosts)
        self.store = Store(os.path.join(cfg["store"], "blobs"), int(cfg.get("cap_bytes", 10 << 30)))
        self.up = Upstreams(cfg.get("upstreams"), cfg.get("upstream_ca"))
        self.serve_gate = None   # tests only: a threading.Event that store reads wait on
        # auth_ttl > 0: skip the per-blob HEAD when, within the TTL, the same Authorization was
        # accepted upstream for the same (registry, repo), AND the digest is known to belong to
        # that repo (a "link", learned from an upstream 2xx/3xx for that repo and digest).
        # Both are needed: a token for a public repo plus a private digest must still be checked.
        self.auth_ttl = float(cfg.get("auth_ttl", 0))
        self.authz = {}
        self.links_path = os.path.join(cfg["store"], "links.jsonl")
        self.links = set()
        if os.path.exists(self.links_path):
            with open(self.links_path) as f:
                for line in f:
                    self.links.add(tuple(json.loads(line)))
        self.llock = threading.Lock()
        self.counters = {}
        self.clock = threading.Lock()
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        ctx.sni_callback = self._sni
        self.tls_ctx = ctx
        super().__init__((host, int(port)), Handler)

    def _sni(self, sock, name, _ctx):
        c = self.certs.context((name or "").lower())
        if c is None:
            return ssl.ALERT_DESCRIPTION_UNRECOGNIZED_NAME
        sock.context = c
        sock.sni_name = name.lower()
        return None

    @staticmethod
    def _cred(auth):
        return hashlib.sha256((auth or "").encode()).hexdigest()

    def remember_authz(self, host, repo, auth):
        if self.auth_ttl > 0:
            with self.llock:
                self.authz[(host, repo, self._cred(auth))] = time.time() + self.auth_ttl

    def remember_link(self, host, repo, hexd):
        k = (host, repo, hexd)
        with self.llock:
            if k in self.links:
                return
            self.links.add(k)
            with open(self.links_path, "a") as f:
                f.write(json.dumps(list(k)) + "\n")

    def authz_known(self, host, repo, hexd, auth):
        if self.auth_ttl <= 0:
            return False
        with self.llock:
            exp = self.authz.get((host, repo, self._cred(auth)), 0)
            return exp > time.time() and (host, repo, hexd) in self.links

    def handle_error(self, request, client_address):
        e = sys.exc_info()[1]
        log(ev="conn-error", src=client_address[0], error=repr(e))

    def wire_of(self, addr):
        try:
            a = ipaddress.ip_address(addr)
        except ValueError:
            return None
        if a.version == 6 and a.ipv4_mapped:
            a = a.ipv4_mapped
        for w in self.wires:
            if a in w["net"]:
                return w
        return None

    def count(self, k):
        with self.clock:
            self.counters[k] = self.counters.get(k, 0) + 1


def main(argv):
    if len(argv) == 3 and argv[1] == "make-ca":
        make_ca(argv[2])
        return 0
    if len(argv) == 5 and argv[1] == "issue":
        Certs(argv[2], argv[4], [argv[3]]).context(argv[3])
        return 0
    if len(argv) == 3 and argv[1] == "serve":
        with open(argv[2]) as f:
            cfg = json.load(f)
        srv = Server(cfg)
        log(ev="listen", addr=cfg.get("listen"), store=cfg["store"], cap=srv.store.cap,
            blobs=len(srv.store.index))
        srv.serve_forever()
        return 0
    sys.stderr.write(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
