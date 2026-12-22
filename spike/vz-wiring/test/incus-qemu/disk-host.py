#!/usr/bin/env python3
"""test/disk-incus-qemu.sh, beside QEMU: answers the VM's requests on the virtio-serial port (a
unix socket here) as the Mac does between DISK=1's steps.

  MEASURE <target>       -> the allocated bytes of that target's disk file (st_blocks * 512)
  GROW <target> <bytes>  -> QMP block_resize of its drive by that many bytes; "ok <new size>"

  disk-host.py --port SOCK --qmp SOCK --file root=F --file blk=F --file nvme=F [--drive blk=ID ...]
"""
import argparse
import json
import os
import socket
import sys
import time


def connect(path, timeout=120):
    end = time.time() + timeout
    while True:
        try:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.connect(path)
            return s
        except OSError:
            if time.time() > end:
                raise
            time.sleep(0.5)


def qmp(path, cmd, args):
    s = connect(path, 10)
    f = s.makefile("rw")
    f.readline()  # greeting
    for c in ({"execute": "qmp_capabilities"}, {"execute": cmd, "arguments": args}):
        f.write(json.dumps(c) + "\n")
        f.flush()
        while True:
            r = json.loads(f.readline())
            if "return" in r or "error" in r:
                break
    s.close()
    return r


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", required=True)
    ap.add_argument("--qmp", required=True)
    ap.add_argument("--file", action="append", default=[])
    ap.add_argument("--drive", action="append", default=[])
    a = ap.parse_args()
    files = dict(x.split("=", 1) for x in a.file)
    files.setdefault("loop", files.get("root"))
    drives = dict(x.split("=", 1) for x in a.drive)
    s = connect(a.port)
    f = s.makefile("rw")
    for line in f:
        w = line.split()
        if not w:
            continue
        if w[0] == "MEASURE":
            os.sync()
            out = str(os.stat(files[w[1]]).st_blocks * 512)
        elif w[0] == "GROW":
            p = files[w[1]]
            new = os.path.getsize(p) + int(w[2])
            r = qmp(a.qmp, "block_resize", {"device": drives[w[1]], "size": new})
            out = "ok %d" % new if "return" in r else "error %s" % r.get("error")
        else:
            out = "unknown"
        print("%s -> %s" % (line.strip(), out), file=sys.stderr, flush=True)
        f.write(out + "\n")
        f.flush()


if __name__ == "__main__":
    main()
