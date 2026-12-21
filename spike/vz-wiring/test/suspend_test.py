#!/usr/bin/env python3
"""Unit checks for SUSPEND=1 (Issue #26), no VM: the folder sync across a suspend (the guest
frozen and its vsock socket gone for a while, changes on the host meanwhile, a put cut in the
middle), the guest agent with a clock that jumps or stands still, a guest clock an hour off,
and suspend_check.py's parsing. Standard library only:  python3.9 test/suspend_test.py"""
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
KIT = os.path.dirname(HERE)
SYNC_PY = os.path.join(KIT, "guest", "sync", "sync.py")
sys.path.insert(0, KIT)
sys.path.insert(0, os.path.join(KIT, "guest", "sync"))
import suspend_check  # noqa: E402
import sync as core  # noqa: E402

# the guest agent with its wall clock moved by OFFSET seconds (the guest's clock after a resume)
OFFSET_AGENT = """import runpy, sys, time
off = float(sys.argv[1]); rt, rn = time.time, time.time_ns
time.time = lambda: rt() + off
time.time_ns = lambda: rn() + int(off * 1e9)
sys.argv = sys.argv[2:]
runpy.run_path(sys.argv[0], run_name="__main__")
"""


def wait(cond, timeout, step=0.1):
    end = time.time() + timeout
    while time.time() < end:
        try:
            if cond():
                return True
        except (OSError, ValueError):
            pass
        time.sleep(step)
    return False


def rd(p):
    try:
        with open(p) as f:
            return f.read()
    except OSError:
        return None


def wr(p, s):
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w") as f:
        f.write(s)


class Proxy:
    """vfkit's vsock socket: connections to path are joined to the guest's listener at target.
    close() is vfkit exiting at a save: the socket and every connection through it go away."""

    def __init__(self, path, target, cut_results=False):
        self.path, self.target, self.conns, self.cut_results = path, target, [], cut_results
        self.cut = threading.Event()
        self.ls = socket.socket(socket.AF_UNIX)
        self.ls.bind(path)
        self.ls.listen(8)
        threading.Thread(target=self.loop, daemon=True).start()

    def loop(self):
        while True:
            try:
                c, _ = self.ls.accept()
            except OSError:
                return
            g = socket.socket(socket.AF_UNIX)
            try:
                g.connect(self.target)
            except OSError:
                c.close()
                continue
            self.conns += [c, g]
            for a, b, up in ((c, g, False), (g, c, True)):
                threading.Thread(target=self.pump, args=(a, b, up), daemon=True).start()

    def pump(self, a, b, up):
        try:
            while True:
                d = a.recv(65536)
                if not d:
                    break
                if up and self.cut_results and b'"results"' in d:
                    # the guest's answer to a put is lost: the link goes (as at a save) first
                    self.close()
                    self.cut.set()
                    return
                b.sendall(d)
        except OSError:
            pass
        try:
            b.shutdown(socket.SHUT_WR)
        except OSError:
            pass

    def close(self):
        self.ls.close()
        try:
            os.unlink(self.path)
        except FileNotFoundError:
            pass
        for c in self.conns:
            try:
                c.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            c.close()


