#!/usr/bin/env python3
"""Unit checks for onevm.py (Issue #29): bench rows and their verdict, footprint parsing, the
memory comparison; and kit.py's ONEVM=1 topology. Standard library only:  python3.9 test/onevm_test.py"""
import io
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import onevm  # noqa: E402

KIT = os.path.join(HERE, "..", "kit.py")


def bench_file(d, name, values):
    p = os.path.join(d, name)
    with open(p, "w") as f:
        for k, v in values.items():
            f.write("bench.%s %s\n" % (k, v))
        f.write("some other line\n")
    return p


def run(argv):
    out = io.StringIO()
    with redirect_stdout(out):
        rc = onevm.main(argv)
    return rc, [line.split(" ", 2) for line in out.getvalue().splitlines()]


BASE = {"create": "4.000", "git-status": "0.200", "wt-add": "1.500", "npm-install": "30.0", "npm-ci": "8.000", "build": "10.000"}


class Bench(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.base = bench_file(self.d, "solo", BASE)

    def rows(self, sandbox, trusted):
        s = bench_file(self.d, "s", sandbox)
        t = bench_file(self.d, "t", trusted)
        rc, rows = run(["bench", "--run", "sandbox=" + s, "--run", "trusted=" + t, "--base", "solo=" + self.base])
        self.assertEqual(rc, 0)
        return {r[0]: (r[1], r[2]) for r in rows}

    def test_same_speed_passes(self):
        r = self.rows(BASE, {k: "%.3f" % (float(v) * 1.2) for k, v in BASE.items()})
        self.assertEqual(r["onevm.bench.same"][0], "PASS")
        self.assertIn("sandbox 0.20s (x1.00), trusted 0.24s (x1.20); solo 0.20s", r["onevm.bench.git-status"][1])
        self.assertEqual(len([k for k in r if k.startswith("onevm.bench.")]), 7)

    def test_slower_is_info_much_slower_fails(self):
        s = dict(BASE, build="13.000")
        self.assertEqual(self.rows(s, BASE)["onevm.bench.same"], ("INFO", "above x1.25: sandbox build x1.30"))
        s = dict(BASE, **{"git-status": "0.400"})
        st, d = self.rows(s, BASE)["onevm.bench.same"]
        self.assertEqual(st, "FAIL")
        self.assertIn("sandbox git-status x2.00", d)

    def test_npm_install_is_not_judged(self):
        r = self.rows(dict(BASE, **{"npm-install": "300"}), BASE)
        self.assertEqual(r["onevm.bench.same"][0], "PASS")
        self.assertIn("x10.00", r["onevm.bench.npm-install"][1])

    def test_not_measured_is_info_not_pass(self):
        s = dict(BASE, build="none no typescript in node_modules")
        r = self.rows(s, BASE)
        self.assertEqual(r["onevm.bench.same"], ("INFO", "not compared: sandbox build"))
        self.assertIn("sandbox not measured (no typescript in node_modules)", r["onevm.bench.build"][1])
        t = dict(BASE)
        del t["wt-add"]
        r = self.rows(BASE, t)
        self.assertIn("trusted no result", r["onevm.bench.wt-add"][1])
        self.assertEqual(r["onevm.bench.same"][0], "INFO")

    def test_git_status_runs_and_memory_are_shown(self):
        extra = {"git-status.runs": "0.013 0.040 0.039", "cgroup": "memory 900 of 1536 MiB, file 600 MiB, slab 120 MiB"}
        r = self.rows(dict(BASE, **extra), BASE)
        st, d = r["onevm.bench.git-status.detail"]
        self.assertEqual(st, "INFO")
        self.assertIn("sandbox: runs 0.013 0.040 0.039; memory 900 of 1536 MiB, file 600 MiB, slab 120 MiB", d)
        self.assertNotIn("trusted", d)  # no such lines: not listed
        # the extra lines are not bench keys: the judgement is unchanged
        self.assertEqual(r["onevm.bench.same"][0], "PASS")

    def test_no_detail_row_without_runs(self):
        self.assertNotIn("onevm.bench.git-status.detail", self.rows(BASE, BASE))

    def test_missing_base_file(self):
        s = bench_file(self.d, "s", BASE)
        rc, rows = run(["bench", "--run", "sandbox=" + s, "--base", "solo=" + os.path.join(self.d, "nope")])
        r = {x[0]: (x[1], x[2]) for x in rows}
        self.assertEqual(r["onevm.bench.same"][0], "INFO")
        self.assertIn("solo no result", r["onevm.bench.create"][1])


class Mem(unittest.TestCase):
    def test_footprint_forms(self):
        self.assertEqual(onevm.footprint_mb("com.apple.Virtualization.VirtualMachine [12]: 64-bit    Footprint: 1463 MB (16384 bytes per page)"), 1463)
        self.assertEqual(onevm.footprint_mb("Physical footprint:         1.5G"), 1536)
        self.assertEqual(onevm.footprint_mb("top MEM 900M"), 900)
        self.assertIsNone(onevm.footprint_mb("physical footprint n/a (footprint: no such pid)"))
        self.assertIsNone(onevm.footprint_mb(""))

    def test_compare(self):
        rc, rows = run(["mem", "--zone", "Footprint: 2000 MB", "--solo", "Footprint: 1500 MB",
                        "--zone-used", "1800", "--solo-used", "1100", "--zone-rss", "2100", "--solo-rss", "1600"])
        r = {x[0]: (x[1], x[2]) for x in rows}
        self.assertEqual(r["onevm.mem.compare"][1], "footprint: one zone VM with two containers 2000 MB vs two VMs of one container ~ 2 x 1500 = 3000 MB: 1000 MB (33%) less")
        self.assertIn("zone VM 1800 MiB vs 2 x 1100 = 2200 MiB", r["onevm.mem.compare.guest"][1])
        self.assertIn("RSS: zone VM 2100 MiB vs 2 x 1600 = 3200 MiB", r["onevm.mem.compare.rss"][1])

    def test_not_measured(self):
        rc, rows = run(["mem", "--zone", "physical footprint n/a", "--solo", "Footprint: 1 MB"])
        self.assertEqual(rows, [["onevm.mem.compare", "INFO", "not measured: footprint zone 'physical footprint n/a', solo 'Footprint: 1 MB'"]])


class Topology(unittest.TestCase):
    def kit(self, *args, env=None):
        e = dict(os.environ, ONEVM="1")
        e.pop("SPIKE_WIRES", None)
        e.update(env or {})
        return subprocess.check_output([sys.executable, KIT] + list(args), env=e).decode().split()

    def test_vms_and_wires(self):
        self.assertEqual(self.kit("vms"), ["gw", "zone", "solo"])
        self.assertEqual(self.kit("wires"), ["a:1", "b:2", "c:3"])
        self.assertEqual(self.kit("vms", env={"ONEVM": "0"}), ["gw", "app-a", "app-b", "app-c"])


if __name__ == "__main__":
    unittest.main()
