#!/usr/bin/env python3
"""A stand-in for vfkit in tests/vfkit_fake.rs: the sockets vfkit binds and what answers on them.

- the control port's socket (virtio-vsock ...,connect): a guest agent that echoes each command
  as its output with exit code 0, and exits the process on "systemctl poweroff" (the guest
  powered off, so vfkit exits)
- the REST socket (--restful-uri unix://...): POST /vm/state with HardStop answers 200 and exits
- the NIC on gvproxy's socket (virtio-net,unixSocketPath=...): the socket must exist; binds its
  own end next to it as vfkit does
Prints its arguments on stdout first.
"""
import os
import socket
import struct
import sys
import threading

print(" ".join(sys.argv[1:]), flush=True)
args = sys.argv[1:]
ctl = rest = None
own_end = None
for i, a in enumerate(args):
    if a == "--restful-uri":
        rest = args[i + 1][len("unix://"):]
    if a.startswith("virtio-vsock,") and a.endswith(",connect"):
        ctl = dict(kv.split("=", 1) for kv in a.split(",")[1:-1])["socketURL"]
    if a.startswith("virtio-net,unixSocketPath="):
        nat = a.split(",")[1].split("=", 1)[1]
        if not os.path.exists(nat):
            sys.exit("no NAT socket at " + nat)
        own_end = os.path.join(os.path.dirname(nat), "vfkit-%x-1.sock" % os.getpid())
        s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        s.bind(own_end)
if not ctl or not rest:
    sys.exit("missing the control or the REST socket")


def recv_exact(c, n):
    b = b""
    while len(b) < n:
        x = c.recv(n - len(b))
        if not x:
            raise EOFError
        b += x
    return b


def bye():
    for p in (ctl, rest, own_end):
        if p:
            try:
                os.unlink(p)
            except OSError:
                pass
    os._exit(0)


def serve_ctl(l):
    while True:
        c, _ = l.accept()
        try:
            _, n = struct.unpack(">II", recv_exact(c, 8))
            cmd = recv_exact(c, n)
            c.sendall(b"o" + struct.pack(">I", len(cmd)) + cmd + b"x" + struct.pack(">Ii", 4, 0))
            c.close()
            if cmd == b"systemctl poweroff":
                bye()
        except EOFError:
            c.close()


def serve_rest(l):
    while True:
        c, _ = l.accept()
        req = c.recv(4096)
        if b"HardStop" in req:
            c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            c.close()
            bye()
        c.sendall(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
        c.close()


for path, fn in ((ctl, serve_ctl), (rest, serve_rest)):
    l = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    l.bind(path)
    l.listen(4)
    threading.Thread(target=fn, args=(l,), daemon=True).start()
threading.Event().wait()
