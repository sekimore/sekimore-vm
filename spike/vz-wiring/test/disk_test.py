#!/usr/bin/env python3
"""DISK=1 (Issue #34): disk.py's rows and measurements. python3 test/disk_test.py"""
import os
import socket
import subprocess
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
DISK = os.path.join(HERE, "..", "disk.py")
M = 1 << 20
fails = 0


def run(*args):
    p = subprocess.run([sys.executable, DISK] + [str(a) for a in args], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return p.returncode, p.stdout.decode().strip()


def check(name, ok, got=""):
    global fails
    print(("ok    " if ok else "FAIL  ") + name + ("" if ok else "\n      got: " + got))
    fails += 0 if ok else 1


def row(*alloc, fill=100, loop=None):
    args = ["trim-row", "--target", "t", "--fill-mib", fill, "--alloc"] + [a * M for a in alloc]
    if loop:
        args += ["--loopfile"] + [a * M for a in loop]
    return run(*args)[1]


r = row(1000, 1100, 1100, 1001)
check("fstrim gave it back: PASS", r == "disk.trim.t PASS 100 MiB written: the file 1000 -> 1100 MiB allocated (+100), 1100 after the delete, 1001 after fstrim (99 MiB back)", r)
r = row(1000, 1100, 1100, 1095)
check("stays at its peak: FAIL", r.startswith("disk.trim.t FAIL ") and r.endswith("(5 MiB back): stays at its peak"), r)
r = row(1000, 1100, 1050, 1050)
check("half back: INFO", r.startswith("disk.trim.t INFO 100 MiB written"), r)
r = row(1000, 1010, 1010, 1000)
check("the fill did not reach the file: INFO", r.startswith("disk.trim.t INFO the fill did not reach the file ("), r)
r = row(1000, 1100, 1000, 1000)
check("the delete alone gave it back", r.startswith("disk.trim.t PASS ") and "the delete alone gave it back (online discard)" in r, r)
r = row(1000, 1100, 1100, 1000, loop=[400, 500, 400, 400])
check("the loop file's allocation in the VM", r.endswith("; the loop file in the VM 400 -> 500 -> 400 -> 400 MiB"), r)

with tempfile.TemporaryDirectory() as d:
    f = os.path.join(d, "disk.raw")
    with open(f, "wb") as fh:
        fh.truncate(64 * M)
    rc, out = run("alloc", "--stable", 0, f)
    check("alloc: a sparse file has nothing allocated", rc == 0 and int(out) < M, out)
    with open(f, "r+b") as fh:
        fh.seek(8 * M)
        fh.write(os.urandom(4 * M))
        fh.flush()
        os.fsync(fh.fileno())
    rc, out = run("alloc", "--stable", 5, f)
    check("alloc: 4 MiB written, settled", rc == 0 and 4 * M <= int(out) < 5 * M, out)
    rc, out = run("grow", f, 1)
    check("grow: 1 GiB more, sparse", rc == 0 and int(out) == 64 * M + (1 << 30) == os.path.getsize(f) and run("alloc", "--stable", 0, f)[1] == str(os.stat(f).st_blocks * 512), out)
    rc, out = run("size", f)
    check("size", out == str(64 * M + (1 << 30)), out)

    # save: the patched vfkit's REST endpoint, a stand-in that answers as vfkit-suspend.patch does
    sock = os.path.join(d, "rest.sock")
    seen = []
    ls = socket.socket(socket.AF_UNIX)
    ls.bind(sock)
    ls.listen(1)

    def serve():
        c, _ = ls.accept()
        req = c.recv(65536).decode()
        seen.append(req)
        body = b'{"pauseMs":7,"saveMs":1234}'
        c.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n%s" % (len(body), body))
        c.close()

    t = threading.Thread(target=serve, daemon=True)
    t.start()
    rc, out = run("save", "--sock", sock, "--path", "/x/state", "--timeout", 10)
    t.join(5)
    check("save: POST /vm/save with the path, the answer", rc == 0 and out == '200 {"pauseMs":7,"saveMs":1234}'
          and seen and seen[0].startswith("POST /vm/save ") and seen[0].endswith('{"path": "/x/state"}'), out + " " + repr(seen))
    rc, out = run("save", "--sock", os.path.join(d, "none.sock"), "--path", "/x", "--timeout", 2)
    check("save: no socket is rc 1 with the error", rc == 1 and out.startswith("POST /vm/save: "), out)

print("disk_test: %d failed" % fails)
sys.exit(1 if fails else 0)
