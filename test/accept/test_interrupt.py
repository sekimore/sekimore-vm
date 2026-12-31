#!/usr/bin/env python3
"""accept.sh and accept-gw.sh stopped by Ctrl-C (INT to all processes of the terminal), TERM or
HUP: they still take the VMs down, write summary.md and remove the disks when asked to. The real
scripts, with stubs for the tools; no VM, no network. On macOS with its own bash 3.2."""
import json
import os
import signal
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def pinned(tool):
    p = json.loads((ROOT / "third_party" / tool / "pin.json").read_text())
    return next(a["sha256"] for a in p["artifacts"] if a["target"] == "aarch64-macos")


STUBS = {
    "uname": 'case $1 in -s) echo Darwin ;; *) echo arm64 ;; esac',
    "sw_vers": "echo 0",
    "sysctl": "echo 1073741824",
    "shasum": f'case $3 in *vfkit*) echo "{pinned("vfkit")}  x" ;; *) echo "{pinned("gvproxy")}  x" ;; esac',
    "vfkit": "echo stub",
    "gvproxy": "echo stub",
    "go": "echo go version stub",
    # hangs once, in the command that BLOCK_AT names, and logs every call
    "sekimore-vm": """echo "$1" >> "$T/calls"
echo "${SSH_AUTH_SOCK-none} ${SEKIMORE_VM_CONFIG-none}" >> "$T/persons"
if [ "$1" = "$BLOCK_AT" ] && [ ! -e "$T/blocked" ]; then : > "$T/blocked"; exec sleep 60; fi
if [ "$1" = down ] && [ -e "$T/blocked" ]; then echo "stub down"; exit "$DOWN_EXIT"; fi""",
}


class Stubbed(unittest.TestCase):
    def stubs(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        d = Path(t.name).resolve()
        (d / "bin").mkdir()
        for name, body in STUBS.items():
            f = d / "bin" / name
            f.write_text(f"#!/bin/sh\n{body}\n")
            f.chmod(0o755)
        work = d / "work"
        (work / "image").mkdir(parents=True)
        (work / "image/base.raw").touch()
        env = dict(os.environ, T=str(d), SSH_AUTH_SOCK="/persons-agent", SEKIMORE_VM_CONFIG="/persons.toml", BLOCK_AT="", DOWN_EXIT="0")
        env.update(PATH=f"{d}/bin:{env['PATH']}", WORK=str(work))
        for k, n in ("VFKIT", "vfkit"), ("GVPROXY", "gvproxy"), ("GO", "go"), ("SEKIMORE_VM", "sekimore-vm"):
            env[k] = str(d / "bin" / n)
        return d, work, env


class UsedZone(Stubbed):
    """A finished zone disk whose recipe has changed: refused, and no file is touched (Issue #148)."""

    def run_with(self, *args):
        d, work, env = self.stubs()
        zone = work / "vm-gw/zone"
        zone.mkdir(parents=True)
        for n in "disk.raw", "provisioned.ok", "recipe.txt", "sizes.json":
            (zone / n).write_text("the person's\n")
        tool = work / "bin/sekivm-cable"
        tool.parent.mkdir()
        tool.write_text("#!/bin/sh\n")
        tool.chmod(0o755)
        p = subprocess.run(
            ["/bin/bash", str(HERE / "accept-gw.sh"), "--results", str(d / "results"), "--images-only", *args],
            env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=60)
        kept = {f.name: f.read_text() for f in zone.iterdir() if f.name != "disk.raw" or f.stat().st_size < 99}
        return p.returncode, p.stdout.decode(), kept, sorted(f.name for f in (work / "vm-gw").iterdir())

    def test_refused_without_a_switch(self):
        rc, out, kept, dirs = self.run_with()
        self.assertEqual(rc, 1, out)
        self.assertRegex(out, r"deletes everything in the zone .*zone/disk\.raw\. .*--reprovision")
        self.assertEqual(set(kept.values()), {"the person's\n"}, kept)
        self.assertEqual((len(kept), dirs), (4, ["zone"]))

    def test_redone_with_one(self):
        for a in "--reprovision", "--redo-changed":
            with self.subTest(a):
                _, out, kept, _ = self.run_with(a)
                self.assertNotIn("deletes everything", out)
                self.assertNotIn("the person's\n", kept.values(), out)


class Interrupted(Stubbed):
    def run_until_signal(self, script, args, block_at, sig, down_exit=0, close_output=False):
        d, work, env = self.stubs()
        env.update(BLOCK_AT=block_at, DOWN_EXIT=str(down_exit))
        # a session of its own: what the terminal's Ctrl-C reaches is this script's processes
        p = subprocess.Popen(
            ["/bin/bash", str(HERE / script), "--results", str(d / "results"), *args],
            env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            start_new_session=True)
        end = time.monotonic() + 60
        while not (d / "blocked").exists():
            if p.poll() is not None or time.monotonic() > end:
                os.killpg(p.pid, signal.SIGKILL)
                self.fail(f"did not get to {block_at}: {p.communicate()[0].decode()}")
            time.sleep(0.05)
        before = len((d / "calls").read_text().split())
        disks = work / "vm-gw"
        self.assertTrue(script != "accept-gw.sh" or disks.exists())
        if close_output:
            p.stdout.close()   # `accept.sh | tee log`: Ctrl-C ends that tee too
        os.killpg(p.pid, sig)
        try:
            rc = p.wait(30)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, signal.SIGKILL)
            raise
        if not close_output:
            p.stdout.close()
        calls = (d / "calls").read_text().split()[before:]
        # no call has the agent or the settings of the person whose Mac it is
        ours = {f"none {work}/no-settings.toml", f"none {work}/settings.toml"}
        self.assertLessEqual(set((d / "persons").read_text().splitlines()), ours)
        found = list((d / "results").glob("*/summary.md"))
        return rc, calls, found[0].read_text() if found else "", disks.exists()

    def test_the_vms_go_down_and_the_disks_are_removed(self):
        for script, args, at in ("accept.sh", [], "down"), ("accept-gw.sh", ["--remove-disks"], "gw-config"):
            for sig in signal.SIGINT, signal.SIGTERM, signal.SIGHUP:
                for closed in False, True:
                    with self.subTest(script=script, sig=sig.name, output_closed=closed):
                        rc, calls, summary, disks = self.run_until_signal(script, args, at, sig, close_output=closed)
                        self.assertEqual((rc, calls), (1, ["down"]))
                        self.assertIn("| run | FAIL | interrupted |", summary)
                        self.assertFalse(disks)

    def test_a_down_that_fails_is_a_row_and_keeps_the_disks(self):
        rc, calls, summary, disks = self.run_until_signal(
            "accept-gw.sh", ["--remove-disks"], "gw-config", signal.SIGINT, down_exit=1)
        self.assertEqual((rc, calls), (1, ["down"]))
        self.assertRegex(summary, r"\| cleanup\.down \| FAIL \| .*stub down")
        self.assertTrue(disks)


if __name__ == "__main__":
    unittest.main()
