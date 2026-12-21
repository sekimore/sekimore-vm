#!/usr/bin/env python3
"""SUSPEND=1 (Issue #26): suspend a zone VM to a file and resume it, and check what survives.
One PASS / FAIL / INFO line per check on stdout (suspend.sh turns them into summary rows).

Runs on the Mac (macOS system python3 3.9, standard library only) and, with stand-ins, in
test/dry-run.sh. The zone VM (app-a) runs the patched vfkit (vfkit-suspend.patch); the launcher
(kit.py launch) restarts it from the saved state when run/restore-<vm> appears.

  setup        save/restore support as vz reports it, folders.py on the sync link (vsock 7000),
               a nested container that writes a tick every second
  each cycle   files changed on both sides and synced; a long ssh session started; a change on
               each side right before the save (in flight); POST /vm/save; vfkit and the VM's
               VirtualMachine process exit; changes on the host while the VM is suspended;
               run/restore-<vm>; the first new ssh is "ready"; then the clock, the wire to the gw
               VM, ssh into the container, the sync link and the files, docker and the nested
               container

Every wait is bounded; a check that cannot run says INFO "not measured".
"""
import argparse
import http.client
import json
import os
import re
import shlex
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import mem  # noqa: E402  (Footprint: the VirtualMachine process's physical footprint)
import sync_check as sc  # noqa: E402  (vm(), vm_manifest(), host_manifest(), wait(), Daemon)

A = None
FAILS = 0
CONFLICT = ".sync-conflict-"


def row(name, st, detail):
    global FAILS
    if st == "FAIL":
        FAILS += 1
    sys.stdout.write("%s %s %s\n" % (name, st, str(detail).replace("\n", " ")[:300]))
    sys.stdout.flush()


def check(name, ok, good, bad=None):
    row(name, "PASS" if ok else "FAIL", good if ok else (bad or good))
    return ok


def run(cmd, timeout=60):
    """(rc, output) of a host command line (a shell prefix from the arguments + one argument)."""
    try:
        p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
        return p.returncode, p.stdout.decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        return 124, "timed out after %ds" % timeout
    except OSError as e:
        return 127, str(e)


def dev(cmd, timeout=120):
    """a command in the dev container (ssh to its sshd over vsock 2222 on the Mac)"""
    return run(shlex.split(A.dev_exec) + [cmd], timeout)


def last_line(out):
    lines = [x for x in out.strip().splitlines() if x.strip()]
    return lines[-1].strip() if lines else ""


def read(path, default=""):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return default


def pid_of(name):
    s = read(os.path.join(A.run, name)).strip()
    return int(s) if s.isdigit() else None


def gone_at(pids, t0, timeout):
    """{pid: seconds after t0 when it was gone, or None}, waiting up to timeout for all of them"""
    out = {p: None for p in pids if p}
    end = time.time() + timeout
    while any(v is None for v in out.values()) and time.time() < end:
        for p in out:
            if out[p] is None and not mem.alive(p):
                out[p] = time.time() - t0
        time.sleep(0.1)
    return out


# ---- parsing (unit-tested in test/suspend_test.py) ---------------------------------------------

SUPPORT_RE = re.compile(r"sekimore-vm: save/restore support: (.*?)\"?$")
RESTORED_RE = re.compile(r"sekimore-vm: restored in (\d+) ms, resumed in (\d+) ms")


def support_line(log):
    """the last 'save/restore support' line of a vfkit log: (True | False | None, text)"""
    found = None
    for ln in log.splitlines():
        m = SUPPORT_RE.search(ln)
        if m:
            found = m.group(1).strip()
    if found is None:
        return None, "no 'save/restore support' line in the vfkit log"
    return found == "true", found


def restored_ms(log):
    """(restore ms, resume ms) from the last restore line of a vfkit log, or None"""
    m = None
    for m in RESTORED_RE.finditer(log):
        pass
    return (int(m.group(1)), int(m.group(2))) if m else None


