#!/usr/bin/env python3
"""Client probes for the gw rows (accept-gw.ps1), run in the zone VM's containers. Standard library only.

Taken from sekimore/sekimore-gw test/netns/probe.py (Apache-2.0); `keep` is added here. Each prints one line: "ok <detail>" or "fail <detail>", and exits 0 either way (the
caller judges).

  probe.py dns SERVER NAME [--type A|AAAA] [--tcp]   rcode=<n> answers=<ip,...>
  probe.py tls HOST PORT [--sni NAME]                the first line the server sends after the handshake
  probe.py http HOST PORT --host NAME                the body
  probe.py pipeline HOST PORT --host A --host2 B     two keep-alive requests in one write; the
                                                     bodies that came back, and whether it closed
  probe.py raw HOST PORT --data TEXT                 sends TEXT (\\r \\n unescaped); the reply
  probe.py tcp HOST PORT                             the first line the server sends (a banner)
  probe.py talk HOST PORT                            sends an HTTP request; how many bytes came back
  probe.py ports HOST PORT...                        "PORT open|closed|filtered" per port
  probe.py hold HOST PORT --sni NAME --wait FILE     handshake, wait until FILE exists, then echo
  probe.py keep HOST PORT --sni NAME                 one connection: a request, its answer, three
                                                     seconds of waiting, over and over. "open <epoch>" after
                                                     the first answer, "at <epoch>" after each other one, "cut <epoch> <why>" at its end
  probe.py proxy HOST PORT                           an upstream proxy that knows CONNECT only and wants no
                                                     password; a line with the target for each connection
"""

import argparse
import os
import socket
import ssl
import struct
import sys
import threading
import time

TIMEOUT = 3.0


def out(ok, detail):
    print(("ok " if ok else "fail ") + str(detail).replace("\n", " ")[:300])
    return 0


def dns_query(name, qtype):
    q = struct.pack("!HHHHHH", 0x5a5a, 0x0100, 1, 0, 0, 0)
    for label in name.split("."):
        q += bytes([len(label)]) + label.encode()
    return q + b"\0" + struct.pack("!HH", qtype, 1)


def dns_answers(r):
    rcode = r[3] & 0x0F
    an = struct.unpack("!H", r[6:8])[0]
    i = 12
    while r[i] != 0:
        i += 1 + r[i]
    i += 5
    ips = []
    for _ in range(an):
        if r[i] & 0xC0 == 0xC0:
            i += 2
        else:
            while r[i] != 0:
                i += 1 + r[i]
            i += 1
        rtype, _, _, rdlen = struct.unpack("!HHIH", r[i:i + 10])
        i += 10
        if rtype == 1 and rdlen == 4:
            ips.append(socket.inet_ntoa(r[i:i + 4]))
        i += rdlen
    return rcode, ips


def cmd_dns(a):
    qtype = {"A": 1, "AAAA": 28}[a.type]
    q = dns_query(a.name, qtype)
    try:
        if a.tcp:
            s = socket.create_connection((a.server, 53), TIMEOUT)
            s.sendall(struct.pack("!H", len(q)) + q)
            n = struct.unpack("!H", recv_exact(s, 2))[0]
            r = recv_exact(s, n)
        else:
            s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            s.settimeout(a.timeout)
            s.sendto(q, (a.server, 53))
            r, _ = s.recvfrom(4096)
    except (OSError, socket.timeout) as e:
        return out(False, "no answer: %s" % (e or type(e).__name__))
    rcode, ips = dns_answers(r)
    return out(True, "rcode=%d answers=%s" % (rcode, ",".join(ips)))


def cmd_first(a):
    """The first answer at all: which query got it, and when. A new one after 1 s without."""
    t0 = time.monotonic()
    for n in range(1, 16):
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.settimeout(1.0)
        try:
            s.sendto(dns_query(a.name, 1), (a.server, 53))
            rcode, ips = dns_answers(s.recvfrom(4096)[0])
            return out(rcode == 0 and bool(ips), "query %d, %d ms, rcode=%d" % (n, (time.monotonic() - t0) * 1000, rcode))
        except OSError:
            pass
        finally:
            s.close()
    return out(False, "no answer to 15 queries")


