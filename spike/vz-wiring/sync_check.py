#!/usr/bin/env python3
"""The sync driver's checks (Issue #14): one PASS / FAIL / INFO line per check on stdout.

Runs folders.py against the VM's agent and works on both sides: the host folder directly, the VM
through --vm-exec (ssh to app-a on the Mac; docker exec or a local shell in test/). The same
script runs on the Mac (run.sh, sync.sh) and on Linux (test/sync-in-docker.sh), so the Mac runs
nothing that was not run here. macOS system python3 (3.9), standard library only.

Folders: <vm-root> two-way -> <work>/sync/<vm>; <vm-root>/build vm-to-host -> <work>/sync/<vm>-build.
Every wait is bounded; a check that cannot run says INFO "not measured".
"""
import argparse
import hashlib
import json
import os
import re
import shlex
import signal
import stat
import statistics
import subprocess
import sys
import time
import unicodedata

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "guest", "sync"))
import sync as core  # noqa: E402

A = None
FAILS = 0


def row(name, st, detail):
    global FAILS
    if st == "FAIL":
        FAILS += 1
    detail = str(detail).replace("\n", " ")[:300]
    sys.stdout.write("%s %s %s\n" % (name, st, detail))
    sys.stdout.flush()


def check(name, ok, good, bad=None):
    row(name, "PASS" if ok else "FAIL", good if ok else (bad or good))
    return ok


def wait(cond, timeout, step=0.2):
    """Seconds until cond() held, or None after timeout."""
    t = time.time()
    while True:
        try:
            if cond():
                return time.time() - t
        except (OSError, ValueError):
            pass
        if time.time() - t > timeout:
            return None
        time.sleep(step)