class Stand(object):
    """a VM folder served by the real guest agent behind a proxy, and folders.py on the host"""

    def __init__(self, offset=0.0):
        self.d = tempfile.mkdtemp(prefix="suspend-test-")
        self.vm = os.path.join(self.d, "vm")
        self.host = os.path.join(self.d, "host")
        self.state = os.path.join(self.d, "state")
        os.makedirs(self.vm)
        self.sock = os.path.join(self.d, "v.sock")
        self.guest = self.sock + ".guest"
        argv = [sys.executable, SYNC_PY, "agent", "--unix", self.guest, "--base", self.vm,
                "--trash", self.vm + "-trash", "--timeout", "3"]
        if offset:
            argv = [sys.executable, "-c", OFFSET_AGENT, str(offset)] + argv[1:]
        self.agent = subprocess.Popen(argv, start_new_session=True)
        assert wait(lambda: os.path.exists(self.guest), 10)
        self.proxy = Proxy(self.sock, self.guest)
        cfg = os.path.join(self.d, "folders.json")
        with open(cfg, "w") as f:
            json.dump({"folders": [{"name": "work", "vm": self.vm, "host": self.host, "driver": "sync",
                                    "options": {"direction": "two-way"}}]}, f)
        self.log = open(os.path.join(self.d, "folders.log"), "wb")
        self.folders = subprocess.Popen(
            [sys.executable, os.path.join(KIT, "folders.py"), "run", "--config", cfg, "--state", self.state,
             "--connect", "unix:" + self.sock, "--interval", "0.2", "--io-timeout", "2", "--retry", "0.5",
             "--watch", "poll"], stdout=self.log, stderr=self.log)

    def suspend(self):
        """the guest stops where it is; vfkit and its socket go away"""
        os.kill(self.agent.pid, signal.SIGSTOP)
        self.proxy.close()

    def resume(self):
        os.kill(self.agent.pid, signal.SIGCONT)
        self.proxy = Proxy(self.sock, self.guest)

    def cut_next_answer(self):
        """the next answer to a put is lost with the link (the write lands in the VM)"""
        self.proxy.close()
        self.proxy = Proxy(self.sock, self.guest, cut_results=True)

    def connects(self):
        return (rd(self.log.name) or "").count(" folders: connected")

    def same(self):
        return self.manifest(self.vm) == self.manifest(self.host)

    @staticmethod
    def manifest(root):
        t = core.Tree(root)
        try:
            return {p: list(core.key_of(r)) for p, r in t.scan().items()}
        finally:
            t.close()

    @staticmethod
    def leftovers(root):
        out = []
        for d, _, fs in os.walk(root):
            out += [f for f in fs if ".sync-conflict-" in f or f.startswith(core.TMP_PREFIX)]
        return out

    def close(self):
        for p in (self.folders, self.agent):
            try:
                os.kill(p.pid, signal.SIGCONT)
            except OSError:
                pass
            p.kill()
            p.wait()
        self.log.close()
        try:
            self.proxy.close()
        except OSError:
            pass
        shutil.rmtree(self.d, ignore_errors=True)


class SyncAcrossSuspend(unittest.TestCase):
    def setUp(self):
        self.s = Stand()

    def tearDown(self):
        self.s.close()

    def log_tail(self):
        return (rd(self.s.log.name) or "")[-2000:]

    def test_long_pause(self):
        s = self.s
        wr(os.path.join(s.vm, "a/vm-before.txt"), "vm before\n")
        wr(os.path.join(s.host, "a/host-before-1.txt"), "host before 1\n")
        wr(os.path.join(s.host, "a/host-before-2.txt"), "host before 2\n")
        self.assertTrue(wait(lambda: rd(os.path.join(s.host, "a/vm-before.txt")) == "vm before\n"
                             and rd(os.path.join(s.vm, "a/host-before-2.txt")) == "host before 2\n", 20))
        links = s.connects()
        # in flight: a change on each side, and a large file from the host, then the save
        wr(os.path.join(s.vm, "a/vm-last.txt"), "vm last\n")
        wr(os.path.join(s.host, "a/host-last.txt"), "host last\n")
        big = os.urandom(24 << 20)
        with open(os.path.join(s.host, "a/big.bin"), "wb") as f:
            f.write(big)
        time.sleep(0.6)
        s.suspend()
        # while suspended: the host changes the folder; folders.py keeps failing to connect
        wr(os.path.join(s.host, "a/host-before-1.txt"), "host before 1 edited while suspended\n")
        os.unlink(os.path.join(s.host, "a/host-before-2.txt"))
        for i in range(3):
            wr(os.path.join(s.host, "a/host-during-%d.txt" % i), "during %d\n" % i)
        time.sleep(8)  # several --io-timeout and --retry periods
        s.resume()
        vm = s.vm

        def arrived():
            return (rd(os.path.join(vm, "a/host-before-1.txt")) == "host before 1 edited while suspended\n"
                    and not os.path.exists(os.path.join(vm, "a/host-before-2.txt"))
                    and all(rd(os.path.join(vm, "a/host-during-%d.txt" % i)) == "during %d\n" % i for i in range(3))
                    and rd(os.path.join(vm, "a/host-last.txt")) == "host last\n"
                    and rd(os.path.join(s.host, "a/vm-last.txt")) == "vm last\n"
                    and os.path.exists(os.path.join(vm, "a/big.bin"))
                    and os.path.getsize(os.path.join(vm, "a/big.bin")) == len(big))
        self.assertTrue(wait(arrived, 60), "the changes did not all arrive: " + self.log_tail())
        self.assertTrue(wait(s.same, 20), "the two sides differ")
        with open(os.path.join(vm, "a/big.bin"), "rb") as f:
            self.assertEqual(f.read(), big)
        self.assertEqual(s.leftovers(s.vm) + s.leftovers(s.host), [], "conflict copies or temp files")
        self.assertGreater(s.connects(), links, "folders.py did not connect again")
        with open(os.path.join(s.state, "work", "status.json")) as f:
            st = json.load(f)
        self.assertFalse(st.get("paused"), st)

    def test_two_suspends_in_a_row(self):
        s = self.s
        wr(os.path.join(s.vm, "x.txt"), "1\n")
        self.assertTrue(wait(lambda: rd(os.path.join(s.host, "x.txt")) == "1\n", 20))
        for n in (2, 3):
            s.suspend()
            wr(os.path.join(s.host, "x.txt"), "%d\n" % n)
            time.sleep(3)
            s.resume()
            self.assertTrue(wait(lambda: rd(os.path.join(s.vm, "x.txt")) == "%d\n" % n, 30), "cycle %d: %s" % (n, self.log_tail()))
        self.assertTrue(wait(s.same, 10))
        self.assertEqual(s.leftovers(s.vm) + s.leftovers(s.host), [])


