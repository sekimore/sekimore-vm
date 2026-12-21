#!/usr/bin/env python3
"""Stands in for gvproxy in dry-run.sh (Linux): checks kit.py's config (no host-loopback mapping,
an API token file with mode 0600), binds the vfkit unixgram socket and logs what vfkit sends."""
import json
import os
import signal
import socket
import stat
import sys

args = sys.argv[1:]
if args == ["-version"]:
    print("gvproxy version v0.9.1")
    sys.exit(0)
assert args[0] == "-config" and len(args) == 2, args
with open(args[1]) as f:
    cfg = json.load(f)
st = cfg["stack"]
assert "127.0.0.1" not in st["nat"].values(), st["nat"]
assert st["hostIP"] not in st["gatewayVirtualIPs"], st
tok = cfg["api-token-file"]
assert stat.S_IMODE(os.stat(tok).st_mode) == 0o600, oct(os.stat(tok).st_mode)
assert len(open(tok).read().strip()) >= 32
path = cfg["interfaces"]["vfkit"]
assert path.startswith("unixgram://"), path
path = path[len("unixgram://"):]
assert not os.path.exists(path), path
log = open(cfg["log-file"], "a")


def say(m):
    log.write(m + "\n")
    log.flush()


s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind(path)
say("listening on %s (fake)" % path)


def bye(*_):
    os.unlink(path)
    say("stopped by SIGTERM")
    sys.exit(0)


signal.signal(signal.SIGTERM, bye)
while True:
    data, peer = s.recvfrom(65536)
    say("received %r from %s" % (data[:40], os.path.basename(peer or "?")))