def vm(cmd, timeout=120, root=False):
    """(rc, output) of a shell command in the VM, as the work folder's user (or root)."""
    pre = shlex.split(A.vm_root_exec if root else A.vm_exec)
    if root and A.quote_root:
        cmd = shlex.quote(cmd)  # ssh ... sudo sh -c: the remote shell parses the line once more
    try:
        p = subprocess.run(pre + [cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
        return p.returncode, p.stdout.decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        return 124, "timed out after %ds" % timeout


def vq(s):
    return shlex.quote(s)


def vpath(rel):
    return A.vm_root.rstrip("/") + "/" + rel


def vm_py(code, timeout=120, root=False):
    return vm("python3 -c %s" % vq(code), timeout, root)


def vm_manifest(rel):
    rc, out = vm("python3 %s manifest %s" % (vq(A.vm_sync), vq(vpath(rel))), timeout=600)
    if rc != 0:
        raise OSError("manifest in the VM: %s" % out[-200:])
    return json.loads(out)


def host_manifest(path):
    t = core.Tree(path)
    try:
        return {p: list(core.key_of(r)) for p, r in t.scan().items()}
    finally:
        t.close()


def rd(path):
    with open(path, "rb") as f:
        return f.read()


def wr(path, data):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)


def status(name):
    try:
        with open(os.path.join(A.state, name, "status.json")) as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def history_files(name, prefix):
    out = []
    root = os.path.join(A.state, name, "history")
    for d, _, fs in os.walk(root):
        for f in fs:
            rel = os.path.relpath(os.path.join(d, f), root).split(os.sep, 1)[-1]
            if rel == prefix or rel.startswith(prefix + "/") or rel.startswith(prefix + "."):
                out.append(os.path.join(d, f))
    return out


def tree_digest(path):
    h = hashlib.sha256()
    for d, ds, fs in os.walk(path):
        ds.sort()
        for f in sorted(fs) + ds:
            st = os.lstat(os.path.join(d, f))
            h.update(("%s %o %d %d\n" % (os.path.relpath(os.path.join(d, f), path), st.st_mode, st.st_size, st.st_mtime_ns)).encode())
            if stat.S_ISREG(st.st_mode):
                h.update(rd(os.path.join(d, f)))
    return h.hexdigest()


def bad_entries(path):
    """Anything on the host that sync must never create: links, special files, set-id bits, temp files."""
    bad = []
    for d, ds, fs in os.walk(path):
        for f in ds + fs:
            p = os.path.join(d, f)
            st = os.lstat(p)
            if not (stat.S_ISREG(st.st_mode) or stat.S_ISDIR(st.st_mode)) or st.st_mode & 0o7000 \
                    or f.startswith(core.TMP_PREFIX):
                bad.append("%s(%o)" % (os.path.relpath(p, path), st.st_mode))
    return bad


class Daemon:
    def __init__(self, config, state, connect, extra=()):
        self.args = [sys.executable, os.path.join(HERE, "folders.py"), "run", "--config", config, "--state", state,
                     "--connect", connect, "--interval", str(A.interval), "--io-timeout", str(A.io_timeout),
                     "--retry", "1", "--mass", str(A.mass)] + list(extra)
        for k in ("quiet", "poll", "watch"):
            if getattr(A, k) is not None:
                self.args += ["--" + k, str(getattr(A, k))]
        os.makedirs(state, exist_ok=True)
        self.log = open(os.path.join(state, "folders.log"), "ab")
        self.p = subprocess.Popen(self.args, stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log)

    def signal(self, s):
        os.kill(self.p.pid, s)

    def cpu(self):
        """(cpu seconds, rss KiB) of the host process."""
        try:
            with open("/proc/%d/stat" % self.p.pid) as f:
                v = f.read().rsplit(")", 1)[1].split()
            cpu = (int(v[11]) + int(v[12])) / os.sysconf("SC_CLK_TCK")
        except OSError:
            t = subprocess.run(["ps", "-o", "time=", "-p", str(self.p.pid)], stdout=subprocess.PIPE).stdout.decode().strip()
            cpu = 0.0
            for part in t.replace("-", ":").split(":"):
                cpu = cpu * 60 + float(part)
        rss = subprocess.run(["ps", "-o", "rss=", "-p", str(self.p.pid)], stdout=subprocess.PIPE).stdout.decode().strip()
        return cpu, int(rss or 0)

    def stop(self):
        if self.p.poll() is None:
            self.p.terminate()
            try:
                self.p.wait(30)
            except subprocess.TimeoutExpired:
                self.p.kill()
                self.p.wait()
        self.log.close()


def write_config(path, folders):
    with open(path, "w") as f:
        json.dump({"folders": folders}, f, indent=1)


# ---- the checks ------------------------------------------------------------------------------------

def t_platform():
    need = [os.open, os.stat, os.mkdir, os.unlink, os.rmdir, os.rename, os.link]
    miss = [f.__name__ for f in need if f not in os.supports_dir_fd] + ([] if os.listdir in os.supports_fd else ["listdir(fd)"])
    check("sync.platform.dir-fd", not miss, "python %s: dir_fd for open/stat/mkdir/unlink/rmdir/rename/link, listdir(fd)" % sys.version.split()[0],
          "missing: %s" % ", ".join(miss))


def t_config():
    """refused at start: overlapping host paths (also only by case), the stubs"""
    tmp = os.path.join(A.state + "-cfg")
    os.makedirs(tmp, exist_ok=True)
    base = os.path.join(A.work, "sync-cfgtest")
    cases = [
        ("overlap", [{"vm": "/srv/a", "host": base + "/x", "driver": "sync"},
                     {"vm": "/srv/b", "host": base + "/x/sub", "driver": "sync"}], "host folders overlap"),
        ("overlap-case", [{"vm": "/srv/a", "host": base + "/Case", "driver": "sync"},
                          {"vm": "/srv/b", "host": base + "/case", "driver": "sync"}], "host folders overlap"),
        ("state-inside", [{"vm": "/srv/a", "host": tmp, "driver": "sync"}], "state dir overlap"),
        ("host-to-vm", [{"vm": "/srv/a", "host": base + "/h", "driver": "sync", "options": {"direction": "host-to-vm"}}], "stub"),
        ("virtiofs", [{"vm": "/srv/a", "host": base + "/v", "driver": "virtiofs"}], "not built"),
        ("share", [{"vm": "/srv/a", "host": base + "/s", "driver": "share"}], "driver must be one of"),
    ]
    for name, folders, want in cases:
        cfg = os.path.join(tmp, name + ".json")
        write_config(cfg, folders)
        st = tmp if name == "state-inside" else os.path.join(tmp, "state")
        p = subprocess.run([sys.executable, os.path.join(HERE, "folders.py"), "run", "--config", cfg, "--state", st,
                            "--connect", "unix:/nonexistent", "--once"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=60)
        out = p.stdout.decode()
        check("sync.config.%s" % name, p.returncode == 2 and want in out, "refused at start: %s" % out.strip().split("refused: ")[-1],
              "rc %d: %s" % (p.returncode, out.strip()[-200:]))


def t_initial(d):
    rel = A.repo
    try:
        listed = vm_manifest(rel)
    except (OSError, ValueError) as e:
        row("sync.initial", "FAIL", "no manifest of %s in the VM: %s" % (vpath(rel), e))
        return
    # what the host must get: files and dirs whose names can land on every host OS; the rest
    # (links, special files, colliding or forbidden names, and what is below them) is reported
    # in status.json, never synced
    full = {rel + "/" + p: v for p, v in listed.items()}
    why = {p: core.path_problem(p) or {"l": "vm-symlink", "o": "vm-special", "u": "vm-unreadable"}.get(v[0])
           for p, v in full.items()}
    for p, w in core.collisions([p for p in full if not why[p]]).items():
        why[p] = w
    bad = {p: w for p, w in why.items() if w}

    def under_bad(p):
        while p:
            if p in bad:
                return True
            p = p.rpartition("/")[0]
        return False

    want = {p[len(rel) + 1:]: v for p, v in full.items() if not under_bad(p)}
    nfiles = sum(1 for v in want.values() if v[0] == "f")
    hp = os.path.join(A.host, rel)

    def count():
        n = 0
        for _, _, fs in os.walk(hp):
            n += len([f for f in fs if not f.startswith(core.TMP_PREFIX)])
        return n >= nfiles

    t = wait(count, A.initial_timeout, 0.5)
    t = wait(lambda: host_manifest(hp) == want, 60, 1) if t is not None else None
    reached = d.t0_elapsed()
    got = host_manifest(hp) if os.path.isdir(hp) else {}
    if t is not None:
        row("sync.initial", "PASS", "%s: %d files, %d dirs, identical (sha256, exec bit) on the host %.1fs after start" % (
            vpath(rel), nfiles, len(want) - nfiles, reached))
    else:
        missing = sorted(p for p in want if p not in got)
        extra = sorted(p for p in got if p not in want)
        differ = sorted(p for p in want if p in got and got[p] != want[p])
        row("sync.initial", "FAIL", "%d of %d entries after %.0fs; missing %d e.g. %s; not expected %d e.g. %s; differ %d e.g. %s" % (
            len(got), len(want), reached, len(missing), missing[:3], len(extra), extra[:3], len(differ), differ[:3]))
    sk = status("work").get("skipped", {})
    # status.json lists the first 500 skipped paths: past that, only what it lists is compared
    wrong = {p: (w, sk.get(p)) for p, w in bad.items() if sk.get(p) != w and (p in sk or len(sk) < 500)}
    there = [p for p in bad if os.path.lexists(os.path.join(A.host, p))]
    kinds = sorted(set(bad.values()))
    check("sync.initial.skipped", not wrong and not there,
          "%d entries of the checkout reported, not synced (%s)" % (len(bad), ", ".join(kinds) or "none"),
          "reported wrongly (want, got): %s; on the host: %s" % (dict(list(wrong.items())[:3]), there[:3]))
    vm("mkdir -p %s %s && printf '[core]\\n' > %s && echo 1 > %s" % (
        vq(vpath("case/.Git")), vq(vpath("case/Node_Modules")), vq(vpath("case/.Git/config")), vq(vpath("case/Node_Modules/a.js"))))
    settle()
    hc = os.path.join(A.host, "case")
    check("sync.exclude.case", os.path.isdir(hc) and not os.listdir(hc),
          "case/.Git and case/Node_Modules made in the VM are excluded like .git and node_modules (a case-insensitive host would open the real ones)",
          "on the host: %s" % (os.listdir(hc) if os.path.isdir(hc) else "no case/"))
    for x in (".git", "node_modules"):
        found = [r for r, ds, fs in os.walk(A.host) if x in ds or x in fs]
        rc, out = vm("test -e %s && echo yes" % vq(vpath(rel + "/" + x)))
        there = out.strip() == "yes"
        check("sync.exclude.%s" % x.lstrip("."), there and not found, "%s exists in the VM, not on the host" % x,
              "in the VM: %s; on the host: %s" % (there, found[:3]))
    w = status("work").get("watch")
    row("sync.watch", "INFO", "change notifications: host %s, VM %s (poll otherwise)" % (w.get("host"), w.get("vm")) if w
        else "change notifications: not reported (polling)")


def t_idle(d):
    time.sleep(3 * A.interval)
    c0, _ = d.cpu()
    time.sleep(A.idle)
    c1, rss = d.cpu()
    n = len(json.load(open(os.path.join(A.state, "work", "base.json"))))
    row("sync.idle", "INFO", "host process over %ds idle, %d paths in sync, %.1fs interval: CPU %.2f%%, RSS %d MiB" % (
        A.idle, n, A.interval, 100.0 * (c1 - c0) / A.idle, rss // 1024))


def t_latency():
    vh, hv = [], []
    for i in range(3):
        tok = "lat-%d-%f\n" % (i, time.time())
        rc, out = vm("mkdir -p %s && printf %%s %s > %s.tmp && mv %s.tmp %s" % (
            vq(vpath("lat")), vq(tok), vq(vpath("lat/v%d" % i)), vq(vpath("lat/v%d" % i)), vq(vpath("lat/v%d" % i))))
        t0 = time.time()
        if rc != 0:
            row("sync.latency.vm-to-host", "FAIL", "write in the VM: %s" % out[-200:])
            return
        t = wait(lambda: rd(os.path.join(A.host, "lat/v%d" % i)) == tok.encode(), 60, 0.02)
        if t is None:
            row("sync.latency.vm-to-host", "FAIL", "lat/v%d not on the host within 60s" % i)
            return
        vh.append(time.time() - t0)
    for i in range(3):
        f = vpath("lat/h%d" % i)
        p = subprocess.Popen(shlex.split(A.vm_exec) + ["echo ready; i=0; while [ ! -f %s ]; do sleep 0.02; i=$((i+1)); [ $i -gt 3000 ] && exit 1; done; echo seen" % vq(f)],
                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        if p.stdout.readline().strip() != b"ready":
            row("sync.latency.host-to-vm", "FAIL", "the VM-side waiter did not start")
            p.kill()
            return
        t0 = time.time()
        wr(os.path.join(A.host, "lat/h%d" % i), b"host %d\n" % i)
        try:
            ok = p.stdout.readline().strip() == b"seen"
            p.wait(70)
        except subprocess.TimeoutExpired:
            ok = False
            p.kill()
        if not ok:
            row("sync.latency.host-to-vm", "FAIL", "lat/h%d not in the VM within 60s" % i)
            return
        hv.append(time.time() - t0)
    q = A.interval if A.quiet is None else A.quiet
    lat("sync.latency.vm-to-host", vh, "quiet %.1fs, interval %.1fs" % (q, A.interval))
    lat("sync.latency.host-to-vm", hv, "quiet %.1fs, interval %.1fs (VM side: a shell loop polling every 20ms)" % (q, A.interval))
    # the same files edited in place (truncate + write, as many editors save): a notifier that only
    # sees names come and go (kqueue on directories) would miss these
    vh, hv = [], []
    for i in range(3):
        tok = "edit-%d-%f\n" % (i, time.time())
        rc, out = vm("printf %%s %s > %s" % (vq(tok), vq(vpath("lat/v%d" % i))))
        t0 = time.time()
        t = wait(lambda: rd(os.path.join(A.host, "lat/v%d" % i)) == tok.encode(), 60, 0.02) if rc == 0 else None
        if t is None:
            row("sync.latency.vm-to-host.in-place", "FAIL", "lat/v%d edited in the VM: not on the host within 60s (%s)" % (i, out[-100:]))
            return
        vh.append(time.time() - t0)
    for i in range(3):
        f = vpath("lat/h%d" % i)
        tok = "edit %d %f" % (i, time.time())
        p = subprocess.Popen(shlex.split(A.vm_exec) + ["echo ready; i=0; while [ \"$(cat %s)\" != %s ]; do sleep 0.02; i=$((i+1)); [ $i -gt 3000 ] && exit 1; done; echo seen" % (vq(f), vq(tok))],
                             stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        if p.stdout.readline().strip() != b"ready":
            row("sync.latency.host-to-vm.in-place", "FAIL", "the VM-side waiter did not start")
            p.kill()
            return
        t0 = time.time()
        with open(os.path.join(A.host, "lat/h%d" % i), "r+b") as fh:
            fh.truncate(0)
            fh.write(tok.encode())
        try:
            ok = p.stdout.readline().strip() == b"seen"
            p.wait(70)
        except subprocess.TimeoutExpired:
            ok = False
            p.kill()
        if not ok:
            row("sync.latency.host-to-vm.in-place", "FAIL", "lat/h%d edited on the host: not in the VM within 60s" % i)
            return
        hv.append(time.time() - t0)
    lat("sync.latency.vm-to-host.in-place", vh, "a file rewritten in place")
    lat("sync.latency.host-to-vm.in-place", hv, "a file rewritten in place")


def lat(name, xs, what):
    """A latency row: with change notifications on both sides it must not look like the fallback
    poll (a notifier that started but never wakes the host)."""
    w = status("work").get("watch") or {}
    poll = A.poll if A.poll is not None else 10.0
    both = w.get("host", "poll") != "poll" and w.get("vm", "poll") != "poll"
    m = statistics.median(xs)
    detail = "median %.2fs (%s), %s" % (m, ", ".join("%.2f" % x for x in xs), what)
    check(name, not both or m < poll / 2, detail, detail + "; notifiers on both sides (%s), yet as slow as the %.0fs poll" % (w, poll))


def t_throughput():
    """one A.big_mb file each way, timed from the moment it is complete (renamed into place) to
    the moment it is whole on the other side (both sides install a file atomically: it shows up
    complete or not at all)"""
    mb = A.big_mb
    rel = "big/tp-v.bin"
    part = "big/%stp-v.part" % core.TMP_PREFIX  # never synced (the temp prefix): only the rename is
    rc, out = vm("mkdir -p %s && head -c %dM /dev/urandom > %s && sha256sum %s | cut -d' ' -f1" % (
        vq(vpath("big")), mb, vq(vpath(part)), vq(vpath(part))), timeout=300)
    want = out.strip().split()[-1] if rc == 0 and out.strip() else ""
    t0 = time.time()  # before the rename: the time of the command around it counts against the sync
    rc, out2 = vm("mv %s %s" % (vq(vpath(part)), vq(vpath(rel))))
    want = want if rc == 0 else ""
    out += out2
    target = os.path.join(A.host, rel)
    t = wait(lambda: os.path.exists(target), 300, 0.01) if want else None
    if t is None:
        row("sync.throughput.vm-to-host", "FAIL", "%s not on the host within 300s (%s)" % (rel, out.strip()[-100:]))
    else:
        t = time.time() - t0
        whole = hashlib.sha256(rd(target)).hexdigest() == want
        check("sync.throughput.vm-to-host", whole, "%d MiB in %.1fs from the rename in the VM to the whole file on the host: %.0f MB/s "
              "(with the quiet time and both sides' sha256)" % (mb, t, mb * 1.048576 / t), "%s arrived, but its sha256 differs" % rel)
    rel = "big/tp-h.bin"
    f = vpath(rel)
    data = os.urandom(mb << 20)
    want = hashlib.sha256(data).hexdigest()
    part = os.path.join(A.host, "big", core.TMP_PREFIX + "tp-h.part")
    os.makedirs(os.path.dirname(part), exist_ok=True)
    wr(part, data)
    del data
    p = subprocess.Popen(shlex.split(A.vm_exec) + ["echo ready; i=0; while [ ! -f %s ]; do sleep 0.02; i=$((i+1)); [ $i -gt 15000 ] && exit 1; done; echo seen" % vq(f)],
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    if p.stdout.readline().strip() != b"ready":
        row("sync.throughput.host-to-vm", "FAIL", "the VM-side waiter did not start")
        p.kill()
        return
    os.rename(part, os.path.join(A.host, rel))
    t0 = time.time()
    try:
        ok = p.stdout.readline().strip() == b"seen"
        t = time.time() - t0
        p.wait(10)
    except subprocess.TimeoutExpired:
        p.kill()
    if not ok:
        row("sync.throughput.host-to-vm", "FAIL", "%s not in the VM within 300s" % rel)
        return
    got = vm("sha256sum %s" % vq(f), timeout=300)[1].split()[:1]
    check("sync.throughput.host-to-vm", got == [want], "%d MiB in %.1fs from the rename on the host to the whole file in the VM: %.0f MB/s "
          "(with the quiet time and both sides' sha256)" % (mb, t, mb * 1.048576 / t), "%s arrived, but its sha256 differs" % rel)


def settle(extra=0):
    time.sleep(3 * A.interval + 0.5 + extra)


def t_conflict(d):
    """the daemon is stopped (SIGSTOP) while both sides change, so it sees both changes at once"""
    h = lambda r: os.path.join(A.host, r)  # noqa: E731
    vm("mkdir -p %s && printf 'base\\n' > %s && printf 'base\\n' > %s && printf 'base\\n' > %s" % (
        vq(vpath("conf")), vq(vpath("conf/c.txt")), vq(vpath("conf/same.txt")), vq(vpath("conf/del.txt"))))
    if wait(lambda: rd(h("conf/c.txt")) == b"base\n" and rd(h("conf/del.txt")) == b"base\n", 60) is None:
        row("sync.conflict", "FAIL", "conf/ never reached the host")
        return
    settle()
    d.signal(signal.SIGSTOP)
    try:
        vm("printf 'vm edit\\n' > %s && printf 'same\\n' > %s && rm %s" % (vq(vpath("conf/c.txt")), vq(vpath("conf/same.txt")), vq(vpath("conf/del.txt"))))
        wr(h("conf/c.txt"), b"host edit\n")
        wr(h("conf/same.txt"), b"same\n")
        wr(h("conf/del.txt"), b"host kept\n")
    finally:
        d.signal(signal.SIGCONT)

    def copies():
        return [f for f in os.listdir(h("conf")) if f.startswith("c.sync-conflict-")]

    def vm_ls():
        return vm("ls -1 %s" % vq(vpath("conf")))[1].split()

    t = wait(lambda: rd(h("conf/c.txt")) == b"vm edit\n" and len(copies()) == 1
             and rd(h("conf/" + copies()[0])) == b"host edit\n" and copies()[0] in vm_ls(), 60, 0.5)
    c = copies()
    vc = vm("cat %s" % vq(vpath("conf/" + c[0])))[1] if c else ""
    check("sync.conflict.both-kept", t is not None and vc == "host edit\n",
          "both sides edited conf/c.txt: c.txt holds the VM's edit, %s the host's, on both sides" % (c[0] if c else "?"),
          "host c.txt=%r copies=%s; VM copy=%r" % (rd(h("conf/c.txt")), c, vc))
    t = wait(lambda: rd(h("conf/del.txt")) == b"host kept\n" and vm("cat %s" % vq(vpath("conf/del.txt")))[1] == "host kept\n", 30, 0.5)
    check("sync.conflict.delete-vs-edit", t is not None, "deleted in the VM, edited on the host: the edit is kept on both sides")
    same = [f for f in os.listdir(h("conf")) if f.startswith("same.sync-conflict")]
    check("sync.conflict.same-edit", rd(h("conf/same.txt")) == b"same\n" and not same, "the same edit on both sides: no conflict copy",
          "same.txt=%r, copies %s" % (rd(h("conf/same.txt")), same))


def t_editors():
    """rename-over and a slow truncate + write, on each side; the history shows whether a half-written
    state was ever synced"""
    h = lambda r: os.path.join(A.host, r)  # noqa: E731
    vm("mkdir -p %s && for f in v1 v2 h1 h2; do printf 'orig\\n' > %s/$f.txt; done" % (vq(vpath("ed")), vq(vpath("ed"))))
    if wait(lambda: all(rd(h("ed/%s.txt" % f)) == b"orig\n" for f in ("v1", "v2", "h1", "h2")), 60) is None:
        row("sync.editor", "FAIL", "ed/ never reached the host")
        return
    settle()
    vm("find %s -path '*/ed/h2.txt*' -type f -delete" % vq(A.vm_trash), root=True)  # an earlier run's
    vm("cd %s && printf 'renamed over\\n' > .v1.txt.swp && mv .v1.txt.swp v1.txt && "
       ": > v2.txt && sleep 0.4 && printf 'part1 ' >> v2.txt && sleep 0.4 && printf 'part2\\n' >> v2.txt" % vq(vpath("ed")))
    wr(h("ed/.h1.txt.swp"), b"renamed over\n")
    os.rename(h("ed/.h1.txt.swp"), h("ed/h1.txt"))
    with open(h("ed/h2.txt"), "r+b") as f:
        f.truncate(0)
        f.flush()
        time.sleep(0.4)
        f.write(b"part1 ")
        f.flush()
        time.sleep(0.4)
        f.write(b"part2\n")
    t = wait(lambda: rd(h("ed/v1.txt")) == b"renamed over\n" and rd(h("ed/v2.txt")) == b"part1 part2\n", 60, 0.2)
    check("sync.editor.vm-to-host", t is not None, "rename-over and truncate + write in the VM arrive whole on the host",
          "host v1=%r v2=%r" % (rd(h("ed/v1.txt")), rd(h("ed/v2.txt"))))
    t = wait(lambda: vm("cat %s %s" % (vq(vpath("ed/h1.txt")), vq(vpath("ed/h2.txt"))))[1] == "renamed over\npart1 part2\n", 60, 0.5)
    check("sync.editor.host-to-vm", t is not None, "rename-over and truncate + write on the host arrive whole in the VM")
    hist = [rd(p) for p in history_files("work", "ed/v2.txt")]
    check("sync.editor.no-partial", hist == [b"orig\n"], "the host's history of ed/v2.txt holds only the original: no empty or half-written version was synced",
          "history of ed/v2.txt: %r" % hist[:4])
    rc, out = vm("find %s -path '*/ed/h2.txt*' -type f -exec sh -c 'printf \"[%%s]\" \"$(cat \"$1\")\"' _ {} \\;" % vq(A.vm_trash), root=True)
    check("sync.editor.no-partial.vm", rc == 0 and out == "[orig]", "the VM's trash holds only the original of ed/h2.txt: no empty or half-written host version was synced",
          "VM's trash for ed/h2.txt (rc %d): %r" % (rc, out[:200]))
    copies = [f for f in os.listdir(h("ed")) if "sync-conflict" in f]
    check("sync.editor.no-conflict", not copies, "no conflict copies from editor saves", "copies: %s" % copies)


COLL = {"coll/A.txt": "collision-case", "coll/a.txt": "collision-case",
        "coll/" + unicodedata.normalize("NFC", "caf\u00e9.txt"): "collision-unicode",
        "coll/" + unicodedata.normalize("NFD", "caf\u00e9.txt"): "collision-unicode",
        "win/CON": "windows-name", "win/aux.txt": "windows-name", "win/a:b.txt": "windows-name",
        "win/trail.": "windows-name", "ctl/bell\x07.txt": "control-char", "ctl/new\nline.txt": "control-char"}
NFD_ONLY = "nfd/" + unicodedata.normalize("NFD", "r\u00e9sum\u00e9.txt")


def t_names():
    code = ("import os,sys\nr=sys.argv[1]\nfor p in sys.argv[2:]:\n os.makedirs(os.path.join(r,os.path.dirname(p)),exist_ok=True)\n"
            " open(os.path.join(r,p),'w').write(p+'\\n')\n")
    names = list(COLL) + [NFD_ONLY]
    rc, out = vm("python3 -c %s %s %s" % (vq(code), vq(A.vm_root), " ".join(vq(n) for n in names)))
    if rc != 0:
        row("sync.names", "FAIL", "creating the names in the VM: %s" % out[-200:])
        return
    t = wait(lambda: all(status("work").get("skipped", {}).get(p) == w for p, w in COLL.items())
             and os.path.exists(os.path.join(A.host, NFD_ONLY)), 60, 0.5)
    sk = status("work").get("skipped", {})
    on_host = [p for p in COLL if os.path.lexists(os.path.join(A.host, p))]
    check("sync.names.reported", t is not None, "reported, not synced: %s" % "; ".join(sorted(set("%s: %d" % (w, list(COLL.values()).count(w)) for w in COLL.values()))),
          "status.json skipped: %s" % {p: sk.get(p) for p in COLL})
    # on a case-insensitive host the lexists() of A.txt also finds a.txt: list the directory instead
    listed = []
    for d in ("coll", "win", "ctl"):
        try:
            listed += [d + "/" + f for f in os.listdir(os.path.join(A.host, d))]
        except FileNotFoundError:
            pass
    check("sync.names.none-on-host", not listed, "none of the colliding, Windows-forbidden or control-character names is on the host",
          "on the host: %s (lexists: %s)" % (listed, on_host))
    try:
        got = os.listdir(os.path.join(A.host, "nfd"))
    except OSError:
        got = []
    want = NFD_ONLY.split("/")[1]
    check("sync.names.nfd-only", got == [want], "a name in NFD alone is synced, and the host lists it in NFD (as stored)",
          "host lists %r (NFC: %s), want the NFD spelling" % (got, [unicodedata.is_normalized("NFC", g) for g in got] if hasattr(unicodedata, "is_normalized") else "?"))


def t_hostile():
    rc, out = vm("find %s -type l | wc -l; find %s ! -type f ! -type d ! -type l | wc -l" % (vq(vpath("hostile")), vq(vpath("hostile"))), root=True)
    nums = out.split()
    if rc != 0 or len(nums) != 2 or not all(n.isdigit() for n in nums) or int(nums[0]) < 5:
        row("sync.hostile.fixtures", "FAIL", "the hostile/ fixtures are missing in the VM: %s" % out.strip()[-200:])
        return
    row("sync.hostile.fixtures", "PASS", "%s symlinks and %s FIFO/device/socket in the VM's hostile/, plus setuid and setgid files" % (nums[0], nums[1]))
    home = os.path.expanduser("~")
    vm("ln -sfn %s %s && ln -sfn ../../../.. %s" % (vq(home), vq(vpath("hostile/home")), vq(vpath("hostile/up4"))), root=True)
    before = tree_digest(A.canary)
    hp = os.path.join(A.host, "hostile")
    t = wait(lambda: os.path.exists(os.path.join(hp, "suid-sh")) and "hostile/home" in status("work").get("skipped", {}), 60, 0.5)
    if t is None:
        row("sync.hostile", "FAIL", "hostile/ did not settle on the host: %s" % (os.listdir(hp) if os.path.isdir(hp) else "missing"))
        return
    bad = bad_entries(hp)
    listed = sorted(os.listdir(hp))
    check("sync.hostile.only-files", not bad, "hostile/ on the host: only regular files and dirs, no set-id bits: %s" % " ".join(listed),
          "on the host: %s" % bad)
    st = os.lstat(os.path.join(hp, "suid-sh"))
    check("sync.hostile.setuid", stat.S_ISREG(st.st_mode) and stat.S_IMODE(st.st_mode) == 0o755, "the VM's 4755 suid-sh is 755 on the host",
          "mode %o" % st.st_mode)
    # late: a file the host already has is swapped for a link to the canary
    rc, out = vm("bash /opt/spike/share/hostile.sh late" if A.hostile_late == "vm" else A.hostile_late, root=True)
    host_ln = os.path.join(A.host, "hostlink")
    os.symlink(A.canary, host_ln)
    vm("mkdir -p %s && printf 'pwned\\n' > %s" % (vq(vpath("hostlink")), vq(vpath("hostlink/pwn.txt"))))
    settle(2)
    sk = status("work").get("skipped", {})
    swapped = os.path.join(hp, "swap")
    check("sync.hostile.late-swap", os.path.isfile(swapped) and not os.path.islink(swapped) and sk.get("hostile/swap") == "vm-symlink",
          "a synced file swapped for a link in the VM: reported, the host keeps its regular file",
          "host swap: link=%s; skipped: %s; hostile.sh late rc %d" % (os.path.islink(swapped), sk.get("hostile/swap"), rc))
    check("sync.hostile.host-link", sk.get("hostlink") == "host-symlink" and not os.path.exists(os.path.join(A.canary, "pwn.txt")),
          "a link the host user made (hostlink -> canary) is reported and never written through",
          "skipped: %s; canary: %s" % (sk.get("hostlink"), os.listdir(A.canary)))
    vm("rm -rf %s" % vq(vpath("hostlink")))
    settle()
    os.unlink(host_ln)
    after = tree_digest(A.canary)
    check("sync.hostile.canary", before == after, "the canary directory is unchanged (names, modes, sizes, mtimes, contents)")


def t_many(d):
    n = A.files
    code = "import os,sys\nd=sys.argv[1]\nos.makedirs(d)\nfor i in range(int(sys.argv[2])): open(os.path.join(d,'f%05d.txt'%i),'w').write('%d\\n'%i)\n"
    t0 = time.time()
    rc, out = vm("python3 -c %s %s %d" % (vq(code), vq(vpath("many")), n))
    tc = time.time() - t0
    hp = os.path.join(A.host, "many")
    t = wait(lambda: len(os.listdir(hp)) == n and not any(f.startswith(core.TMP_PREFIX) for f in os.listdir(hp)), 600, 0.2)
    check("sync.create.vm-to-host", rc == 0 and t is not None, "%d files made in the VM (%.1fs) are all on the host %.1fs after" % (n, tc, (t or 0) + tc),
          "rc %d %s; %d on the host" % (rc, out[-100:], len(os.listdir(hp)) if os.path.isdir(hp) else 0))
    hm = os.path.join(A.host, "many-h")
    t0 = time.time()
    os.makedirs(hm)
    for i in range(n):
        wr(os.path.join(hm, "f%05d.txt" % i), b"%d\n" % i)
    tc = time.time() - t0
    t = wait(lambda: vm("ls %s | grep -c '^f'" % vq(vpath("many-h")))[1].strip() == str(n), 600, 1)
    check("sync.create.host-to-vm", t is not None, "%d files made on the host (%.1fs) are all in the VM %.1fs after" % (n, tc, (t or 0) + tc))
    settle()

    def paused():
        return status("work").get("paused") or {}

    def pause_covers(paths):
        """Seconds until the pause lists all of paths (a change caught half-way by a scan pauses
        first and grows on the next scans; an approval binds to the pause it saw), or None."""
        paths = set(paths)
        return wait(lambda: paths <= set(paused().get("paths", [])), 60, 0.5)

    def approve(*extra):
        subprocess.run([sys.executable, os.path.join(HERE, "folders.py"), "approve", "--state", A.state, "--folder", "work"] + list(extra),
                       check=True, stdout=subprocess.DEVNULL)

    names = ["f%05d.txt" % i for i in range(n)]

    # a mass delete in the VM pauses; nothing goes until approved, then everything is in history
    vm("rm -rf %s" % vq(vpath("many")))
    t = pause_covers("many/" + f for f in names)
    left = len(os.listdir(hp))
    check("sync.mass.vm-delete-pauses", t is not None and left == n, "rm -rf of %d files in the VM: paused (%s), all %d still on the host" % (
        n, paused().get("deletes_or_rewrites_on_host"), left),
          "paused: %s, %d of %d on the host" % (paused().get("deletes_or_rewrites_on_host"), left, n))
    settle()
    check("sync.mass.held", len(os.listdir(hp)) == n, "still all %d on the host %.0fs later" % (n, 3 * A.interval))
    approve()
    t = wait(lambda: not os.path.exists(hp) and not paused(), 120, 0.5)
    hist = history_files("work", "many")
    intact = all(rd(p) == b"%d\n" % int(os.path.basename(p)[1:6]) for p in hist)
    check("sync.mass.approved-to-history", t is not None and len(hist) == n and intact,
          "approved: deleted on the host, all %d in history with their contents" % n,
          "host many/ exists: %s; %d in history, intact %s" % (os.path.exists(hp), len(hist), intact))

    # a mass delete on the host pauses too; restore puts it back from the VM
    import shutil
    shutil.rmtree(hm)
    t = pause_covers("many-h/" + f for f in names)
    vn = vm("ls %s | grep -c '^f'" % vq(vpath("many-h")))[1].strip()
    check("sync.mass.host-delete-pauses", t is not None and vn == str(n), "rm -rf of %d files on the host: paused, all %s still in the VM" % (n, vn),
          "paused: %s; VM has %s" % (paused().get("deletes_or_rewrites_in_vm"), vn))
    approve("--restore")
    t = wait(lambda: len(os.listdir(hm)) == n and not paused(), 300, 0.5)
    check("sync.mass.restore", t is not None, "approve --restore: all %d back on the host from the VM in %.1fs" % (n, t or 0))
    settle()

    # a mass rewrite in the VM (ransomware-like), spread over about two scans so the pause grows
    # while it runs (only when each scan still sees well over --mass of it: fewer per scan would
    # rightly sync before the limit is reached): paused; restore puts the synced versions back in
    # the VM and keeps the rewritten ones in its trash
    code = "import os,sys,time\nd=sys.argv[1]\nfor f in sorted(os.listdir(d)):\n open(os.path.join(d,f),'w').write('encrypted\\n')\n time.sleep(float(sys.argv[2]))\n"
    vm("python3 -c %s %s %f" % (vq(code), vq(vpath("many-h")), 2.0 * A.interval / n if n >= 4 * A.mass else 0), timeout=300)
    t = pause_covers("many-h/" + f for f in names)
    same = rd(os.path.join(hm, "f00000.txt")) == b"0\n"
    check("sync.mass.vm-rewrite-pauses", t is not None and same, "%d files rewritten in the VM: paused, the host still has the old contents" % n,
          "paused: %s of %d; host f00000.txt=%r" % (len(paused().get("paths", [])), n, rd(os.path.join(hm, "f00000.txt"))))
    approve("--restore")

    def vm_clean():
        return vm("grep -l encrypted %s/* | wc -l" % vq(vpath("many-h")))[1].strip() == "0"

    t = wait(lambda: vm_clean() and not paused(), 300, 1)
    tr = vm("grep -rl encrypted %s | wc -l" % vq(A.vm_trash), root=True)[1].strip()
    check("sync.mass.rewrite-restore", t is not None and tr.isdigit() and int(tr) >= n,
          "approve --restore: the VM has the synced versions again, the %s rewritten ones are in its trash" % tr,
          "VM clean: %s; rewritten files in the VM's trash: %s; paused: %s" % (vm_clean(), tr, bool(paused())))
    settle()

    # the limit adds up over 10 minutes: two deletes under it, one after the other, pause on the second
    k = min(150, n // 2)
    if paused():
        # approving now would apply whatever is still paused, and the rows below would test that
        row("sync.mass.approve-needs-pause", "FAIL", "not measured: work is still paused (%d paths)" % len(paused().get("paths", [])))
        return
    p0 = subprocess.run([sys.executable, os.path.join(HERE, "folders.py"), "approve", "--state", A.state, "--folder", "work"],
                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    check("sync.mass.approve-needs-pause", p0.returncode != 0 and b"not paused" in p0.stdout,
          "approve with nothing paused is refused (an approval cannot be left waiting for the next one)", p0.stdout.decode()[-200:])
    first = sorted(os.listdir(hm))[:k]
    second = sorted(os.listdir(hm))[k:2 * k]
    vm("cd %s && rm -f %s" % (vq(vpath("many-h")), " ".join(first)))
    t1 = wait(lambda: len(os.listdir(hm)) == n - k, 60, 0.5)
    vm("cd %s && rm -f %s" % (vq(vpath("many-h")), " ".join(second)))
    t2 = pause_covers("many-h/" + f for f in first + second)
    left = len(os.listdir(hm))
    pz = paused()
    check("sync.mass.window", t1 is not None and t2 is not None and left == n - k and not pz.get("deletes_or_rewrites_in_vm"),
          "%d deletes in the VM applied, %d more a moment later paused (%s on the host in 10 min), %d files still on the host" % (
              k, k, pz.get("deletes_or_rewrites_on_host"), left),
          "first applied: %s, paused: %s, %d on the host" % (t1 is not None, {x: pz.get(x) for x in ("deletes_or_rewrites_on_host", "deletes_or_rewrites_in_vm")}, left))
    approve()
    t = wait(lambda: len(os.listdir(hm)) == n - 2 * k and not paused(), 120, 0.5)
    check("sync.mass.window-approved", t is not None, "approved: the other %d deleted too, into history" % k)


def t_vm_to_host():
    hb = A.host + "-build"
    rc, out = vm("mkdir -p %s && printf 'built\\n' > %s" % (vq(vpath("build")), vq(vpath("build/out.txt"))))
    t = wait(lambda: rd(os.path.join(hb, "out.txt")) == b"built\n", 60, 0.2)
    m = stat.S_IMODE(os.lstat(os.path.join(hb, "out.txt")).st_mode) if t is not None else 0
    dm = stat.S_IMODE(os.lstat(hb).st_mode)
    check("sync.vm-to-host.arrives-read-only", t is not None and m == 0o444 and dm == 0o555,
          "build/out.txt is on the host as 444 in a 555 folder (%.1fs)" % (t or 0), "mode %o, folder %o" % (m, dm))
    check("sync.vm-to-host.nested", not os.path.lexists(os.path.join(A.host, "build")),
          "the two-way folder leaves build/ (an inner pair) alone: no %s/build on the host" % os.path.basename(A.host))
    try:
        with open(os.path.join(hb, "x.txt"), "w") as f:
            f.write("x")
        ro = False
    except OSError:
        ro = True
    check("sync.vm-to-host.read-only", ro, "a plain write into the host folder fails (EACCES)")
    os.chmod(hb, 0o755)
    os.chmod(os.path.join(hb, "out.txt"), 0o644)
    wr(os.path.join(hb, "out.txt"), b"host edit\n")
    wr(os.path.join(hb, "extra.txt"), b"host extra\n")
    t = wait(lambda: rd(os.path.join(hb, "out.txt")) == b"built\n" and not os.path.exists(os.path.join(hb, "extra.txt")), 60, 0.2)
    vc = vm("cat %s; ls %s" % (vq(vpath("build/out.txt")), vq(vpath("build"))))[1]
    check("sync.vm-to-host.host-edit-restored", t is not None and vc == "built\nout.txt\n",
          "a host edit and a host-made file never reach the VM; the VM's version is put back in %.1fs" % (t or 0),
          "host out.txt=%r extra=%s; VM: %r" % (rd(os.path.join(hb, "out.txt")), os.path.exists(os.path.join(hb, "extra.txt")), vc))
    hist = sorted(rd(p) for p in history_files("build", "out.txt") + history_files("build", "extra.txt"))
    check("sync.vm-to-host.history", hist == [b"host edit\n", b"host extra\n"], "the host's edit and its extra file are kept in history",
          "history: %r" % hist)
    dm = stat.S_IMODE(os.lstat(hb).st_mode)
    check("sync.vm-to-host.read-only-again", dm == 0o555, "the folder is 555 again", "folder %o" % dm)


def t_transfer(d, kind, cmd, name):
    """a big file VM -> host, cut while in flight: no partial file, then it resumes. The host
    process is stopped (SIGSTOP) as soon as its temp file shows up and continued after the cut,
    so the cut lands mid-transfer however fast the link is."""
    if not cmd:
        row("sync.cut.%s" % kind, "INFO", "not measured (no command for this environment)")
        return
    rel = "big/%s.bin" % name
    rc, out = vm("mkdir -p %s && head -c %dM /dev/urandom > %s.part && mv %s.part %s && sha256sum %s | cut -d' ' -f1" % (
        vq(vpath("big")), A.big_mb, vq(vpath(rel)), vq(vpath(rel)), vq(vpath(rel)), vq(vpath(rel))), timeout=300)
    want = out.strip().split()[-1] if rc == 0 and out.strip() else ""
    hb = os.path.join(A.host, "big")
    target = os.path.join(A.host, rel)

    def temp():
        return [f for f in os.listdir(hb) if f.startswith(core.TMP_PREFIX)] if os.path.isdir(hb) else []

    t = wait(lambda: temp() or os.path.exists(target), 120, 0.002)
    d.signal(signal.SIGSTOP)
    try:
        tmps = temp()
        if t is None or not tmps or os.path.exists(target):
            row("sync.cut.%s" % kind, "INFO", "not measured: the %d MiB transfer was not caught in flight" % A.big_mb)
            return
        try:
            size_then = os.lstat(os.path.join(hb, tmps[0])).st_size
        except OSError:
            size_then = 0
        cut = subprocess.Popen(cmd, shell=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            cut.wait(10)
        except subprocess.TimeoutExpired:
            pass  # `docker exec` may wait for the stopped host to read the killed agent's output
    finally:
        d.signal(signal.SIGCONT)
    try:
        cut.wait(60)
    except subprocess.TimeoutExpired:
        cut.kill()
        cut.wait()
    t0 = time.time()
    t = wait(lambda: not temp(), A.io_timeout + 30, 0.2)
    gone = time.time() - t0
    if os.path.lexists(target):
        whole = os.path.isfile(target) and hashlib.sha256(rd(target)).hexdigest() == want
        if whole and t is not None:
            # the bytes already on their way (buffered in the link) were the whole rest of it
            row("sync.cut.%s.no-partial" % kind, "INFO", "not measured: cut at %d of %d MiB, but %s still arrived whole" % (
                size_then >> 20, A.big_mb, rel))
            return want, rel
        check("sync.cut.%s.no-partial" % kind, False, "", "cut at %d of %d MiB: %s on the host, whole: %s; temp files: %s" % (
            size_then >> 20, A.big_mb, rel, whole, temp()))
        return want, rel
    check("sync.cut.%s.no-partial" % kind, t is not None,
          "cut at %d of %d MiB: the temp file was removed %.1fs later, no %s on the host" % (size_then >> 20, A.big_mb, gone, rel),
          "temp files: %s %.0fs after the cut" % (temp(), gone))
    return want, rel


def t_cuts(d):
    r = t_transfer(d, "freeze", A.freeze, "b1")
    if r:
        if A.thaw:
            subprocess.run(A.thaw, shell=True, timeout=60, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        want, rel = r
        t = wait(lambda: hashlib.sha256(rd(os.path.join(A.host, rel))).hexdigest() == want, 600, 1)
        check("sync.cut.freeze.resumes", t is not None, "after the VM continued: %s arrived whole (sha256) in %.1fs" % (rel, t or 0))
    elif A.thaw:
        subprocess.run(A.thaw, shell=True, timeout=60, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    r = t_transfer(d, "agent-kill", A.kill_agent, "b2")
    if r:
        want, rel = r
        t = wait(lambda: hashlib.sha256(rd(os.path.join(A.host, rel))).hexdigest() == want, 600, 1)
        check("sync.cut.agent-kill.resumes", t is not None, "after the agent came back: %s arrived whole (sha256) in %.1fs" % (rel, t or 0))
    if A.freeze and A.thaw:
        # host -> VM: the VM stops while the host sends; the host must not block on the write
        rel = "big/h1.bin"
        data = os.urandom(A.big_mb << 20)
        logf = os.path.join(A.state, "folders.log")
        msg = b"link: LinkError: peer not reading"  # raised by a write, not by the next scan's read
        n0 = rd(logf).count(msg)
        # stop the VM once the agent's temp file for it shows up there (a waiter in the VM)
        vm("mkdir -p %s" % vq(vpath("big")))
        w = subprocess.Popen(shlex.split(A.vm_exec) + ["echo ready; i=0; until ls -a %s | grep -q '^%s'; do sleep 0.02; i=$((i+1)); [ $i -gt 3000 ] && exit 1; done; echo seen" % (
            vq(vpath("big")), re.escape(core.TMP_PREFIX))], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        w.stdout.readline()
        wr(os.path.join(A.host, rel), data)
        want = hashlib.sha256(data).hexdigest()
        seen = w.stdout.readline().strip() == b"seen"
        if seen:
            subprocess.run(A.freeze, shell=True, timeout=60, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            w.wait(10)
        except subprocess.TimeoutExpired:
            w.kill()
        t = wait(lambda: rd(logf).count(msg) > n0, A.io_timeout + 30, 0.5) if seen else None
        subprocess.run(A.thaw, shell=True, timeout=60, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if t is None:
            row("sync.cut.freeze-put", "INFO", "not measured: %s" % (
                "the stopped VM never left the host's write waiting (a buffering stand-in?)" if seen else "the transfer was not seen in flight"))
        else:
            row("sync.cut.freeze-put", "PASS", "the VM stopped while the host sent %s: the host gave up on the link after %.1fs instead of blocking" % (rel, t))
        t = wait(lambda: vm("sha256sum %s" % vq(vpath(rel)))[1].split()[:1] == [want], 300, 2)
        check("sync.cut.freeze-put.resumes", t is not None, "after the VM continued: %s arrived whole (sha256) in the VM" % rel)
    t_stalled_put(d)

    def vm_temps():
        rc, out = vm("find %s %s -name '%s*' | head -n 3" % (vq(A.vm_root), vq(A.vm_trash), core.TMP_PREFIX), root=True)
        return out.strip() if rc == 0 else "find rc %d: %s" % (rc, out.strip())

    # an agent whose link died mid-put removes its temp file within its --timeout
    t = wait(lambda: not vm_temps(), 60, 2)
    check("sync.cut.vm-clean", t is not None, "no temp files left in the VM", "VM: %s" % vm_temps()[:200])


def t_stalled_put(d):
    """a host that stops in the middle of a batch of puts and never closes the link (the host gave up, the
    close did not reach the VM): the agent drops that link and removes its temp file, on its own
    --timeout (the host process stopped meanwhile, so nothing else ends the link) and, on a socket,
    as soon as the host connects again"""
    stalled_put(d, "sync.cut.stalled-put", False)
    if A.connect.startswith("unix:"):
        stalled_put(d, "sync.cut.stalled-put.replaced", True)
    else:
        row("sync.cut.stalled-put.replaced", "INFO", "not measured: one agent process per link here (%s)" % A.connect.split(":")[0])


def stalled_put(d, name, replaced):
    import folders
    rel = "stalled/stalled.bin"  # a directory of its own: no other put's temp file is taken for this one
    find = "find %s -name '%s*'" % (vq(vpath("stalled")), core.TMP_PREFIX)
    vm("mkdir -p %s" % vq(vpath("stalled")))
    d.signal(signal.SIGSTOP)
    close = None
    try:
        try:
            conn, close = folders.connect(A.connect, A.io_timeout)
            conn.send({"op": "hello", "v": core.PROTO})
            conn.recv()
            conn.send({"op": "puts", "root": A.vm_root,
                       "files": [{"path": rel, "size": 8 << 20, "sha": "0" * 64, "exec": False, "expect": None}]},
                      [b"\0" * (1 << 20)], 1 << 20)
        except (OSError, ValueError, core.LinkError, core.ProtoError) as e:
            row(name, "INFO", "not measured: no second link to the agent (%s)" % e)
            return
        if wait(lambda: vm(find)[1].strip(), 30, 0.2) is None:
            row(name, "INFO", "not measured: the agent's temp file for %s never showed up" % rel)
            return
        t0 = time.time()
        if replaced:
            d.signal(signal.SIGCONT)  # it finds its link gone and connects again
        t = wait(lambda: not vm(find)[1].strip(), A.agent_timeout + 60, 0.5)
        took = time.time() - t0
    finally:
        d.signal(signal.SIGCONT)
        if close:
            close()
    there = vm("test -e %s && echo yes" % vq(vpath(rel)))[1].strip() == "yes"
    if replaced:
        # before the agent's own timeout (the host may first wait out its --io-timeout to notice)
        ok = t is not None and took < A.agent_timeout - 5 and not there
        how = "the host's next link replaced it"
    else:
        ok = t is not None and A.agent_timeout - 5 <= took and not there
        how = "the agent's --timeout of %.0fs" % A.agent_timeout
    check(name, ok, "a put stalled at 1 of 8 MiB, its link left open: the temp file was gone %.1fs later (%s), no %s" % (took, how, rel),
          "temp file gone: %s after %.1fs (want: by %s), %s in the VM: %s" % (t is not None, took, how, rel, there))


def t_final():
    bad = bad_entries(A.host) + bad_entries(A.host + "-build")
    check("sync.final.host-tree", not bad, "both host folders hold only regular files and dirs, no set-id bits, no temp files", "found: %s" % bad[:5])
    junk = [n for n in os.listdir(os.path.dirname(A.host)) if n not in (os.path.basename(A.host), os.path.basename(A.host) + "-build")
            and not n.startswith("evil-")]
    check("sync.final.nothing-else", not junk, "nothing else appeared next to the host folders", "found: %s" % junk)


def t_evil():
    """a VM root that replaced the agent: its listing and its answers must not get anything but
    ok.txt onto the host, and the host process must survive (drop the link) every time"""
    if not A.evil:
        row("sync.evil", "INFO", "not measured (no --evil command)")
        return
    outside = os.path.join(A.work, "sync-outside")
    os.makedirs(outside, exist_ok=True)
    before = tree_digest(A.canary)
    home_before = sorted(os.listdir(os.path.expanduser("~")))
    # each behaviour on a fresh host folder and state, so each one is asked for files again;
    # the log must show the host dropping the link for that reason
    expect = {"lies": (4, ""), "swap": (3, "expected 'badhash.txt'"), "bigsize": (3, "size 1099511627776"),
              "frame": (3, "frame of 2147483647"), "garbage": (3, "bad frame: Expecting value"),
              # how deep a json gets before it gives up depends on the Python and its stack (the
              # Mac's 3.15 parsed 100,000 levels): either way the frame is refused
              "nested": (3, ("bad frame: nested too deep for json", "bad frame: nested deeper than 16")),
              "deep": (3, "bad frame: nested deeper than 16"), "stall": (3, "no data for 5.0s"),
              "oldproto": (3, "another protocol"),
              # a wait never answered: the host gives up once the wait's own timeout and
              # --io-timeout have passed
              "waitstall": (3, "no answer to wait"),
              # a batch of puts (an 8 MiB host file) the agent stops reading: the host's write gives
              # up (or, when the pipe in between buffers all of it, its read of the reply)
              "putstall": (3, ("puts: peer not reading for 5.0s", "puts: no data for 5.0s")),
              "putreply": (3, "puts: bad reply")}
    host_files = {"putstall": ("up.bin", os.urandom(8 << 20)), "putreply": ("up.txt", b"up\n")}
    for beh, (want_rc, why) in expect.items():
        host = os.path.join(os.path.dirname(A.host), "evil-%s-%s" % (A.vm, beh))
        state = A.state + "-evil-" + beh
        os.makedirs(host, exist_ok=True)
        if not os.path.lexists(os.path.join(host, "hostlink")):
            os.symlink(A.canary, os.path.join(host, "hostlink"))
        if beh in host_files:
            wr(os.path.join(host, host_files[beh][0]), host_files[beh][1])
        cfg = os.path.join(A.work, "sync-evil-%s.json" % beh)
        write_config(cfg, [{"name": "evil", "vm": "/srv/evil", "host": host, "driver": "sync"}])
        t0 = time.time()
        try:
            p = subprocess.run([sys.executable, os.path.join(HERE, "folders.py"), "run", "--config", cfg, "--state", state,
                                "--connect", "cmd:%s --behavior %s --outside %s" % (A.evil, beh, shlex.quote(outside)),
                                "--once", "--interval", "0.3", "--io-timeout", "5", "--max-cycles", "20"],
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=120)
            rc, out = p.returncode, p.stdout.decode("utf-8", "replace")
        except subprocess.TimeoutExpired:
            rc, out = 124, "timed out"
        took = time.time() - t0
        listed = sorted(os.listdir(host))
        # what an honest listing among the lies may bring: two empty dirs, ok.txt and suid.txt (as 755)
        allowed = ["a", "hostlink", "ok.txt", "sub", "suid.txt"] + ([host_files[beh][0]] if beh in host_files else [])
        ok = rc == want_rc and any(w in out for w in ((why,) if isinstance(why, str) else why)) and (listed == allowed if beh == "lies" else set(listed) <= set(allowed)) \
            and not os.listdir(outside) and not bad_entries_but_link(host) \
            and all(not os.listdir(os.path.join(host, x)) for x in ("a", "sub") if os.path.isdir(os.path.join(host, x))) \
            and (beh != "lies" or took >= 1.9)  # its wait answers flood: 20 cycles, 0.1s apart at least
        last = [ln for ln in out.splitlines() if "link:" in ln or "refused" in ln][-1:]
        check("sync.evil.%s" % beh, ok, "rc %d in %.1fs; on the host: %s%s" % (rc, took, " ".join(listed), (": " + last[0][9:]) if last else ""),
              "rc %d (want %d, %r); on the host: %s; outside: %s; %s" % (rc, want_rc, why, listed, os.listdir(outside), out.strip()[-200:]))
        if beh == "lies":
            sk = status_at(state, "evil").get("skipped", {})
            check("sync.evil.lies.ok-control", rd(os.path.join(host, "ok.txt")) == b"fine\n",
                  "the one good file (the control) arrived, so the session was live")
            row("sync.evil.lies.reported", "INFO", "; ".join("%s: %s" % (shown(p), w) for p, w in sorted(sk.items()))[:300])
            m = stat.S_IMODE(os.lstat(os.path.join(host, "ok.txt")).st_mode)
            m2 = stat.S_IMODE(os.lstat(os.path.join(host, "suid.txt")).st_mode) if os.path.exists(os.path.join(host, "suid.txt")) else 0
            check("sync.evil.lies.mode", m == 0o644 and m2 == 0o755, "ok.txt is 644, suid.txt (exec, mode 4755 claimed) 755",
                  "modes %o %o" % (m, m2))
    found = []
    for d, ds, fs in os.walk(A.work):
        found += [os.path.join(d, f) for f in fs if f.startswith("escape-") or f == "pwn.txt" or f == "pwned"]
    check("sync.evil.nothing-outside", not found and before == tree_digest(A.canary) and home_before == sorted(os.listdir(os.path.expanduser("~"))),
          "no escape-* or pwn.txt anywhere under the work dir, the canary and the home directory listing unchanged",
          "found %s" % found[:3])


def shown(p):
    return p.encode("unicode_escape", "backslashreplace").decode("ascii")[:40]


def status_at(state, name):
    try:
        with open(os.path.join(state, name, "status.json")) as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def bad_entries_but_link(path):
    return [b for b in bad_entries(path) if not b.startswith("hostlink(")]


def t_stop_vm(d):
    if not A.stop_vm:
        return
    r = t_transfer(d, "vm-stop", A.stop_vm, "b3")
    if r:
        row("sync.cut.vm-stop.resume", "INFO", "not measured: the kit cannot restart a VM (its cable end is gone)")


def main():
    global A
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", required=True)
    ap.add_argument("--vm", default="app-a")
    ap.add_argument("--connect", required=True)
    ap.add_argument("--vm-exec", required=True)
    ap.add_argument("--vm-root-exec", required=True)
    ap.add_argument("--no-quote-root", dest="quote_root", action="store_false",
                    help="--vm-root-exec takes the command as is (by default it goes through ssh ... sh -c: quoted once more)")
    ap.add_argument("--vm-root", default="/srv/work")
    ap.add_argument("--vm-trash", default="/srv/sync-trash")
    ap.add_argument("--vm-sync", default="/opt/spike/sync/sync.py")
    ap.add_argument("--repo", default="repo")
    ap.add_argument("--hostile-late", default="vm")
    ap.add_argument("--freeze", default="")
    ap.add_argument("--thaw", default="")
    ap.add_argument("--kill-agent", default="")
    ap.add_argument("--stop-vm", default="")
    ap.add_argument("--evil", default="")
    ap.add_argument("--files", type=int, default=2000)
    ap.add_argument("--big-mb", type=int, default=512)
    ap.add_argument("--interval", type=float, default=1.0)
    ap.add_argument("--quiet", type=float, default=None, help="folders.py --quiet (its default: --interval)")
    ap.add_argument("--poll", type=float, default=None, help="folders.py --poll (its default: 10)")
    ap.add_argument("--watch", default=None, help="folders.py --watch (auto | poll; its default: auto)")
    ap.add_argument("--io-timeout", type=float, default=10.0)
    ap.add_argument("--agent-timeout", type=float, default=30.0, help="the agent's --timeout")
    ap.add_argument("--idle", type=int, default=30)
    ap.add_argument("--mass", type=int, default=200)
    ap.add_argument("--initial-timeout", type=int, default=900)
    ap.add_argument("--only", default="", help="comma-separated check names (debugging)")
    A = ap.parse_args()
    A.work = os.path.abspath(A.work)
    A.host = os.path.join(A.work, "sync", A.vm)
    A.state = os.path.join(A.work, "sync-state")
    A.canary = os.path.join(A.work, "sync-canary")
    os.makedirs(A.canary, exist_ok=True)
    if not os.path.exists(os.path.join(A.canary, "secret.txt")):
        wr(os.path.join(A.canary, "secret.txt"), b"sekimore-vm sync canary %d\n" % os.getpid())
    only = set(filter(None, A.only.split(",")))

    def want(n):
        return not only or n in only

    t_platform()
    if want("config"):
        t_config()
    cfg = os.path.join(A.work, "sync-folders.json")
    write_config(cfg, [{"name": "work", "vm": A.vm_root, "host": A.host, "driver": "sync", "options": {"direction": "two-way"}},
                       {"name": "build", "vm": A.vm_root.rstrip("/") + "/build", "host": A.host + "-build", "driver": "sync",
                        "options": {"direction": "vm-to-host"}}])
    t0 = time.time()
    d = Daemon(cfg, A.state, A.connect)
    d.t0_elapsed = lambda: time.time() - t0
    steps = [("initial", lambda: t_initial(d)), ("idle", lambda: t_idle(d)), ("latency", t_latency), ("throughput", t_throughput),
             ("conflict", lambda: t_conflict(d)), ("editor", t_editors), ("names", t_names), ("hostile", t_hostile),
             ("vm-to-host", t_vm_to_host), ("many", lambda: t_many(d)), ("cuts", lambda: t_cuts(d)),
             ("final", t_final), ("evil", t_evil), ("stop-vm", lambda: t_stop_vm(d))]
    try:
        for n, f in steps:
            if not want(n):
                continue
            if d.p.poll() is not None:
                row("sync.daemon", "FAIL", "folders.py exited with %s before %s" % (d.p.returncode, n))
                break
            try:
                f()
            except Exception as e:  # a check that breaks is a FAIL row, the rest still runs
                row("sync.%s" % n, "FAIL", "%s: %s" % (type(e).__name__, e))
        alive = d.p.poll() is None
        check("sync.daemon.alive", alive, "the host process ran through every check", "exited with %s" % d.p.returncode)
    finally:
        d.stop()
    sys.exit(1 if FAILS else 0)


if __name__ == "__main__":
    main()
