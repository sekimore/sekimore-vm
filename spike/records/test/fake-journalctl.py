#!/usr/bin/env python3
"""Stands in for `journalctl -o json -f [--after-cursor=C]`: prints the JSON lines of FILE (each with
__CURSOR), after the given cursor, then follows the file. The real journald's output shape is
from memory: the machine run checks it (README)."""
import sys
import time

path = sys.argv[1]
after = next((a.split("=", 1)[1] for a in sys.argv[2:] if a.startswith("--after-cursor=")), None)
follow = "-f" in sys.argv[2:]
skipping = after is not None
with open(path) as f:
    while True:
        line = f.readline()
        if not line:
            if not follow:
                break
            time.sleep(0.05)
            continue
        if skipping:
            if '"__CURSOR": "%s"' % after in line or '"__CURSOR":"%s"' % after in line:
                skipping = False
            continue
        sys.stdout.write(line)
        sys.stdout.flush()
