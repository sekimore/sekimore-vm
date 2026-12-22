#!/usr/bin/env python3
"""VM-side bench for a work folder shared between the sandbox VM and the trusted VM (Issue #25).

The same file runs in a VM (run.sh GITSYNC=1, over ssh) and in a container standing in for one
(test/gitnfs-in-docker.sh, over docker exec). Python 3.9+, standard library only. Run as root:
timed commands drop to --uid (the folder's user); cold-cache commands (remount, evict) stay root.

  gitshare-bench.py prepare ROOT                 once, on the side that owns the folder: a branch
                                                 `other` in the large clone (3,000 files differ),
                                                 node_modules/ and target/ excluded and created
  gitshare-bench.py mktar PATH [--files 10000]   the install stand-in: a tar of small files
  gitshare-bench.py suite ROOT --label L [--cold CMD] [--env K=V ...] [--ops a,b] [--runs 5]
                                                 time the operations, print one row per operation
  gitshare-bench.py watcher ROOT [--port 7999]   inotify watcher for the fsmonitor hook (sandbox side)
  gitshare-bench.py write-hook PATH HOST [PORT]  the fsmonitor hook (protocol v2) that asks it
  gitshare-bench.py poll (--file F | --cmd C) [--timeout 90]
                                                 print the wall time at which the output changes
  gitshare-bench.py evict ROOT                   drop ROOT's files from the page cache (fadvise)
  two VMs on one folder (run on both at once; the host compares):
  gitshare-bench.py churn ROOT --side S [--seconds 60]   random commit/checkout/rebase/gc/worktree
  gitshare-bench.py verify ROOT                  fsck, refs that do not resolve, leftover *.lock
  gitshare-bench.py excl PATH --start T [--rounds 50]    O_EXCL creates at agreed moments
  gitshare-bench.py inotify-wait DIR [--timeout 5]       does a write by the other VM fire inotify

Rows: "<prefix>.time.<op>.<label> INFO median=<ms>ms runs=<ms,...>" (--prefix, default gitshare).
The fsmonitor hook must be the trusted side's own config (-c / GIT_CONFIG_COUNT), never the
shared .git/config: a hook named there is code the sandbox VM chose.
"""
import argparse
import ctypes
import json
import os
import random
import socket
import socketserver
import statistics
import signal
import struct
import subprocess
import sys
import tempfile
import threading
import time

GIT_ENV = {"GIT_CONFIG_NOSYSTEM": "1", "LC_ALL": "C", "GIT_AUTHOR_NAME": "bench",
           "GIT_AUTHOR_EMAIL": "bench@example.com", "GIT_COMMITTER_NAME": "bench",
           "GIT_COMMITTER_EMAIL": "bench@example.com"}
BIG = "third_party/big"
HEAVY = ("install", "install-rm", "build")  # at most 3 runs, no warm-up: minutes each over NFS
OP_TIMEOUT = 120.0  # every command the bench runs: killed (with its children) after this

# name: (cwd relative to ROOT, prep, timed command, post, cold?)
OPS = {
    "status-top-cold": (".", None, "git status --porcelain >/dev/null", None, True),
    "status-top-warm": (".", None, "git status --porcelain >/dev/null", None, False),
    "status-big-cold": (BIG, None, "git status --porcelain >/dev/null", None, True),
    "status-big-warm": (BIG, None, "git status --porcelain >/dev/null", None, False),
    "commit": (".", "echo $RANDOM >> app/p1/f1.txt", "git commit -qam bench", None, False),
    "checkout": (BIG, "git checkout -q main", "git checkout -q other", "git checkout -q main", False),
    "worktree-add": (".", None, "git worktree add -q -b bench-$$ .work/worktrees/bench-$$",
                     "for w in .work/worktrees/bench-*; do git worktree remove --force $w; done; "
                     "git branch --list 'bench-*' | xargs -r git branch -q -D", False),
    "install": (".", "find node_modules -mindepth 1 -delete", "tar -C node_modules -xf $NPM_TAR",
                None, False),
    "install-rm": (".", "tar -C node_modules -xf $NPM_TAR", "find node_modules -mindepth 1 -delete",
                   None, False),
    "build": (".", "find target -mindepth 1 -delete", "cp -r %s/pkg* target/" % BIG,
              "find target -mindepth 1 -delete", False),
}


