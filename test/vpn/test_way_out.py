#!/usr/bin/env python3
"""way_out.py with stand-ins: a gw VM that answers on its control channel, and ifconfig, pgrep, lsof
and sekimore-vm from a folder of this test. This computer's own connections go to a listener here."""
import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import way_out  # noqa: E402

HERE = Path(__file__).resolve().parent
IFCONFIG = """utun4: flags=8051<UP> mtu 1400
\tinet 10.77.0.9 --> 10.77.0.1 netmask 0xffffff00
en0: flags=8863<UP> mtu 1500
\tinet6 fe80::1%en0 prefixlen 64
\tinet 192.0.2.10 netmask 0xffffff00 broadcast 192.0.2.255
lo0: flags=8049<UP> mtu 16384
\tinet 127.0.0.1 netmask 0xff000000
"""


class WayOut(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.d = d = Path(t.name).resolve()
        for x in "bin", "run":
            (d / x).mkdir()
        (d / "ifconfig").write_text(IFCONFIG)
        (d / "open").write_text("p1\nfcwd\nn/\n")
        self.by("en0")
        for name, body in {"ifconfig": f"cat {d}/ifconfig", "pgrep": "echo 1", "lsof": f"cat {d}/open", "route": f"cat {d}/route",
                           "sekimore-vm": 'echo "$*" >> %s/svm; exit 0' % d}.items():
            f = d / "bin" / name
            f.write_text(f"#!/bin/sh\n{body}\n")
            f.chmod(0o755)
        (d / "ifconfig").write_text(IFCONFIG.replace("lo0:", "en0:"))
        self.srv = socket.create_server(("127.0.0.1", 0))
        self.port = self.srv.getsockname()[1]
        self.addCleanup(self.srv.close)
        self.source = "192.0.2.10"           # where gvproxy's connection starts
        self.state = "CLOSED"                # what a Mac's lsof said of connections that carried data
        self.stays = 1.5                     # seconds that the gw VM's connection is there
        self.other = None                    # where one of a zone's to the same host starts, a second before
        self.slow = False                    # lsof, from then on
        self.reached = 0                     # the VM's own word, for a connection that lsof shows
        self.name = "127.0.0.1  STREAM x"    # what the gw VM finds for a name
        self.getent = 0
        self.big = (0, "9000000 2.5")
        self.held = iter(())
        self.asked = []
        self.now, self.lock, self.opened = set(), threading.Lock(), 0
        l = socket.socket(socket.AF_UNIX)
        l.bind(str(d / "run/gw.sock"))
        l.listen(9)
        self.addCleanup(l.close)
        threading.Thread(target=self.serve, args=(l,), daemon=True).start()

    def by(self, name):
        (self.d / "route").write_text("   route to: x\n  interface: %s\n      flags: <UP>\n" % name)

    def tool(self, name, body):
        (self.d / "bin" / name).write_text("#!/bin/sh\n%s\n" % body)

    def opens(self, change):
        """What lsof shows: a set, as the connection of one look may still be there in the next."""
        with self.lock:
            change(self.now)
            try:
                (self.d / "open.new").write_text("p1\nfcwd\nn/\n" + "".join("f9\n%s\nTST=%s\nTQR=0\n" % (x, self.state) for x in self.now))
                (self.d / "open.new").rename(self.d / "open")
            except OSError:
                pass   # the test is over

    def serve(self, l):
        while True:
            try:
                c, _ = l.accept()
            except OSError:
                return
            threading.Thread(target=self.answer, args=(c,), daemon=True).start()

    def answer(self, c):
        f = c.makefile("rb")
        cmd = f.read(struct.unpack(">II", f.read(8))[1]).decode()
        self.asked.append(cmd)
        code, said = 0, ""
        if "/dev/tcp/" in cmd:
            if isinstance(self.source, int):   # the VM's own word, and nothing that lsof shows
                code = self.source
            else:
                if self.other:
                    self.opens(lambda s: s.add("n%s:49999->127.0.0.1:%d" % (self.other, self.port)))
                    if self.slow:
                        (self.d / "slow").touch()
                    time.sleep(1)
                self.opened += 1
                mine = "n%s:%d->127.0.0.1:%d" % (self.source, 50000 + self.opened, self.port)
                self.opens(lambda s: s.add(mine))
                time.sleep(self.stays)
                self.opens(lambda s: s.discard(mine))
                code = self.reached
        elif "getent" in cmd:
            code, said = self.getent, self.name
            if code == "gone":
                return c.close()
        elif "size_download" in cmd:
            code, said = self.big
        elif cmd.startswith("cat /run/sekivm-held"):
            said = next(self.held, "- 0 broken")
        try:
            c.sendall(b"o" + struct.pack(">I", len(said)) + said.encode() + b"x" + struct.pack(">Ii", 4, code))
        except OSError:
            pass
        f.close()
        c.close()

    def run_it(self, *args, keys=""):
        env = dict(os.environ, SEKIMORE_VM_HOME=str(self.d), PATH=f"{self.d}/bin:{os.environ['PATH']}", WAY_OUT_WATCH="1")
        # github.com is the listener here: no network
        code = ("import socket, runpy, sys; g = socket.getaddrinfo\n"
                "def f(h, p, *a, **k):\n"
                "    if h == 'nowhere.example': raise socket.gaierror(socket.EAI_NONAME, 'x')\n"
                "    return g('127.0.0.1', %d if p == 443 else p, *a, **k)\n"
                "socket.getaddrinfo = f; sys.argv = sys.argv[1:]\n"
                "c = socket.create_connection; socket.create_connection = lambda a, **k: c((a[0], %d), **k)\n"
                "runpy.run_path(sys.argv[0], run_name='__main__')" % (self.port, self.port))
        if "--row" not in args:
            args = [*args, "--host", "inside.example:%d" % self.port]
        p = subprocess.run([sys.executable, "-c", code, str(HERE / "way_out.py"), *args], env=env, input=keys.encode(),
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=100)
        return p.returncode, p.stdout.decode()

    def test_the_row(self):
        two = IFCONFIG.replace("lo0:", "en0:") + "utun9: flags=1<UP>\n\tinet 127.0.0.1 netmask 0xff\n"
        for ifconfig, route, source, want in (
                ("en0", "en0", "127.0.0.1", "ok to an allowed host: ok: the gw VM's connection leaves by the network, "),
                ("utun4", "utun4", "127.0.0.1", "ok to an allowed host: ok: the gw VM's connection leaves by a tunnel (VPN), "),
                ("utun4", "utun4", "192.0.2.10", "FAIL to an allowed host: DIFFERENT: this Mac's own starts at an address of a tunnel (VPN), the gw VM's at one of the network"),
                ("en0", "utun4", "127.0.0.1", "FAIL to an allowed host: NOT KNOWN: it starts at an address of the network, and the route is by a tunnel (VPN)"),
                ("en0", "", "127.0.0.1", "FAIL to an allowed host: NOT KNOWN: route gave no interface"),
                ("en0", "en0", "192.0.2.99", "FAIL to an allowed host: NOT KNOWN: ifconfig does not show"),
                (two, "en0", "127.0.0.1", "FAIL to an allowed host: NOT KNOWN: two interfaces have the same address"),
                (None, "en0", "127.0.0.1", "FAIL to an allowed host: NOT KNOWN: ifconfig does not show"),
                ("en0", "en0", 1, "FAIL to an allowed host: NOT SEEN: this Mac gets there, the gw VM does not"),
                ("en0", "en0", 0, "FAIL to an allowed host: NOT KNOWN: the gw VM gets there, but lsof did not show")):
            with self.subTest(want):
                self.source = source
                self.by(route)
                self.tool("ifconfig", "cat %s/ifconfig" % self.d if ifconfig else "exit 1")
                (self.d / "ifconfig").write_text(ifconfig if "\n" in (ifconfig or "") else IFCONFIG.replace("lo0:", (ifconfig or "en0") + ":"))
                rc, out = self.run_it("--row", "127.0.0.1:%d" % self.port)
                self.assertEqual((rc, out[:len(want)]), (0, want), out)
        self.by("en0")
        self.tool("ifconfig", "cat %s/ifconfig" % self.d)
        (self.d / "ifconfig").write_text(IFCONFIG.replace("lo0:", "en0:"))
        self.source, self.state = "127.0.0.1", "ESTABLISHED"
        self.assertIn("ok to an allowed host: ok: ", self.run_it("--row", "127.0.0.1:%d" % self.port)[1])
        # not taken for the gw VM's: one of a zone's that goes another way
        for self.source, self.other in ("192.0.2.10", "127.0.0.1"), ("127.0.0.1", "192.0.2.10"):
            self.assertIn("FAIL to an allowed host: NOT KNOWN: connections of gvproxy to this host start at different addresses",
                          self.run_it("--row", "127.0.0.1:%d" % self.port)[1])
            self.opens(lambda s: s.clear())
        # an lsof that takes longer than the connection is there: it saw only the other one
        self.tool("lsof", "cat %s/open; [ ! -e %s/slow ] || sleep 7" % (self.d, self.d))
        self.source, self.other, self.stays, self.slow = "192.0.2.10", "127.0.0.1", 6, True
        self.assertIn("FAIL to an allowed host: NOT KNOWN: the gw VM gets there, but lsof did not show its connection, or not in time (1 looks",
                      self.run_it("--row", "127.0.0.1:%d" % self.port)[1])
        self.opens(lambda s: s.clear())
        (self.d / "slow").unlink()
        self.source, self.other, self.stays, self.slow = "127.0.0.1", None, 1.5, False
        # gvproxy tries, and does not get there
        self.state, self.reached = "SYN_SENT", 124
        self.assertIn("FAIL to an allowed host: NOT SEEN: this Mac gets there, the gw VM does not", self.run_it("--row", "127.0.0.1:%d" % self.port)[1])
        self.tool("lsof", "exit 1")
        self.assertIn("FAIL to an allowed host: NOT KNOWN: lsof shows nothing", self.run_it("--row", "127.0.0.1:%d" % self.port)[1])

    def test_one_look_says_all_and_no_name_or_address(self):
        self.source = "127.0.0.1"
        rc, out = self.run_it("--once", "--name", "only.vpn.example", "--name", "nowhere.example")
        self.assertEqual(rc, 0, out)
        block = out.split("---- pass on")[1]
        for line in ("to --host 1: ok: ", "--name 1: ok: the same answer", "--name 2: DIFFERENT: only the gw VM finds it",
                     "large download: ok: 9.0 MB in 2 s", "sandbox: ok: it reaches github.com"):
            self.assertIn(line, block)
        self.assertNotRegex(block, r"\d+\.\d+\.\d+\.\d+|::|inside|only\.vpn|nowhere\.example|utun|en0")
        self.assertIn("exec sandbox -- curl", (self.d / "svm").read_text())

    def test_what_goes_wrong_is_said(self):
        self.source, self.name, self.getent, self.big = 1, "", 2, (28, "1200000 20.1")
        self.tool("sekimore-vm", "exit 7")
        rc, out = self.run_it("--once", "--name", "only.vpn.example")
        for line in ("to --host 1: NOT SEEN: this Mac gets there, the gw VM does not", "--name 1: DIFFERENT: only this Mac finds it",
                     "large download: STOPPED (curl's exit code 28): 1.2 MB in 20 s", "sandbox: does not reach github.com (curl's exit code 7)"):
            self.assertIn(line, out)

    def test_no_answer_is_not_a_finding(self):
        self.source = 0
        self.tool("sekimore-vm", "exit 125")
        for getent in "gone", 1:
            self.getent = getent
            out = self.run_it("--once", "--name", "only.vpn.example")[1]
            for line in "--name 1: NOT KNOWN", "a public name: NOT KNOWN", "sandbox: NOT KNOWN":
                self.assertIn(line, out)
            self.assertNotIn("DIFFERENT", out)

    def test_names_that_are_none(self):
        for bad in "a..b", "-x.example", "x;y":
            self.assertEqual(self.run_it("--once", "--name=" + bad)[0], 2)

    def switched(self, *answers, route="utun4"):
        """2/4 only: a download that is held over the switch, with these answers of its file."""
        peer = "203.0.113.5:443"
        self.by("en0")

        def held():
            for i, a in enumerate(answers):
                if i == 1:
                    self.by(route)
                yield a % peer if "%s" in a else a
        self.held = held()
        self.tool("lsof", "cat %s/open; printf 'f8\\nn192.0.2.10:50009->%s\\nTST=ESTABLISHED\\n'" % (self.d, peer))
        rc, out = self.run_it(keys="s\n\ns\ns\n")
        self.assertEqual(rc, 0, out)
        self.assertNotIn("203.0.113.5", out)
        return next(x for x in out.splitlines() if "from before the switch" in x)

    def test_a_connection_from_before_the_switch(self):
        first, end = "%s 100 open", "; still held on this Mac; it began by the network, and this Mac's way to that host is now a tunnel (VPN)"
        for answers, want in (
                (["%s 200 open", "%s 800200 open", "%s 900200 open"], "STILL GETS DATA (0.9 MB in 1 s)" + end),
                (["%s 200 open", "%s 900200 open", "%s 900200 open"], "STANDS STILL (nothing in the last 0 s)" + end),
                (["%s 200 open", "%s 100200 open", "%s 200200 open"], "NOT KNOWN: little came (0.2 MB in 1 s), which may be what was in buffers" + end),
                (["%s 200 broken"], "BROKEN OFF" + end),
                (["%s 200 open", "%s 900 done"], "NOT KNOWN: it was complete" ),
                (["%s 200 open", "", ""], "NOT KNOWN: the gw VM has no word of it" + end)):
            with self.subTest(want):
                self.assertIn(want, self.switched(first, *answers))
        self.assertIn("is now the network", self.switched(first, "%s 200 open", "%s 800200 open", "%s 900200 open", route="en0"))
        self.assertIn("NOT KNOWN: it did not start", self.switched("- 0 broken"))
        self.assertTrue(any("systemctl stop sekivm-held" in a for a in self.asked[-3:]))

    def test_the_vms_are_down(self):
        (self.d / "run/gw.sock").unlink()
        rc, out = self.run_it("--once")
        self.assertEqual(rc, 1)
        self.assertIn("sekimore-vm up", out)


class OwnTools(unittest.TestCase):
    """What the stand-ins above assume of pgrep, lsof, ifconfig and route, with the real ones."""

    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.home = os.path.realpath(t.name)
        self.addCleanup(os.environ.pop, "SEKIMORE_VM_HOME", None)
        os.environ["SEKIMORE_VM_HOME"] = self.home

    @unittest.skipUnless(shutil.which("lsof"), "no lsof")
    def test_every_open_connection_is_seen(self):
        srv = socket.create_server(("127.0.0.1", 0))
        self.addCleanup(srv.close)
        port = srv.getsockname()[1]
        # one process with three, as gvproxy has them; bash has the name that is looked for
        p = subprocess.Popen([self.home + "/exe/gvproxy", "-c", "for f in 5 6 7; do eval \"exec $f<>/dev/tcp/127.0.0.1/%d\"; done; read x" % port],
                             executable="/bin/bash", stdin=subprocess.PIPE)
        self.addCleanup(p.wait)
        self.addCleanup(p.kill)
        self.addCleanup(p.stdin.close)
        srv.settimeout(10)
        want = set()
        for _ in range(3):
            c, peer = srv.accept()
            self.addCleanup(c.close)
            want.add(("127.0.0.1", peer[1], "127.0.0.1:%d" % port))
        self.assertEqual(way_out.gvproxy(), want)

    @unittest.skipUnless(sys.platform == "darwin", "the Mac's own tools")
    def test_the_way_of_an_address(self):
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.connect(("192.0.2.1", 9))   # sends nothing
            self.assertEqual(way_out.leaves(s.getsockname()[0], "192.0.2.1"), "the network")


if __name__ == "__main__":
    unittest.main()