def recv_exact(s, n):
    b = b""
    while len(b) < n:
        c = s.recv(n - len(b))
        if not c:
            raise OSError("closed")
        b += c
    return b


def readline(s):
    b = b""
    while not b.endswith(b"\n") and len(b) < 512:
        c = s.recv(1)
        if not c:
            break
        b += c
    return b.decode(errors="replace").strip()


def tls_connect(host, port, sni):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    raw = socket.create_connection((host, port), TIMEOUT)
    raw.settimeout(TIMEOUT)
    return ctx.wrap_socket(raw, server_hostname=sni)


def cmd_tls(a):
    try:
        s = tls_connect(a.host, a.port, a.sni)
        line = readline(s)
    except (OSError, ssl.SSLError, socket.timeout) as e:
        return out(False, type(e).__name__ + ": " + str(e))
    return out(bool(line), line or "no data")


def cmd_http(a):
    try:
        s = socket.create_connection((a.host, a.port), TIMEOUT)
        s.settimeout(TIMEOUT)
        s.sendall(("GET / HTTP/1.1\r\nHost: %s\r\nConnection: close\r\n\r\n" % a.host_header).encode())
        b = b""
        while True:
            c = s.recv(4096)
            if not c:
                break
            b += c
    except (OSError, socket.timeout) as e:
        return out(False, type(e).__name__ + ": " + str(e))
    if b"\r\n\r\n" not in b:
        return out(False, "no response (%d bytes)" % len(b))
    return out(True, b.split(b"\r\n\r\n", 1)[1].decode(errors="replace").strip())


def read_all(s):
    b = b""
    try:
        while True:
            c = s.recv(4096)
            if not c:
                return b, "closed"
            b += c
    except socket.timeout:
        return b, "open"


def cmd_pipeline(a):
    req = "GET / HTTP/1.1\r\nHost: %s\r\n\r\n"
    try:
        s = socket.create_connection((a.host, a.port), TIMEOUT)
        s.settimeout(TIMEOUT)
        s.sendall((req % a.host_header + req % a.host2).encode())
        b, state = read_all(s)
    except OSError as e:
        return out(False, type(e).__name__ + ": " + str(e))
    bodies = [x.decode(errors="replace") for x in b.split(b"\r\n\r\n")[1:]]
    bodies = [x.split("\n")[0] for x in bodies if x]
    return out(bool(bodies), "%s; %s" % (" | ".join(bodies) or "no response", state))


def cmd_raw(a):
    data = a.data.replace("\\r", "\r").replace("\\n", "\n").encode()
    try:
        s = socket.create_connection((a.host, a.port), TIMEOUT)
        s.settimeout(TIMEOUT)
        s.sendall(data)
        b, state = read_all(s)
    except OSError as e:
        return out(False, type(e).__name__ + ": " + str(e))
    if not b:
        return out(False, "no response; %s" % state)
    return out(True, b.split(b"\r\n\r\n", 1)[-1].decode(errors="replace").strip())


def cmd_tcp(a):
    try:
        s = socket.create_connection((a.host, a.port), TIMEOUT)
        s.settimeout(TIMEOUT)
        line = readline(s)
    except (OSError, socket.timeout) as e:
        return out(False, type(e).__name__ + ": " + str(e))
    return out(bool(line), line or "closed without data")


def cmd_talk(a):
    try:
        s = socket.create_connection((a.host, a.port), 2)
    except socket.timeout:
        return out(True, "filtered 0")
    except OSError as e:
        return out(True, "closed 0 (%s)" % e.strerror)
    s.settimeout(2)
    n = 0
    try:
        s.sendall(b"GET /v1/status HTTP/1.0\r\nHost: x\r\n\r\n")
        while True:
            c = s.recv(4096)
            if not c:
                break
            n += len(c)
    except (OSError, socket.timeout):
        pass
    return out(True, "connected %d" % n)


def cmd_ports(a):
    for p in a.ports:
        c = socket.socket()
        c.settimeout(a.timeout)
        try:
            c.connect((a.host, p))
            st = "open"
        except socket.timeout:
            st = "filtered"
        except ConnectionRefusedError:
            st = "closed"
        except OSError as e:
            st = "error:%s" % e.errno
        finally:
            c.close()
        print("%d %s" % (p, st))
    return 0


