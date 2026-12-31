#!/usr/bin/env python3
"""A stand-in for vfkit in tests/vfkit_fake.rs: the sockets vfkit binds and what answers on them.

- the control port's socket (virtio-vsock ...,connect): a guest agent that echoes each command
  as its output with exit code 0, and exits the process on "systemctl poweroff" (the guest
  powered off, so vfkit exits)
- the REST socket (--restful-uri unix://...): POST /vm/state with HardStop answers 200 and exits
- the NIC on gvproxy's socket (virtio-net,unixSocketPath=...): the socket must exist; binds its
  own end next to it as vfkit does
- the console (virtio-serial,logFilePath=...): a boot's first line and, at the end, a last one;
  with a file <first disk>.flood, lines without end in between
Prints its arguments on stdout first.
"""
import os
import socket
import struct
import sys
import threading
import time

print(" ".join(sys.argv[1:]), flush=True)
args = sys.argv[1:]
ctl = rest = con = disk = None
own_end = None
for i, a in enumerate(args):
    if a == "--restful-uri":
        rest = args[i + 1][len("unix://"):]
    if a.startswith("virtio-vsock,") and a.endswith(",connect"):
        ctl = dict(kv.split("=", 1) for kv in a.split(",")[1:-1])["socketURL"]
    if a.startswith("virtio-serial,logFilePath="):
        con = os.open(a.split("=", 1)[1], os.O_WRONLY)
    if a.startswith("virtio-blk,path=") and disk is None:
        disk = a.split(",")[1].split("=", 1)[1]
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


def say(b):
    try:
        os.write(con, b)
    except OSError:  # nobody reads any more
        pass


def flood():
    while True:
        say(b"a console without end, " * 1000 + b"\n")


def bye():
    # the process that runs the VM is not vfkit's, and says the last line a moment after vfkit's end
    if con is not None and os.fork() == 0:
        time.sleep(0.3)
        say(b"reboot: Power down\n")
        os._exit(0)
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
        # vfkit's client writes the head and the body in pieces
        req = b""
        while not req.endswith(b"}"):
            x = c.recv(4096)
            if not x:
                break
            req += x
        if b"HardStop" in req:
            c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            c.close()
            bye()
        c.sendall(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
        c.close()


if con is not None:
    say(b"[    0.000000] Booting\n")
    if os.path.exists(disk + ".flood"):
        threading.Thread(target=flood, daemon=True).start()
for path, fn in ((ctl, serve_ctl), (rest, serve_rest)):
    l = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    l.bind(path)
    l.listen(4)
    threading.Thread(target=fn, args=(l,), daemon=True).start()
threading.Event().wait()