def sh(cmd, cwd="/", env=None, uid=None, check=False):
    """bash -c CMD; after OP_TIMEOUT its whole process group is killed and it returns 124."""
    kw = {}
    if uid is not None and os.getuid() == 0:
        kw = dict(user=uid, group=uid, extra_groups=[])
    q = subprocess.Popen(["bash", "-c", cmd], cwd=cwd, env=env, stdout=subprocess.PIPE,
                         stderr=subprocess.PIPE, start_new_session=True, **kw)
    _CHILD[:] = [q.pid]
    try:
        out, err = q.communicate(timeout=OP_TIMEOUT)
        rc = q.returncode
    except subprocess.TimeoutExpired:
        try:
            os.killpg(q.pid, signal.SIGKILL)
        except OSError:
            pass
        try:  # a process stuck in the kernel (a hard NFS mount) may not go: do not wait for it
            out, err = q.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            out, err = b"", b""
        rc, err = 124, err + (b"\ntimeout: killed after %ds" % OP_TIMEOUT)
    _CHILD[:] = []
    p = subprocess.CompletedProcess(q.args, rc, out, err)
    if check and p.returncode != 0:
        raise SystemExit("failed (%d): %s: %s" % (p.returncode, cmd, p.stderr.decode()[-300:]))
    return p


def user_env(uid, extra):
    import pwd
    try:
        home = pwd.getpwuid(uid).pw_dir
    except KeyError:
        home = "/tmp"
    env = dict(PATH=os.environ.get("PATH", "/usr/bin:/bin"), HOME=home, GIT_CONFIG_GLOBAL=safe_config(),
               **GIT_ENV)
    # trusted-side git config: GIT_CONFIG_COUNT outranks the repository's .git/config
    cfg = [kv.split("=", 1) for kv in extra if kv.startswith("git:")]
    if cfg:
        env["GIT_CONFIG_COUNT"] = str(len(cfg))
        for i, (k, v) in enumerate(cfg):
            env["GIT_CONFIG_KEY_%d" % i] = k[4:]
            env["GIT_CONFIG_VALUE_%d" % i] = v
    for kv in extra:
        if not kv.startswith("git:"):
            k, v = kv.split("=", 1)
            env[k] = v
    return env


_SAFE = []
_CHILD = []  # the process group sh() runs now: killed with the bench (pkill after a suite timeout)


def _on_term(signum, _frame):
    for pid in _CHILD:
        try:
            os.killpg(pid, signal.SIGKILL)
        except OSError:
            pass
    if _SAFE:
        try:
            os.unlink(_SAFE[0])
        except OSError:
            pass
    os._exit(128 + signum)


def safe_config():
    """A global git config with safe.directory=*: on virtio-fs the files keep the Mac user's
    owner, and git refuses a repository another uid owns ("dubious ownership"). Measurement only:
    in real use that refusal is a guard the trusted VM keeps (the folder is the sandbox VM's)."""
    if not _SAFE:
        fd, path = tempfile.mkstemp(prefix="gitshare-", suffix=".gitconfig")
        with os.fdopen(fd, "w") as f:
            f.write("[safe]\n\tdirectory = *\n")
        os.chmod(path, 0o644)
        _SAFE.append(path)
    return _SAFE[0]


def evict(root):
    n = 0
    for d, _, fs in os.walk(root):
        for f in fs:
            try:
                fd = os.open(os.path.join(d, f), os.O_RDONLY | os.O_NOFOLLOW)
            except OSError:
                continue
            try:
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
                n += 1
            finally:
                os.close(fd)
    return n


