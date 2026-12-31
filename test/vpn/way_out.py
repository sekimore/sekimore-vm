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
import signal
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

# in the gw VM: takes LONG slowly; its file says "<peer's address>:<port> <bytes so far> <open|done|broken>"
HOLD = """
import os, sys, time, urllib.request
url, rate, out = sys.argv[1], int(sys.argv[2]), sys.argv[3]
n, peer = 0, "-"
def say(state):
    open(out + ".new", "w").write("%s %d %s" % (peer, n, state)); os.rename(out + ".new", out)
try:
    r = urllib.request.urlopen(url, timeout=600)
    peer = "%s:%d" % r.fp.raw._sock.getpeername()[:2]
    size = int(r.headers.get("Content-Length") or 0)
    while True:
        b = r.read1(rate // 4)
        n += len(b)
        if not b: break
        say("open")
        time.sleep(len(b) / rate)
    say("done" if n == size else "broken")
except Exception as e:
    say("broken")
"""


class Trouble(Exception):
    """Something was seen that ends a look: the text says what."""


class Unknown(Exception):
    """A tool gave no answer. Never to be read as a finding."""


def run(*argv, timeout=30):
    """(exit code, output); the code is 255 when it could not be run or did not end."""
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
    """A command in the gw VM: (exit code, output). Unknown when the VM did not answer (ctl.py's 255)."""
    rc, out = run(*ctl(cmd, timeout), timeout=timeout + 10)
    if rc == 255:
        raise Unknown("the gw VM did not answer")
    return rc, out


def interfaces(text):
    """{address: {interface, ...}} of ifconfig's output."""
    out, name = {}, ""
    for line in text.splitlines():
        m = re.match(r"(\S+?): ", line)
        if m:
            name = m.group(1)
        m = re.match(r"\s+inet (\d+\.\d+\.\d+\.\d+)", line)
        if m:
            out.setdefault(m.group(1), set()).add(name)
    return out


def kind(name):
    if re.match(r"(utun|ipsec|ppp|tun|tap)\d", name):
        return "a tunnel (VPN)"
    return "the network" if re.match(r"(en|bridge|vlan|bond)\d", name) else "another interface"


def holder(address):
    """The one interface that has this address."""
    rc, text = run("ifconfig")
    names = interfaces(text).get(address, set()) if rc == 0 else set()
    if len(names) != 1:
        raise Unknown("ifconfig does not show which interface has the address" if not names else "two interfaces have the same address")
    return names.pop()


def route(ip):
    """The interface by which this Mac sends to ip now."""
    rc, text = run("route", "-n", "get", ip)
    m = re.search(r"interface: (\S+)", text)
    if rc or not m:
        raise Unknown("route gave no interface")
    return m.group(1)


def leaves(address, ip):
    """The kind of interface by which a connection from address to ip leaves."""
    name = holder(address)
    if route(ip) != name:
        raise Unknown("it starts at an address of %s, and the route is by %s" % (kind(name), kind(route(ip))))
    return kind(name)


def gvproxy():
    """The TCP connections that the gw VM's gvproxy holds: {(local address, local port, peer)}. Not
    whether they are up: on a Mac lsof was seen to say TST=CLOSED of those that carry data."""
    rc, out = run("pgrep", "-f", "^%s/exe/gvproxy " % home())
    pid = out.split()
    if rc == 1:
        raise Trouble("the gw VM's gvproxy does not run: sekimore-vm up")
    if rc or len(pid) != 1:
        raise Unknown("the gw VM's gvproxy was not found")
    # all its files, so that no answer at all shows; f: the line that begins each of them
    text = run("lsof", "-nP", "-p", pid[0], "-FfnT")[1]
    if not re.search(r"^n", text, re.M):
        raise Unknown("lsof shows nothing of gvproxy")
    out = set()
    for one in re.split(r"^f", text, flags=re.M):
        m = re.search(r"^n([\d.]+):(\d+)->(\S+)$", one, re.M)
        if m and "TST=" in one:   # UDP has no state
            out.add((m.group(1), int(m.group(2)), m.group(3)))
    return out


