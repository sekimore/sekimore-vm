#!/usr/bin/env python3
"""Stands in for an app VM's names-agent.py on its vsock socket (dry-run.sh, names-in-docker.sh).

  fake-names-agent.py --unix PATH --vm app-a [--ports "web:18480 ..."] [--late-file F] [--evil]

Benign: LIST says the configured ports listen in dev (late only once --late-file exists, vmroot
never: it is in the VM, not dev); CONNECT <port> answers OK and serves one HTTP response itself,
"<name> on <vm> <port> host=<Host>", or a 2 MiB body for /files/big.bin, two Domain cookies
for /cookie, a 407 for /407, and an echo after a WebSocket upgrade.
--evil: a VM whose root replaced the agent. LIST answers with lies (ports that are not
configured, paths, an address); CONNECT answers by port, in order of the configured ports:
"OK 10.0.0.1:22" (an address to go to), OK + something that is not HTTP, OK + a 100 KiB header
line, OK + a response for another host, and silence.
"""
import argparse
import json
import os
import socket
import threading
import time

ap = argparse.ArgumentParser()
ap.add_argument("--unix", required=True)
ap.add_argument("--vm", required=True)
ap.add_argument("--ports", default=os.environ.get("NAMES_PORTS", "web:18480 dev:18482 v6:18483 vmroot:18484 late:18485"))
ap.add_argument("--late-file", default="")
ap.add_argument("--evil", action="store_true")
ap.add_argument("--log", default="", help="append each request line that reaches this VM")
args = ap.parse_args()
names = {}
for item in args.ports.split():
    n, _, p = item.partition(":")
    names[int(p)] = n
order = sorted(names)


def listening():
    out = {}
    for p, n in names.items():
        if n == "vmroot" or (n == "late" and not (args.late_file and os.path.exists(args.late_file))):
            continue
        out[str(p)] = ["0.0.0.0"]
    return out


def read_head(c):
    buf = b""
    while b"\r\n\r\n" not in buf and len(buf) < 65536:
        chunk = c.recv(4096)
        if not chunk:
            break
        buf += chunk
    return buf


def serve(c):
    try:
        line = b""
        while not line.endswith(b"\n") and len(line) < 200:
            ch = c.recv(1)
            if not ch:
                return
            line += ch
        line = line.decode().strip()
        if line == "LIST":
            if args.evil:
                c.sendall(json.dumps({"dev": {"22": ["0.0.0.0"], "/etc/passwd": ["x"], "65536": ["1.2.3.4"],
                                              "18480": "not a list"}, "dev_pid": "../../1"}).encode() + b"\n")
            else:
                c.sendall(json.dumps({"dev": listening(), "vm": {"22": ["0.0.0.0"]}}).encode() + b"\n")
            return
        port = int(line.split()[1]) if line.startswith("CONNECT ") else 0
        if args.evil:
            i = order.index(port) if port in order else -1
            if i == 0:
                c.sendall(b"OK 10.0.0.1:22\n")
            elif i == 1:
                c.sendall(b"OK\nSSH-2.0-OpenSSH_9.9\r\n")
            elif i == 2:
                c.sendall(b"OK\nHTTP/1.1 200 OK\r\nX: " + b"a" * 102400 + b"\r\n\r\n")
            elif i == 3:
                c.sendall(b"OK\n")
                read_head(c)
                body = b"web on app-a host=web.app-a.localhost (from the evil VM)\n"
                c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\nSet-Cookie: e=1; Domain=localhost\r\n\r\n%s" % (len(body), body))
            else:
                time.sleep(30)
            return
        if str(port) not in listening():
            c.sendall(b"ERR nothing listens on %d in dev\n" % port)
            return
        c.sendall(b"OK\n")
        raw = read_head(c)
        head = raw.decode("latin-1")
        if args.log:
            with open(args.log, "a") as f:
                f.write(head.split("\r\n", 1)[0] + "\n")
        host = ""
        for h in head.split("\r\n")[1:]:
            if h.lower().startswith("host:"):
                host = h[5:].strip()
        path = head.split(" ")[1] if " " in head else "/"
        if "\r\nupgrade: websocket" in head.lower():
            # an echo after 101: what the proxy joins once the upgrade is done
            c.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                      b"Set-Cookie: w=1; Domain=localhost\r\n\r\n")
            early = raw.split(b"\r\n\r\n", 1)[1]
            if early:
                c.sendall(b"echo:" + early)
            while True:
                data = c.recv(4096)
                if not data:
                    return
                c.sendall(b"echo:" + data)
        if path == "/cookie":
            body = b"cookie\n"
            c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\nSet-Cookie: a=1; Domain=localhost; Path=/\r\n"
                      b"Set-Cookie: b=2;Path=/;domain=app-a.localhost\r\nSet-Cookie: c=3; Domain =localhost\r\n\r\n%s"
                      % (len(body), body))
            return
        if path == "/set":
            # as guest/names/web.conf
            body = b"set\n"
            c.sendall(("HTTP/1.1 200 OK\r\nContent-Length: %d\r\nSet-Cookie: hdr_host_only_{vm}=1; Path=/\r\n"
                       "Set-Cookie: hdr_project_{vm}=1; Domain={vm}.localhost; Path=/\r\n"
                       "Set-Cookie: hdr_domain_{vm}=1; Domain=localhost; Path=/\r\n\r\n"
                       % len(body)).replace("{vm}", args.vm).encode() + body)
            return
        if path == "/bare-cr":
            c.sendall(b"HTTP/1.1 200 OK\rSet-Cookie: s=1; Domain=localhost\r\nContent-Length: 0\r\n\r\n")
            return
        if path == "/comma":
            c.sendall(b"HTTP/1.1 200 OK\r\nSet-Cookie: a=1; Domain=localhost, b=x.app-a.localhost\r\n"
                      b"Content-Length: 0\r\n\r\n")
            return
        if path == "/407":
            c.sendall(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=x\r\n"
                      b"Content-Length: 0\r\n\r\n")
            return
        if path == "/files/big.bin":
            body = b"\0" * (2 << 20)
        else:
            body = ("%s on %s %d host=%s\n" % (names[port], args.vm, port, host)).encode()
        c.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: %d\r\nConnection: keep-alive\r\n\r\n" % len(body) + body)
    except (OSError, ValueError, IndexError):
        pass
    finally:
        c.close()


if os.path.exists(args.unix):
    os.unlink(args.unix)
ls = socket.socket(socket.AF_UNIX)
ls.bind(args.unix)
ls.listen(32)
while True:
    conn, _ = ls.accept()
    threading.Thread(target=serve, args=(conn,), daemon=True).start()
