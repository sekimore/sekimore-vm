#!/usr/bin/env python3
"""Small-file and stat-walk timings for one directory; the same code in the VM and on the Mac.

  bench.py DIR [--files N] [--walk SUBDIR]

Prints one line: walk_cold=S walk_warm=S entries=N create=S delete=S (seconds), each step only
when asked for, then error=... (exit 1) if a step failed. walk: os.walk + lstat of every entry
(what `git status` costs in stat calls, without running git on the host). create: N files of
1 KiB in a fresh directory; delete: removes them. Standard library only (macOS python3 3.9).
"""
import argparse
import os
import sys
import time


def walk(top):
    n = 0
    for root, dirs, files in os.walk(top):
        for name in dirs + files:
            os.lstat(os.path.join(root, name))
            n += 1
    return n


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dir")
    ap.add_argument("--files", type=int, default=0)
    ap.add_argument("--walk", default="")
    a = ap.parse_args()
    out = []
    try:
        run(a, out)
    except OSError as e:
        out.append("error=%s" % str(e.strerror or e).replace(" ", "_"))
    print(" ".join(out))
    sys.exit(1 if out and out[-1].startswith("error=") else 0)


def run(a, out):
    if a.walk:
        top = os.path.join(a.dir, a.walk)
        if not os.path.isdir(top):
            raise OSError("no directory %s" % top)
        for label in ("walk_cold", "walk_warm"):
            t = time.time()
            n = walk(top)
            out.append("%s=%.2f" % (label, time.time() - t))
        out.append("entries=%d" % n)
    if a.files:
        # created and removed relative to the directory's fd, never through a link: on a plain
        # export the VM could swap the directory for a link into the Mac's home
        d = os.path.join(a.dir, "bench-%d" % os.getpid())
        os.mkdir(d)
        dfd = os.open(d, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            data = b"x" * 1024
            flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
            t = time.time()
            for i in range(a.files):
                fd = os.open("f%05d" % i, flags, 0o644, dir_fd=dfd)
                os.write(fd, data)
                os.close(fd)
            out.append("create=%.2f" % (time.time() - t))
            t = time.time()
            for i in range(a.files):
                os.unlink("f%05d" % i, dir_fd=dfd)
            out.append("delete=%.2f" % (time.time() - t))
        finally:
            os.close(dfd)
        os.rmdir(d)


if __name__ == "__main__":
    main()