class LostAnswer(unittest.TestCase):
    """a put that landed in the VM but whose answer the link lost (the save came between them):
    after the link is back, the host's next edit of that file is not a conflict"""

    def test_put_landed_answer_lost(self):
        s = Stand()
        try:
            wr(os.path.join(s.host, "x.txt"), "1\n")
            self.assertTrue(wait(lambda: rd(os.path.join(s.vm, "x.txt")) == "1\n", 20))
            self.assertTrue(wait(s.same, 10))
            time.sleep(1)  # the base saved
            s.cut_next_answer()
            wr(os.path.join(s.host, "x.txt"), "2\n")
            self.assertTrue(s.proxy.cut.wait(20), "no put was cut")
            self.assertEqual(rd(os.path.join(s.vm, "x.txt")), "2\n")  # it landed
            wr(os.path.join(s.host, "x.txt"), "3\n")  # edited again while the link is down
            time.sleep(2)
            s.proxy = Proxy(s.sock, s.guest)
            self.assertTrue(wait(lambda: rd(os.path.join(s.vm, "x.txt")) == "3\n", 20), (rd(s.log.name) or "")[-2000:])
            self.assertTrue(wait(s.same, 10))
            self.assertEqual(s.leftovers(s.vm) + s.leftovers(s.host), [], (rd(s.log.name) or "")[-2000:])
        finally:
            s.close()


class GuestClockOff(unittest.TestCase):
    """the guest's wall clock an hour behind (as after a resume, before it is set) or ahead: the
    guest agent's file ages are wrong, the sync must still move both ways and not conflict"""

    def run_with(self, offset):
        s = Stand(offset)
        try:
            wr(os.path.join(s.vm, "from-vm.txt"), "vm %s\n" % offset)
            wr(os.path.join(s.host, "from-host.txt"), "host %s\n" % offset)
            ok = wait(lambda: rd(os.path.join(s.host, "from-vm.txt")) == "vm %s\n" % offset
                      and rd(os.path.join(s.vm, "from-host.txt")) == "host %s\n" % offset, 20)
            self.assertTrue(ok, (rd(s.log.name) or "")[-2000:])
            # an edit on each side, a second apart
            wr(os.path.join(s.vm, "from-vm.txt"), "vm edited\n")
            time.sleep(1)
            wr(os.path.join(s.host, "from-host.txt"), "host edited\n")
            self.assertTrue(wait(lambda: rd(os.path.join(s.host, "from-vm.txt")) == "vm edited\n"
                                 and rd(os.path.join(s.vm, "from-host.txt")) == "host edited\n", 20))
            self.assertTrue(wait(s.same, 10))
            self.assertEqual(s.leftovers(s.vm) + s.leftovers(s.host), [])
        finally:
            s.close()

    def test_behind(self):
        self.run_with(-3600.0)

    def test_ahead(self):
        self.run_with(3600.0)


class Clock(object):
    """sync.py's time module, with CLOCK_MONOTONIC moved: jump seconds added from the call after
    `after` on, or frozen at its first value"""

    def __init__(self, jump=0.0, after=1, frozen=False):
        self.jump, self.after, self.frozen, self.n, self.first = jump, after, frozen, 0, None

    def monotonic(self):
        self.n += 1
        t = time.monotonic()
        if self.frozen:
            if self.first is None:
                self.first = t
            return self.first
        return t + (self.jump if self.n > self.after else 0.0)

    def __getattr__(self, name):
        return getattr(time, name)


