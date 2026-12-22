"""Token server for registry:3 (distribution token auth), for the Docker integration test.

It also fronts the registry: every other path is proxied to REGISTRY, so the registry and its
token endpoint share one origin (https://priv.registry.test and .../token), as on ghcr.io.
registry:3 3.1.5 as a proxy only trusts a token realm on the upstream's own origin (or Docker Hub's
auth.docker.io), so a separate auth host would make the candidate test vacuous.

Stands in for a real registry's auth service (Docker Hub, ghcr): per-repo access.
- library/* and public/*: anonymous pull.
- team-a/*: alice pulls. team-b/*: bob pulls. seed: pull and push on everything.
- Bad Basic credentials: 401. Scopes the user may not have are left out of the token (no error),
  like Docker Hub.
JWTs are RS256, signed with the openssl CLI; the header carries the cert in x5c, and registry:3
trusts it through auth.token.rootcertbundle.

  tokensrv.py init DIR          # DIR/token.key, DIR/token.crt
  tokensrv.py serve DIR PORT ISSUER REGISTRY [TLS_PORT CERT KEY]   # REGISTRY: host:port

GET /token (Docker's classic flow) and POST /token (the OAuth2 password grant containerd uses
when it has credentials; Docker 29 sends it) are both answered.
"""
import base64
import http.server
import json
import re
import secrets
import subprocess
import sys
import time
import urllib.parse

USERS = {"alice": "alice-pw", "bob": "bob-pw", "seed": "seed-pw"}


def b64u(b):
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def allowed(user, repo, actions):
    if user == "seed":
        return actions
    if repo.startswith(("library/", "public/")) or (user == "alice" and repo.startswith("team-a/")) \
            or (user == "bob" and repo.startswith("team-b/")):
        return [a for a in actions if a == "pull"]
    return []


def main(argv):
    if argv[1] == "init":
        d = argv[2]
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout",
                        f"{d}/token.key", "-out", f"{d}/token.crt", "-days", "30",
                        "-subj", "/CN=token signer"], check=True, capture_output=True)
        return 0
    import http.client
    d, port, issuer, backend = argv[2], int(argv[3]), argv[4], argv[5]
    der = subprocess.run(["openssl", "x509", "-in", f"{d}/token.crt", "-outform", "DER"],
                         check=True, capture_output=True).stdout

    def sign(claims):
        head = b64u(json.dumps({"typ": "JWT", "alg": "RS256",
                                "x5c": [base64.b64encode(der).decode()]}).encode())
        body = b64u(json.dumps(claims).encode())
        sig = subprocess.run(["openssl", "dgst", "-sha256", "-sign", f"{d}/token.key"],
                             input=f"{head}.{body}".encode(), check=True, capture_output=True).stdout
        return f"{head}.{body}.{b64u(sig)}"

    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *a):
            sys.stderr.write("tokensrv " + (fmt % a) + "\n")

        def send(self, code, obj):
            b = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(b)))
            self.end_headers()
            self.wfile.write(b)

        def proxy(self):
            c = http.client.HTTPConnection(backend, timeout=60)
            h = {}
            for k, v in self.headers.items():   # join repeated headers (several Accept lines)
                if k.lower() not in ("host", "connection"):
                    h[k] = h[k] + ", " + v if k in h else v
            n = int(self.headers.get("Content-Length") or 0)
            c.request(self.command, self.path, body=self.rfile.read(n) if n else None, headers=h)
            r = c.getresponse()
            body = r.read()
            self.send_response(r.status)
            for k, v in r.getheaders():
                if k.lower() not in ("connection", "transfer-encoding", "content-length"):
                    self.send_header(k, v)
            if self.command == "HEAD":
                self.send_header("Content-Length", r.getheader("Content-Length", "0"))
            else:
                self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(body)

        def do_HEAD(self):
            self.proxy()

        def do_POST(self):
            u = urllib.parse.urlsplit(self.path)
            if u.path != "/token":
                return self.proxy()
            body = self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode()
            q = urllib.parse.parse_qs(body)
            if q.get("grant_type", [""])[0] != "password":
                return self.send(400, {"error": "unsupported_grant_type"})
            return self.issue(q, q.get("username", [""])[0], q.get("password", [""])[0])

        def do_GET(self):
            u = urllib.parse.urlsplit(self.path)
            if u.path != "/token":
                return self.proxy()
            q = urllib.parse.parse_qs(u.query)
            n = p = None
            a = self.headers.get("Authorization", "")
            if a.startswith("Basic "):
                n, _, p = base64.b64decode(a[6:]).decode().partition(":")
            return self.issue(q, n, p)

        def issue(self, q, n, p):
            user = ""
            if n:
                if USERS.get(n) != p:
                    return self.send(401, {"details": "bad credentials"})
                user = n
            access = []
            for s in " ".join(q.get("scope", [])).split():
                m = re.match(r"^repository:([^:]+):([a-z*,]+)$", s)
                if m:
                    acts = allowed(user, m.group(1), m.group(2).split(","))
                    if acts:
                        access.append({"type": "repository", "name": m.group(1), "actions": acts})
            now = int(time.time())
            tok = sign({"iss": issuer, "sub": user, "aud": q.get("service", [""])[0],
                        "exp": now + 600, "nbf": now - 10, "iat": now, "jti": secrets.token_hex(8),
                        "access": access})
            self.send(200, {"token": tok, "access_token": tok, "expires_in": 600})

    if len(argv) > 8:
        import ssl
        import threading
        t = http.server.ThreadingHTTPServer(("0.0.0.0", int(argv[6])), H)
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(argv[7], argv[8])
        t.socket = ctx.wrap_socket(t.socket, server_side=True)
        threading.Thread(target=t.serve_forever, daemon=True).start()
    http.server.ThreadingHTTPServer(("0.0.0.0", port), H).serve_forever()


if __name__ == "__main__":
    sys.exit(main(sys.argv))
