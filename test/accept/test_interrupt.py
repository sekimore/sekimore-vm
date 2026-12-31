#!/usr/bin/env python3
"""accept.sh and accept-gw.sh stopped by Ctrl-C (INT to all processes of the terminal), TERM or
HUP: they still take the VMs down, write summary.md and remove the disks when asked to. Also the provisioning boot: its gvproxys, and what the
person reads when a VM has no way out. The real scripts, with stubs for the tools; no VM, no network. On macOS with its own bash 3.2."""
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
import unittest.mock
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


# gvproxy: its socket as the config says, one line of log, then nothing more
GVPROXY = """import json, os, socket, sys, threading
c = json.load(open(sys.argv[sys.argv.index("-config") + 1]))
open(os.environ["T"] + "/gvproxy.pids", "a").write("%d\\n" % os.getpid())
open(os.environ["T"] + "/gvproxy.json", "a").write(json.dumps(c) + "\\n")
open(c["log-file"], "w").write("stub gvproxy\\n")
assert os.stat(c["api-token-file"]).st_mode & 0o77 == 0 and len(open(c["api-token-file"]).read()) == 64
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind(c["interfaces"]["vfkit"][len("unixgram://"):])
threading.Event().wait()
"""
# vfkit: a VM whose control channel (crates/proto/src/ctl.rs) answers from the texts in ANSWERS: the first
# whose key is in the command. No NIC's socket there: no VM
VFKIT = """import json, os, re, socket, struct, sys
if "--version" in sys.argv: sys.exit(print("stub"))
a = " ".join(sys.argv)
open(os.environ["T"] + "/vfkit.pids", "a").write("%d\\n" % os.getpid())
nic = re.search(r"virtio-net,unixSocketPath=([^,]+),mac=(\\S+)", a)
if not nic or not os.path.exists(nic.group(1)): sys.exit("no gvproxy socket: " + a)
l = socket.socket(socket.AF_UNIX)
l.bind(re.search(r"port=1025,socketURL=([^,]+)", a).group(1))
l.listen(5)
while True:
    c, _ = l.accept()
    f = c.makefile("rb")
    cmd = f.read(struct.unpack(">II", f.read(8))[1]).decode()
    said = next((v for k, v in json.loads(os.environ["ANSWERS"]).items() if k in cmd), "").encode()
    try:
        c.sendall(b"o" + struct.pack(">I", len(said)) + said + b"x" + struct.pack(">Ii", 4, 0))
    except OSError: pass
    f.close(); c.close()
    if "poweroff" in cmd: break
"""


