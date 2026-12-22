"""A stdlib mock of a registry with a Bearer token flow and a blob CDN, for the unit tests.

From memory, not from a recorded exchange: it imitates Docker Hub / ghcr in the parts the cache
depends on.
- /token?scope=repository:NAME:pull, optional Basic credentials. Grants pull on public repos to
  anyone, on private repos to listed readers; otherwise grants nothing (no error), like Docker Hub.
- /v2/... without a valid token: 401 + WWW-Authenticate: Bearer realm=...,service=...,scope=...
- Blobs are linked per repo: a digest not pushed to that repo is 404 BLOB_UNKNOWN, even if it
  exists in another repo.
- Blob GET and HEAD answer 307 to a CDN host with a signed query; the CDN needs no Authorization.
"""
import hashlib
import hmac
import http.server
import json
import re
import secrets
import threading
import urllib.parse
import base64

MT_MANIFEST = "application/vnd.oci.image.manifest.v1+json"
MT_CONFIG = "application/vnd.oci.image.config.v1+json"
MT_LAYER = "application/vnd.oci.image.layer.v1.tar+gzip"


def sha(b):
    return "sha256:" + hashlib.sha256(b).hexdigest()


class Registry:
    def __init__(self, name, cdn_name):
        self.name = name          # logical host, e.g. reg.test (what the client and the cache see)
        self.cdn_name = cdn_name
        self.users = {"alice": "alice-pw", "bob": "bob-pw"}
        self.repos = {}           # name -> {"public", "readers", "tags", "manifests", "blobs"}
        self.blobs = {}           # digest -> bytes
        self.tokens = {}          # token -> set of repos with pull
        self.key = secrets.token_bytes(16)
        self.corrupt = set()      # digests the CDN serves altered
        self.clean_paths = False  # 301 a path with // to its clean form, before auth
        self.redirect_before_auth = False  # 301 every blob request to the same host, before auth
        self.lock = threading.Lock()
        self.reset_counts()

    def reset_counts(self):
        self.counts = {"blob_get": 0, "blob_head": 0, "cdn_get": 0, "cdn_auth_seen": 0,
                       "manifest_get": 0, "token": 0}

    def inc(self, k):
        with self.lock:
            self.counts[k] += 1

    def repo(self, name, public=False, readers=()):
        r = self.repos.setdefault(name, {"public": public, "readers": set(readers), "tags": {},
                                         "manifests": {}, "blobs": set()})
        return r

    def push_image(self, repo, tag, layers):
        """layers: list of bytes. Returns (manifest digest, [layer digests], config digest)."""
        r = self.repos[repo]
        cfg = json.dumps({"architecture": "arm64", "os": "linux", "tag": tag,
                          "rootfs": {"type": "layers", "diff_ids": [sha(x) for x in layers]}}).encode()
        for b in [cfg] + layers:
            self.blobs[sha(b)] = b
            r["blobs"].add(sha(b))
        man = json.dumps({"schemaVersion": 2, "mediaType": MT_MANIFEST,
                          "config": {"mediaType": MT_CONFIG, "digest": sha(cfg), "size": len(cfg)},
                          "layers": [{"mediaType": MT_LAYER, "digest": sha(x), "size": len(x)}
                                     for x in layers]}).encode()
        d = sha(man)
        r["manifests"][d] = man
        r["tags"][tag] = d
        return d, [sha(x) for x in layers], sha(cfg)


