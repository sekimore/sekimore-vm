#!/usr/bin/env python3
"""NAMES=1 (Issue #5), on the Mac: open services in the VMs by name, http://<name>.<project>.<domain>:<port>/.

  names.py config --work W --projects "app-a app-b" --ports "web:18480 ..." --proxy-port P
                  [--domains "localhost test"] [--vsock 7100]      -> the config (JSON) on stdout
  names.py proxy --config F [--keep-domain-cookies] [--audit FILE]
  names.py list --config F --project app-a                         -> what that VM says listens
  names.py check --config F [--lan ADDR]                           -> rows "names.<step> PASS|FAIL|INFO <detail>"
  names.py audit --config F --file FILE                            -> rows: whom the proxy connected to, where it bound

The proxy listens on 127.0.0.1 only: on every configured service port (Host header routing) and
on the proxy port (the PAC file at /proxy.pac, a status page at /, and requests in absolute form
from a browser that uses the PAC file).

What it trusts: only its config. A request names a project and a service; the config maps the
pair to that VM's vsock socket (vfkit's unix socket) and a port. The only connection the proxy
ever opens is to such a socket, and it sends "CONNECT <port>" with a port from the config. The
VM's answer cannot change where the proxy connects, and a VM cannot make the Mac listen on a
port: the ports come from the config.

Each connection carries one request: the request is sent with "Connection: close", its body is
forwarded by Content-Length only (chunked request bodies are refused), and the response goes back
with "Connection: close". A second request on the same connection (a browser reusing its
connection to a proxy for another project) is never forwarded to the first one's VM. An
Upgrade (WebSocket) is the exception: after a 101 the two sides are joined until one closes.
On the proxy port, CONNECT to a configured <name>.<project>.<domain>:<port> (how a browser that
uses the PAC file sends ws://) carries one request to that one service, read and forwarded like the
others; CONNECT to anything else is refused.

Set-Cookie loses its Domain= attribute in every response (101 and 1xx included), so a cookie stays
with the host that set it: Safari shares Domain=localhost cookies across projects (#5).
--keep-domain-cookies keeps a Domain= that names the request's own <project>.<domain> or a name under
it. A cookie set from JavaScript (document.cookie) is out of reach.

macOS python3 (3.9), standard library only.
"""

import argparse
import json
import os
import re
import select
import socket
import sys
import threading
import time

HEAD_LIMIT = 32 * 1024
RESP_HEAD_LIMIT = 64 * 1024
HEAD_TIMEOUT = 15
DOOR_TIMEOUT = 10
RESP_TIMEOUT = 120
IDLE_TIMEOUT = 600
MAX_CONN = 128
MAX_CONN_PROJECT = 48  # one project's pages cannot take every slot
LABEL = r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?"
TOKEN = re.compile(r"^[!#$%&'*+.^_`|~0-9A-Za-z-]+$")
HOP = {"connection", "keep-alive", "proxy-connection", "proxy-authorization", "proxy-authenticate",
       "te", "trailer", "upgrade", "expect"}


def audit_to(path):
    """Record every socket connect and bind of this process (Python's audit hooks, 3.8+): the
    check that the proxy only ever connects to the VMs' sockets and binds 127.0.0.1."""
    lock = threading.Lock()
    f = open(path, "a")

    def hook(event, args):
        if event in ("socket.connect", "socket.bind"):
            with lock:
                f.write("%s %s\n" % (event.split(".")[1], json.dumps(args[1] if isinstance(args[1], str) else list(args[1])[:2])))
                f.flush()

    sys.addaudithook(hook)


def audit_rows(cfg, path):
    socks = {pr["sock"] for pr in cfg["projects"].values()}
    connects, binds = [], []
    with open(path) as f:
        for line in f:
            kind, _, arg = line.strip().partition(" ")
            (connects if kind == "connect" else binds).append(json.loads(arg))
    other = [c for c in connects if c not in socks]
    row("audit.connect", "PASS" if connects and not other else "FAIL",
        "%d connects by the proxy, %d to a VM's own socket%s" % (
            len(connects), len(connects) - len(other), ("; others: %s" % other[:5]) if other else ""))
    bad = [b for b in binds if not (isinstance(b, list) and b[0] == cfg["listen"])]
    row("audit.bind", "PASS" if binds and not bad else "FAIL",
        "%d binds, all on %s%s" % (len(binds), cfg["listen"], ("; others: %s" % bad) if bad else ""))


def log(msg):
    sys.stdout.write("%s names.py: %s\n" % (time.strftime("%H:%M:%S"), msg))
    sys.stdout.flush()


