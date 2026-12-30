"""in-shell.py <line>... -- <command>...: opens a shell on a terminal and types each line into it.

A line is typed once the screen has been still for a second, so after the prompt. Prints the screen
without its colours; exits with the command's code, 124 after 60 s.
"""
import fcntl
import os
import pty
import re
import select
import subprocess
import sys
import termios
import time

cut = sys.argv.index("--")
lines = sys.argv[1:cut]
me, end = pty.openpty()


def own_terminal():
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


p = subprocess.Popen(sys.argv[cut + 1:], stdin=end, stdout=end, stderr=end, preexec_fn=own_terminal)
os.close(end)
screen, new, stop = b"", False, time.time() + 60
while time.time() < stop:
    if not select.select([me], [], [], 1)[0]:
        if new and lines:
            os.write(me, lines.pop(0).encode() + b"\r")
            new = False
        continue
    try:
        got = os.read(me, 4096)
    except OSError:  # Linux: the command closed its end
        got = b""
    if not got:
        break
    screen += got
    new = True
text = screen.decode("utf-8", "replace").replace("\r", "\n")
print(re.sub(r"\x1b(\[[0-9;?>=]*[a-zA-Z]|\][^\x07]*\x07|[=>])", "", text))
try:
    sys.exit(p.wait(timeout=max(1, stop - time.time())))
except subprocess.TimeoutExpired:
    p.kill()
    print("in-shell.py: the shell did not end")
    sys.exit(124)