def say_way(what, host, port):
    """How a connection of the gw VM leaves, next to one of this Mac's own to the same address."""
    try:
        try:
            ip = socket.getaddrinfo(host, port, socket.AF_INET, socket.SOCK_STREAM)[0][4][0]
            s = socket.create_connection((ip, port), timeout=10)
        except OSError as e:
            return "%s: NOT SEEN: this Mac itself does not get there (%s)" % (what, type(e).__name__)
        mine = s.getsockname()[0]
        s.close()
        before, new, looks, longest, whole = gvproxy(), set(), 0, 0.0, 0.0
        # as long for the connection as this Mac's own has, and 6 s to see it
        cmd = "timeout 17 bash -c 'exec 3<>/dev/tcp/%s/%d && sleep 6'" % (ip, port)
        with subprocess.Popen(ctl(cmd), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as p:
            while p.poll() is None:
                time.sleep(0.3)
                t = time.monotonic()
                # to the end: one of a zone's to the same host can be there before it
                new |= {c for c in gvproxy() - before if c[2] == "%s:%d" % (ip, port)}
                looks, longest = looks + 1, max(longest, time.monotonic() - t)
                if p.poll() is None:
                    whole = t   # the beginning of the last look that was over before the command
        end = time.monotonic()
        if p.returncode == 255:
            raise Unknown("the gw VM did not answer")
        # its connection was up for the last 6 s: without a whole look in them, what was seen can be another's
        if p.returncode == 0 and (not new or whole < end - 6):
            raise Unknown("the gw VM gets there, but lsof did not show its connection, or not in time (%d looks, the longest %.1f s)" % (looks, longest))
        if p.returncode:
            return "%s: NOT SEEN: this Mac gets there, the gw VM does not" % what
        theirs = {c[0] for c in new}
        if len(theirs) > 1:
            raise Unknown("connections of gvproxy to this host start at different addresses, and which one is the gw VM's is not seen; run it again")
        if theirs == {mine}:
            return "%s: ok: the gw VM's connection leaves by %s, from the same address as this Mac's own" % (what, leaves(mine, ip))
        return "%s: DIFFERENT: this Mac's own starts at an address of %s, the gw VM's at one of %s" % (
            what, kind(holder(mine)), kind(holder(theirs.pop())))
    except Unknown as e:
        return "%s: NOT KNOWN: %s" % (what, e)


def say_name(what, name):
    try:
        mine = {a[4][0] for a in socket.getaddrinfo(name, None, socket.AF_INET)}
    except socket.gaierror as e:
        if e.errno not in (socket.EAI_NONAME, getattr(socket, "EAI_NODATA", None)):
            return "%s: NOT KNOWN: this Mac's resolver gave no answer" % what
        mine = set()
    try:
        rc, out = gw("getent ahostsv4 '%s'" % name)
    except Unknown as e:
        return "%s: NOT KNOWN: %s" % (what, e)
    if rc not in (0, 2):   # 2: not found
        return "%s: NOT KNOWN: the gw VM could not look (exit %d)" % (what, rc)
    theirs = set(re.findall(r"^(\d+\.\d+\.\d+\.\d+)\s", out + "\n", re.M))
    if not mine and not theirs:
        return "%s: neither this Mac nor the gw VM finds it" % what
    if not mine or not theirs:
        return "%s: DIFFERENT: only %s finds it" % (what, "this Mac" if mine else "the gw VM")
    return "%s: %s" % (what, "ok: the same answer" if mine & theirs else "other addresses than this Mac gets (large sites do that by themselves)")


def say_big():
    try:
        rc, out = gw("curl -sS -o /dev/null -m 120 --speed-time 20 --speed-limit 1000 -w '%%{size_download} %%{time_total}' %s" % BIG, 130)
    except Unknown as e:
        return "large download: NOT KNOWN: %s" % e
    m = re.search(r"(\d+) ([\d.]+)$", out)
    got = "%.1f MB in %.0f s" % (int(m.group(1)) / 1e6, float(m.group(2))) if m else "nothing"
    return "large download: %s: %s" % ("ok" if rc == 0 and m else "STOPPED (curl's exit code %d)" % rc, got)


def say_zone(svm):
    if not svm:
        return "sandbox: not looked at: no sekimore-vm in the PATH (--sekimore-vm)"
    rc, _ = run(svm, "exec", "sandbox", "--", "curl", "-sS", "-o", "/dev/null", "-m", "20", "https://github.com/", timeout=40)
    if rc in (125, 255):   # sekimore-vm's own
        return "sandbox: NOT KNOWN: sekimore-vm exec did not run the command (exit %d)" % rc
    return "sandbox: ok: it reaches github.com" if rc == 0 else "sandbox: does not reach github.com (curl's exit code %d); do the approved rules allow it?" % rc


class Held:
    """A download of the gw VM that is under way while the VPN is switched."""
    FILE, UNIT = "/run/sekivm-held", "sekivm-held"
    WHAT = "the download from before the switch"

    def __init__(self):
        self.was, self.began, self.why = None, "", "it did not start"

    def start(self):
        try:
            self.stop()
            code = base64.b64encode(HOLD.encode()).decode()
            # it ends by itself if this program does not get to end it
            gw("echo %s | base64 -d > %s.py && systemd-run --quiet --collect -p RuntimeMaxSec=900 --unit=%s python3 %s.py %s %d %s"
               % (code, self.FILE, self.UNIT, self.FILE, LONG, RATE, self.FILE))
            end = time.monotonic() + 30
            while time.monotonic() < end:
                time.sleep(1)
                peer, n, state = self.now()
                if state in ("done", "broken"):
                    return
                if n > 0:
                    mine = [c for c in gvproxy() if c[2] == peer]
                    if len(mine) == 1:
                        self.began = leaves(mine[0][0], peer.partition(":")[0])
                        self.was = mine[0]
                        return
        except (Unknown, Trouble) as e:
            self.why = str(e)

    def now(self):
        w = gw("cat %s 2>/dev/null" % self.FILE)[1].split()
        return (w[0], int(w[1]), w[2]) if len(w) == 3 and w[1].isdigit() else ("-", 0, "none")

    def stop(self):
        try:
            gw("systemctl stop %s; rm -f %s %s.py" % (self.UNIT, self.FILE, self.FILE))
        except Unknown:
            pass

    def say(self):
        """After the switch. That nothing comes any more is only said of the end of the watch: data
        from before may still be in buffers, and a slow line is not one that stands still."""
        if not self.was:
            return "%s: NOT KNOWN: %s" % (self.WHAT, self.why)
        try:
            n0, state = self.now()[1:]
            n1 = n2 = n0
            if state == "open":
                time.sleep(WATCH * 3 / 4)
                n1, state = self.now()[1:]
            if state == "open":
                time.sleep(WATCH / 4)
                n2, state = self.now()[1:]
            there = self.was in gvproxy()
            to = kind(route(self.was[2].partition(":")[0]))
        except (Unknown, Trouble) as e:
            return "%s: NOT KNOWN: %s" % (self.WHAT, e)
        finally:
            self.stop()
        got = "%.1f MB in %d s" % ((n2 - n0) / 1e6, WATCH)
        if state == "none":
            said = "NOT KNOWN: the gw VM has no word of it"
        elif state == "done":
            said = "NOT KNOWN: it was complete before the end of the look"
        elif state == "broken":
            said = "BROKEN OFF"
        elif n2 == n1:
            said = "STANDS STILL (nothing in the last %d s)" % (WATCH / 4)
        elif n2 - n0 < MOVED:
            said = "NOT KNOWN: little came (%s), which may be what was in buffers" % got
        else:
            said = "STILL GETS DATA (%s)" % got
        return "%s: %s; %s on this Mac; it began by %s, and this Mac's way to that host is now %s" % (
            self.WHAT, said, "still held" if there else "not held any more", self.began, to)


def clean(line, names):
    """The last guard: nothing that looks like an address, and none of the names given."""
    for n in sorted(names, key=len, reverse=True):
        line = line.replace(n, "<name>")
    line = re.sub(r"\d+\.\d+\.\d+\.\d+", "<address>", line)
    return re.sub(r"[0-9a-fA-F:]*(::|(:[0-9a-fA-F]+){3})[0-9a-fA-F:]*(%\w+)?", "<address>", line)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--host", action="append", default=[], help="connect here too: a host that only the VPN reaches, or one that must not go through it")
    p.add_argument("--name", action="append", default=[], help="compare this name's addresses: one that only the VPN's resolver knows")
    p.add_argument("--sekimore-vm", default=shutil.which("sekimore-vm") or "")
    p.add_argument("--once", action="store_true")
    p.add_argument("--row", metavar="HOST")
    o = p.parse_args()
    hosts = [(h.rpartition(":")[0], int(h.rpartition(":")[2])) if re.search(r":\d+$", h) else (h, 443) for h in o.host]
    if any(not re.fullmatch(r"[A-Za-z0-9_-]{1,63}(\.[A-Za-z0-9_-]{1,63})*\.?", n) or n.startswith("-") for n in [h for h, _ in hosts] + o.name):
        p.error("a name has only letters, digits, dots and hyphens")

    if o.row:
        h, _, port = o.row.partition(":")
        said = say_way("to an allowed host", h, int(port or 443))
        print("ok" if ": ok: " in said else "FAIL", said)
        return 0
    try:
        gw("true")
    except Unknown:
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

    # a closed terminal window ends the download in the gw VM, too
    for s in signal.SIGHUP, signal.SIGTERM:
        signal.signal(s, signal.default_int_handler)
    held = None
    try:
        if o.once:
            look("one look")
        else:
            if step("1/4  Switch the VPN OFF."):
                look("VPN off")
            print("\n  starting a download that goes on over the switch ...")
            held = Held()
            held.start()
            if step("2/4  Within five minutes, switch the VPN ON, and wait until it says connected."):
                look("VPN on", held)
            held.stop()
            if step("3/4  Let the Mac sleep for a minute, wake it, and wait until the VPN is connected."):
                look("after sleep")
            print("\n  starting a download that goes on over the switch ...")
            held = Held()
            held.start()
            if step("4/4  Within five minutes, switch the VPN OFF."):
                look("VPN off again", held)
    except (KeyboardInterrupt, EOFError):
        print("\nstopped")
    except Exception as e:  # noqa: BLE001 - what was seen so far is still worth passing on
        add("STOPPED: %s" % (e if isinstance(e, (Trouble, Unknown)) else type(e).__name__))
    finally:
        if held:
            held.stop()
    print("\n---- pass on from here: no address and no name is in it ----")
    print("\n".join(out).strip())
    print("---- to here ----")
    return 0


if __name__ == "__main__":
    sys.exit(main())
