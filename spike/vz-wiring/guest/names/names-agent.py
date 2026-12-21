#!/usr/bin/env python3
"""NAMES=1 (Issue #5), in the app VM as root: which TCP ports listen, and a door to them.

  names-agent.py watch [--poll S]   poll /proc/<pid>/net/tcp{,6} of the VM (pid 1) and of dev's
                                    network namespace; write the state and first-seen events
  names-agent.py door --vsock PORT  the host's door (--unix PATH in the docker test): one forked
                                    child per connection reads one line
                                    "LIST"          -> the state as one JSON line
                                    "CONNECT <port>" -> "OK" and then the bytes of a TCP
                                                       connection to that port in dev's
                                                       namespace, or "ERR <reason>"

Only dev's namespace is served: the VM's own listeners (sshd, the vsock forwarders, docker-proxy
for dev's 2222) are watched for the record and never connected to. The host does not trust
anything this program says: it sends only a port it was configured with, and only ever talks
to this VM's own vsock socket.

Standard library only (Debian trixie's python3). os.setns is Python 3.12+; older ones use libc.
"""

import argparse
import ctypes
import json
import os
import re
import select
import signal
import socket
import subprocess
import sys
import time

RUN = os.environ.get("NAMES_RUN", "/run/spike-names")
STATE = os.path.join(RUN, "state.json")
EVENTS = os.path.join(RUN, "events.log")
DEV_PID_CMD = os.environ.get("NAMES_DEV_PID_CMD", "docker inspect -f {{.State.Pid}} " + os.environ.get("NAMES_DEV", "dev"))
CLONE_NEWNET = 0x40000000
LISTEN = "0A"


def parse_addr(hexaddr, v6):
    """/proc/net/tcp{,6} local_address: the address as 32-bit words in host byte order."""
    a, p = hexaddr.split(":")
    raw = bytes.fromhex(a)
    if sys.byteorder == "little":
        raw = b"".join(raw[i:i + 4][::-1] for i in range(0, len(raw), 4))
    fam = socket.AF_INET6 if v6 else socket.AF_INET
    return socket.inet_ntop(fam, raw), int(p, 16)


def listeners(pid):
    """{port: [addr, ...]} of the sockets in LISTEN in pid's network namespace, or None."""
    out = {}
    seen_any = False
    for name, v6 in (("tcp", False), ("tcp6", True)):
        try:
            with open("/proc/%s/net/%s" % (pid, name)) as f:
                lines = f.read().splitlines()[1:]
        except OSError:
            continue
        seen_any = True
        for line in lines:
            parts = line.split()
            if len(parts) < 4 or parts[3] != LISTEN:
                continue
            addr, port = parse_addr(parts[1], v6)
            out.setdefault(port, [])
            if addr not in out[port]:
                out[port].append(addr)
    return out if seen_any else None


def netns(pid):
    try:
        return os.readlink("/proc/%s/ns/net" % pid)
    except OSError:
        return None


def find_dev_pid():
    try:
        out = subprocess.run(DEV_PID_CMD, shell=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                             timeout=10).stdout.decode().strip()
    except (OSError, subprocess.SubprocessError):
        return None
    if not out.isdigit() or out == "0":
        return None
    pid = int(out)
    # dev must have a namespace of its own (not the VM's)
    if netns(pid) is None or netns(pid) == netns(1):
        return None
    return pid


def write_atomic(path, data):
    tmp = path + ".tmp"
    with open(tmp, "w") as f:
        f.write(data)
    os.replace(tmp, path)


def watch(args):
    os.makedirs(RUN, exist_ok=True)
    start = time.time()
    t0 = os.times()
    dev_pid = None
    dev_ns = None
    next_lookup = 0.0
    known = {"vm": set(), "dev": set()}
    last_state = None
    polls = 0
    with open(EVENTS, "a") as ev:
        ev.write("start %.3f poll %s\n" % (start, args.poll))
        ev.flush()
        while True:
            now = time.time()
            if dev_pid is None or netns(dev_pid) != dev_ns:
                dev_pid = None
                if now >= next_lookup:
                    dev_pid = find_dev_pid()
                    dev_ns = netns(dev_pid) if dev_pid else None
                    next_lookup = now + 2
            tables = {"vm": listeners(1) or {}, "dev": (listeners(dev_pid) if dev_pid else None) or {}}
            polls += 1
            now = time.time()
            for ns, table in tables.items():
                ports = set(table)
                for p in sorted(ports - known[ns]):
                    ev.write("seen %s %d %.3f %s\n" % (ns, p, now, ",".join(table[p])))
                for p in sorted(known[ns] - ports):
                    ev.write("gone %s %d %.3f\n" % (ns, p, now))
                known[ns] = ports
            ev.flush()
            t = os.times()
            state = {"dev_pid": dev_pid,
                     "vm": {str(p): a for p, a in sorted(tables["vm"].items())},
                     "dev": {str(p): a for p, a in sorted(tables["dev"].items())}}
            body = json.dumps(state, sort_keys=True)
            # the CPU figures change every poll: written with the rest only when that changes,
            # or every 100 polls
            if body != last_state or polls % 100 == 0:
                state.update({"poll": args.poll, "polls": polls, "since": round(start, 3),
                              "cpu": round(t.user + t.system - t0.user - t0.system, 3), "at": round(now, 3)})
                write_atomic(STATE, json.dumps(state, sort_keys=True) + "\n")
                last_state = body
            time.sleep(args.poll)