def make_handler(reg, is_cdn):
    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *a):
            pass

        def send(self, code, body=b"", headers=None):
            self.send_response(code)
            for k, v in (headers or {}).items():
                self.send_header(k, v)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(body)

        def err(self, code, ecode, msg, headers=None):
            self.send(code, json.dumps({"errors": [{"code": ecode, "message": msg}]}).encode(),
                      {"Content-Type": "application/json", **(headers or {})})

        def do_GET(self):
            self.route()

        def do_HEAD(self):
            self.route()

        def challenge(self, repo=None):
            h = f'Bearer realm="https://{reg.name}/token",service="{reg.name}"'
            if repo:
                h += f',scope="repository:{repo}:pull"'
            self.err(401, "UNAUTHORIZED", "authentication required", {"WWW-Authenticate": h})

        def granted(self):
            a = self.headers.get("Authorization", "")
            if not a.startswith("Bearer "):
                return None
            return reg.tokens.get(a[7:])

        def route(self):
            u = urllib.parse.urlsplit(self.path)
            q = urllib.parse.parse_qs(u.query)
            if is_cdn:
                return self.cdn(u, q)
            if reg.clean_paths and "//" in u.path:
                return self.send(301, b"", {"Location": re.sub("/+", "/", u.path)})
            if reg.redirect_before_auth and "/blobs/" in u.path:
                return self.send(301, b"", {"Location": u.path + "?signin=1"})
            if u.path == "/token":
                return self.token(q)
            if u.path == "/v2/":
                return self.send(200, b"{}") if self.granted() is not None else self.challenge()
            m = re.match(r"^/v2/(.+)/(manifests|blobs)/([^/]+)$", u.path)
            if not m:
                return self.err(404, "NAME_UNKNOWN", "no route")
            repo, kind, ref = m.groups()
            g = self.granted()
            if g is None or repo not in g:
                return self.challenge(repo)
            r = reg.repos.get(repo)
            if r is None:
                return self.err(404, "NAME_UNKNOWN", repo)
            if kind == "manifests":
                if self.command == "GET":
                    reg.inc("manifest_get")
                d = r["tags"].get(ref, ref)
                if d not in r["manifests"]:
                    return self.err(404, "MANIFEST_UNKNOWN", ref)
                return self.send(200, r["manifests"][d], {"Content-Type": MT_MANIFEST,
                                                          "Docker-Content-Digest": d})
            reg.inc("blob_get" if self.command == "GET" else "blob_head")
            if ref not in r["blobs"]:
                return self.err(404, "BLOB_UNKNOWN", ref)
            hexd = ref.split(":", 1)[1]
            sig = hmac.new(reg.key, hexd.encode(), "sha256").hexdigest()
            self.send(307, b"", {"Location": f"https://{reg.cdn_name}/b/{hexd}?sig={sig}"})

        def token(self, q):
            reg.inc("token")
            user = None
            a = self.headers.get("Authorization", "")
            if a.startswith("Basic "):
                u, _, p = base64.b64decode(a[6:]).decode().partition(":")
                if reg.users.get(u) != p:
                    return self.err(401, "UNAUTHORIZED", "bad credentials")
                user = u
            grant = set()
            for s in q.get("scope", []):
                m = re.match(r"^repository:(.+):([a-z,]+)$", s)
                if not m:
                    continue
                r = reg.repos.get(m.group(1))
                if r and (r["public"] or user in r["readers"]):
                    grant.add(m.group(1))
            t = secrets.token_hex(16)
            reg.tokens[t] = grant
            self.send(200, json.dumps({"token": t, "access_token": t}).encode(),
                      {"Content-Type": "application/json"})

        def cdn(self, u, q):
            if self.headers.get("Authorization"):
                reg.inc("cdn_auth_seen")
            m = re.match(r"^/b/([0-9a-f]{64})$", u.path)
            if not m:
                return self.send(404)
            hexd = m.group(1)
            sig = hmac.new(reg.key, hexd.encode(), "sha256").hexdigest()
            if q.get("sig", [""])[0] != sig:
                return self.send(403, b"bad signature")
            if self.command == "GET":
                reg.inc("cdn_get")
            b = reg.blobs["sha256:" + hexd]
            if "sha256:" + hexd in reg.corrupt:
                b = bytes([b[0] ^ 0xFF]) + b[1:]
            self.send(200, b, {"Content-Type": "application/octet-stream"})

    return H


def start(reg):
    """Start the registry and its CDN on 127.0.0.1; returns (registry port, cdn port, servers)."""
    out = []
    for is_cdn in (False, True):
        s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), make_handler(reg, is_cdn))
        s.daemon_threads = True
        threading.Thread(target=s.serve_forever, daemon=True).start()
        out.append(s)
    return out[0].server_address[1], out[1].server_address[1], out
