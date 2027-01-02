#!/usr/bin/env python3
"""Helpers of image/build/qemu.sh (Issue #240). Standard library only.

  files.py record <file> <path>   one line: path, sha256, size, data_size (its 64 KiB blocks that
                                  are not all zeros: what it takes written sparse)
  files.py json < lines           those lines as files.json: {path: {sha256, size, data_size}}
  files.py licences < rows        inventory.sh's rows, sorted and without repeats, with a header
                                  and the parts that are not Debian packages: licences.tsv
  files.py gomods <program> < out   the modules of `go version -m <program>`: program, module,
                                  version, h1 sum (the module actually used where one is replaced;
                                  "-" where the program carries none, as one built from vendor/)
  files.py gosums <go> <cache> < rows   those rows with each "-" filled by `go mod download -json`,
                                  checked against sum.golang.org; <cache> a new, empty folder. A
                                  fifth column says where the sum is from: program or sum.golang.org
"""
import hashlib
import json
import os
import re
import subprocess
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


NOSUM = "-"


def gomods(program):
    """Every module the program is built from, with its h1 sum: its own, or that of the module it is
    replaced by. A program built from vendor/ carries no sums: those rows get NOSUM, for gosums to
    fill from sum.golang.org. A module replaced by a folder stops it: it has no source to check."""
    rows, waiting = [], None
    for line in sys.stdin:
        f = line.strip().split("\t")
        if waiting and f[0] != "=>":
            rows.append(waiting + [NOSUM])
        waiting = None
        if f[0] == "mod" and len(f) == 4:
            rows.append(f[1:])
        elif f[0] == "mod" and len(f) == 3 and f[2] != "(devel)":
            rows.append(f[1:] + [NOSUM])
        elif f[0] == "dep" and len(f) == 4:
            rows.append(f[1:])
        elif f[0] == "dep" and len(f) == 3:
            # its sum is on the `=>` line that may follow
            waiting = f[1:]
        elif f[0] == "dep":
            sys.exit("files.py: %s: not a dep line: %r" % (program, line))
        elif f[0] == "=>":
            if len(f) == 4:
                rows.append(f[1:])
            elif len(f) == 3 and f[2].startswith("v"):
                rows.append(f[1:] + [NOSUM])
            else:
                sys.exit("files.py: %s: a module replaced by a folder: %r" % (program, line))
    if waiting:
        rows.append(waiting + [NOSUM])
    if not rows:
        sys.exit("files.py: %s: no modules (not a Go program?)" % program)
    for r in rows:
        print("\t".join([program] + r))


# what `go mod download` is given: a module path of letters, digits and ._~+- in segments (no
# segment empty or of dots only, the first with a dot and no upper case) and a version v...
MODULE = re.compile(r"[a-z0-9][a-z0-9-]*(\.[a-z0-9-]+)+(/[A-Za-z0-9_~+-][A-Za-z0-9._~+-]*)*")
VERSION = re.compile(r"v[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?")
# Go settings that would let `go mod download` skip sum.golang.org, or take a module from elsewhere
UNSAFE_GO_ENV = ["GOFLAGS", "GONOSUMDB", "GOPRIVATE", "GOINSECURE"]


def go_env(go, env):
    r = subprocess.run([go, "env", "-json"] + UNSAFE_GO_ENV + ["GOSUMDB"], env=env, capture_output=True, text=True)
    if r.returncode != 0:
        sys.exit("files.py: go env: %s" % r.stderr.strip())
    return json.loads(r.stdout)


def gosums(go, cache):
    """gomods' rows, with each NOSUM filled by `go mod download -json`: Go checks the module against
    sum.golang.org, and its sum is what sources.py then checks the module's zip against. Nothing in
    the environment may loosen that check; Go's own config file is not read (GOENV=off), and the
    module cache is a new, empty folder, so that every module is downloaded and checked."""
    for k in UNSAFE_GO_ENV:
        if os.environ.get(k):
            sys.exit("files.py: %s is set (%r): the sums of sum.golang.org could be skipped" % (k, os.environ[k]))
    if os.environ.get("GOSUMDB", "sum.golang.org") != "sum.golang.org":
        sys.exit("files.py: GOSUMDB is %r, not sum.golang.org" % os.environ["GOSUMDB"])
    go = os.path.abspath(go) if os.sep in go else go
    os.makedirs(cache, exist_ok=True)
    if os.listdir(cache):
        sys.exit("files.py: %s: the module cache must be a new, empty folder" % cache)
    env = dict(os.environ, GOENV="off", GOMODCACHE=os.path.abspath(cache), GOPATH=os.path.abspath(cache) + ".gopath",
               GOTOOLCHAIN="local", GO111MODULE="on")
    e = go_env(go, env)
    if e.get("GOSUMDB") != "sum.golang.org" or any(e.get(k) for k in UNSAFE_GO_ENV):
        sys.exit("files.py: go env: %r: not the default check against sum.golang.org" % e)
    for line in sys.stdin:
        r = line.rstrip("\n").split("\t")
        if len(r) != 4:
            sys.exit("files.py: not a row of gomods: %r" % line)
        if r[3] != NOSUM:
            print("\t".join(r + ["program"]))
            continue
        if not MODULE.fullmatch(r[1]) or any(s.strip(".") == "" for s in r[1].split("/")) or not VERSION.fullmatch(r[2]):
            sys.exit("files.py: %r %r: not a module path and version" % (r[1], r[2]))
        mv = "%s@%s" % (r[1], r[2])
        p = subprocess.run([go, "mod", "download", "-json", "--", mv], env=env, cwd=cache, capture_output=True, text=True)
        try:
            d = json.loads(p.stdout)
        except ValueError:
            d = {}
        if p.returncode != 0 or d.get("Error") or d.get("Path") != r[1] or d.get("Version") != r[2] \
                or not str(d.get("Sum", "")).startswith("h1:"):
            sys.exit("files.py: go mod download %s: %s" % (mv, d.get("Error") or p.stderr.strip() or p.stdout.strip()))
        r[3] = d["Sum"]
        print("\t".join(r + ["sum.golang.org"]))


def main(argv):
    if len(argv) == 4 and argv[1] == "record":
        record(argv[2], argv[3])
    elif len(argv) == 2 and argv[1] == "json":
        to_json()
    elif len(argv) == 2 and argv[1] == "licences":
        licences()
    elif len(argv) == 3 and argv[1] == "gomods":
        gomods(argv[2])
    elif len(argv) == 4 and argv[1] == "gosums":
        gosums(argv[2], argv[3])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv)
