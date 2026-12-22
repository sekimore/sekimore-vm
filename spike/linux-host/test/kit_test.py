#!/usr/bin/env python3
"""kit.py's cloud-hypervisor steps without KVM: prereq_ch, pause, snapshot and restore, driven
with a stub cloud-hypervisor / ch-remote (they record their arguments) and stubbed guests.
What the real binaries do with these lines is test/ch-argv.sh's part and the KVM run's.
    python3 test/kit_test.py
"""
import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import kit  # noqa: E402

STUB = """#!/bin/sh
echo "$(basename "$0") $*" >> "%(log)s"
case "$*" in
  --version) echo "cloud-hypervisor v55.0" ;;
  *" snapshot file://"*) d=${*##*file://}; echo '{}' > "$d/state.json"; echo '{}' > "$d/config.json"; head -c 4096 /dev/zero > "$d/memory-ranges" ;;
  *--restore*) exec sleep 60 ;;
esac
exit 0
"""


class ChSteps(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.log = os.path.join(self.d, "calls")
        for n in ("ch", "ch-remote"):
            p = os.path.join(self.d, n)
            with open(p, "w") as f:
                f.write(STUB % {"log": self.log})
            os.chmod(p, 0o755)
        os.environ.update(CH=os.path.join(self.d, "ch"), CH_REMOTE=os.path.join(self.d, "ch-remote"), SUSPEND_SECS="0")
        a = argparse.Namespace(vmm="ch", work=os.path.join(self.d, "w"), results=os.path.join(self.d, "r"))
        self.k = kit.Kit(a)
        os.makedirs(self.k.run_dir)
        os.makedirs(self.k.p("vm", kit.ZONE))
        self.k.img = self.d
        # stubbed guests: the zone answers ping and date; the guest agent says ready
        self.k.ssh = lambda vm, cmd, timeout=120: (0, "%.3f" % time.time()) if cmd.startswith("date") else \
            (0, "20 packets transmitted, 20 received, 0% packet loss\nrtt min/avg/max/mdev = 1/1.5/2/0.1 ms")
        self.k.agent = lambda vm, timeout=10.0: "ready 1.0"

    def tearDown(self):
        self.k.stop_all()
        shutil.rmtree(self.d)
        for v in ("CH", "CH_REMOTE", "SUSPEND_SECS"):
            os.environ.pop(v, None)

    def calls(self):
        with open(self.log) as f:
            return f.read().splitlines()

    def rows(self):
        return {n: (st, d) for n, st, d in self.k.rows}

    def test_prereq_ch_takes_given_binaries(self):
        self.assertTrue(self.k.prereq_ch())
        self.assertEqual(self.k.ch_remote_bin, os.environ["CH_REMOTE"])
        self.assertIn("cloud-hypervisor v55.0", self.rows()["prereq.ch.version"][1])

    def test_pause_and_snapshot(self):
        self.assertTrue(self.k.prereq_ch())
        self.k.procs[kit.ZONE] = subprocess.Popen(["sleep", "60"])
        self.k.step_pause()
        self.k.step_snapshot()
        r = self.rows()
        api = os.path.join(self.k.run_dir, kit.ZONE + ".api")
        for _ in range(50):   # the restored "VMM" is a process just started
            if any("--restore" in x for x in self.calls()):
                break
            time.sleep(0.1)
        c = self.calls()
        self.assertIn("ch-remote --api-socket %s pause" % api, c)
        self.assertIn("ch-remote --api-socket %s resume" % api, c)
        self.assertTrue(any(x.startswith("ch-remote --api-socket %s snapshot file://" % api) for x in c), c)
        self.assertTrue(any("--restore source_url=file://" in x and x.endswith(",resume=true") for x in c), c)
        for name in ("pause.cable", "snapshot.save", "snapshot.restore", "snapshot.clock", "snapshot.cable"):
            self.assertEqual(r[name][0], "PASS", (name, r[name]))

    def test_summary_masks_addresses(self):
        self.k.row("guest.gw.wan.dhcp", "PASS", "enp0s5 172.17.0.2 via 172.17.0.1, dns 192.168.5.3")
        self.k.row("cable.ping", "PASS", "app-a -> 10.100.1.1")
        self.k.summary()
        with open(os.path.join(self.k.res, "summary.md")) as f:
            s = f.read()
        self.assertNotIn("172.17.0.2", s)
        self.assertNotIn("192.168.5.3", s)
        self.assertIn("10.100.1.1", s)


if __name__ == "__main__":
    unittest.main(verbosity=2)