def cmd_suite(a):
    env = user_env(a.uid, a.env)
    ops = a.ops.split(",") if a.ops else list(OPS)
    res = {}
    for op in ops:
        rel, prep, cmd, post, cold = OPS[op]
        cwd = os.path.join(a.root, rel)
        times, errs = [], []
        heavy = op in HEAVY
        def run(c, step):  # an untimed step; a timeout there is this op's error too
            t0 = time.time()
            q = sh(c, cwd, env, a.uid)
            if q.returncode == 124:
                errs.append("%s: timeout after %ds" % (step, OP_TIMEOUT))
                drop_locks(a.root, t0)
            return q.returncode != 124
        ok = True
        if not cold and not heavy:  # one warm-up, untimed
            ok = (not prep or run(prep, "prep")) and run(cmd, "warm-up") and (not post or run(post, "post"))
        for _ in range(min(a.runs, 3) if heavy else a.runs):
            if not ok:  # a step that hung once would hang again: the op is FAIL, the suite goes on
                break
            if prep and not run(prep, "prep"):
                break
            if cold:
                if a.cold:
                    q = sh(a.cold, "/", None, None)
                    if q.returncode != 0:
                        errs.append("cold: " + q.stderr.decode("utf-8", "replace").strip()[-120:])
                        break
                else:
                    evict(a.root)
            t, t0 = time.monotonic(), time.time()
            p = sh(cmd, cwd, env, a.uid)
            times.append(time.monotonic() - t)
            if p.returncode != 0:
                errs.append(p.stderr.decode("utf-8", "replace").strip()[-160:])
            if p.returncode == 124:
                drop_locks(a.root, t0)
                break
            if post and not run(post, "post"):
                break
        med = statistics.median(times) * 1000 if times else None
        res[op] = {"median_ms": None if med is None else round(med, 1), "runs_ms": [round(x * 1000) for x in times],
                   "errors": errs}
        st = "FAIL" if errs else "INFO"
        print("%s.time.%s.%s %s median=%s runs=%s%s" % (
            a.prefix, op, a.label, st, "-" if med is None else "%.0fms" % med,
            ",".join(str(round(x * 1000)) for x in times), (" error=" + errs[0]) if errs else ""), flush=True)
    if a.json:
        with open(a.json, "w") as f:
            json.dump(res, f)


def drop_locks(root, since):
    """*.lock files a killed git left in the repositories under ROOT (made after SINCE): the next
    op would fail on them. Skips objects/ (large, never locked this way)."""
    for d, ds, fs in os.walk(root):
        ds[:] = [x for x in ds if x not in ("objects", "node_modules", "target")]
        if "/.git" not in d + "/" and not d.endswith(".git"):
            continue
        for f in fs:
            p = os.path.join(d, f)
            try:
                if f.endswith(".lock") and os.lstat(p).st_mtime >= since - 1:
                    os.unlink(p)
            except OSError:
                pass


def cmd_prepare(a):
    env = user_env(a.uid, [])
    big = os.path.join(a.root, BIG)
    sh("git checkout -q -b other && git ls-files | head -3000 | while read f; do echo other >> \"$f\"; done"
       " && git commit -qam 'other: 3000 files differ' && git checkout -q main", big, env, a.uid, check=True)
    sh("printf '%s\\n' /node_modules/ /target/ >> .git/info/exclude && mkdir -p node_modules target"
       " && git config gc.auto 0 && git config maintenance.auto false", a.root, env, a.uid, check=True)
    print("prepared %s" % a.root)