class AgentClock(unittest.TestCase):
    def setUp(self):
        self.real = core.time
        self.d = tempfile.mkdtemp(prefix="suspend-clock-")
        self.a, self.b = socket.socketpair()

    def tearDown(self):
        core.time = self.real
        self.a.close()
        self.b.close()
        shutil.rmtree(self.d, ignore_errors=True)

    def agent(self):
        ag = core.Agent(self.d, self.d + "-trash", fsync=False)
        if ag.watch is not None:
            ag.watch.close()
        ag.watch = None
        return ag

    def test_wait_after_a_jump(self):
        """a wait of 300s whose clock jumps an hour (the guest's monotonic clock after a resume)
        answers at once"""
        ag = self.agent()
        conn = core.Conn(self.b.fileno(), self.b.fileno(), 5)
        core.time = Clock(jump=3600)
        t = time.monotonic()
        ag.wait(conn, 300)
        self.assertLess(time.monotonic() - t, 2)
        host = core.Conn(self.a.fileno(), self.a.fileno(), 5)
        self.assertEqual(host.recv(), {"changed": False, "watching": False})

    def test_wait_with_a_frozen_clock_answers_the_next_request(self):
        """while the clock stands still the wait does not time out, but the host's next request
        ends it (the host gives up on a wait after its own --io-timeout, by its own clock)"""
        ag = self.agent()
        conn = core.Conn(self.b.fileno(), self.b.fileno(), 5)
        core.time = Clock(frozen=True)
        host = core.Conn(self.a.fileno(), self.a.fileno(), 5)
        threading.Timer(1.0, lambda: host.send({"op": "hello", "v": core.PROTO})).start()
        t = time.monotonic()
        ag.wait(conn, 0.2)
        self.assertLess(time.monotonic() - t, 3)
        self.assertEqual(host.recv(), {"changed": False, "watching": False})

    def test_frame_cut_by_a_jump(self):
        """half a frame, then the clock jumps: the guest agent drops the link (LinkError) at once instead of
        waiting for the rest"""
        conn = core.Conn(self.b.fileno(), self.b.fileno(), 30)
        self.a.sendall(b"\x00\x00\x00\x64" + b"{" * 10)
        core.time = Clock(jump=3600, after=1)
        t = time.monotonic()
        with self.assertRaises(core.LinkError):
            conn.recv()
        self.assertLess(time.monotonic() - t, 2)

    def test_serve_keeps_an_idle_link_across_a_jump(self):
        """between requests the guest agent waits without a limit: a jump does not drop an idle link"""
        core.time = Clock(jump=3600, after=0)
        t = threading.Thread(target=core.serve, args=(self.d, self.d + "-trash", self.b.fileno(), self.b.fileno(), False, 5),
                             daemon=True)
        t.start()
        time.sleep(0.5)
        host = core.Conn(self.a.fileno(), self.a.fileno(), 5)
        host.send({"op": "hello", "v": core.PROTO})
        self.assertEqual(host.recv().get("v"), core.PROTO)


class Parsing(unittest.TestCase):
    def test_support_line(self):
        log = ('time="2026-12-21T10:00:00+09:00" level=info msg="sekimore-vm: save/restore support: no: '
               'Error Domain=VZErrorDomain Code=2 \\"Invalid virtual machine configuration.\\""\n')
        ok, text = suspend_check.support_line(log)
        self.assertFalse(ok)
        self.assertIn("VZErrorDomain Code=2", text)
        self.assertEqual(suspend_check.support_line('level=info msg="sekimore-vm: save/restore support: true"\n'),
                         (True, "true"))
        self.assertEqual(suspend_check.support_line("sekimore-vm: save/restore support: true\n"), (True, "true"))
        self.assertIsNone(suspend_check.support_line("nothing\n")[0])

    def test_restored_ms(self):
        log = "sekimore-vm: restored in 900 ms, resumed in 4 ms\nx\nsekimore-vm: restored in 812 ms, resumed in 3 ms\n"
        self.assertEqual(suspend_check.restored_ms(log), (812, 3))
        self.assertIsNone(suspend_check.restored_ms("no restore\n"))

    def test_skew_and_ticks(self):
        self.assertAlmostEqual(suspend_check.skew_of(1000.0, "940.5", 1001.0), -60.0)
        self.assertEqual(suspend_check.ticks_gap("10\n11\n12\n75\n76\n"), (63, 5))
        self.assertEqual(suspend_check.ticks_gap(""), (None, 0))
        self.assertEqual(suspend_check.fmt_skew(-61.25), "61.2s behind")

    def test_vm_stat(self):
        out = ("Mach Virtual Memory Statistics: (page size of 16384 bytes)\n"
               "Pages free:                               65536.\nPages active:  1.\n"
               "Pages speculative:                         1024.\n")
        self.assertEqual(suspend_check.vm_stat_free_mib(out), 1040)
        self.assertIsNone(suspend_check.vm_stat_free_mib("nothing"))


if __name__ == "__main__":
    unittest.main()