def setns_net(pid):
    fd = os.open("/proc/%d/ns/net" % pid, os.O_RDONLY)
    try:
        if hasattr(os, "setns"):
            os.setns(fd, CLONE_NEWNET)
        else:
            libc = ctypes.CDLL(None, use_errno=True)
            if libc.setns(fd, CLONE_NEWNET) != 0:
                e = ctypes.get_errno()
                raise OSError(e, os.strerror(e))
    finally:
        os.close(fd)


def read_line(conn, limit, timeout):
    buf = b""
    conn.settimeout(timeout)
    try:
        while b"\n" not in buf:
            if len(buf) > limit:
                return None, b""
            chunk = conn.recv(256)
            if not chunk:
                return None, b""
            buf += chunk
    except OSError:
        return None, b""
    conn.settimeout(None)
    line, rest = buf.split(b"\n", 1)
    return line.decode("ascii", "replace").strip(), rest


def splice(a, b, leftover):
    """a (the host) <-> b (the service). The host's EOF becomes a half close towards the service;
    the service's EOF ends it all (the caller closes the host's connection), so the end of a
    response does not depend on a half close crossing vfkit's vsock socket."""
    if leftover:
        b.sendall(leftover)
    peer = {a: b, b: a}
    open_ = [a, b]
    while open_:
        r, _, _ = select.select(open_, [], [], 600)
        if not r:
            return  # idle for 10 minutes
        for s in r:
            data = s.recv(65536)
            if data:
                peer[s].sendall(data)
            elif s is b:
                return
            else:
                open_.remove(s)
                try:
                    b.shutdown(socket.SHUT_WR)
                except OSError:
                    pass


def serve(conn):
    def reply(text):
        conn.sendall((text + "\n").encode())

    line, rest = read_line(conn, 128, 10)
    if line is None:
        return
    if line == "LIST":
        try:
            with open(STATE) as f:
                reply(f.read().strip())
        except OSError:
            reply("{}")
        return
    m = re.fullmatch(r"CONNECT ([0-9]{1,5})", line)
    if not m or not 0 < int(m.group(1)) < 65536:
        reply("ERR bad request")
        return
    port = int(m.group(1))
    pid = None
    try:
        with open(STATE) as f:
            pid = json.load(f).get("dev_pid")
    except (OSError, ValueError):
        pass
    # a pid from the state file may be stale (dev restarted, the number reused by a VM process)
    if not pid or netns(pid) is None or netns(pid) == netns(1):
        pid = find_dev_pid()
    if not pid:
        reply("ERR dev is not running")
        return
    # fresh, not the watcher's last poll: a listener that just went away is refused here
    table = listeners(pid) or {}
    addrs = table.get(port)
    if not addrs:
        reply("ERR nothing listens on %d in dev" % port)
        return
    # a wildcard or loopback listener is reached on loopback; one bound to one address, there
    order = []
    for a in addrs:
        if a in ("0.0.0.0", "127.0.0.1"):
            order.append(("127.0.0.1", socket.AF_INET))
        elif a in ("::", "::1"):
            order.append(("::1", socket.AF_INET6))
        else:
            order.append((a, socket.AF_INET6 if ":" in a else socket.AF_INET))
    order.sort(key=lambda x: x[1] != socket.AF_INET)
    try:
        setns_net(pid)
    except OSError as e:
        reply("ERR setns: %s" % e.strerror)
        return
    err = "no address"
    for addr, fam in order:
        s = socket.socket(fam, socket.SOCK_STREAM)
        s.settimeout(5)
        try:
            s.connect((addr, port))
        except OSError as e:
            err = "%s: %s" % (addr, e.strerror or e)
            s.close()
            continue
        s.settimeout(None)
        reply("OK")
        try:
            splice(conn, s, rest)
        except OSError:
            pass
        s.close()
        return
    reply("ERR connect %d: %s" % (port, err))


def door(args):
    """Accept the host's connections; each one is served by a forked child (setns is per process)."""
    if args.unix:
        ls = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        if os.path.exists(args.unix):
            os.unlink(args.unix)
        old = os.umask(0o077)
        ls.bind(args.unix)
        os.umask(old)
    else:
        ls = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
        ls.bind((socket.VMADDR_CID_ANY, args.vsock))
    ls.listen(64)
    signal.signal(signal.SIGCHLD, signal.SIG_IGN)  # no zombies
    while True:
        conn, _ = ls.accept()
        try:
            pid = os.fork()
        except OSError:
            conn.close()
            continue
        if pid == 0:
            ls.close()
            try:
                serve(conn)
            except Exception:  # noqa: BLE001 - a child must never go back to the accept loop
                pass
            finally:
                os._exit(0)
        conn.close()


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    w = sub.add_parser("watch")
    w.add_argument("--poll", type=float, default=0.25)
    d = sub.add_parser("door")
    d.add_argument("--vsock", type=int, default=7100)
    d.add_argument("--unix", default="")
    args = ap.parse_args()
    if args.cmd == "watch":
        watch(args)
    elif args.cmd == "door":
        door(args)
    else:
        ap.print_help()
        sys.exit(2)


if __name__ == "__main__":
    main()