class Provisioning(Stubbed):
    """The provisioning boot of both scripts: each VM's NIC is on a gvproxy of its own (Issue #174)."""

    def start(self, script, answers, curl="exit 0"):
        d, work, env = self.stubs()
        for name, body in ("gvproxy", GVPROXY), ("vfkit", VFKIT):
            (d / "bin" / name).write_text("#!%s\n%s" % (sys.executable, body))
        (d / "bin/curl").write_text("#!/bin/sh\n%s\n" % curl)
        (d / "bin/curl").chmod(0o755)
        (work / "bin").mkdir()
        (work / "bin/sekivm-cable").write_text("#!/bin/sh\n")
        (work / "bin/sekivm-cable").chmod(0o755)
        env.update(ANSWERS=json.dumps(answers))
        self.d, self.prov, self.env = d, work / "prov", env
        args = ["--images-only"] if script == "accept-gw.sh" else []
        p = subprocess.Popen(["/bin/bash", str(HERE / script), "--results", str(d / "results"), *args], env=env,
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)

        def end():
            if p.poll() is None:
                os.killpg(p.pid, signal.SIGKILL)
            p.communicate()
        self.addCleanup(end)
        return p

    def pids(self, tool):
        f = self.d / (tool + ".pids")
        return [int(x) for x in f.read_text().split()] if f.exists() else []

    def nothing_is_left(self):
        for tool in "gvproxy", "vfkit":
            pids = self.pids(tool)
            self.assertEqual(len(pids), 2, tool)
            for p in pids:
                with self.assertRaises(ProcessLookupError, msg=tool):
                    os.kill(p, 0)
        self.assertEqual(list(self.prov.iterdir()), [])

    def result(self, name):
        return next((self.d / "results").glob("*/" + name)).read_text()

    def test_no_way_out_says_what_to_look_at_and_ends_both(self):
        no = {"base64 -d": "FAIL connection: https://mirror.example/x: timed out", "sekivm-provision.log": "the whole log"}
        for script in "accept-gw.sh", "accept.sh":
            for curl, host in ("exit 0", "this Mac itself reaches"), ("exit 7", "this Mac itself does not reach"):
                with self.subTest(script=script, host=host):
                    p = self.start(script, no, curl)
                    out = p.communicate(timeout=60)[0].decode()
                    self.assertEqual(p.returncode, 1, out)
                    self.assertRegex(out, r"FAIL +gw\.network .*https://mirror\.example/x: timed out\. " + host + ".*VPN.*firewall")
                    self.assertNotIn("gw.provision ", out)
                    self.assertEqual(self.result("gw-provision.log"), "the whole log")
                    self.assertEqual(self.result("gw-provision-gvproxy.log"), "stub gvproxy\n")
                    self.nothing_is_left()

    def test_apts_own_errors_are_in_the_row(self):
        said = {"base64 -d": "ok fetched", "/var/lib/sekivm/provisioned": "FAIL apt-get install x",
                "sekivm-provision.log": "Get:1 fine\nErr:2 https://mirror.example y\n  Connection failed\nE: Unable to fetch\nsekivm: FAIL apt-get install x\n"}
        for script in "accept-gw.sh", "accept.sh":
            with self.subTest(script):
                p = self.start(script, said)
                out = p.communicate(timeout=120)[0].decode()
                self.assertRegex(out, r"PASS +gw\.network .*ok fetched")
                self.assertRegex(out, r"FAIL +gw\.provision .*Err:2 https://mirror\.example y \| *Connection failed \| E: Unable to fetch")
                self.assertNotIn("Get:1 fine", out)
                self.nothing_is_left()

    def test_a_failed_image_has_the_logs_too(self):
        p = self.start("accept-gw.sh", {"sha256sum": pinned("gvproxy") + "  x", "python3 -": "ok fetched", "provisioned": "ok",
                                        "sekivm-provision.log": "the whole log", "gw-image": "FAIL the build"})
        out = p.communicate(timeout=60)[0].decode()
        self.assertRegex(out, r"FAIL +gw\.image .*FAIL the build")
        self.assertEqual(self.result("gw-provision.log"), "the whole log")
        for vm in "gw", "zone":
            self.assertEqual(self.result(vm + "-provision-gvproxy.log"), "stub gvproxy\n")
        self.nothing_is_left()

    def test_a_proxy_that_only_the_mac_has_is_named(self):
        for proxy in "", "http://proxy.example:3128":
            with self.subTest(proxy), unittest.mock.patch.dict(os.environ, https_proxy=proxy):
                p = self.start("accept-gw.sh", {"base64 -d": "FAIL connection: x"})
                out = p.communicate(timeout=60)[0].decode()
                self.assertEqual("by the proxy that your environment names" in out, bool(proxy), out)
                self.assertNotIn("proxy.example", out)

    def test_what_a_killed_run_left_is_ended_by_the_next(self):
        p = self.start("accept-gw.sh", {"base64 -d": "ok fetched"})
        self.wait_for_both()
        p.kill()
        p.wait(10)
        old = self.pids("gvproxy") + self.pids("vfkit")
        for x in old:
            os.kill(x, 0)   # they are there
        env = dict(self.env, ANSWERS=json.dumps({"base64 -d": "FAIL connection: x"}))
        q = subprocess.run(p.args, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=60)
        self.assertIn("gw.network", q.stdout.decode())
        for x in old:
            with self.assertRaises(ProcessLookupError):
                os.kill(x, 0)

    def wait_for_both(self):
        end = time.monotonic() + 30
        while len(self.pids("vfkit")) < 2 and time.monotonic() < end:
            time.sleep(0.05)

    def test_stopped_in_the_middle(self):
        for script in "accept-gw.sh", "accept.sh":
            for sig in signal.SIGINT, signal.SIGTERM, signal.SIGHUP:
                with self.subTest(script=script, sig=sig.name):
                    p = self.start(script, {"base64 -d": "ok fetched"})
                    self.wait_for_both()
                    # each has the lease for its own VM's MAC, and no port of the host is forwarded
                    cs = [json.loads(x) for x in (self.d / "gvproxy.json").read_text().splitlines()]
                    self.assertEqual([c["stack"]["dhcpStaticLeases"] for c in cs],
                                     [{"192.168.127.2": "02:5e:c0:00:00:0%d" % n} for n in (1, 3)])
                    self.assertFalse(any("forwards" in c or "forwards" in c["stack"] for c in cs))
                    os.killpg(p.pid, sig)
                    out = p.communicate(timeout=30)[0].decode()
                    self.assertEqual(p.returncode, 1, out)
                    self.nothing_is_left()

    def test_a_gvproxy_that_does_not_start(self):
        d, work, env = self.stubs()
        (work / "bin").mkdir()
        (work / "bin/sekivm-cable").write_text("#!/bin/sh\n")
        (work / "bin/sekivm-cable").chmod(0o755)
        p = subprocess.run(["/bin/bash", str(HERE / "accept-gw.sh"), "--results", str(d / "results"), "--images-only"],
                           env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=60)
        self.assertEqual(p.returncode, 1)
        self.assertRegex(p.stdout.decode(), r"gvproxy for gw ended: stub")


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


