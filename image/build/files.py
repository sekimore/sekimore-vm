#!/usr/bin/env python3
"""Helpers of image/build/qemu.sh (Issue #240). Standard library only.

  files.py record <file> <path>   one line: path, sha256, size, data_size (its 64 KiB blocks that
                                  are not all zeros: what it takes written sparse)
  files.py json < lines           those lines as files.json: {path: {sha256, size, data_size}}
  files.py licences < rows        inventory.sh's rows, sorted and without repeats, with a header
                                  and the parts that are not Debian packages: licences.tsv
  files.py gomods <program> < out   the modules of `go version -m <program>`: program, module,
                                  version, h1 sum (the module actually used where one is replaced)
"""
import hashlib
import json
import sys

BLOCK = 64 << 10
HEADER = ["place", "package", "version", "source package", "source version", "licences", "built using"]
# Parts of the images that no Debian package brings. sekimore-gw is a package, built in the gw VM
# from its pinned source, whose copyright file may not name the licence.
OTHERS = [
    ["zone", "sekimore-vm-guest-agent", "(the image's sekimore-vm commit)", "sekimore-vm", "(the same)", "Apache-2.0", ""],
    ["gw", "sekivm-cable", "(the image's sekimore-vm commit)", "sekimore-vm", "(the same)", "Apache-2.0 AND BSD-3-Clause", ""],
    ["zone", "sekivm-cable", "(the image's sekimore-vm commit)", "sekimore-vm", "(the same)", "Apache-2.0 AND BSD-3-Clause", ""],
]
KNOWN = {"sekimore-gw": "Apache-2.0"}


def record(path, name):
    h = hashlib.sha256()
    size = data = 0
    with open(path, "rb") as f:
        while True:
            b = f.read(BLOCK)
            if not b:
                break
            h.update(b)
            size += len(b)
            if b.count(0) != len(b):
                data += len(b)
    print("\t".join([name, h.hexdigest(), str(size), str(data)]))


def to_json():
    out = {}
    for line in sys.stdin:
        name, sha, size, data = line.rstrip("\n").split("\t")
        out[name] = {"sha256": sha, "size": int(size), "data_size": int(data)}
    json.dump(out, sys.stdout, indent=2, sort_keys=True)
    print()


def licences():
    rows = set()
    for line in sys.stdin:
        r = line.rstrip("\n").split("\t")
        if len(r) != 7:
            sys.exit("files.py: not a row of inventory.sh: %r" % line)
        if r[1] in KNOWN and r[5] == "NOASSERTION":
            r[5] = KNOWN[r[1]]
        rows.add(tuple(r))
    if not rows:
        sys.exit("files.py: no rows")
    rows.update(tuple(o) for o in OTHERS)
    print("\t".join(HEADER))
    for r in sorted(rows):
        print("\t".join(r))


def gomods(program):
    """Every module must end with an h1 sum: its own, or that of the module it is replaced by. A
    module without one (a program built from vendor/ or a folder) stops it: its source could not be
    checked."""
    rows, waiting = [], None
    for line in sys.stdin:
        f = line.strip().split("\t")
        if waiting and f[0] != "=>":
            sys.exit("files.py: %s: %s %s has no sum and is not replaced by a module that has one (built from vendor/?)" % (program, *waiting))
        waiting = None
        if f[0] == "mod" and len(f) == 4:
            rows.append(f[1:])
        elif f[0] == "dep" and len(f) == 4:
            rows.append(f[1:])
        elif f[0] == "dep" and len(f) == 3:
            # its sum is on the `=>` line that must follow
            waiting = f[1:]
        elif f[0] == "dep":
            sys.exit("files.py: %s: not a dep line: %r" % (program, line))
        elif f[0] == "=>":
            if len(f) != 4:
                sys.exit("files.py: %s: a module replaced by a folder or without a sum: %r" % (program, line))
            rows.append(f[1:])
    if waiting:
        sys.exit("files.py: %s: %s %s has no sum and is not replaced by a module that has one (built from vendor/?)" % (program, *waiting))
    if not rows:
        sys.exit("files.py: %s: no modules (not a Go program?)" % program)
    for r in rows:
        print("\t".join([program] + r))


def main(argv):
    if len(argv) == 4 and argv[1] == "record":
        record(argv[2], argv[3])
    elif len(argv) == 2 and argv[1] == "json":
        to_json()
    elif len(argv) == 2 and argv[1] == "licences":
        licences()
    elif len(argv) == 3 and argv[1] == "gomods":
        gomods(argv[2])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv)
