"""A minimal registry client that talks to the cache the way a container engine would.

- Connects to the cache address, from a given source address (= which wire), with SNI = the
  registry host name, verifying the cache CA.
- Handles the 401 -> Bearer token (realm via the cache too) and Basic flows.

CLI (used by the Docker integration test from a container on a wire):
  regclient.py --cache IP --ca CA [--user U --pw P] get HOST PATH     # prints: STATUS SHA256(body)
  regclient.py --cache IP --ca CA [--user U --pw P] pull HOST REPO REF # prints: STATUS NBLOBS
  regclient.py --cache IP --ca CA [--user U --pw P] layers HOST REPO REF # prints: STATUS DIGEST...
  --plain: talk plain HTTP to --cache:--port (a candidate registry), Host header = HOST
"""
import argparse
import base64
import hashlib
import http.client
import json
import re
import socket
import ssl
import sys
import urllib.parse

ACCEPT = ", ".join([
    "application/vnd.oci.image.index.v1+json",
    "application/vnd.oci.image.manifest.v1+json",
    "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.docker.distribution.manifest.v2+json",
])


class Conn(http.client.HTTPSConnection):
    def __init__(self, cache_ip, cache_port, sni, ctx, src=None):
        super().__init__(sni, cache_port, context=ctx, timeout=60)
        self._ip, self._src = cache_ip, src

    def connect(self):
        s = socket.create_connection((self._ip, self.port), self.timeout,
                                     source_address=(self._src, 0) if self._src else None)
        self.sock = self._context.wrap_socket(s, server_hostname=self.host)


class Client:
    def __init__(self, cache_ip, cache_port, cafile, src=None, user=None, pw=None, plain=False):
        self.ip, self.port, self.src, self.plain = cache_ip, cache_port, src, plain
        self.cafile = cafile
        self.ctx = None if plain else ssl.create_default_context(cafile=cafile)
        self.user, self.pw = user, pw
        self.tokens = {}

    def raw(self, host, method, path, headers=None):
        if self.plain:   # a registry spoken to over plain HTTP (the candidates)
            c = http.client.HTTPConnection(self.ip, self.port, timeout=60)
        else:
            c = Conn(self.ip, self.port, host, self.ctx, self.src)
        c.request(method, path, headers={"Host": host, **(headers or {})})
        r = c.getresponse()
        body = r.read()
        c.close()
        return r.status, {k.lower(): v for k, v in r.getheaders()}, body

    def basic(self):
        return "Basic " + base64.b64encode(f"{self.user}:{self.pw}".encode()).decode()

    def get(self, host, path, method="GET", accept=ACCEPT):
        h = {"Accept": accept}
        m = re.match(r"^/v2/(.+)/(manifests|blobs|tags)/", path)
        tkey = (host, m.group(1) if m else path)      # one token per repository, like an engine
        if tkey in self.tokens:
            h["Authorization"] = self.tokens[tkey]
        st, hd, body = self.raw(host, method, path, h)
        if st != 401:
            return st, hd, body
        ch = hd.get("www-authenticate", "")
        if ch.startswith("Basic"):
            if not self.user:
                return st, hd, body
            h["Authorization"] = self.basic()
        elif ch.startswith("Bearer"):
            kv = dict(re.findall(r'(\w+)="([^"]*)"', ch))
            q = {"service": kv.get("service", "")}
            if "scope" in kv:
                q["scope"] = kv["scope"]
            u = urllib.parse.urlsplit(kv["realm"])
            th = {"Authorization": self.basic()} if self.user else {}
            tpath = u.path + "?" + urllib.parse.urlencode(q)
            if self.plain:   # the realm is reached directly (https, verified with --ca)
                tc = http.client.HTTPSConnection(u.hostname, u.port or 443, timeout=60,
                                                 context=ssl.create_default_context(cafile=self.cafile))
                tc.request("GET", tpath, headers=th)
                tr = tc.getresponse()
                tst, tbody = tr.status, tr.read()
            else:
                tst, _, tbody = self.raw(u.hostname, "GET", tpath, th)
            if tst != 200:
                return tst, hd, tbody
            t = json.loads(tbody)
            h["Authorization"] = "Bearer " + (t.get("token") or t.get("access_token"))
        else:
            return st, hd, body
        st, hd, body = self.raw(host, method, path, h)
        if st != 401:
            self.tokens[tkey] = h["Authorization"]
        return st, hd, body

    def pull(self, host, repo, ref):
        """Fetch the manifest and every blob; verify digests. Returns (status, {digest: bytes})."""
        st, hd, man = self.get(host, f"/v2/{repo}/manifests/{ref}")
        if st != 200:
            return st, {}
        m = json.loads(man)
        if "manifests" in m:   # an index: take linux/arm64 if present, else the first
            pick = next((x for x in m["manifests"] if x.get("platform", {}).get("architecture") == "arm64"),
                        m["manifests"][0])
            return self.pull(host, repo, pick["digest"])
        out = {}
        for d in [m["config"]["digest"]] + [x["digest"] for x in m["layers"]]:
            st, _, b = self.get(host, f"/v2/{repo}/blobs/{d}", accept="*/*")
            if st != 200:
                return st, out
            if "sha256:" + hashlib.sha256(b).hexdigest() != d:
                return -1, out
            out[d] = b
        return 200, out


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--cache", required=True)
    p.add_argument("--port", type=int, default=443)
    p.add_argument("--ca")
    p.add_argument("--user")
    p.add_argument("--pw")
    p.add_argument("--plain", action="store_true")
    p.add_argument("cmd", choices=["get", "pull", "layers"])
    p.add_argument("args", nargs="+")
    a = p.parse_args()
    c = Client(a.cache, a.port, a.ca, user=a.user, pw=a.pw, plain=a.plain)
    try:
        if a.cmd == "get":
            st, _, body = c.get(a.args[0], a.args[1], accept="*/*")
            print(st, hashlib.sha256(body).hexdigest())
        elif a.cmd == "pull":
            st, blobs = c.pull(*a.args)
            print(st, len(blobs))
        else:
            host, repo, ref = a.args
            st, _, man = c.get(host, f"/v2/{repo}/manifests/{ref}")
            if st != 200:
                print(st)
                return 0
            m = json.loads(man)
            if "manifests" in m:
                d = next((x for x in m["manifests"] if x.get("platform", {}).get("architecture") == "arm64"),
                         m["manifests"][0])["digest"]
                st, _, man = c.get(host, f"/v2/{repo}/manifests/{d}")
                m = json.loads(man)
            print(st, *[x["digest"] for x in m["layers"]])
    except (OSError, http.client.HTTPException) as e:
        print("ERR", type(e).__name__, e)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