class Again(unittest.TestCase):
    """again() of the images' scripts, taken from the file that has it. The network is a stand-in: `timeout`
    is the look at the mirror, one letter of LOOKS each (y: reached); time passes by SECONDS alone."""

    def again(self, tries, works_at, looks, seconds=0, takes=0):
        text = (ROOT / "spike/win-cable/guest/provision.sh").read_text()
        text = text.split("cat > /usr/local/lib/sekivm/again.sh <<'EOF'\n")[1].split("\nEOF\n")[0]
        with tempfile.TemporaryDirectory() as d:
            p = subprocess.run(["bash", "-euc", text.replace("/run/", d + "/") + """
n=0 at=$2 looks=$3
sleep() { SECONDS=$((SECONDS + $4)); }
timeout() { local l=${looks:0:1}; looks=${looks:1}; [ "${l:-n}" = y ]; }
work() { n=$((n + 1)) SECONDS=$((SECONDS + $5)); [ $n -ge $at ]; }
if again $1 work; then echo "ok $n"; else echo "no $n$(no_network)"; fi""".replace("$4", str(seconds)).replace("$5", str(takes)),
                                "x", str(tries), str(works_at), looks], stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=20)
        return p.stdout.decode().strip(), p.stderr.decode()

    def test_a_network_that_is_gone_costs_no_try(self):
        self.assertEqual(self.again(2, 1, ""), ("ok 1", ""))
        self.assertEqual(self.again(2, 2, "y")[0], "ok 2")
        self.assertEqual(self.again(2, 9, "yy")[0], "no 2")
        out, err = self.again(1, 3, "nnnnynny")
        self.assertEqual(out, "ok 3")
        self.assertEqual((err.count("no network since"), err.count("the network is back")), (2, 2), err)

    def test_a_long_step_has_all_of_the_wait(self):
        self.assertEqual(self.again(2, 2, "nnnnnny", 60, 700)[0], "ok 2")
        self.assertEqual(self.again(2, 3, "nnnnnyy", 60, 700)[0], "ok 3")

    def test_it_ends_and_says_why(self):
        out, _ = self.again(2, 99, "", 60)
        self.assertRegex(out, r"^no 1; the VM has no network since \d\d:\d\d:\d\d UTC: does this computer reach .* run the same command again")
        # it comes and goes, and the command never works: an end all the same
        self.assertRegex(self.again(2, 99, "ny" * 50, 60)[0], r"^no \d+; the VM has no network since ")
        self.assertRegex(self.again(2, 99, "ny" * 5 + "yy", 60)[0], r"^no \d$")


if __name__ == "__main__":
    unittest.main()
