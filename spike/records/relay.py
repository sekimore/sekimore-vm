#!/usr/bin/env python3
"""The host's part (Issue #40): carries each zone VM's records to the gw VM's record store.

On a Mac, vz gives the host one Unix socket per vsock port per VM, so the host knows which zone VM
a connection came from without asking it. The host opens its own connection to the gw VM, says
which zone this is (the hello line), then copies bytes both ways. The zone VM cannot name another
zone: the hello is the host's, and the store ignores any later hello.

Here each zone VM's socket is a Unix socket mounted only into that zone VM's stand-in.

  python3 relay.py --gw GW_SOCK --zone ZONE:PROJECT:SOCK [--zone ...]
"""
import argparse
import json
import os
import socket
import sys
import threading


def _pipe(src, dst):
    try:
        while True:
            b = src.recv(65536)
            if not b:
                break
            dst.sendall(b)
    except OSError:
        pass
    finally:
        for s in (src, dst):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass


def handle(gw_sock, zone, project, conn):
    gw = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        gw.connect(gw_sock)
    except OSError:
        conn.close()            # the gw VM is down: the zone VM keeps its records and retries
        return
    gw.sendall((json.dumps({"hello": {"zone": zone, "project": project}}) + "\n").encode())
    t = threading.Thread(target=_pipe, args=(gw, conn), daemon=True)
    t.start()
    _pipe(conn, gw)
    t.join()
    gw.close()
    conn.close()


def listen(gw_sock, zone, project, path):
    if os.path.exists(path):
        os.unlink(path)
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.bind(path)
    os.chmod(path, 0o666)       # the zone VM's stand-in runs as another uid; vz's socket is the host's
    s.listen(4)
    while True:
        c, _ = s.accept()
        threading.Thread(target=handle, args=(gw_sock, zone, project, c), daemon=True).start()


def main(argv=None):
    ap = argparse.ArgumentParser(prog="relay.py")
    ap.add_argument("--gw", required=True)
    ap.add_argument("--zone", action="append", required=True, help="ZONE:PROJECT:SOCK")
    a = ap.parse_args(argv)
    ts = []
    for spec in a.zone:
        zone, project, path = spec.split(":", 2)
        t = threading.Thread(target=listen, args=(a.gw, zone, project, path), daemon=True)
        t.start()
        ts.append(t)
    print("relay: up", file=sys.stderr, flush=True)
    for t in ts:
        t.join()


if __name__ == "__main__":
    sys.exit(main())