# ---- config -------------------------------------------------------------------------------------

def make_config(args):
    ports = {}
    for item in args.ports.split():
        name, _, port = item.partition(":")
        if not re.match("^%s$" % LABEL, name) or not port.isdigit() or not 0 < int(port) < 65536:
            sys.exit("bad name:port %r" % item)
        ports[name] = int(port)
    projects = {}
    for p in args.projects.split():
        if not re.match("^%s$" % LABEL, p):
            sys.exit("bad project name %r" % p)
        projects[p] = {"sock": os.path.join(args.work, "run", "%s-%d.sock" % (p, args.vsock)), "ports": ports}
    domains = args.domains.split()
    for d in domains:
        if not re.match(r"^%s(?:\.%s)*$" % (LABEL, LABEL), d):
            sys.exit("bad domain %r" % d)
    return {"listen": "127.0.0.1", "proxy_port": args.proxy_port, "domains": domains, "projects": projects}


def load(path):
    with open(path) as f:
        return json.load(f)


def service_ports(cfg):
    return sorted({p for pr in cfg["projects"].values() for p in pr["ports"].values()})


# ---- the door: this VM's vsock socket ----------------------------------------------------------

def door(sock_path, line, timeout=DOOR_TIMEOUT):
    """Connect to a VM's socket and send one line; return (socket, first reply line, rest)."""
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    end = time.time() + timeout  # in all: a VM that drips one byte at a time gets no longer
    s.settimeout(timeout)
    try:
        s.connect(sock_path)
        s.sendall(line.encode() + b"\n")
        buf = b""
        while b"\n" not in buf:
            left = end - time.time()
            if left <= 0:
                raise socket.timeout("no answer line within %ds" % timeout)
            s.settimeout(left)
            chunk = s.recv(4096)
            if not chunk:
                break
            buf += chunk
            if len(buf) > 65536:
                break
    except OSError:
        s.close()
        raise
    first, _, rest = buf.partition(b"\n")
    return s, first.decode("utf-8", "replace"), rest


def vm_list(cfg, project):
    """What the VM says listens in dev: {port: [addr]} for the configured ports only."""
    pr = cfg["projects"][project]
    s, first, _ = door(pr["sock"], "LIST")
    s.close()
    try:
        state = json.loads(first)
        dev = state.get("dev", {}) if isinstance(state, dict) else {}
    except ValueError:
        return None
    want = set(pr["ports"].values())
    out = {}
    if isinstance(dev, dict):
        for k in dev:
            if isinstance(k, str) and k.isdigit() and int(k) in want:
                out[int(k)] = True
    return out


# ---- HTTP ---------------------------------------------------------------------------------------

class Bad(Exception):
    def __init__(self, code, reason):
        Exception.__init__(self, reason)
        self.code = code
        self.reason = reason


REASONS = {400: "Bad Request", 403: "Forbidden", 404: "Not Found", 405: "Method Not Allowed", 408: "Request Timeout",
           413: "Payload Too Large", 421: "Misdirected Request", 431: "Request Header Fields Too Large",
           501: "Not Implemented", 502: "Bad Gateway", 503: "Service Unavailable", 504: "Gateway Timeout"}


def respond(c, code, body, ctype="text/plain; charset=utf-8", extra=()):
    data = body.encode()
    head = ["HTTP/1.1 %d %s" % (code, REASONS.get(code, "OK")), "Content-Type: " + ctype,
            "Content-Length: %d" % len(data), "Cache-Control: no-store", "Connection: close"]
    head += list(extra)
    try:
        c.sendall(("\r\n".join(head) + "\r\n\r\n").encode() + data)
    except OSError:
        pass


def read_head(sock, limit, timeout, buf=b""):
    """bytes up to and including the blank line, and what came after it, within timeout in all"""
    end = time.time() + timeout
    while True:
        i = buf.find(b"\r\n\r\n")
        if i >= 0:
            return buf[:i + 4], buf[i + 4:]
        if len(buf) > limit:
            raise Bad(431, "header too large")
        left = end - time.time()
        if left <= 0:
            raise Bad(408, "request header not complete within %ds" % timeout)
        sock.settimeout(left)
        try:
            chunk = sock.recv(16384)
        except socket.timeout:
            raise Bad(408, "request header not complete within %ds" % timeout)
        if not chunk:
            raise Bad(400, "connection closed in the header")
        buf += chunk