def cmd_hold(a):
    try:
        s = tls_connect(a.host, a.port, a.sni)
        hello = readline(s)
        print("open " + hello, flush=True)
        end = time.time() + 60
        while not os.path.exists(a.wait) and time.time() < end:
            time.sleep(0.05)
        s.sendall(b"ping\n")
        line = readline(s)
    except (OSError, ssl.SSLError, socket.timeout) as e:
        return out(False, type(e).__name__ + ": " + str(e))
    return out(line == "echo ping", line or "no echo")


def cmd_keep(a):
    n = 0
    try:
        s = tls_connect(a.host, a.port, a.sni)
        s.settimeout(10)
        while True:
            s.sendall(("HEAD / HTTP/1.1\r\nHost: %s\r\nUser-Agent: probe\r\n\r\n" % a.sni).encode())
            b = b""
            while b"\r\n\r\n" not in b:
                c = s.recv(4096)
                if not c:
                    raise OSError("closed")
                b += c
            n += 1
            print("%s %.2f" % ("open" if n == 1 else "at", time.time()), flush=True)
            # nothing is to come now: what does come is the end
            s.settimeout(3)
            try:
                if not s.recv(1):
                    raise OSError("closed while idle")
            except socket.timeout:
                pass
            s.settimeout(10)
    except (OSError, ssl.SSLError) as e:
        print("cut %.2f after %d answers: %s" % (time.time(), n, str(e) or type(e).__name__), flush=True)
    return 0


def cmd_proxy(a):
    def copy(src, dst):
        try:
            while True:
                b = src.recv(65536)
                if not b:
                    break
                dst.sendall(b)
        except OSError:
            pass
        for s in (src, dst):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def serve(c):
        try:
            c.settimeout(10)
            head = b""
            while not head.endswith(b"\r\n\r\n") and len(head) < 8192:
                b = c.recv(1)
                if not b:
                    return
                head += b
            words = head.split(b"\r\n")[0].decode(errors="replace").split(" ")
            print(" ".join(words[:2]), flush=True)
            if words[0] != "CONNECT":
                c.sendall(b"HTTP/1.1 405 no\r\nContent-Length: 0\r\n\r\n")
                return
            host, port = words[1].rsplit(":", 1)
            try:
                u = socket.create_connection((host, int(port)), 10)
            except OSError:
                c.sendall(b"HTTP/1.1 503 no\r\nContent-Length: 0\r\n\r\n")
                return
            c.sendall(b"HTTP/1.1 200 ok\r\n\r\n")
            for s in (c, u):
                s.settimeout(None)
            t = threading.Thread(target=copy, args=(u, c), daemon=True)
            t.start()
            copy(c, u)
            t.join()
            u.close()
        except (OSError, ValueError, IndexError):
            pass
        finally:
            c.close()

    s = socket.create_server((a.host, a.port), backlog=64)
    while True:
        threading.Thread(target=serve, args=(s.accept()[0],), daemon=True).start()


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    d = sub.add_parser("dns")
    d.add_argument("server")
    d.add_argument("name")
    d.add_argument("--type", default="A")
    d.add_argument("--tcp", action="store_true")
    d.add_argument("--timeout", type=float, default=TIMEOUT)
    f = sub.add_parser("first")
    f.add_argument("server")
    f.add_argument("name")
    for n in ("tls", "http", "tcp", "talk", "hold", "keep", "pipeline", "raw", "proxy"):
        p = sub.add_parser(n)
        p.add_argument("host")
        p.add_argument("port", type=int)
        p.add_argument("--sni")
        p.add_argument("--host", dest="host_header")
        p.add_argument("--host2")
        p.add_argument("--data")
        p.add_argument("--wait")
    p = sub.add_parser("ports")
    p.add_argument("host")
    p.add_argument("ports", type=int, nargs="+")
    p.add_argument("--timeout", type=float, default=1.5)
    a = ap.parse_args()
    return globals()["cmd_" + a.cmd](a)


if __name__ == "__main__":
    sys.exit(main())