def cmd_mktar(a):
    import io
    import tarfile
    with tarfile.open(a.path, "w") as t:
        for i in range(a.files):
            data = ("module.exports = %d; // stand-in for a package file\n" % i).encode()
            ti = tarfile.TarInfo("pkg%d/lib/sub%d/file%d.js" % (i // 40, i % 4, i))
            ti.size = len(data)
            ti.mtime = 1700000000
            t.addfile(ti, io.BytesIO(data))
    os.chmod(a.path, 0o644)
    print("%s: %d files" % (a.path, a.files))


def cmd_poll(a):
    def read():
        if a.file:
            try:
                with open(a.file, "rb") as f:
                    return f.read()
            except OSError as e:
                return str(e).encode()
        return sh(a.cmd, "/", user_env(a.uid, a.env), a.uid).stdout
    end = time.time() + a.timeout
    first = read()
    while a.absent and a.absent.encode() not in first and time.time() < end:
        first = read()  # what is to go away must be seen first
        time.sleep(a.interval)
    print("ready", flush=True)
    while time.time() < end:
        b = read()
        if (a.expect.encode() in b) if a.expect else (a.absent.encode() not in b) if a.absent else b != first:
            print("seen %.3f" % time.time(), flush=True)
            return
        time.sleep(a.interval)
    print("timeout", flush=True)


# --- fsmonitor: an inotify watcher on the side that owns the files, a v2 hook on the other ----
IN_MODIFY, IN_ATTRIB, IN_CLOSE_WRITE = 0x2, 0x4, 0x8
IN_MOVED_FROM, IN_MOVED_TO, IN_CREATE, IN_DELETE = 0x40, 0x80, 0x100, 0x200
IN_DELETE_SELF, IN_MOVE_SELF, IN_Q_OVERFLOW, IN_IGNORED, IN_ISDIR = 0x400, 0x800, 0x4000, 0x8000, 0x40000000
MASK = (IN_MODIFY | IN_ATTRIB | IN_CLOSE_WRITE | IN_MOVED_FROM | IN_MOVED_TO | IN_CREATE | IN_DELETE
        | IN_DELETE_SELF | IN_MOVE_SELF)


class Watcher:
    def __init__(self, root):
        self.libc = ctypes.CDLL("libc.so.6", use_errno=True)
        self.fd = self.libc.inotify_init1(0o4000)  # IN_NONBLOCK
        self.lock = threading.Lock()
        self.wds, self.log = {}, []
        self.epoch = "%08x" % random.getrandbits(32)
        self.add(root)

    def add(self, path):
        for d, ds, _ in os.walk(path):
            ds[:] = [x for x in ds if x != ".git"]
            wd = self.libc.inotify_add_watch(self.fd, d.encode(), MASK)
            if wd >= 0:
                self.wds[wd] = d

    def drain(self):
        """Read every queued event (caller holds the lock)."""
        while True:
            try:
                buf = os.read(self.fd, 1 << 16)
            except BlockingIOError:
                return
            i = 0
            while i < len(buf):
                wd, mask, _, ln = struct.unpack_from("iIII", buf, i)
                name = buf[i + 16:i + 16 + ln].split(b"\0", 1)[0].decode("utf-8", "surrogateescape")
                i += 16 + ln
                if mask & IN_Q_OVERFLOW:
                    self.epoch = "%08x" % random.getrandbits(32)  # every token is now unknown: "/"
                    self.log = []
                    continue
                base = self.wds.get(wd)
                if mask & IN_IGNORED:
                    self.wds.pop(wd, None)
                if base is None:
                    continue
                p = os.path.join(base, name) if name else base
                if "/.git/" in p + "/" and not p.endswith("/.git"):
                    continue
                if mask & IN_ISDIR:
                    if mask & (IN_CREATE | IN_MOVED_TO):
                        self.add(p)
                    self.log.append(p + "/")
                else:
                    self.log.append(p)

    def since(self, token, root):
        with self.lock:
            self.drain()
            now = "gitshare:%s:%d" % (self.epoch, len(self.log))
            parts = token.split(":")
            if len(parts) != 3 or parts[0] != "gitshare" or parts[1] != self.epoch:
                return now, ["/"]
            pre = root.rstrip("/") + "/"
            seen = []
            for p in self.log[int(parts[2]):]:
                if p.startswith(pre) and p != pre:
                    seen.append(p[len(pre):])
            return now, sorted(set(seen))


def cmd_watcher(a):
    w = Watcher(os.path.abspath(a.root))

    class H(socketserver.StreamRequestHandler):
        def handle(self):
            line = self.rfile.readline().decode("utf-8", "surrogateescape").rstrip("\n")
            parts = line.split(" ", 2)
            if len(parts) != 3 or parts[0] != "since":
                return
            tok, paths = w.since(parts[1], parts[2])
            # an empty entry ends the reply: the hook does not wait for EOF, which the vsock
            # relays between the VMs need not pass on
            self.wfile.write(tok.encode() + b"\0" + b"".join(
                p.encode("utf-8", "surrogateescape") + b"\0" for p in paths) + b"\0")

    def pump():
        while True:
            time.sleep(0.2)
            with w.lock:
                w.drain()
    threading.Thread(target=pump, daemon=True).start()
    socketserver.ThreadingTCPServer.allow_reuse_address = True
    srv = socketserver.ThreadingTCPServer((a.bind, a.port), H)
    print("watcher on %s:%d, %d directories" % (a.bind, a.port, len(w.wds)), flush=True)
    srv.serve_forever()


HOOK = """#!/bin/bash
# fsmonitor hook, protocol v2: $1 = 2, $2 = token. Asks the watcher on the side that owns the
# files what changed under this working tree (git runs the hook at the top of the working tree).
# Each reported file is opened once: on NFS, open() revalidates the client's cached attributes
# (close-to-open), so git's lstat sees the new size and mtime even with a long actimeo.
# The reply ends with an empty entry; every read is bounded: a failed hook (exit 1) makes git
# scan the whole tree, never hang.
[ "$1" = 2 ] || exit 1
exec 3<>/dev/tcp/%s/%d || exit 1
printf 'since %%s %%s\\n' "$2" "$PWD" >&3
IFS= read -r -t 10 -d '' tok <&3 || exit 1
printf '%%s\\0' "$tok"
while :; do
  IFS= read -r -t 10 -d '' p <&3 || exit 1
  [ -n "$p" ] || exit 0
  case $p in /|*/) ;; *) [ -f "$p" ] && : < "$p" 2>/dev/null ;; esac
  printf '%%s\\0' "$p"
done
"""


def cmd_write_hook(a):
    with open(a.path, "w") as f:
        f.write(HOOK % (a.host, a.port))
    os.chmod(a.path, 0o755)
    print(a.path)


# --- two VMs on one folder (virtio-fs): run on both at once, the host compares --------------------
CHURN = [
    "echo c$RANDOM >> app/p1/f1.txt && git commit -qam churn",
    "git checkout -q -B churn-$SIDE && echo s$RANDOM >> app/p2/f2.txt && git commit -qam side && git checkout -q main",
    "git rebase -q main churn-$SIDE 2>/dev/null; git checkout -q main",
    "git gc -q",
    "git worktree add -q -f .work/worktrees/churn-$SIDE-$RANDOM 2>/dev/null; "
    "for w in .work/worktrees/churn-$SIDE-*; do git worktree remove --force $w; done",
    "git status --porcelain >/dev/null",
]


def cmd_churn(a):
    env = user_env(a.uid, ["SIDE=%s" % a.side])
    end, n, errs, kinds = time.time() + a.seconds, 0, 0, {}
    while time.time() < end:
        c = random.choice(CHURN)
        p = sh(c, a.root, env, a.uid)
        n += 1
        if p.returncode != 0:
            errs += 1
            e = p.stderr.decode("utf-8", "replace")
            k = "index.lock" if "index.lock" in e else "ref lock" if "lock" in e else "other"
            kinds[k] = kinds.get(k, 0) + 1
    print("ops=%d errors=%d %s" % (n, errs, " ".join("%s=%d" % kv for kv in sorted(kinds.items()))))


def cmd_verify(a):
    """fsck, refs that do not resolve, leftover *.lock files under .git."""
    env = user_env(a.uid, [])
    p = sh("git fsck --full --no-dangling --no-progress", a.root, env, a.uid)
    q = sh("git for-each-ref --format='%(objectname) %(refname)' | while read o r; do "
           "git cat-file -e $o 2>/dev/null || echo $r; done", a.root, env, a.uid)
    locks = [os.path.join(d, f) for d, _, fs in os.walk(os.path.join(a.root, ".git")) for f in fs if f.endswith(".lock")]
    bad = q.stdout.decode().split()
    why = ""
    if p.returncode != 0:  # the first line says what kind of failure; HEAD whether the repo is there
        err = p.stderr.decode("utf-8", "replace").strip().splitlines()
        try:
            with open(os.path.join(a.root, ".git", "HEAD"), "rb") as f:
                head = f.read(80).decode("utf-8", "replace").strip()
        except OSError as e:
            head = "unreadable: %s" % e
        why = "rc %d: %s ... %s; .git/HEAD: %s" % (p.returncode, err[0][:120] if err else "",
                                                   err[-1][:120] if len(err) > 1 else "", head)
    print("fsck=%s wrong_refs=%d locks=%d %s" % (
        "ok" if p.returncode == 0 else "errors", len(bad), len(locks),
        (why + " " + " ".join(bad[:3] + locks[:3])).strip().replace("\n", " ")))


def cmd_excl(a):
    """O_CREAT|O_EXCL on the same names at the same moments from both VMs: 1 = this side won."""
    out = []
    for i in range(a.rounds):
        t = a.start + i * a.gap
        while time.time() < t:
            pass
        try:
            os.close(os.open("%s.%d" % (a.path, i), os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644))
            out.append("1")
        except FileExistsError:
            out.append("0")
        except OSError:
            out.append("E")  # not the other VM's file: an error, never counted as exclusive
    print("".join(out))


def cmd_inotify_wait(a):
    """Wait for any event on DIR (one level); print the delay from --since, or none."""
    libc = ctypes.CDLL("libc.so.6", use_errno=True)
    fd = libc.inotify_init1(0)
    if fd < 0 or libc.inotify_add_watch(fd, a.dir.encode(), MASK) < 0:
        print("error: no inotify watch on %s (errno %d)" % (a.dir, ctypes.get_errno()), flush=True)
        return 1
    print("ready", flush=True)
    import select
    r, _, _ = select.select([fd], [], [], a.timeout)
    print("event %.3f" % time.time() if r else "none", flush=True)


def main():
    global OP_TIMEOUT
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="sub", required=True)
    p = sub.add_parser("suite")
    p.add_argument("root")
    p.add_argument("--label", required=True)
    p.add_argument("--cold")
    p.add_argument("--env", action="append", default=[], help="K=V, or git:KEY=VALUE for git config")
    p.add_argument("--ops")
    p.add_argument("--runs", type=int, default=5)
    p.add_argument("--uid", type=int, default=1000)
    p.add_argument("--prefix", default="gitshare")
    p.add_argument("--json")
    p = sub.add_parser("prepare")
    p.add_argument("root")
    p.add_argument("--uid", type=int, default=1000)
    p = sub.add_parser("mktar")
    p.add_argument("path")
    p.add_argument("--files", type=int, default=10000)
    p = sub.add_parser("poll")
    p.add_argument("--file")
    p.add_argument("--cmd")
    p.add_argument("--env", action="append", default=[])
    p.add_argument("--uid", type=int, default=1000)
    p.add_argument("--timeout", type=float, default=90)
    p.add_argument("--interval", type=float, default=0.01)
    p.add_argument("--expect", help="seen once this text is in what is read (else: any change)")
    p.add_argument("--absent", help="seen once this text is gone (waits until it is there first)")
    p = sub.add_parser("watcher")
    p.add_argument("root")
    p.add_argument("--bind", default="0.0.0.0")
    p.add_argument("--port", type=int, default=7999)
    p = sub.add_parser("write-hook")
    p.add_argument("path")
    p.add_argument("host")
    p.add_argument("port", type=int, nargs="?", default=7999)
    p = sub.add_parser("churn")
    p.add_argument("root")
    p.add_argument("--side", required=True)
    p.add_argument("--seconds", type=float, default=60)
    p.add_argument("--uid", type=int, default=1000)
    p = sub.add_parser("verify")
    p.add_argument("root")
    p.add_argument("--uid", type=int, default=1000)
    p = sub.add_parser("excl")
    p.add_argument("path")
    p.add_argument("--start", type=float, required=True)
    p.add_argument("--rounds", type=int, default=50)
    p.add_argument("--gap", type=float, default=0.2)
    p = sub.add_parser("inotify-wait")
    p.add_argument("dir")
    p.add_argument("--timeout", type=float, default=5)
    p = sub.add_parser("evict")
    p.add_argument("root")
    for p in sub.choices.values():
        p.add_argument("--op-timeout", type=float, default=OP_TIMEOUT, help="seconds per command (120)")
    a = ap.parse_args()
    signal.signal(signal.SIGTERM, _on_term)
    signal.signal(signal.SIGHUP, _on_term)
    OP_TIMEOUT = a.op_timeout
    if a.sub == "evict":
        print("evicted %d files" % evict(a.root))
    else:
        {"suite": cmd_suite, "prepare": cmd_prepare, "mktar": cmd_mktar, "poll": cmd_poll,
         "watcher": cmd_watcher, "write-hook": cmd_write_hook, "churn": cmd_churn, "verify": cmd_verify,
         "excl": cmd_excl, "inotify-wait": cmd_inotify_wait}[a.sub](a)
    if _SAFE:
        try:
            os.unlink(_SAFE[0])
        except OSError:
            pass


if __name__ == "__main__":
    sys.exit(main())
