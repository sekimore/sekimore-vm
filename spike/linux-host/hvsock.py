#!/usr/bin/env python3
"""The host's side of a VM's vsock (Issue #39): the "hybrid vsock" convention of cloud-hypervisor,
Firecracker and vhost-device-vsock (the same one OpenVMM uses on Windows).

- Host to guest: connect to the VM's unix socket, send "CONNECT <port>\\n", read "OK <n>\\n", then
  the stream is the guest's listener on <port>. Send nothing before the OK line: vhost-device-vsock
  drops bytes that arrive with the CONNECT line (found here: ssh's banner went missing).
- Guest to host: the VMM connects to "<socket>_<port>"; whoever listens there gets the stream.

    hvsock.py connect <sock> <port>            stdin/stdout to the guest's port (ssh ProxyCommand)
    hvsock.py request <sock> <port> <line>     one line out, one line back (the guest agent)
"""
import os
import selectors
import socket
import sys


def dial(sock, port, timeout=10.0):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(timeout)
    s.connect(sock)
    s.sendall(b"CONNECT %d\n" % port)
    line = b""
    while not line.endswith(b"\n"):
        b = s.recv(1)
        if not b:
            raise OSError("closed before OK (nothing listens on guest port %d?)" % port)
        line += b
        if len(line) > 64:
            raise OSError("no OK line: %r" % line)
    if not line.startswith(b"OK "):
        raise OSError("refused: %r" % line.strip())
    s.settimeout(None)
    return s


def connect(sock, port):
    s = dial(sock, port)
    sel = selectors.DefaultSelector()
    sel.register(0, selectors.EVENT_READ, "in")
    sel.register(s, selectors.EVENT_READ, "vm")
    open_in = True
    while True:
        for key, _ in sel.select():
            if key.data == "in":
                b = os.read(0, 65536)
                if not b:
                    sel.unregister(0)
                    open_in = False
                    s.shutdown(socket.SHUT_WR)
                else:
                    s.sendall(b)
            else:
                b = s.recv(65536)
                if not b:
                    return 0
                os.write(1, b)
        if not open_in and not sel.get_map():
            return 0


def request(sock, port, line, timeout=10.0):
    s = dial(sock, port, timeout)
    s.settimeout(timeout)
    s.sendall(line.encode() + b"\n")
    buf = b""
    while b"\n" not in buf:
        b = s.recv(256)
        if not b:
            break
        buf += b
    s.close()
    return buf.decode(errors="replace").strip()


def main():
    a = sys.argv[1:]
    try:
        if len(a) == 3 and a[0] == "connect":
            return connect(a[1], int(a[2]))
        if len(a) == 4 and a[0] == "request":
            out = request(a[1], int(a[2]), a[3])
            print(out)
            return 0 if out else 1
    except OSError as e:
        print("no answer: %s" % e)
        return 1
    sys.exit(__doc__)


if __name__ == "__main__":
    sys.exit(main())
