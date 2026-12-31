#!/usr/bin/env python3
"""A guard that starts its child as the real one does (crates/vmm/src/guard.rs), and then hears
nothing: neither an order nor the end of its lifeline."""
import fcntl
import os
import subprocess
import sys
import time

_, _arg, out, lock, _console, exe, *args = sys.argv
fd = os.open(lock, os.O_RDWR | os.O_CREAT, 0o600)
fcntl.flock(fd, fcntl.LOCK_EX)
child = subprocess.Popen([exe, *args], stdin=subprocess.DEVNULL, stdout=open(out, "ab"), pass_fds=[fd])
os.ftruncate(fd, 0)
os.write(fd, b"%d\n" % child.pid)
print("pid", child.pid, flush=True)
time.sleep(120)
