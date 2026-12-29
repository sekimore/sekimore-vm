#!/usr/bin/env python3
"""DISK=1 (Issue #34): the host-side measurements of disk.sh.

Runs on the macOS system python3 (3.9), standard library only.

  disk.py alloc FILE [--stable SECS]
      the bytes allocated to FILE on the Mac (st_blocks * 512, what du counts: a sparse file's
      holes are not), after it has not changed for 3 readings 1 s apart (at most SECS: vz's
      cached writes and APFS settle a moment after the guest's sync)
  disk.py size FILE                    its size (st_size)
  disk.py grow FILE GIB                make FILE GIB GiB larger (truncate); prints the new size
  disk.py save --sock S --path P [--timeout SECS]
      POST /vm/save {"path": P} on the patched vfkit's REST socket (vfkit-suspend.patch)
  disk.py trim-row --target T --fill-mib N --alloc A0 A1 A2 A3 [--loopfile L0 L1 L2 L3]
      A0..A3: the disk file's allocated bytes before the fill, after it, after the delete, after
      fstrim; L: the loop file's (in the VM) for target loop. Prints "disk.trim.T STATUS detail":
      PASS when fstrim gave back at least 80% of what the fill took, FAIL when under 20% (the
      file stays at its peak), else INFO; INFO when the fill did not grow the file.
"""

import argparse
import http.client
import json
import os
import socket
import sys
import time

MIB = 1 << 20


def alloc(path):
    return os.stat(path).st_blocks * 512


def mib(b):
    return "%.0f" % (b / MIB)


def cmd_alloc(a):
    last, same = None, 0
    end = time.time() + a.stable
    while True:
        v = alloc(a.file)
        same = same + 1 if v == last else 0
        last = v
        if same >= 2 or time.time() >= end:
            break
        time.sleep(1)
    print(last)


class UnixHTTP(http.client.HTTPConnection):
    def __init__(self, path, timeout):
        super().__init__("localhost", timeout=timeout)
        self.path = path

    def connect(self):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(self.timeout)
        s.connect(self.path)
        self.sock = s


def cmd_save(a):
    c = UnixHTTP(a.sock, a.timeout)
    body = json.dumps({"path": a.path})
    try:
        c.request("POST", "/vm/save", body, {"Content-Type": "application/json"})
        r = c.getresponse()
        out = r.read().decode(errors="replace").strip()
    except OSError as e:
        print("POST /vm/save: %s" % e)
        return 1
    print("%d %s" % (r.status, out))
    return 0 if r.status == 200 else 1


def trim_row(a):
    a0, a1, a2, a3 = a.alloc
    fill = a.fill_mib * MIB
    grew, returned = a1 - a0, a1 - a3
    detail = "%s MiB written: the file %s -> %s MiB allocated (+%s), %s after the delete, %s after fstrim (%s MiB back)" % (
        a.fill_mib, mib(a0), mib(a1), mib(grew), mib(a2), mib(a3), mib(returned))
    if a.loopfile:
        l0, l1, l2, l3 = a.loopfile
        detail += "; the loop file in the VM %s -> %s -> %s -> %s MiB" % (mib(l0), mib(l1), mib(l2), mib(l3))
    if a2 < a1 - fill * 0.8:
        detail += "; the delete alone gave it back (online discard)"
    if grew < fill * 0.8:
        st = "INFO"
        detail = "the fill did not reach the file (" + detail + ")"
    elif returned >= fill * 0.8:
        st = "PASS"
    elif returned < fill * 0.2:
        st = "FAIL"
        detail += ": stays at its peak"
    else:
        st = "INFO"
    print("disk.trim.%s %s %s" % (a.target, st, detail))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    p = sub.add_parser("alloc")
    p.add_argument("file")
    p.add_argument("--stable", type=float, default=30)
    p = sub.add_parser("size")
    p.add_argument("file")
    p = sub.add_parser("grow")
    p.add_argument("file")
    p.add_argument("gib", type=float)
    p = sub.add_parser("save")
    p.add_argument("--sock", required=True)
    p.add_argument("--path", required=True)
    p.add_argument("--timeout", type=float, default=300)
    p = sub.add_parser("trim-row")
    p.add_argument("--target", required=True)
    p.add_argument("--fill-mib", type=int, required=True)
    p.add_argument("--alloc", type=int, nargs=4, required=True)
    p.add_argument("--loopfile", type=int, nargs=4)
    a = ap.parse_args()
    if a.cmd == "alloc":
        cmd_alloc(a)
    elif a.cmd == "size":
        print(os.path.getsize(a.file))
    elif a.cmd == "grow":
        new = os.path.getsize(a.file) + int(a.gib * (1 << 30))
        os.truncate(a.file, new)
        print(new)
    elif a.cmd == "save":
        sys.exit(cmd_save(a))
    elif a.cmd == "trim-row":
        trim_row(a)
    else:
        ap.print_help()
        sys.exit(2)


if __name__ == "__main__":
    main()