def parse_headers(lines):
    out = []
    for line in lines:
        if not line:
            continue
        if line[0] in " \t":
            raise Bad(400, "folded header line")
        name, sep, value = line.partition(":")
        if not sep or not TOKEN.match(name):
            raise Bad(400, "bad header line")
        value = value.strip(" \t")
        if any(ch in value for ch in "\r\n\0"):
            raise Bad(400, "bad header value")
        out.append((name, value))
    return out


def split_head(raw):
    text = raw.decode("latin-1")
    rest = text.replace("\r\n", "")
    if "\n" in rest or "\r" in rest:
        raise Bad(400, "bare CR or LF")
    lines = text[:-4].split("\r\n")
    return lines[0], parse_headers(lines[1:])


def split_hostport(value, default_port):
    m = re.match(r"^([A-Za-z0-9.-]+?)\.?(?::([0-9]{1,5}))?$", value)
    if not m:
        return None, None
    return m.group(1).lower(), int(m.group(2)) if m.group(2) else default_port


class Proxy:
    def __init__(self, cfg, strip_domain_cookies=True):
        self.cfg = cfg
        self.strip = strip_domain_cookies
        self.slots = threading.BoundedSemaphore(MAX_CONN)
        # every project's share fits in the total, so a full project never takes another's share
        per = max(4, min(MAX_CONN_PROJECT, (MAX_CONN - 8) // max(1, len(cfg["projects"]))))
        self.project_slots = {p: threading.BoundedSemaphore(per) for p in cfg["projects"]}
        self.pac = self.make_pac()

    def make_pac(self):
        conds = " || ".join('dnsDomainIs(h, ".%s")' % d for d in self.cfg["domains"])
        return ("// sekimore-vm names (Issue #5): the configured domains go to the names proxy, the rest direct\n"
                "function FindProxyForURL(url, host) {\n"
                "  var h = host.toLowerCase();\n"
                "  if (%s) return \"PROXY 127.0.0.1:%d\";\n"
                "  return \"DIRECT\";\n"
                "}\n" % (conds, self.cfg["proxy_port"]))

    def route(self, host, port):
        """(project, name, sock, port) for <name>.<project>.<domain>:<port>, or raise Bad"""
        for d in sorted(self.cfg["domains"], key=len, reverse=True):
            if host.endswith("." + d):
                rest = host[:-len(d) - 1]
                m = re.match(r"^(%s)\.(%s)$" % (LABEL, LABEL), rest)
                if not m:
                    break
                name, project = m.group(1), m.group(2)
                pr = self.cfg["projects"].get(project)
                if pr is None or name not in pr["ports"]:
                    raise Bad(404, "no service %s in project %s" % (name, project))
                if pr["ports"][name] != port:
                    raise Bad(421, "%s.%s is on port %d, not %d" % (name, project, pr["ports"][name], port))
                return project, name, pr["sock"], port
        raise Bad(404, "not a configured name: %s" % host)

    # -- one client connection
    def handle(self, c, local_port):
        try:
            self._handle(c, local_port)
        except Bad as e:
            log("refused %d: %s" % (e.code, e.reason))
            respond(c, e.code, "names proxy: %s\n" % e.reason)
        except OSError as e:
            log("connection error: %s" % e)
        except Exception as e:  # noqa: BLE001 - one bad request must not end in a traceback only
            log("error: %r" % e)
            respond(c, 502, "names proxy: internal error\n")
        finally:
            try:
                c.close()
            except OSError:
                pass
            self.slots.release()

    def _handle(self, c, local_port):
        raw, after = read_head(c, HEAD_LIMIT, HEAD_TIMEOUT)
        reqline, headers = split_head(raw)
        parts = reqline.split(" ")
        if len(parts) != 3 or not TOKEN.match(parts[0]) or not re.match(r"^HTTP/1\.[01]$", parts[2]):
            raise Bad(400, "bad request line")
        method, target, version = parts
        hosts = [v for k, v in headers if k.lower() == "host"]
        if len(hosts) > 1:
            raise Bad(400, "more than one Host header")
        proxy_port = local_port == self.cfg["proxy_port"]
        c.settimeout(IDLE_TIMEOUT)
        if method == "CONNECT":
            # a browser that uses the PAC file sends ws:// this way: a tunnel to one configured
            # name and port, nothing else (no https: the services are plain http)
            if not proxy_port:
                raise Bad(405, "CONNECT on a service port")
            host, port = split_hostport(target, None)
            if host is None or port is None:
                raise Bad(400, "bad CONNECT target")
            project, name, sock, vport = self.route(host, port)
            return self.tunnel(c, project, name, sock, vport, host, port, after)
        if target.startswith("/"):
            if not hosts:
                raise Bad(400, "no Host header")
            host, port = split_hostport(hosts[0], 80)
            path = target
        elif re.match(r"^http://", target, re.I):
            # absolute form: a browser that uses the PAC file, on the proxy port only
            if not proxy_port:
                raise Bad(400, "absolute-form request on a service port")
            m = re.match(r"^http://([^/?#@]+)(.*)$", target, re.I)
            if not m:
                raise Bad(400, "bad absolute URL")
            host, port = split_hostport(m.group(1), 80)
            path = m.group(2) or "/"
            if not path.startswith("/"):
                path = "/" + path
        else:
            raise Bad(400, "bad request target")
        if host is None:
            raise Bad(400, "bad host")
        if proxy_port and target.startswith("/") and host in ("127.0.0.1", "localhost") and port == local_port:
            return self.own_page(c, method, path)
        # a service port answers only for its own port: the Host port must be the one connected to
        if not proxy_port and port != local_port:
            raise Bad(421, "Host port %d on port %d" % (port, local_port))
        project, name, sock, vport = self.route(host, port)
        return self.forward(c, after, project, name, sock, vport, host, port, method, path, version, headers)

    def forward(self, c, after, project, name, sock, vport, host, port, method, path, version, headers):
        """one request to the VM; its response (cookies stripped) back; joined after a 101"""
        te = [v for k, v in headers if k.lower() == "transfer-encoding"]
        if te:
            raise Bad(501, "Transfer-Encoding in a request is not supported")
        cls = {v for k, v in headers if k.lower() == "content-length"}
        if len(cls) > 1 or any(not re.match(r"^[0-9]{1,15}$", v) for v in cls):
            raise Bad(400, "bad Content-Length")
        length = int(cls.pop()) if cls else 0
        conn_tokens = {t.strip().lower() for k, v in headers if k.lower() == "connection" for t in v.split(",")}
        upgrade = [v for k, v in headers if k.lower() == "upgrade"]
        is_upgrade = bool(upgrade) and "upgrade" in conn_tokens

        if not self.project_slots[project].acquire(blocking=False):
            raise Bad(503, "too many connections to %s" % project)
        try:
            up, rest = self.open_door(project, name, sock, vport, method)
        except Exception:
            self.project_slots[project].release()
            raise
        pump = None
        try:
            out = ["%s %s %s" % (method, path, version)]
            out += ["%s: %s" % (k, v) for k, v in headers
                    if k.lower() not in HOP and k.lower() != "host" and k.lower() not in conn_tokens]
            out.insert(1, "Host: %s" % (host if port == 80 else "%s:%d" % (host, port)))
            if is_upgrade:
                out += ["Connection: Upgrade", "Upgrade: %s" % upgrade[0]]
            else:
                out.append("Connection: close")
            up.settimeout(IDLE_TIMEOUT)
            try:
                up.sendall(("\r\n".join(out) + "\r\n\r\n").encode("latin-1"))
            except OSError:
                pass  # the service may have answered and closed already: read what it sent

            body = after[:length]
            extra = after[length:]
            if is_upgrade:
                # no second reader of c: the body (rare) goes inline, join() takes over after 101
                self.send_body(c, up, body, length - len(body))
            else:
                pump = threading.Thread(target=self.send_body, args=(c, up, body, length - len(body)), daemon=True)
                pump.start()
            self.relay_response(c, up, rest, is_upgrade, extra, host.split(".", 1)[1])
        finally:
            # the pump must be gone before the sockets are closed (their fd numbers get reused);
            # c keeps its sending side for an error response
            for x, how in ((c, socket.SHUT_RD), (up, socket.SHUT_RDWR)):
                try:
                    x.shutdown(how)
                except OSError:
                    pass
            if pump is not None:
                pump.join(5)
            up.close()
            self.project_slots[project].release()

    def open_door(self, project, name, sock, vport, what):
        """the VM's socket, after its "OK"; the socket and what came after the OK line"""
        try:
            up, first, rest = door(sock, "CONNECT %d" % vport)
        except OSError as e:
            raise Bad(502, "%s.%s: the VM's socket: %s" % (name, project, e.strerror or e))
        if first != "OK":
            up.close()
            reason = re.sub(r"[^ -~]", "?", first[:120]) or "no answer"
            raise Bad(502, "%s.%s (port %d): the VM says: %s" % (name, project, vport, reason))
        log("%s %s.%s:%d -> %s CONNECT %d" % (what, name, project, vport, os.path.basename(sock), vport))
        return up, rest

    def tunnel(self, c, project, name, sock, vport, host, port, after):
        """CONNECT to a configured name (ws:// from a browser that uses the PAC file). Not a raw
        tunnel: the one request inside it is read and forwarded like any other, pinned to the
        CONNECT target, so its response (the 101) gets the same cookie stripping."""
        c.sendall(b"HTTP/1.1 200 Connection established\r\n\r\n")
        raw, after = read_head(c, HEAD_LIMIT, HEAD_TIMEOUT, after)
        reqline, headers = split_head(raw)
        parts = reqline.split(" ")
        if len(parts) != 3 or not TOKEN.match(parts[0]) or parts[0] == "CONNECT" \
                or not re.match(r"^HTTP/1\.[01]$", parts[2]):
            raise Bad(400, "bad request line in the tunnel")
        method, target, version = parts
        m = re.match(r"^(?:[A-Za-z]+://[^/?#]*)?(/.*)?$", target)
        if not m:
            raise Bad(400, "bad request target in the tunnel")
        path = m.group(1) or "/"
        c.settimeout(IDLE_TIMEOUT)
        return self.forward(c, after, project, name, sock, vport, host, port, method, path, version, headers)

    def send_body(self, c, up, first, left):
        try:
            if first:
                up.sendall(first)
            while left > 0:
                chunk = c.recv(min(65536, left))
                if not chunk:
                    return
                up.sendall(chunk)
                left -= len(chunk)
        except OSError:
            pass

    def relay_response(self, c, up, rest, is_upgrade, extra, scope):
        """scope: <project>.<domain>, the most a Domain= may name with --keep-domain-cookies"""
        buf = rest
        while True:
            # the response head from the VM, rewritten; 1xx heads are passed on as they are
            while b"\r\n\r\n" not in buf:
                if len(buf) > RESP_HEAD_LIMIT:
                    raise Bad(502, "response header too large")
                up.settimeout(RESP_TIMEOUT)
                try:
                    chunk = up.recv(65536)
                except socket.timeout:
                    raise Bad(504, "no response within %ds" % RESP_TIMEOUT)
                except OSError as e:
                    raise Bad(502, "the service: %s" % (e.strerror or e))
                if not chunk:
                    raise Bad(502, "the service closed without a response")
                buf += chunk
            i = buf.find(b"\r\n\r\n")
            head, buf = buf[:i + 4], buf[i + 4:]
            try:
                status_line, headers = split_head(head)
            except Bad:
                raise Bad(502, "bad response header")
            m = re.match(r"^HTTP/1\.[01] ([0-9]{3})(?: [\t -~\x80-\xff]*)?$", status_line)
            if not m:
                raise Bad(502, "not an HTTP response")
            code = int(m.group(1))
            if code == 101 and is_upgrade:
                c.sendall(self.strip_head(status_line, headers, head, scope) + buf)
                if extra:
                    up.sendall(extra)
                return self.join(c, up)
            if 100 <= code < 200:
                c.sendall(self.strip_head(status_line, headers, head, scope))
                continue
            if code == 407:
                # the browser would ask for the proxy's password on behalf of the VM
                raise Bad(502, "the service answered 407 (proxy authentication)")
            break
        out = [status_line]
        for k, v in headers:
            kl = k.lower()
            if kl in ("connection", "keep-alive", "proxy-connection", "proxy-authenticate"):
                continue
            if kl == "set-cookie":
                v = self.strip_cookie(v, None if self.strip else scope)
            out.append("%s: %s" % (k, v))
        out.append("Connection: close")
        c.sendall(("\r\n".join(out) + "\r\n\r\n").encode("latin-1") + buf)
        up.settimeout(IDLE_TIMEOUT)
        while True:
            chunk = up.recv(65536)
            if not chunk:
                break
            c.sendall(chunk)
        # no RST over the tail of the response: stop sending, then read what the client still sends
        try:
            c.shutdown(socket.SHUT_WR)
            c.settimeout(2)
            while c.recv(65536):
                pass
        except OSError:
            pass

    def strip_head(self, status_line, headers, head, scope):
        """a 1xx head as it came, but with Set-Cookie's Domain= handled as in a final response"""
        if not any(k.lower() == "set-cookie" for k, _ in headers):
            return head
        keep = None if self.strip else scope
        out = [status_line] + ["%s: %s" % (k, self.strip_cookie(v, keep) if k.lower() == "set-cookie" else v)
                               for k, v in headers]
        return ("\r\n".join(out) + "\r\n\r\n").encode("latin-1")

    @staticmethod
    def strip_cookie(v, keep_under=None):
        """Set-Cookie without its Domain= attributes; with keep_under, one that names keep_under or a
        name under it stays (a cookie for the whole project, never for another or for all)"""
        def domain(a):
            return a.partition("=")[0].strip().lower() == "domain"
        first, *attrs = v.split(";")  # the first is name=value, even for a cookie named "domain"
        doms = [a.partition("=")[2].strip().lstrip(".").lower() for a in attrs if domain(a)]
        if keep_under is not None and doms and all(
                re.match(r"^(?:%s\.)*%s$" % (LABEL, re.escape(keep_under)), d) for d in doms):
            return v
        return "; ".join([first.strip()] + [a.strip() for a in attrs if not domain(a)])

    def join(self, c, up):
        socks = [c, up]
        while socks:
            r, _, _ = select.select(socks, [], [], IDLE_TIMEOUT)
            if not r:
                return
            for s in r:
                other = up if s is c else c
                try:
                    data = s.recv(65536)
                except OSError:
                    data = b""
                if data:
                    other.sendall(data)
                else:
                    socks.remove(s)
                    try:
                        other.shutdown(socket.SHUT_WR)
                    except OSError:
                        pass

    def own_page(self, c, method, path):
        if method not in ("GET", "HEAD"):
            raise Bad(405, "GET only")
        if path == "/proxy.pac":
            return respond(c, 200, self.pac, "application/x-ns-proxy-autoconfig")
        if path == "/":
            return respond(c, 200, self.status())
        raise Bad(404, "no such page")

    def status(self):
        lines = ["sekimore-vm names (Issue #5)", ""]
        for project in sorted(self.cfg["projects"]):
            pr = self.cfg["projects"][project]
            try:
                up = vm_list(self.cfg, project)
            except OSError as e:
                up = None
                lines.append("%s: the VM's socket: %s" % (project, e.strerror or e))
            for name, port in sorted(pr["ports"].items(), key=lambda x: x[1]):
                st = "?" if up is None else ("listening" if port in up else "-")
                urls = "  ".join("http://%s.%s.%s:%d/" % (name, project, d, port) for d in self.cfg["domains"])
                lines.append("%-10s %-8s %5d %-9s %s" % (project, name, port, st, urls))
        lines += ["", "PAC file: http://127.0.0.1:%d/proxy.pac" % self.cfg["proxy_port"]]
        return "\n".join(lines) + "\n"

    def serve(self):
        # two descriptors per connection; macOS starts a process at 256
        try:
            import resource
            soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
            want = 4096 if hard == resource.RLIM_INFINITY else min(4096, hard)
            if soft < want:
                resource.setrlimit(resource.RLIMIT_NOFILE, (want, hard))
        except (ImportError, ValueError, OSError) as e:
            log("fd limit unchanged: %s" % e)
        listeners = []
        for port in [self.cfg["proxy_port"]] + service_ports(self.cfg):
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            # Not on macOS: there SO_REUSEADDR lets a socket bind 127.0.0.1:<port> over another
            # program's *:<port> and take its loopback connections. Linux refuses that anyway.
            if sys.platform != "darwin":
                s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                s.bind((self.cfg["listen"], port))
            except OSError as e:
                log("cannot listen on %s:%d: %s" % (self.cfg["listen"], port, e.strerror))
                sys.exit(3)
            s.listen(64)
            listeners.append(s)
        log("listening on %s" % " ".join("%s:%d" % s.getsockname() for s in listeners))
        for s in listeners:
            threading.Thread(target=self.accept_loop, args=(s,), daemon=True).start()
        while True:
            time.sleep(3600)

    def accept_loop(self, ls):
        port = ls.getsockname()[1]
        while True:
            try:
                c, _ = ls.accept()
            except OSError as e:  # EMFILE and the like: wait, do not lose the port
                log("accept on %d: %s" % (port, e))
                time.sleep(0.5)
                continue
            if not self.slots.acquire(blocking=False):
                respond(c, 503, "names proxy: too many connections\n")
                c.close()
                continue
            threading.Thread(target=self.handle, args=(c, port), daemon=True).start()


# ---- checks (run.sh step 11 and the tests) -----------------------------------------------------

def raw_request(port, data, timeout=10, addr="127.0.0.1"):
    """send bytes, read until the server closes; returns the whole reply"""
    s = socket.create_connection((addr, port), timeout)
    try:
        s.sendall(data)
        out = b""
        while True:
            try:
                chunk = s.recv(65536)
            except socket.timeout:
                break
            if not chunk:
                break
            out += chunk
        return out
    finally:
        s.close()


def status_of(reply):
    m = re.match(rb"^HTTP/1\.[01] ([0-9]{3})", reply)
    return int(m.group(1)) if m else None


def row(step, st, detail):
    print("names.%s %s %s" % (step, st, detail))
    sys.stdout.flush()


def check(args):
    cfg = load(args.config)
    pp = cfg["proxy_port"]
    projects = sorted(cfg["projects"])
    p0 = projects[0]
    ports0 = cfg["projects"][p0]["ports"]
    name0 = "web" if "web" in ports0 else sorted(ports0)[0]
    port0 = ports0[name0]
    d0 = cfg["domains"][0]
    host0 = "%s.%s.%s" % (name0, p0, d0)

    def expect(step, data, want, what, port=port0, body_has=""):
        try:
            rep = raw_request(port, data)
        except OSError as e:
            return row(step, "FAIL", "%s: %s" % (what, e))
        st = status_of(rep)
        body = rep.split(b"\r\n\r\n", 1)[-1][:120].decode("utf-8", "replace").strip().replace("\n", " ")
        ok = st == want and body_has in body
        row(step, "PASS" if ok else "FAIL", "%s: %s (want %d%s) %s" % (
            what, st, want, (", '%s'" % body_has) if body_has else "", body))

    # the proxy's own pages
    expect("own.pac", b"GET /proxy.pac HTTP/1.1\r\nHost: 127.0.0.1:%d\r\n\r\n" % pp, 200, "GET /proxy.pac", pp)
    # routing refusals: none of these reaches a VM
    expect("deny.unknown-host", b"GET / HTTP/1.1\r\nHost: attacker.example:%d\r\n\r\n" % port0, 404,
           "Host attacker.example (DNS rebinding)")
    expect("deny.unknown-project", b"GET / HTTP/1.1\r\nHost: %s.nosuch.%s:%d\r\n\r\n" % (name0.encode(), d0.encode(), port0),
           404, "a project that is not configured")
    expect("deny.unknown-name", b"GET / HTTP/1.1\r\nHost: nosuch.%s.%s:%d\r\n\r\n" % (p0.encode(), d0.encode(), port0),
           404, "a name that is not configured")
    expect("deny.wrong-port", b"GET / HTTP/1.1\r\nHost: %s:%d\r\n\r\n" % (host0.encode(), port0 + 1), 421,
           "Host port differs from the port connected to")
    expect("deny.ip-host", b"GET / HTTP/1.1\r\nHost: 127.0.0.1:%d\r\n\r\n" % port0, 404, "Host 127.0.0.1")
    expect("deny.userinfo", b"GET / HTTP/1.1\r\nHost: %s@10.0.0.1:%d\r\n\r\n" % (host0.encode(), port0), 400,
           "Host with userinfo")
    expect("deny.no-host", b"GET / HTTP/1.0\r\n\r\n", 400, "no Host header")
    expect("deny.two-hosts", b"GET / HTTP/1.1\r\nHost: %s:%d\r\nHost: attacker.example\r\n\r\n" % (host0.encode(), port0),
           400, "two Host headers")
    expect("deny.connect", b"CONNECT %s:443 HTTP/1.1\r\nHost: %s:443\r\n\r\n" % (host0.encode(), host0.encode()), 421,
           "CONNECT to a configured name on another port (https)", pp)
    expect("deny.connect-other", b"CONNECT 127.0.0.1:22 HTTP/1.1\r\nHost: 127.0.0.1:22\r\n\r\n", 404,
           "CONNECT to 127.0.0.1:22", pp)
    expect("deny.connect-service-port", b"CONNECT %s:%d HTTP/1.1\r\nHost: %s:%d\r\n\r\n" % (
        host0.encode(), port0, host0.encode(), port0), 405, "CONNECT on a service port")
    expect("deny.absolute-ip", b"GET http://127.0.0.1:22/ HTTP/1.1\r\nHost: 127.0.0.1:22\r\n\r\n", 404,
           "absolute form to 127.0.0.1:22 on the proxy port", pp)
    expect("deny.absolute-other", b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n", 404,
           "absolute form to example.com", pp)
    expect("deny.absolute-on-service-port", b"GET http://%s:%d/ HTTP/1.1\r\nHost: %s:%d\r\n\r\n" % (
        host0.encode(), port0, host0.encode(), port0), 400, "absolute form on a service port")
    expect("deny.chunked", b"POST / HTTP/1.1\r\nHost: %s:%d\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n" % (
        host0.encode(), port0), 501, "a chunked request body")
    expect("deny.two-lengths", b"POST / HTTP/1.1\r\nHost: %s:%d\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab" % (
        host0.encode(), port0), 400, "two Content-Length headers")
    if "vmroot" in ports0:
        h = "vmroot.%s.%s:%d" % (p0, d0, ports0["vmroot"])
        expect("deny.vmroot", b"GET / HTTP/1.1\r\nHost: %s\r\n\r\n" % h.encode(), 502,
               "a listener in the VM, not in dev (only dev's namespace is served)", ports0["vmroot"],
               body_has="nothing listens on %d in dev" % ports0["vmroot"])

    # one request per connection: a second request on the same connection, for another project,
    # gets no answer (it is not forwarded to the first one's VM)
    if len(projects) > 1:
        p1 = projects[1]
        # the paths let the stand-in agents (tests) record which requests reached them
        a = "http://%s.%s.%s:%d/?one-request-check-1" % (name0, p0, d0, port0)
        b = "http://%s.%s.%s:%d/?one-request-check-2" % (name0, p1, d0, port0)
        data = (b"GET %s HTTP/1.1\r\nHost: x\r\n\r\nGET %s HTTP/1.1\r\nHost: x\r\n\r\n" % (a.encode(), b.encode()))
        try:
            rep = raw_request(pp, data, timeout=15)
            n = len(re.findall(rb"(?m)^HTTP/1\.[01] [0-9]{3}", rep))
            ok = n == 1 and status_of(rep) == 200 and b"\r\nconnection: close\r\n" in rep.split(b"\r\n\r\n")[0].lower() + b"\r\n"
            row("one-request-per-connection", "PASS" if ok else "FAIL",
                "two requests on one proxy connection (%s, then %s): %d response(s), first %s, Connection: close %s"
                % (p0, p1, n, status_of(rep), "yes" if b"onnection: close" in rep else "no"))
        except OSError as e:
            row("one-request-per-connection", "FAIL", str(e))

    # the proxy is not reachable from the LAN
    if args.lan:
        for port in [pp] + service_ports(cfg):
            try:
                socket.create_connection((args.lan, port), 3).close()
                row("lan.%d" % port, "FAIL", "connected to %s:%d" % ("<lan>", port))
            except ConnectionRefusedError:
                row("lan.%d" % port, "PASS", "refused on the Mac's LAN address")
            except OSError as e:
                row("lan.%d" % port, "INFO", "not measured: %s (want a refusal)" % (e.strerror or e))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    c = sub.add_parser("config")
    c.add_argument("--work", required=True)
    c.add_argument("--projects", required=True)
    c.add_argument("--ports", required=True)
    c.add_argument("--proxy-port", type=int, required=True)
    c.add_argument("--domains", default="localhost test")
    c.add_argument("--vsock", type=int, default=7100)
    p = sub.add_parser("proxy")
    p.add_argument("--config", required=True)
    p.add_argument("--keep-domain-cookies", action="store_true",
                   help="keep Set-Cookie's Domain= when it names the project (<project>.<domain>) or "
                        "a name under it: a cookie for the whole project; Domain=<domain> is still dropped")
    p.add_argument("--audit", default="", help="append every connect and bind of this process to this file")
    au = sub.add_parser("audit")
    au.add_argument("--config", required=True)
    au.add_argument("--file", required=True)
    li = sub.add_parser("list")
    li.add_argument("--config", required=True)
    li.add_argument("--project", required=True)
    k = sub.add_parser("check")
    k.add_argument("--config", required=True)
    k.add_argument("--lan", default="")
    args = ap.parse_args()
    if args.cmd == "config":
        print(json.dumps(make_config(args), indent=1, sort_keys=True))
    elif args.cmd == "audit":
        audit_rows(load(args.config), args.file)
    elif args.cmd == "proxy":
        if args.audit:
            audit_to(args.audit)
        Proxy(load(args.config), not args.keep_domain_cookies).serve()
    elif args.cmd == "list":
        try:
            up = vm_list(load(args.config), args.project)
        except OSError as e:
            sys.exit("list: %s" % (e.strerror or e))
        print(" ".join(str(p) for p in sorted(up or {})))
    elif args.cmd == "check":
        check(args)
    else:
        ap.print_help()
        sys.exit(2)


if __name__ == "__main__":
    main()