def skew_of(t_host0, guest, t_host1):
    """guest clock minus host clock, the host's time taken as the middle of the round trip"""
    return float(guest) - (t_host0 + t_host1) / 2.0


def ticks_gap(out):
    """the largest step between consecutive integer ticks (seconds) in the output, and the count"""
    ts = [int(x) for x in out.split() if x.isdigit()]
    gaps = [b - a for a, b in zip(ts, ts[1:])]
    return (max(gaps) if gaps else None), len(ts)


def vm_stat_free_mib(out):
    """free + speculative pages from macOS vm_stat output, in MiB, or None"""
    m = re.search(r"page size of (\d+) bytes", out)
    if not m:
        return None
    page = int(m.group(1))
    n = 0
    for key in ("Pages free", "Pages speculative"):
        k = re.search(r"^%s:\s+(\d+)\." % key, out, re.M)
        if k:
            n += int(k.group(1))
    return n * page >> 20


# ---- the pieces ------------------------------------------------------------------------------------

def rest_post(path, body, timeout):
    """POST to the patched vfkit's REST socket: (status, parsed JSON or text)"""
    class Conn(http.client.HTTPConnection):
        def connect(self):
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.settimeout(timeout)
            s.connect(A.rest)
            self.sock = s

    c = Conn("localhost", timeout=timeout)
    try:
        c.request("POST", path, body=json.dumps(body), headers={"Content-Type": "application/json"})
        r = c.getresponse()
        data = r.read().decode("utf-8", "replace")
        try:
            return r.status, json.loads(data)
        except ValueError:
            return r.status, data
    finally:
        c.close()


def host_free():
    rc, out = run(["vm_stat"], 20)
    return vm_stat_free_mib(out) if rc == 0 else None


def guest_clock():
    """(skew in seconds, guest's RTC skew or None): the guest clock and its RTC minus the host's"""
    t0 = time.time()
    rc, out = sc.vm("date +%s.%N; cat /sys/class/rtc/rtc0/since_epoch 2>/dev/null || echo none", timeout=30)
    t1 = time.time()
    lines = out.split()
    if rc != 0 or not lines:
        return None, None
    try:
        g = skew_of(t0, lines[0], t1)
    except ValueError:
        return None, None
    rtc = skew_of(t0, lines[1], t1) if len(lines) > 1 and lines[1].isdigit() else None
    return g, rtc


def fmt_skew(s):
    if s is None:
        return "unknown"
    return "%.1fs %s" % (abs(s), "behind" if s < 0 else "ahead")


def setup():
    ok, text = support_line(read(os.path.join(A.run, A.vm + ".vfkit.log")))
    if ok is None:
        row("suspend.validate", "FAIL", "%s: is app-a running the patched vfkit?" % text)
    else:
        check("suspend.validate", ok, "vz can save this configuration (ValidateSaveRestoreSupport)",
              "vz: %s" % text)
    cfg = os.path.join(A.work, "suspend-folders.json")
    sc.write_config(cfg, [{"name": "work", "vm": A.vm_root, "host": A.host, "driver": "sync",
                           "options": {"direction": "two-way"}}])
    d = sc.Daemon(cfg, A.state, A.connect)
    t0 = time.time()
    sc.vm("mkdir -p %s && echo ready > %s" % (sc.vq(sc.vpath("suspend")), sc.vq(sc.vpath("suspend/ready.txt"))))
    t = sc.wait(lambda: read(os.path.join(A.host, "suspend", "ready.txt")) == "ready\n", A.sync_timeout, 0.5)
    check("suspend.sync.start", t is not None, "folders.py on vsock %s: the VM's work folder in sync with %s after %.1fs" % (
        A.connect.rsplit("-", 1)[-1].split(".")[0], A.host_shown, time.time() - t0),
          "suspend/ready.txt made in the VM is not on the host after %ds (see sync-folders.log)" % A.sync_timeout)
    rc, out = dev("docker rm -f suspend-tick >/dev/null 2>&1; docker run -d --name suspend-tick alpine "
                  "sh -c 'while :; do date +%s; sleep 1; done'", timeout=300)
    check("suspend.nested.start", rc == 0, "a nested container (alpine) in dev writes a tick every second",
          "docker run in dev: %s" % last_line(out))
    return d


