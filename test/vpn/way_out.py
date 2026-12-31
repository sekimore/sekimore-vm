#!/usr/bin/env python3
"""Which way do the VMs' connections leave this Mac, with its VPN off, on, and after it slept
(Issue #175)? To run by hand on a Mac with a VPN while the VMs are up; no root. README.md is next
to this file.

  python3 test/vpn/way_out.py [--host NAME[:PORT]]... [--name NAME]...
  python3 test/vpn/way_out.py --once     one look, nothing to switch
  python3 test/vpn/way_out.py --row      for accept-gw.sh: one line, "ok ..." or "FAIL ..."

What it prints between the two lines has no address and no name in it. Standard library only."""
import argparse
import base64
import os
import re
import shutil
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
CTL = os.path.join(HERE, "..", "accept", "ctl.py")
BIG = "https://deb.debian.org/debian/dists/trixie/main/binary-amd64/Packages.xz"
LONG = "https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-arm64.tar.xz"
RATE = 500_000   # bytes a second of the connection that is held over a switch
WATCH = int(os.environ.get("WAY_OUT_WATCH", "40"))   # seconds; what is on its way in buffers is less than RATE * WATCH
MOVED = RATE * WATCH // 2

# in the gw VM: takes LONG slowly; its file says "<peer's address>:<port> <bytes so far> <open|ended>"
HOLD = """
import os, sys, time, urllib.request
url, rate, out = sys.argv[1], int(sys.argv[2]), sys.argv[3]
n, peer = 0, "-"
def say(state):
    open(out + ".new", "w").write("%s %d %s" % (peer, n, state)); os.rename(out + ".new", out)
try:
    r = urllib.request.urlopen(url, timeout=600)
    peer = "%s:%d" % r.fp.raw._sock.getpeername()[:2]
    while True:
        b = r.read(rate // 4)
        n += len(b); say("open" if b else "ended")
        if not b: break
        time.sleep(0.25)
except Exception as e:
    say("ended")
"""


class Trouble(Exception):
    pass


def run(*argv, timeout=30):
    try:
        p = subprocess.run(argv, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired) as e:
        return 255, str(e)
    return p.returncode, p.stdout.decode(errors="replace").strip()


def home():
    state = os.environ.get("XDG_STATE_HOME") or os.path.expanduser("~/.local/state")
    return os.environ.get("SEKIMORE_VM_HOME") or os.path.join(state, "sekimore-vm")


def ctl(cmd, timeout=20):
    return [sys.executable, CTL, os.path.join(home(), "run", "gw.sock"), str(timeout), cmd]


def gw(cmd, timeout=20):
    """A command in the gw VM."""
    return run(*ctl(cmd, timeout), timeout=timeout + 10)


def interfaces(text):
    """{address: interface} of ifconfig's output."""
    out, name = {}, ""
    for line in text.splitlines():
        m = re.match(r"(\S+?): ", line)
        if m:
            name = m.group(1)
        m = re.match(r"\s+inet (\d+\.\d+\.\d+\.\d+)", line)
        if m:
            out[m.group(1)] = name
    return out


def kind(address):
    """The kind of interface that has this address, not its name."""
    name = interfaces(run("ifconfig")[1]).get(address, "")
    if re.match(r"(utun|ipsec|ppp|tun|tap)\d", name):
        return "a tunnel (VPN)"
    return "the network" if re.match(r"(en|bridge|vlan|bond)\d", name) else "another interface" if name else "an interface that is gone"


def gvproxy():
    """The TCP connections of the gw VM's gvproxy: {(local address, local port, peer)}."""
    pid = run("pgrep", "-f", "^%s/exe/gvproxy " % home())[1].split()
    if len(pid) != 1:
        raise Trouble("the gw VM's gvproxy does not run: sekimore-vm up")
    text = run("lsof", "-nP", "-a", "-p", pid[0], "-iTCP", "-sTCP:ESTABLISHED", "-Fn")[1]
    return {(a, int(p), peer) for a, p, peer in re.findall(r"^n([\d.]+):(\d+)->(\S+)$", text, re.M)}


