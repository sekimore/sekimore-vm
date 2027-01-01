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
- save and restore (vfkit-suspend.patch): POST /vm/save {"path": P} writes P (the boot's id) and
  exits as after a stop; with a file <first disk>.nosave it answers 500 and runs on.
  --restore-from P takes the boot's id from P instead of making one, and needs --machine-id's file
  (made when missing at a boot); a P that is not a save makes it exit 1. The control command
  "boot-id" answers the id
Prints its arguments on stdout first.
"""
import json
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
machine_id = restore_from = None
for i, a in enumerate(args):
    if a == "--machine-id":
        machine_id = args[i + 1]
    if a == "--restore-from":
        restore_from = args[i + 1]
boot_id = os.urandom(8).hex()
if restore_from:
    if not machine_id or not os.path.exists(machine_id):
        sys.exit("--restore-from needs the --machine-id file of the saved VM")
    try:
        with open(restore_from, "rb") as f:
            saved = f.read()
    except OSError as e:
        sys.exit("restore from %s: %s" % (restore_from, e))
    if not saved.startswith(b"saved:"):
        sys.exit("restore from %s: not a saved state" % restore_from)
    boot_id = saved[len(b"saved:"):].decode()
    print("restored " + boot_id, flush=True)
elif machine_id and not os.path.exists(machine_id):
    with open(machine_id, "wb") as f:
        f.write(os.urandom(16))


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
            out = boot_id.encode() if cmd == b"boot-id" else cmd
            c.sendall(b"o" + struct.pack(">I", len(out)) + out + b"x" + struct.pack(">Ii", 4, 0))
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
        if req.startswith(b"POST /vm/save "):
            path = json.loads(req.split(b"\r\n\r\n", 1)[1])["path"]
            if os.path.exists(disk + ".nosave"):
                body = b'{"error":"save: the test refuses it","resumed":true}'
                c.sendall(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: %d\r\n\r\n%s" % (len(body), body))
                c.close()
                continue
            with open(path, "wb") as f:
                f.write(b"saved:" + boot_id.encode())
            body = b'{"pauseMs":1,"saveMs":2}'
            c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n%s" % (len(body), body))
            c.close()
            time.sleep(0.2)
            bye()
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
