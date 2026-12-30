"""at-tty.py <early> <late> <command>...: runs a command on a terminal of its own, as a person would.

<early> is typed before the command starts, <late> once its question ("[y/N] ") is on the screen;
\\n in them is Enter. Prints the screen; exits with the command's code, 124 after 120 s.
"""
import fcntl
import os
import pty
import select
import subprocess
import sys
import termios
import time

early, late = (a.replace("\\n", "\n").encode() for a in sys.argv[1:3])
me, end = pty.openpty()
os.write(me, early)


def own_terminal():
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


p = subprocess.Popen(sys.argv[3:], stdin=end, stdout=end, stderr=end, preexec_fn=own_terminal)
os.close(end)
screen, asked, stop = b"", False, time.time() + 120
while time.time() < stop:
    if not select.select([me], [], [], 0.5)[0]:
        continue
    try:
        got = os.read(me, 4096)
    except OSError:  # Linux: the command closed its end
        got = b""
    if not got:
        break
    screen += got
    if not asked and b"[y/N] " in screen:
        asked = True
        os.write(me, late)
sys.stdout.write(screen.decode("utf-8", "replace").replace("\r\n", "\n"))
sys.stdout.flush()
try:
    sys.exit(p.wait(timeout=max(1, stop - time.time())))
except subprocess.TimeoutExpired:
    p.kill()
    print("at-tty.py: the command did not end")
    sys.exit(124)