def connected(log_path):
    return read(log_path).count(" folders: connected")


def cycle(c, d):
    """one suspend and resume; False when the VM did not come back (no later cycle then)"""
    p = "suspend/c%d" % c
    n = "suspend.c%d" % c
    hp = os.path.join(A.host, p)
    vm_files = {"vm-before-%d.txt" % i: "c%d vm-before %d\n" % (c, i) for i in (1, 2, 3)}
    host_files = {"host-before-%d.txt" % i: "c%d host-before %d\n" % (c, i) for i in (1, 2, 3)}
    sc.vm("mkdir -p %s && cd %s && %s" % (sc.vq(sc.vpath(p)), sc.vq(sc.vpath(p)), " && ".join(
        "printf %%s %s > %s" % (sc.vq(v), k) for k, v in vm_files.items())))
    for k, v in host_files.items():
        sc.wr(os.path.join(hp, k), v.encode())

    def synced_before():
        m = sc.vm_manifest(p)
        return all(read(os.path.join(hp, k)) == v for k, v in vm_files.items()) and all(k in m for k in host_files)

    t = sc.wait(synced_before, A.sync_timeout, 0.5)
    if not check(n + ".sync.before", t is not None, "3 files made in the VM and 3 on the host synced in %.1fs" % (t or 0),
                 "not in sync after %ds" % A.sync_timeout):
        return True
    # the guest's memory in use, for the state file's size
    rc, used = sc.vm("free -m | awk '/^Mem:/ { print $3 }'", timeout=30)
    used = last_line(used) if rc == 0 else "?"
    # a long ssh session into the VM, open across the suspend
    sess_out = os.path.join(A.run, "suspend-session-c%d.out" % c)
    with open(sess_out, "wb") as so:
        sess = subprocess.Popen(shlex.split(A.vm_exec) + ["while :; do date +%s; sleep 1; done"],
                                stdout=so, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
    time.sleep(2)
    # in flight: a change on each side right before the save, not waited for
    sc.vm("printf %%s %s > %s" % (sc.vq("c%d vm-last\n" % c), sc.vq(sc.vpath(p + "/vm-last.txt"))))
    sc.wr(os.path.join(hp, "host-last.txt"), ("c%d host-last\n" % c).encode())
    links0 = connected(d.log.name)
    vfkit_pid, xpc_pid = pid_of(A.vm + ".pid"), pid_of(A.vm + ".xpc")
    fp_before = mem.Footprint()(xpc_pid) if xpc_pid else None
    free0 = host_free()

    # ---- suspend
    state = os.path.join(A.work, "vm", A.vm, "suspend.vzstate")
    if os.path.exists(state):
        os.unlink(state)
    t0 = time.time()
    try:
        status, resp = rest_post("/vm/save", {"path": state}, A.save_timeout)
    except (OSError, http.client.HTTPException) as e:
        status, resp = 0, "%s: %s" % (type(e).__name__, e)
    t_resp = time.time() - t0
    if status != 200:
        row(n + ".save", "FAIL", "POST /vm/save: %s %s" % (status, resp))
        sess.kill()
        return False
    gone = gone_at([vfkit_pid, xpc_pid], t0, 120)
    t_vfkit, t_xpc = gone.get(vfkit_pid), gone.get(xpc_pid)
    check(n + ".save", t_vfkit is not None,
          "POST /vm/save answered in %.1fs (vz: paused in %s ms, saved in %s ms); vfkit exited %.1fs after the request" % (
              t_resp, resp.get("pauseMs"), resp.get("saveMs"), t_vfkit or 0),
          "vfkit (pid %s) still running %.0fs after the save" % (vfkit_pid, time.time() - t0))
    size = os.path.getsize(state) if os.path.exists(state) else None
    row(n + ".state-file", "INFO", "%s for a VM of %d MiB (guest used %s MiB before)" % (
        "%d MiB" % (size >> 20) if size is not None else "no file", A.vm_mem, used))
    free1 = host_free()
    if xpc_pid is None:
        row(n + ".memory", "INFO", "not measured: the launcher recorded no VirtualMachine process for %s" % A.vm)
    else:
        check(n + ".memory", t_xpc is not None,
              "the VirtualMachine process (pid %d, footprint %s MB before) exited %.1fs after the request; macOS free memory %s" % (
                  xpc_pid, "%.0f" % fp_before if fp_before is not None else "?", t_xpc or 0,
                  "%+d MiB" % (free1 - free0) if free0 is not None and free1 is not None else "not measured (vm_stat)"),
              "the VirtualMachine process (pid %d) still runs: its memory stays taken" % xpc_pid)

    # ---- while suspended: the host changes the folder
    sc.wr(os.path.join(hp, "host-before-1.txt"), ("c%d host-before 1 edited while suspended\n" % c).encode())
    os.unlink(os.path.join(hp, "host-before-2.txt"))
    during = {"host-during-%d.txt" % i: "c%d host-during %d\n" % (c, i) for i in (1, 2, 3)}
    for k, v in during.items():
        sc.wr(os.path.join(hp, k), v.encode())
    rc, _ = sc.vm("true", timeout=20)
    row(n + ".suspended.ssh", "INFO", "a new ssh while suspended: %s" % ("connects (unexpected)" if rc == 0 else "fails (rc %d)" % rc))
    left = A.hold - (time.time() - t0)
    if left > 0:
        time.sleep(left)
    suspended_for = time.time() - t0

    # ---- resume
    t0 = time.time()
    with open(os.path.join(A.run, "restore-" + A.vm), "w") as f:
        f.write(state + "\n")
    t = sc.wait(lambda: (pid_of(A.vm + ".pid") or vfkit_pid) != vfkit_pid, 60, 0.2)
    new_pid = pid_of(A.vm + ".pid")
    ready = sc.wait(lambda: sc.vm("true", timeout=10)[0] == 0, A.resume_timeout, 0.5) if t is not None else None
    at_ready = time.time()
    t_ready = at_ready - t0
    log = read(os.path.join(A.run, A.vm + ".vfkit.log"))
    ms = restored_ms(log)
    if ready is None:
        tail = " / ".join(log.strip().splitlines()[-3:])[-250:]
        row(n + ".resume", "FAIL", "no ssh into the VM %.0fs after the restore was asked (%s); vfkit log: %s" % (
            t_ready, "vfkit pid %s %s" % (new_pid, "running" if new_pid and mem.alive(new_pid) else "not running"), tail))
        sess.kill()
        return False
    check(n + ".resume", True, "ready (a new ssh over vsock) %.1fs after the restore was asked; vz: restored in %s ms, resumed in %s ms; suspended %.0fs" % (
        t_ready, ms[0] if ms else "?", ms[1] if ms else "?", suspended_for))

    # ---- the clock, before anything corrects it
    g, rtc = guest_clock()
    row(n + ".clock.after-resume", "INFO", "guest clock %s, its RTC (rtc0) %s, after %.0fs suspended" % (
        fmt_skew(g), fmt_skew(rtc) if rtc is not None else "not there", suspended_for))
    time.sleep(A.clock_wait)
    g2, _ = guest_clock()
    row(n + ".clock.later", "INFO", "%ds later, nothing done: guest clock %s (does the guest correct itself?)" % (A.clock_wait, fmt_skew(g2)))
    if g2 is not None and abs(g2) >= 1:
        how = "set from the host's clock over ssh"
        if rtc is not None and abs(rtc) < 1:
            sc.vm("date -s @$(cat /sys/class/rtc/rtc0/since_epoch) >/dev/null", timeout=30, root=True)
            how = "set from the guest's own RTC"
        else:
            sc.vm("date -s @%.3f >/dev/null" % time.time(), timeout=30, root=True)
        g3, _ = guest_clock()
        check(n + ".clock.corrected", g3 is not None and abs(g3) < 1, "%s: guest clock now %s" % (how, fmt_skew(g3)),
              "%s: guest clock still %s" % (how, fmt_skew(g3)))
    else:
        check(n + ".clock.corrected", g2 is not None, "within 1s without help: %s" % fmt_skew(g2), "not measured")

    # ---- the long ssh session
    alive = sess.poll() is None
    gap, nt = ticks_gap(read(sess_out))
    row(n + ".ssh.existing", "INFO", "the ssh session opened before the suspend %s (%d ticks%s)" % (
        "is still running" if alive else "ended with rc %s" % sess.returncode, nt,
        ", largest gap %ds" % gap if gap is not None else ""))
    if alive:
        sess.kill()
        sess.wait()

    # ---- the wire to the gw VM: https through the gateway
    rc, out = sc.vm("curl -sS -m 20 -o /dev/null -w '%%{http_code}' https://%s/" % A.allowed, timeout=40)
    check(n + ".wire", rc == 0 and last_line(out) == "200", "https://%s/ from the VM through the gw VM: 200" % A.allowed,
          "https://%s/ from the VM: rc %d %s" % (A.allowed, rc, last_line(out)))
    rc, out = dev("docker info --format '{{.ServerVersion}}'", timeout=60)
    check(n + ".ssh.dev", rc == 0, "a new ssh into dev over vsock 2222: docker %s" % last_line(out), "ssh spike-dev-a: %s" % last_line(out))

    # ---- the sync link (vsock 7000) and the files
    tl = sc.wait(lambda: connected(d.log.name) > links0, A.sync_timeout, 0.5)
    check(n + ".vsock.sync", tl is not None, "folders.py connected again %.1fs after ready (vsock %s)" % (
        tl or 0, A.connect.rsplit("-", 1)[-1].split(".")[0]), "folders.py did not connect again within %ds" % A.sync_timeout)
    want_vm = dict(during)
    want_vm["host-before-1.txt"] = "c%d host-before 1 edited while suspended\n" % c
    want_vm["host-last.txt"] = "c%d host-last\n" % c
    want_host = {"vm-last.txt": "c%d vm-last\n" % c}

    def arrived():
        rc, out = sc.vm("cd %s && for f in %s; do printf '%%s\\0' \"$f\"; cat \"$f\" 2>/dev/null; printf '\\0'; done; "
                        "if test -e host-before-2.txt; then echo still-there; fi" % (
                            sc.vq(sc.vpath(p)), " ".join(sorted(want_vm))), timeout=30)
        if rc != 0 or "still-there" in out:
            return False
        parts = out.split("\0")
        got = dict(zip(parts[0::2], parts[1::2]))
        return all(got.get(k) == v for k, v in want_vm.items()) and \
            all(read(os.path.join(hp, k)) == v for k, v in want_host.items())

    ta = sc.wait(arrived, A.sync_timeout, 0.5)
    t_arrived = time.time() - at_ready
    hm, vmm = {}, {}
    if ta is not None:
        sc.wait(lambda: sc.vm_manifest(p) == sc.host_manifest(hp), 30, 1)
        try:
            hm, vmm = sc.host_manifest(hp), sc.vm_manifest(p)
        except (OSError, ValueError) as e:
            row(n + ".sync", "FAIL", "manifests: %s" % e)
            return True
    conflicts = sorted(k for k in set(hm) | set(vmm) if CONFLICT in k)
    paused = bool(sc.status("work").get("paused"))
    files = sum(1 for v in hm.values() if v[0] == "f")
    check(n + ".sync", ta is not None and hm == vmm and not conflicts and not paused,
          "the host's changes made while suspended (3 new, 1 edited, 1 deleted) and the in-flight file of each side arrived "
          "%.1fs after ready; both sides identical (%d files), no conflict copies" % (t_arrived, files),
          "after %ds: arrived %s, identical %s, conflict copies %s, paused %s; host-only %s, VM-only %s" % (
              A.sync_timeout, ta is not None, hm == vmm, conflicts[:3], paused,
              sorted(set(hm) - set(vmm))[:3], sorted(set(vmm) - set(hm))[:3]))

    # ---- docker and the nested container
    rc, out = sc.vm("docker inspect -f '{{.State.Running}}' dev", timeout=60, root=True)
    rc2, out2 = dev("docker inspect -f '{{.State.Running}}' suspend-tick", timeout=60)
    _, l1 = dev("docker logs suspend-tick 2>&1 | tail -n 1", timeout=60)
    time.sleep(3)
    _, logs = dev("docker logs suspend-tick 2>&1", timeout=60)
    gap, nt = ticks_gap(logs)
    l2 = logs.split()[-1] if logs.split() else ""
    ticking = last_line(l1).isdigit() and l2.isdigit() and int(l2) > int(last_line(l1))
    check(n + ".docker", last_line(out) == "true" and last_line(out2) == "true" and ticking,
          "dev runs, the nested container runs and ticks (%d ticks, largest gap %ss by the guest clock)" % (nt, gap),
          "dev running: %s; nested running: %s; ticking: %s (%s -> %s)" % (
              last_line(out), last_line(out2), ticking, last_line(l1), l2))
    rc, out = dev("docker run --rm alpine wget -q -T 15 -O /dev/null https://%s/" % A.allowed, timeout=120)
    check(n + ".nested.wire", rc == 0, "a new nested container reaches https://%s/ through the gw VM" % A.allowed,
          "docker run alpine wget https://%s/: %s" % (A.allowed, last_line(out)))
    return True


def main():
    global A
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", required=True)
    ap.add_argument("--vm", default="app-a")
    ap.add_argument("--connect", required=True, help="the sync guest agent's link (unix:<vfkit's vsock 7000 socket>)")
    ap.add_argument("--rest", required=True, help="the patched vfkit's REST socket")
    ap.add_argument("--vm-exec", required=True)
    ap.add_argument("--vm-root-exec", required=True)
    ap.add_argument("--no-quote-root", dest="quote_root", action="store_false")
    ap.add_argument("--dev-exec", required=True)
    ap.add_argument("--vm-root", default="/srv/work")
    ap.add_argument("--vm-sync", default="/opt/spike/sync/sync.py")
    ap.add_argument("--allowed", default="pypi.org")
    ap.add_argument("--vm-mem", type=int, default=3072)
    ap.add_argument("--cycles", type=int, default=2)
    ap.add_argument("--hold", type=float, default=60, help="seconds the VM stays suspended")
    ap.add_argument("--clock-wait", type=int, default=10)
    ap.add_argument("--save-timeout", type=int, default=600)
    ap.add_argument("--resume-timeout", type=int, default=300)
    ap.add_argument("--sync-timeout", type=int, default=300)
    ap.add_argument("--interval", type=float, default=1.0)
    ap.add_argument("--io-timeout", type=float, default=10.0)
    A = ap.parse_args()
    A.work = os.path.abspath(A.work)
    A.run = os.path.join(A.work, "run")
    A.host = os.path.join(A.work, "sync", A.vm)
    A.host_shown = "~/" + os.path.relpath(A.host, os.path.expanduser("~")) if A.host.startswith(os.path.expanduser("~") + "/") else A.host
    A.state = os.path.join(A.work, "sync-state")
    # what sync_check's helpers read
    for k in ("quiet", "poll", "watch"):
        setattr(A, k, None)
    A.mass = 200
    sc.A = A
    d = None
    try:
        d = setup()
        for c in range(1, A.cycles + 1):
            if d.p.poll() is not None:
                row("suspend.sync.daemon", "FAIL", "folders.py exited with %s before cycle %d" % (d.p.returncode, c))
                break
            try:
                if not cycle(c, d):
                    break
            except Exception as e:  # a check that breaks is a FAIL row; no later cycle then
                row("suspend.c%d" % c, "FAIL", "%s: %s" % (type(e).__name__, e))
                break
    finally:
        if d is not None:
            d.stop()
    sys.exit(1 if FAILS else 0)


if __name__ == "__main__":
    main()
