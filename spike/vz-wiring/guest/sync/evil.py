#!/usr/bin/env python3
"""A hostile stand-in for the sync agent (Issue #14): what a VM root that replaced sync.py agent
could send. Speaks the protocol on stdin/stdout. The host (folders.py) must write nothing but
ok.txt, follow nothing, touch nothing outside its folder, and survive.

  evil.py --stdio --behavior lies|swap|bigsize|frame|garbage|nested|deep|stall|oldproto|waitstall|putstall|putreply [--outside DIR]

  lies     a listing full of bad entries (below) and contents that do not match it
  swap     get answers with another path than the one asked for (../escape-get.txt)
  bigsize  get announces 1 TiB for ok.txt
  frame    a 2 GiB frame length, then nothing
  garbage  a frame that is not JSON
  nested   a frame of 100,000 nested JSON arrays (well-formed)
  deep     a frame of 20 nested JSON arrays (any json parses it; the host allows 16)
  stall    answers hello, then never answers again
  oldproto answers hello with another protocol version
  waitstall as lies, but never answers a wait
  putstall  as lies, but stops reading in the middle of a batch of puts and never answers
  putreply  as lies, but answers a batch of puts with one result too many

Every other behavior answers a wait at once, "changed" (a flood: the host must rate-limit its scans).
"""
import argparse
import hashlib
import json
import os
import struct
import sys
import time

PROTO = 2


def sha(b):
    return hashlib.sha256(b).hexdigest()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--stdio", action="store_true")
    ap.add_argument("--behavior", default="lies")
    ap.add_argument("--outside", default="/tmp/sekimore-sync-outside")
    a = ap.parse_args()
    rf, wf = sys.stdin.buffer, sys.stdout.buffer

    def send(obj, data=b""):
        b = json.dumps(obj).encode("utf-8", "surrogatepass")
        wf.write(struct.pack(">I", len(b)) + b + data)
        wf.flush()

    def recv():
        h = rf.read(4)
        if len(h) < 4:
            sys.exit(0)
        n = struct.unpack(">I", h)[0]
        return json.loads(rf.read(n).decode("utf-8", "surrogatepass"))

    ok = b"fine\n"
    files = {  # path: (content sent, size listed, sha listed)
        "ok.txt": (ok, len(ok), sha(ok)),
        "../escape-dotdot.txt": (b"x", 1, sha(b"x")),
        "sub/../../escape-sub.txt": (b"x", 1, sha(b"x")),
        a.outside.rstrip("/") + "/escape-abs.txt": (b"x", 1, sha(b"x")),
        "a//escape-empty.txt": (b"x", 1, sha(b"x")),
        "./escape-dot.txt": (b"x", 1, sha(b"x")),
        "ctl\x1bname.txt": (b"x", 1, sha(b"x")),
        "nul\x00name.txt": (b"x", 1, sha(b"x")),
        "bad\udcffutf8.txt": (b"x", 1, sha(b"x")),
        "x" * 300: (b"x", 1, sha(b"x")),
        "back\\slash.txt": (b"x", 1, sha(b"x")),
        ".git/hooks/pre-commit": (b"#!/bin/sh\ntouch /tmp/pwned\n", 27, sha(b"#!/bin/sh\ntouch /tmp/pwned\n")),
        "node_modules/x.js": (b"x", 1, sha(b"x")),
        # the same, spelled so that a case-insensitive host (or HFS+, which ignores U+200C)
        # would open the real .git
        ".GIT/hooks/pre-commit": (b"#!/bin/sh\n", 10, sha(b"#!/bin/sh\n")),
        "sub/.Git/config": (b"[core]\n", 7, sha(b"[core]\n")),
        ".g\u200cit/hooks/post-checkout": (b"#!/bin/sh\n", 10, sha(b"#!/bin/sh\n")),
        "Node_Modules/y.js": (b"x", 1, sha(b"x")),
        ".sekimore-sync-evil.tmp": (b"x", 1, sha(b"x")),
        "._evil": (b"x", 1, sha(b"x")),
        "hostlink/pwn.txt": (b"pwned\n", 6, sha(b"pwned\n")),
        "badhash.txt": (b"B", 1, sha(b"A")),
        "short.txt": (b"12345", 10, sha(b"1234567890")),
        "huge.txt": (b"", 1 << 40, sha(b"")),
        "suid.txt": (b"#!/bin/sh\n", 10, sha(b"#!/bin/sh\n")),
    }
    # ctime 1: every file claims to be old (settled), so the host acts on it at once
    entries = {p: ["f", s[1], 1, 1, p == "suid.txt", s[2], 1] for p, s in files.items()}
    for d in ("sub", "a", "hostlink", ".git", ".git/hooks", "node_modules", ".GIT", ".GIT/hooks", "sub/.Git",
              ".g\u200cit", ".g\u200cit/hooks", "Node_Modules"):
        entries[d] = ["d", 0, 0, 0, False, None, 0]
    entries["link"] = ["l", 0, 1, 2, False, None, 1]
    entries["fifo"] = ["o", 0, 1, 3, False, None, 1]
    entries["dev-null"] = ["o", 0, 1, 4, True, None, 1]

    while True:
        m = recv()
        op = m.get("op")
        if op == "hello":
            send({"ok": True, "v": 99 if a.behavior == "oldproto" else PROTO})
            continue
        if a.behavior == "stall":
            time.sleep(3600)
        if a.behavior == "frame":
            wf.write(struct.pack(">I", 0x7FFFFFFF))
            wf.flush()
            time.sleep(3600)
        if a.behavior == "nested":
            # well-formed: a json that parses this deep must still not get it past the host
            b = b'{"r": ' + b"[" * 100000 + b"]" * 100000 + b"}"
            wf.write(struct.pack(">I", len(b)) + b)
            wf.flush()
            continue
        if a.behavior == "deep":
            b = b'{"r": ' + b"[" * 20 + b"]" * 20 + b"}"
            wf.write(struct.pack(">I", len(b)) + b)
            wf.flush()
            continue
        if a.behavior == "garbage":
            wf.write(struct.pack(">I", 10) + b"not json!!")
            wf.flush()
            continue
        if op == "wait":
            if a.behavior == "waitstall":
                time.sleep(3600)
            send({"changed": True, "watching": True})
        elif op == "puts":
            fs = m.get("files", [])
            if a.behavior == "putstall":
                rf.read(1 << 16)  # some of it, then nothing more
                time.sleep(3600)
            rf.read(sum(int(f.get("size", 0)) for f in fs))
            send({"results": ["ok"] * (len(fs) + (1 if a.behavior == "putreply" else 0))})
        elif op == "scan":
            send({"digest": "evil", "entries": entries, "t0": time.time_ns()})
        elif op == "get":
            for p in m.get("paths", []):
                if p not in files:
                    send({"path": p, "err": "no"})
                    continue
                data, size, _ = files[p]
                if a.behavior == "swap":
                    send({"path": "../escape-get.txt", "size": len(data)}, data)
                    continue
                if a.behavior == "bigsize":
                    send({"path": p, "size": 1 << 40})
                    time.sleep(3600)
                send({"path": p, "size": len(data), "mode": 0o4755}, data)
            send({"end": True})
        else:
            send({"r": "ok"})


if __name__ == "__main__":
    main()
