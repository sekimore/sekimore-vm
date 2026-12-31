#!/usr/bin/env python3
"""way_out.py with stand-ins: a gw VM that answers on its control channel, and ifconfig, pgrep, lsof
and sekimore-vm from a folder of this test. This computer's own connections go to a listener here."""
import json
import os
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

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
        (d / "open").write_text("")
        for name, body in {"ifconfig": f"cat {d}/ifconfig", "pgrep": "echo 1", "lsof": f"cat {d}/open",
                           "sekimore-vm": 'echo "$*" >> %s/svm; exit 0' % d}.items():
            f = d / "bin" / name
            f.write_text(f"#!/bin/sh\n{body}\n")
            f.chmod(0o755)
        self.srv = socket.create_server(("127.0.0.1", 0))
        self.port = self.srv.getsockname()[1]
        self.addCleanup(self.srv.close)
        self.source = "192.0.2.10"           # where gvproxy's connection starts
        self.name = "127.0.0.1  STREAM x"    # what the gw VM finds for a name
        self.big = (0, "9000000 2.5")
        self.held = iter(())
        self.asked = []
        self.now, self.lock, self.opened = set(), threading.Lock(), 0
        l = socket.socket(socket.AF_UNIX)
        l.bind(str(d / "run/gw.sock"))
        l.listen(9)
        self.addCleanup(l.close)
        threading.Thread(target=self.serve, args=(l,), daemon=True).start()

    def opens(self, change):
        """What lsof shows: a set, as the connection of one look may still be there in the next."""
        with self.lock:
            change(self.now)
            try:
                (self.d / "open.new").write_text("".join(x + "\n" for x in ["p1", *self.now]))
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
            if not self.source:
                code = 1
            else:
                self.opened += 1
                mine = "n%s:%d->127.0.0.1:%d" % (self.source, 50000 + self.opened, self.port)
                self.opens(lambda s: s.add(mine))
                time.sleep(1.5)
                self.opens(lambda s: s.discard(mine))
        elif "getent" in cmd:
            said = self.name
        elif "size_download" in cmd:
            code, said = self.big
        elif cmd.startswith("cat /run/sekivm-held"):
            said = next(self.held, "- 0 ended")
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
                "    if h == 'nowhere.example': raise OSError()\n"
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
        for own, source, want in (
                ("en0", "127.0.0.1", "ok to an allowed host: ok: the gw VM's connection leaves by the network, "),
                ("utun4", "127.0.0.1", "ok to an allowed host: ok: the gw VM's connection leaves by a tunnel (VPN), "),
                ("utun4", "192.0.2.10", "FAIL to an allowed host: DIFFERENT: this Mac's own leaves by a tunnel (VPN), the gw VM's by the network"),
                ("en0", "192.0.2.99", "FAIL to an allowed host: DIFFERENT: this Mac's own leaves by the network, the gw VM's by an interface that is gone"),
                ("en0", None, "FAIL to an allowed host: NOT SEEN: this Mac gets there, the gw VM does not")):
            with self.subTest(own=own, source=source):
                self.source = source
                (self.d / "ifconfig").write_text(IFCONFIG.replace("lo0:", own + ":"))
                rc, out = self.run_it("--row", "127.0.0.1:%d" % self.port)
                self.assertEqual((rc, out[:len(want)]), (0, want), out)

    def test_one_look_says_all_and_no_name_or_address(self):
        self.source = "127.0.0.1"
        rc, out = self.run_it("--once", "--name", "only.vpn.example", "--name", "nowhere.example")
        self.assertEqual(rc, 0, out)
        block = out.split("---- pass on")[1]
        for line in ("to --host 1: ok: ", "--name 1: ok: the same answer", "--name 2: DIFFERENT: only the gw VM finds it",
                     "large download: ok: 9.0 MB in 2 s", "sandbox: ok: it reaches github.com"):
            self.assertIn(line, block)
        self.assertNotRegex(block, r"\d+\.\d+\.\d+\.\d+|inside|only\.vpn|nowhere\.example|utun|en0")
        self.assertIn("exec sandbox -- curl", (self.d / "svm").read_text())

    def test_what_goes_wrong_is_said(self):
        self.source, self.name, self.big = None, "", (28, "1200000 20.1")
        (self.d / "bin/sekimore-vm").write_text("#!/bin/sh\nexit 7\n")
        rc, out = self.run_it("--once", "--name", "only.vpn.example")
        for line in ("to --host 1: NOT SEEN: this Mac gets there, the gw VM does not", "--name 1: DIFFERENT: only this Mac finds it",
                     "large download: STOPPED (curl's exit code 28): 1.2 MB in 20 s", "sandbox: does not reach github.com (exit 7)"):
            self.assertIn(line, out)

    def switched(self, *answers):
        """2/4 only: a download that is held over the switch, with these answers of its file."""
        peer = "203.0.113.5:443"
        self.held = iter([a % peer if "%s" in a else a for a in answers])
        lines = "p1\nn192.0.2.10:50009->%s\n" % peer
        (self.d / "bin/lsof").write_text("#!/bin/sh\ncat %s/open; printf '%s'\n" % (self.d, lines.replace("\n", "\\n")))
        rc, out = self.run_it(keys="s\n\ns\ns\n")
        self.assertEqual(rc, 0, out)
        self.assertNotIn("203.0.113.5", out)
        return next(x for x in out.splitlines() if "from before the switch" in x)

    def test_a_connection_from_before_the_switch(self):
        for answers, want in (
                (["%s 100 open", "%s 200 open", "%s 900200 open"], "STILL GETS DATA; it began by the network, and is the same connection"),
                (["%s 100 open", "%s 200 open", "%s 200 open"], "stands still (0.0 MB in 1 s), still open on this Mac; it began by the network"),
                (["%s 100 open", "%s 200 ended", "%s 200 ended"], "ended; it began by the network")):
            with self.subTest(want):
                self.assertIn(want, self.switched(*answers))
        self.assertTrue(any("systemctl stop sekivm-held" in a for a in self.asked[-3:]))

    def test_the_vms_are_down(self):
        (self.d / "run/gw.sock").unlink()
        rc, out = self.run_it("--once")
        self.assertEqual(rc, 1)
        self.assertIn("sekimore-vm up", out)


if __name__ == "__main__":
    unittest.main()