def way(host, port):
    """(how this Mac's own connection leaves, how one of the gw VM leaves, whether from the same address)."""
    try:
        ip = socket.getaddrinfo(host, port, socket.AF_INET, socket.SOCK_STREAM)[0][4][0]
        s = socket.create_connection((ip, port), timeout=10)
    except OSError as e:
        raise Trouble("this Mac itself does not get there (%s)" % type(e).__name__) from e
    mine = s.getsockname()[0]
    s.close()
    before = gvproxy()
    cmd = "timeout 10 bash -c 'exec 3<>/dev/tcp/%s/%d && sleep 6'" % (ip, port)
    with subprocess.Popen(ctl(cmd), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as p:
        new, end = set(), time.monotonic() + 12
        while not new and p.poll() is None and time.monotonic() < end:
            time.sleep(0.3)
            new = {c for c in gvproxy() - before if c[2] == "%s:%d" % (ip, port)}
        p.kill()
    if not new:
        raise Trouble("this Mac gets there, the gw VM does not")
    theirs = {c[0] for c in new}
    return kind(mine), " and ".join(sorted({kind(a) for a in theirs})), theirs == {mine}


def say_way(what, host, port):
    try:
        mine, theirs, same = way(host, port)
    except Trouble as e:
        return "%s: NOT SEEN: %s" % (what, e)
    if same:
        return "%s: ok: the gw VM's connection leaves by %s, from the same address as this Mac's own" % (what, theirs)
    return "%s: DIFFERENT: this Mac's own leaves by %s, the gw VM's by %s" % (what, mine, theirs)


def say_name(what, name):
    try:
        mine = {a[4][0] for a in socket.getaddrinfo(name, None, socket.AF_INET)}
    except OSError:
        mine = set()
    theirs = set(re.findall(r"^(\d+\.\d+\.\d+\.\d+)\s", gw("getent ahostsv4 '%s'" % name)[1] + "\n", re.M))
    if not mine and not theirs:
        return "%s: neither this Mac nor the gw VM finds it" % what
    if not mine or not theirs:
        return "%s: DIFFERENT: only %s finds it" % (what, "this Mac" if mine else "the gw VM")
    return "%s: %s" % (what, "ok: the same answer" if mine & theirs else "other addresses than this Mac gets (large sites do that by themselves)")


def say_big():
    rc, out = gw("curl -sS -o /dev/null -m 120 --speed-time 20 --speed-limit 1000 -w '%%{size_download} %%{time_total}' %s" % BIG, 130)
    m = re.search(r"(\d+) ([\d.]+)$", out)
    got = "%.1f MB in %.0f s" % (int(m.group(1)) / 1e6, float(m.group(2))) if m else "nothing"
    return "large download: %s: %s" % ("ok" if rc == 0 and m else "STOPPED (curl's exit code %d)" % rc, got)


def say_zone(svm):
    if not svm:
        return "sandbox: not looked at: no sekimore-vm in the PATH (--sekimore-vm)"
    rc, _ = run(svm, "exec", "sandbox", "--", "curl", "-sS", "-o", "/dev/null", "-m", "20", "https://github.com/", timeout=40)
    return "sandbox: ok: it reaches github.com" if rc == 0 else "sandbox: does not reach github.com (exit %d); do the approved rules allow it?" % rc


class Held:
    """A download of the gw VM that is under way while the VPN is switched."""
    FILE, UNIT = "/run/sekivm-held", "sekivm-held"

    def __init__(self):
        self.stop()
        code = base64.b64encode(HOLD.encode()).decode()
        rc, out = gw("echo %s | base64 -d > %s.py && systemd-run --quiet --collect --unit=%s python3 %s.py %s %d %s"
                     % (code, self.FILE, self.UNIT, self.FILE, LONG, RATE, self.FILE))
        self.was, end = None, time.monotonic() + 30
        while rc == 0 and time.monotonic() < end:
            time.sleep(1)
            peer, n, state = self.now()
            if state == "ended":
                return
            if n > 0 and state == "open":
                mine = [c for c in gvproxy() if c[2] == peer]
                if len(mine) == 1:
                    self.was = mine[0]
                    self.kind = kind(self.was[0])
                    return

    def now(self):
        w = gw("cat %s" % self.FILE)[1].split()
        return (w[0], int(w[1]), w[2]) if len(w) == 3 and w[1].isdigit() else ("-", 0, "none")

    def stop(self):
        gw("systemctl stop %s; rm -f %s %s.py" % (self.UNIT, self.FILE, self.FILE))

    def say(self):
        what = "the download from before the switch"
        if not self.was:
            return "%s: NOT SEEN: it did not start" % what
        n0, state = self.now()[1:]
        if state == "open":
            time.sleep(WATCH)
        n1, state = self.now()[1:]
        there = self.was in gvproxy()
        self.stop()
        began = "it began by %s" % self.kind
        if state != "open":
            return "%s: ended; %s" % (what, began)
        if n1 - n0 >= MOVED:
            return "%s: STILL GETS DATA; %s, and is %s" % (what, began, "the same connection" if there else "no longer open on this Mac")
        return "%s: stands still (%.1f MB in %d s), %s on this Mac; %s" % (what, (n1 - n0) / 1e6, WATCH, "still open" if there else "closed", began)


def clean(line, names):
    """The last guard: nothing that looks like an address, and none of the names given."""
    for n in sorted(names, key=len, reverse=True):
        line = line.replace(n, "<name>")
    line = re.sub(r"\d+\.\d+\.\d+\.\d+", "<address>", line)
    return re.sub(r"\b[0-9a-fA-F]{0,4}(:[0-9a-fA-F]{0,4}){3,}", "<address>", line)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--host", action="append", default=[], help="connect here too: a host that only the VPN reaches, or one that must not go through it")
    p.add_argument("--name", action="append", default=[], help="compare this name's addresses: one that only the VPN's resolver knows")
    p.add_argument("--sekimore-vm", default=shutil.which("sekimore-vm") or "")
    p.add_argument("--once", action="store_true")
    p.add_argument("--row", metavar="HOST")
    o = p.parse_args()
    hosts = [(h.rpartition(":")[0], int(h.rpartition(":")[2])) if re.search(r":\d+$", h) else (h, 443) for h in o.host]
    if any(not re.fullmatch(r"[A-Za-z0-9._-]+", n) for n in [h for h, _ in hosts] + o.name):
        p.error("a name has only letters, digits, dots and hyphens")

    if o.row:
        h, _, port = o.row.partition(":")
        said = say_way("to an allowed host", h, int(port or 443))
        print("ok" if ": ok: " in said else "FAIL", said)
        return 0
    if gw("true")[0] != 0:
        print("the gw VM does not answer: sekimore-vm up, and SEKIMORE_VM_HOME as for that command", file=sys.stderr)
        return 1

    out = []

    def add(line):
        line = clean(line, [h for h, _ in hosts] + o.name)
        out.append(line)
        print("  " + line, flush=True)

    def look(title, held=None):
        out.append("")
        add("== " + title)
        if held:   # first: it does not last for ever
            add(held.say())
        add(say_way("to the internet", "github.com", 443))
        for i, (h, port) in enumerate(hosts, 1):
            add(say_way("to --host %d" % i, h, port))
        add(say_name("a public name", "deb.debian.org"))
        for i, n in enumerate(o.name, 1):
            add(say_name("--name %d" % i, n))
        add(say_big())
        add(say_zone(o.sekimore_vm))

    def step(what):
        return input("\n%s Then press Return (s and Return: leave this out). " % what).strip().lower() != "s"

    held = None
    try:
        if o.once:
            look("one look")
        else:
            if step("1/4  Switch the VPN OFF."):
                look("VPN off")
            print("\n  starting a download that goes on over the switch ...")
            held = Held()
            if step("2/4  Within five minutes, switch the VPN ON, and wait until it says connected."):
                look("VPN on", held)
            held.stop()
            if step("3/4  Let the Mac sleep for a minute, wake it, and wait until the VPN is connected."):
                look("after sleep")
            print("\n  starting a download that goes on over the switch ...")
            held = Held()
            if step("4/4  Within five minutes, switch the VPN OFF."):
                look("VPN off again", held)
    except (KeyboardInterrupt, EOFError):
        print("\nstopped")
    except Trouble as e:
        add("STOPPED: %s" % e)
    finally:
        if held:
            held.stop()
    print("\n---- pass on from here: no address and no name is in it ----")
    print("\n".join(out).strip())
    print("---- to here ----")
    return 0


if __name__ == "__main__":
    sys.exit(main())
