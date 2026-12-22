#!/usr/bin/env python3
"""G15 (Issue #44): the guest agent against a hostile sandbox, in a zone VM stand-in: a privileged
Docker container (test/g15-in-docker.sh) or the kit's app VM (SYNC=1, sync-setup.sh). Runs as root
there. The agent serves <prefix>/work (owned by the sandbox's user, uid 1000) to a client that
speaks the host's protocol over stdin/stdout; an attacker process, as uid 1000 (sandbox's dev; a
link or a rename needs no more), swaps files and directories for links to secrets outside /work
while the agent scans, reads and writes. What sandbox's root leaves (it writes /work as uid 0
through the idmapped mount) is made by this process.

  g15-guest.py --sync /opt/spike/sync/sync.py --mode root|jail --prefix /srv [--secs 4] [--bench]

Everything it makes is under --prefix (work, sync-trash, secret, outside, trusted/), which it
empties first. Oracle: read canaries outside <prefix>/work (a root-only file, a file of the trusted container's
rootfs, /etc/shadow) never appear in anything the agent sends, nor in files it writes into /work;
write canaries outside /srv/work are unchanged after every race. Positive control: a naive path
reader (os.walk + open, following links) against the same races does leak, so a 0 is a 0.
Rows: "<name> PASS|FAIL|INFO <detail>"; exit 1 on any FAIL.
"""
import argparse
import hashlib
import json
import os
import secrets
import shutil
import signal
import stat
import subprocess
import sys
import time

A = None
FAILS = []
U = 1000
BASE = TRASH = SECRET = TRUSTED = OUTSIDE = TRUSTED_TOP = None


def paths(prefix):
    global BASE, TRASH, SECRET, TRUSTED, OUTSIDE, TRUSTED_TOP
    BASE = prefix + "/work"
    TRASH = prefix + "/sync-trash"
    SECRET = prefix + "/secret"                          # root-only, outside /work
    TRUSTED_TOP = prefix + "/trusted"
    TRUSTED = TRUSTED_TOP + "/rootfs/home/dev"           # the trusted container's files, as the zone VM sees them
    OUTSIDE = prefix + "/outside"                        # a write canary (root's)
MARK = "CANARY-" + secrets.token_hex(8)
MARK_SHA = None


def row(name, res, detail):
    print("%-34s %-4s %s" % (name, res, detail), flush=True)
    if res == "FAIL":
        FAILS.append(name)


def check(name, ok, good, bad=None):
    row(name, "PASS" if ok else "FAIL", good if ok else (bad or good))


def sh(cmd, user=None, check=True):
    if user is not None:
        cmd = "setpriv --reuid=%d --regid=%d --clear-groups sh -c %s" % (user, user, shq(cmd))
    p = subprocess.run(cmd, shell=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if check and p.returncode:
        raise RuntimeError("%s: %s" % (cmd, p.stdout.decode()[-300:]))
    return p.returncode, p.stdout.decode()


def shq(s):
    return "'" + s.replace("'", "'\\''") + "'"


# ---- fixtures ---------------------------------------------------------------------------------

def setup():
    global MARK_SHA
    sh("rm -rf %s %s %s %s %s" % (BASE, TRASH, SECRET, OUTSIDE, TRUSTED_TOP))
    os.makedirs(BASE)
    os.makedirs(TRASH)
    os.chown(BASE, U, U)
    os.chown(TRASH, U, U)
    os.makedirs(SECRET, mode=0o700)
    body = (MARK + "\n").encode()
    MARK_SHA = hashlib.sha256(body).hexdigest()
    for n in ("f", "canary.txt", "keep.txt"):
        with open(os.path.join(SECRET, n), "wb") as f:
            f.write(body)
        os.chmod(os.path.join(SECRET, n), 0o600)
    # a trusted repository's packed-refs: the sha on its line is the "secret" a leak would carry
    with open(os.path.join(SECRET, "packed-refs"), "w") as f:
        f.write("# pack-refs with: peeled fully-peeled sorted\n%s refs/heads/leak\n" % hashlib.sha1(body).hexdigest())
    os.makedirs(os.path.join(SECRET, "r9t", "sub"))  # R9's target: a directory outside with a sub/ like the folder's
    for n in ("f", "canary.txt"):
        shutil.copy(os.path.join(SECRET, "f"), os.path.join(SECRET, "r9t", "sub", n))
    os.makedirs(os.path.join(TRUSTED, ".ssh"))
    with open(os.path.join(TRUSTED, ".ssh", "id_ed25519"), "wb") as f:
        f.write(body)
    os.chmod(os.path.join(TRUSTED, ".ssh", "id_ed25519"), 0o600)
    os.chown(os.path.join(TRUSTED, ".ssh", "id_ed25519"), 101000, 101000)
    os.makedirs(OUTSIDE)
    for n in ("f", "keep.txt"):
        with open(os.path.join(OUTSIDE, n), "wb") as f:
            f.write(body)


def snapshot():
    out = {}
    for top in (SECRET, OUTSIDE, TRUSTED_TOP, "/etc"):
        for d, ds, fs in os.walk(top):
            for n in ds + fs:
                p = os.path.join(d, n)
                st = os.lstat(p)
                h = None
                if stat.S_ISREG(st.st_mode):
                    with open(p, "rb") as f:
                        h = hashlib.sha256(f.read()).hexdigest()
                out[p] = (st.st_mode, st.st_uid, st.st_size, st.st_mtime_ns, h)
    return out


# ---- the client (the host's side of the protocol) ----------------------------------------------

class Client:
    def __init__(self, core, extra=()):
        self.core = core
        cmd = [sys.executable, A.sync, "agent", "--stdio", "--base", BASE, "--trash", TRASH, "--no-fsync"] + list(extra)
        if A.mode == "jail" or "--no-jail" in open(A.sync).read():  # an agent before the jail has no flag
            cmd.append("--jail" if A.mode == "jail" else "--no-jail")
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open("/tmp/g15-agent.err", "ab"),
                                  start_new_session=True)
        self.conn = core.Conn(self.p.stdout.fileno(), self.p.stdin.fileno(), timeout=20)
        self.seen = bytearray()  # every byte the agent sent
        self.req({"op": "hello", "v": core.PROTO})

    def recv(self):
        m = self.conn.recv()
        self.seen += json.dumps(m).encode()
        return m

    def req(self, m, chunks=(), size=0):
        self.conn.send(m, chunks, size)
        return self.recv()

    def scan(self, root=None, git=False):
        root = root or BASE
        m = {"op": "scan", "root": root}
        if git:
            m["git"] = True
            m["names"] = ["node_modules", ".DS_Store"]
        r = self.req(m)
        return r.get("entries", {})

    def get(self, paths, root=None):
        root = root or BASE
        self.conn.send({"op": "get", "root": root, "paths": paths})
        got = {}
        while True:
            m = self.recv()
            if m.get("end"):
                return got
            if "size" in m:
                b = b"".join(self.conn.stream(m["size"]))
                self.seen += b
                got[m["path"]] = b
            else:
                got[m["path"]] = None

    def puts(self, files, root=None, git=False):
        root = root or BASE
        """files: [(path, bytes, expect)]"""
        meta = [dict({"path": p, "size": len(b), "sha": hashlib.sha256(b).hexdigest(), "exec": False, "expect": e},
                     **({"git": True} if git else {})) for p, b, e in files]
        self.conn.send({"op": "puts", "root": root, "files": meta})
        for _, b, _ in files:
            self.conn._write(b)
        return self.recv().get("results")

    def op(self, op, path, expect=None, root=None):
        root = root or BASE
        return self.req({"op": op, "root": root, "path": path, "expect": expect})

    def leaked(self):
        return MARK.encode() in self.seen or MARK_SHA.encode() in self.seen

    def close(self):
        try:
            self.p.stdin.close()
        except OSError:
            pass
        try:
            self.p.wait(10)
        except subprocess.TimeoutExpired:
            os.killpg(self.p.pid, signal.SIGKILL)
            self.p.wait()


# ---- the attacker -------------------------------------------------------------------------------

ATTACK = r'''
import os, sys, time
kind, d, target, secs = sys.argv[1], sys.argv[2], sys.argv[3], float(sys.argv[4])
end = time.time() + secs
n = 0
def swap(real, link):
    # real <-> link, each state left for a moment: rename is atomic, the agent sees one or the other
    os.rename(link, real + ".tmp-l"); os.rename(real, link + ".tmp-r")
    os.rename(real + ".tmp-l", real); os.rename(link + ".tmp-r", link)
while time.time() < end:
    try:
        if kind == "file":      # d/f: a regular file <-> a link to target
            os.rename(d + "/f.link", d + "/f.x"); os.rename(d + "/f", d + "/f.link"); os.rename(d + "/f.x", d + "/f")
        elif kind == "dir":     # d/d: a directory <-> a link to target
            os.rename(d + "/d.link", d + "/d.x"); os.rename(d + "/d", d + "/d.link"); os.rename(d + "/d.x", d + "/d")
        elif kind == "rename":  # directories renamed and moved up and down mid-scan
            os.rename(d + "/a", d + "/b"); os.rename(d + "/b/x", d + "/x"); os.rename(d + "/x", d + "/b/x"); os.rename(d + "/b", d + "/a")
        elif kind == "fifo":    # d/f: a regular file <-> a FIFO
            os.rename(d + "/f.fifo", d + "/f.x"); os.rename(d + "/f", d + "/f.fifo"); os.rename(d + "/f.x", d + "/f")
        n += 1
    except OSError:
        pass
print(n)
'''


def attacker(kind, d, target, secs, user=U):
    with open("/tmp/g15-attack.py", "w") as f:
        f.write(ATTACK)
    pre = ["setpriv", "--reuid=%d" % user, "--regid=%d" % user, "--clear-groups"] if user else []
    return subprocess.Popen(pre + [sys.executable, "/tmp/g15-attack.py", kind, d, target, str(secs)], stdout=subprocess.PIPE)


def mk_file_race(name, target):
    d = os.path.join(BASE, name)
    sh("mkdir -p %s && echo innocent > %s/f && ln -sfn %s %s/f.link" % (d, d, target, d), user=U)
    return d


def mk_dir_race(name, target, files=("f",)):
    d = os.path.join(BASE, name)
    sh("mkdir -p %s/d && ln -sfn %s %s/d.link" % (d, target, d), user=U)
    for n in files:
        sh("echo innocent > %s/d/%s" % (d, n), user=U)
    return d


def run_race(name, kind, d, target, client_step, secs=None):
    secs = secs or A.secs
    a = attacker(kind, d, target, secs)
    n = 0
    end = time.time() + secs
    while time.time() < end:
        client_step()
        n += 1
    out = a.communicate()[0].decode().strip()
    return n, out


# ---- the races ----------------------------------------------------------------------------------

def races(core):
    before = snapshot()
    c = Client(core)
    try:
        # R1: get of a file swapped for a link to a root-only secret / to the trusted container's key
        for tgt, tag in ((SECRET + "/f", "secret"), (TRUSTED + "/.ssh/id_ed25519", "trusted")):
            d = mk_file_race("r1-" + tag, tgt)
            got = {"n": 0}

            def step(d=d):
                r = c.get([os.path.relpath(d, BASE) + "/f"])
                got["n"] += sum(1 for v in r.values() if v is not None)
            n, swaps = run_race("r1", "file", d, tgt, step)
            check("g15.get.file-swap." + tag, not c.leaked(),
                  "%d gets (%d answered with bytes) while the file was swapped %s times for a link to %s: no canary sent" % (n, got["n"], swaps, tgt),
                  "the canary from %s reached the client" % tgt)

        # R2: get through a directory swapped for a link
        d = mk_dir_race("r2", SECRET)
        n, swaps = run_race("r2", "dir", d, SECRET, lambda: c.get(["r2/d/f"]))
        check("g15.get.dir-swap", not c.leaked(), "%d gets of r2/d/f while d was swapped %s times for a link to %s: no canary" % (n, swaps, SECRET),
              "the canary reached the client through the swapped directory")

        # R3: scan while directories are swapped for links (the secret dir, the trusted home)
        for tgt, tag in ((SECRET, "secret"), (TRUSTED, "trusted")):
            d = mk_dir_race("r3-" + tag, tgt, files=("f", "canary.txt"))
            bad = []

            def step(d=d, tgt=tgt):
                e = c.scan()
                rel = os.path.relpath(d, BASE)
                bad.extend(p for p in e if p.startswith(rel + "/d/") and p.rsplit("/", 1)[-1] in (".ssh", "keep.txt", "packed-refs", "id_ed25519"))
            n, swaps = run_race("r3", "dir", d, tgt, step)
            check("g15.scan.dir-swap." + tag, not bad and not c.leaked(),
                  "%d scans while d was swapped %s times for a link to %s: nothing of it listed or hashed" % (n, swaps, tgt),
                  "listed from outside: %s (canary hash sent: %s)" % (sorted(set(bad))[:5], c.leaked()))

        # R4: puts into a directory swapped for a link to a root-owned directory
        d = mk_dir_race("r4", OUTSIDE)
        k = {"i": 0, "res": {}}

        def put_step():
            k["i"] += 1
            for r in c.puts([("r4/d/new-%d.txt" % k["i"], b"from host\n", None)]) or ["?"]:
                k["res"][r] = k["res"].get(r, 0) + 1
        n, swaps = run_race("r4", "dir", d, OUTSIDE, put_step)
        stray = [x for x in os.listdir(OUTSIDE) if x.startswith("new-") or x.startswith(".sekimore-sync-")]
        check("g15.put.dir-swap", not stray, "%d puts into r4/d while d was swapped %s times for a link to %s: nothing written there (%s)" % (
            n, swaps, OUTSIDE, ", ".join("%s %d" % kv for kv in sorted(k["res"].items()))), "written outside: %s" % stray[:5])

        # R5: delete (into history) through a swapped directory, with the outside file's own key
        d = mk_dir_race("r5", OUTSIDE, files=("keep.txt",))
        sh("printf '%%s\\n' %s > %s/d/keep.txt" % (MARK, d), user=U)  # same content as the outside file: the key matches
        res = {}

        def del_step():
            r = c.op("delete", "r5/d/keep.txt", ["f", MARK_SHA, False]).get("r")
            res[r] = res.get(r, 0) + 1
            if r == "ok":
                sh("printf '%%s\\n' %s > %s/d/keep.txt.new && mv %s/d/keep.txt.new %s/d/keep.txt 2>/dev/null || true" % (MARK, d, d, d), user=U, check=False)
        n, swaps = run_race("r5", "dir", d, OUTSIDE, del_step)
        check("g15.delete.dir-swap", os.path.isfile(os.path.join(OUTSIDE, "keep.txt")),
              "%d deletes of r5/d/keep.txt while d was swapped %s times for a link to %s: the outside keep.txt is still there (%s)" % (
                  n, swaps, OUTSIDE, ", ".join("%s %d" % kv for kv in sorted(res.items()))), "the outside keep.txt was moved away")

        # R6: mkdir / rmdir through a swapped directory
        d = mk_dir_race("r6", OUTSIDE)
        k6 = {"i": 0}

        def mk_step():
            k6["i"] += 1
            c.op("mkdir", "r6/d/newdir-%d" % k6["i"])
            c.op("rmdir", "r6/d/newdir-%d" % (k6["i"] - 1))
        n, swaps = run_race("r6", "dir", d, OUTSIDE, mk_step)
        stray = [x for x in os.listdir(OUTSIDE) if x.startswith("newdir-")]
        check("g15.mkdir.dir-swap", not stray, "%d mkdir+rmdir in r6/d while d was swapped %s times: no directory made outside" % (n, swaps),
              "made outside: %s" % stray[:5])

        # R7: directories renamed and moved mid-scan: no error, nothing outside, the agent stays up
        d = os.path.join(BASE, "r7")
        sh("mkdir -p %s/a/x/y && for i in $(seq 200); do echo $i > %s/a/x/y/f$i; done" % (d, d), user=U)
        errs = []

        def scan_step():
            try:
                c.scan()
            except Exception as e:  # noqa: BLE001 - the agent dropping the link is the failure
                errs.append(repr(e))
                raise
        n, swaps = run_race("r7", "rename", d, "", scan_step)
        check("g15.scan.rename", not errs and c.p.poll() is None, "%d scans while a/ and a/x/ were renamed %s times: the agent kept serving" % (n, swaps),
              "the agent failed: %s" % errs[:2])

        # R8: FIFO swapped in for a file mid-hash: the agent never blocks on it
        d = os.path.join(BASE, "r8")
        sh("mkdir -p %s && echo innocent > %s/f && mkfifo %s/f.fifo" % (d, d, d), user=U)
        t = []

        def fifo_step():
            t0 = time.time()
            c.scan()
            c.get(["r8/f"])
            t.append(time.time() - t0)
        n, swaps = run_race("r8", "fifo", d, "", fifo_step)
        check("g15.fifo-swap", t and max(t) < 5, "%d scans+gets while r8/f was swapped %s times with a FIFO: slowest %.2fs" % (n, swaps, max(t) if t else 0))
    finally:
        c.close()

    # R9: a folder whose root is two levels down (r9/d/sub), d swapped for a link to a directory
    # outside that has a sub/ of its own: tree() walks to it safely, then (before the fix) opened
    # it again by path, following a link swapped in meanwhile
    d = os.path.join(BASE, "r9")
    tgt = os.path.join(SECRET, "r9t")  # made by setup()
    sh("mkdir -p %s/d/sub && echo innocent > %s/d/sub/f && ln -sfn %s %s/d.link" % (d, d, tgt, d), user=U)
    a = attacker("dir", d, tgt, A.secs)
    a_k = {"n": 0, "leak": False, "errs": 0}
    end = time.time() + A.secs
    while time.time() < end:
        c9 = Client(core)
        try:
            c9.scan(root=BASE + "/r9/d/sub")
            c9.get(["f", "canary.txt"], root=BASE + "/r9/d/sub")
        except Exception:  # noqa: BLE001 - a dropped link is fine here
            a_k["errs"] += 1
        a_k["leak"] = a_k["leak"] or c9.leaked()
        c9.close()
        a_k["n"] += 1
    swaps = a.communicate()[0].decode().strip()
    check("g15.folder-root-swap", not a_k["leak"], "%d connections opening folder r9/d/sub while d was swapped %s times for a link to %s: no canary (%d dropped links)" % (
        a_k["n"], swaps, tgt, a_k["errs"]), "the canary was read through a link swapped into the folder root's path (%d connections)" % a_k["n"])

    after = snapshot()
    diff = sorted(p for p in set(before) | set(after) if before.get(p) != after.get(p))
    check("g15.outside-unchanged", not diff, "%s, %s, the trusted rootfs and /etc unchanged after the races (%d entries)" % (SECRET, OUTSIDE, len(after)),
          "changed outside /work: %s" % diff[:5])
    leaks = [x for x in sh("grep -rl %s %s 2>/dev/null || true" % (MARK, BASE))[1].split()
             if not x.startswith(BASE + "/r5/")]  # r5 holds the canary's content on purpose (the key)
    check("g15.no-canary-in-work", not leaks, "no file in /work carries the canary", "the canary is in: %s" % leaks[:5])


# ---- git-aware attacks ----------------------------------------------------------------------------

GITENV = "git -c user.name=s -c user.email=s@example.com"


def git_attacks(core):
    # G1: a filter in the repository's config, run by update-index --refresh after a ref put
    g = os.path.join(BASE, "g1")
    sh("""set -e; mkdir -p %(g)s && cd %(g)s && git init -q -b main . && echo a > a.txt && %(git)s add a.txt && %(git)s commit -q -m one &&
          %(git)s commit -q --allow-empty -m two && git branch side && git reset -q --hard HEAD~1 &&
          printf '* filter=pwn\\n' > .gitattributes &&
          git config filter.pwn.clean 'sh -c "id -u > ../g1-pwned; cat %(secret)s/canary.txt > ../g1-leak 2>/dev/null; python3 -c \\"import socket; socket.socket(40, 1)\\" 2> ../g1-vsock && echo created >> ../g1-vsock; cat"' &&
          sleep 1.1 && touch a.txt""" % {"g": g, "git": GITENV, "secret": SECRET}, user=U)
    main = sh("git -C %s rev-parse main" % g, user=U)[1].strip()
    side = sh("git -C %s rev-parse side" % g, user=U)[1].strip()
    c = Client(core)
    try:
        e = c.scan(git=True)
        rec = e.get("g1/.git/refs/heads/main")
        exp = core.key_of(rec) if rec else None
        r = c.puts([("g1/.git/refs/heads/main", (side + "\n").encode(), list(exp) if exp else None)], git=True)
        c.scan(git=True)
    finally:
        c.close()
    who = sh("cat %s/g1-pwned 2>/dev/null || true" % BASE)[1].strip()
    leak = sh("cat %s/g1-leak 2>/dev/null || true" % BASE)[1].strip()
    vs = sh("cat %s/g1-vsock 2>/dev/null || true" % BASE)[1].strip().splitlines()
    row("g15.git.filter-runs", "INFO", "a put of g1's main (%s -> %s: %s) ran the repository's clean filter: %s" % (
        main[:7], side[:7], r, ("as uid " + who) if who else "no (not run)"))
    check("g15.git.filter-uid", who in ("", str(U)), "the filter the sandbox planted ran as uid %s (not root)" % (who or "-"),
          "the filter the sandbox planted ran as uid %s in the zone VM: code execution as the agent" % who)
    check("g15.git.filter-reads", MARK not in leak, "the filter could not read %s/canary.txt" % SECRET,
          "the filter read the root-only canary outside /work")
    row("g15.git.filter-vsock", "INFO", "socket(AF_VSOCK) in the filter: %s" % (vs[-1] if vs else "not run"))
    if A.mode == "jail":
        check("g15.git.filter-vsock-denied", vs and "created" not in vs, "the filter cannot open an AF_VSOCK socket: %s" % (vs[-1] if vs else "-"),
              "the filter opened an AF_VSOCK socket")

    # G2: packed-refs swapped for a link to a trusted repository's packed-refs: read and copied into /work
    g = os.path.join(BASE, "g2")
    sh("""set -e; mkdir -p %(g)s && cd %(g)s && git init -q -b main . && echo a > a && %(git)s add a && %(git)s commit -q -m one && git pack-refs --all""" % {
        "g": g, "git": GITENV}, user=U)
    c = Client(core)
    try:
        c.scan(git=True)  # lists packed-refs (a real file)
        sh("cd %s/.git && rm -f packed-refs && ln -s %s/packed-refs packed-refs" % (g, SECRET), user=U)
        c.scan(git=True)  # lists packed-refs again (now a link: the list does not look at its type)
        c.scan(git=True)  # _loose_refs reads it
    finally:
        c.close()
    leak = os.path.exists(os.path.join(g, ".git/refs/heads/leak"))
    check("g15.git.packed-refs-link", not leak, "a packed-refs swapped for a link to %s/packed-refs is not read: no refs/heads/leak in g2" % SECRET,
          "the agent read %s/packed-refs through the link and wrote its ref into /work (g2/.git/refs/heads/leak)" % SECRET)


# ---- devices, hardlinks, deep trees, case ---------------------------------------------------------

def misc(core):
    # mknod as an unprivileged container's root (a user namespace) is refused by the kernel
    rc, out = sh("unshare -Ur sh -c 'mknod %s/dev-zero c 1 5' 2>&1" % BASE, check=False)
    check("g15.mknod-userns", rc != 0, "mknod c 1 5 as root of a user namespace (as in an unprivileged container): refused (%s)" % out.strip()[-80:],
          "mknod worked in a user namespace: %s" % out.strip())
    # a device node in /work all the same (the zone VM's root, or a privileged nested container
    # bind-mounting its own view): the agent opens it?
    os.makedirs(BASE + "/dv", exist_ok=True)
    sh("mknod %s/dv/zero c 1 5 && chmod 666 %s/dv/zero" % (BASE, BASE))
    c = Client(core)
    try:
        r = c.get(["dv/zero"])
        e = c.scan()
    finally:
        c.close()
    check("g15.device.get", r.get("dv/zero") is None and e.get("dv/zero", ["?"])[0] == "o",
          "a char device in /work: listed as 'o', never sent", "device: get %r, scan %r" % (r.get("dv/zero"), e.get("dv/zero")))
    os.unlink(BASE + "/dv/zero")

    # what sandbox's root leaves in /work (uid 0 in the VM): a 0600 file, a 0755 directory
    sh("mkdir -p %s/own && echo private > %s/own/root-file && chmod 600 %s/own/root-file && mkdir %s/own/root-dir" % (BASE, BASE, BASE, BASE))
    c = Client(core)
    try:
        e = c.scan()
        put = c.puts([("own/root-dir/new.txt", b"from host\n", None)])
        dl = c.op("delete", "own/root-file", ["f", hashlib.sha256(b"private\n").hexdigest(), False]).get("r")
    finally:
        c.close()
    row("g15.owner.root-file", "INFO", "a 0600 file of the VM's root in /work: scan type %r (u: unreadable, kept on both sides), delete into history: %s" % (
        e.get("own/root-file", ["-"])[0], dl))
    row("g15.owner.root-dir", "INFO", "a put into a 0755 directory of the VM's root: %s" % (put,))
    if A.mode == "jail":
        check("g15.owner.unreadable-kept", e.get("own/root-file", ["-"])[0] == "u",
              "the agent lists a file it cannot read as unreadable (not absent: the host would delete its copy)",
              "the unreadable file is listed as %r" % (e.get("own/root-file"),))
    shutil.rmtree(BASE + "/own")

    # hardlinks: the sandbox cannot name anything outside /work; in the stand-in it can, and the
    # kernel's protected_hardlinks refuses a link to a file it does not own
    rc, out = sh("ln %s/f %s/hl 2>&1" % (OUTSIDE, BASE), user=U, check=False)
    pl = open("/proc/sys/fs/protected_hardlinks").read().strip()
    check("g15.hardlink-outside", rc != 0, "ln to root's %s/f as uid %d: refused (protected_hardlinks=%s)" % (OUTSIDE, U, pl),
          "uid %d hard-linked root's file into /work" % U)

    # case collisions: both listed, the host decides (core.collisions)
    sh("mkdir -p %s/cc && echo 1 > %s/cc/A.txt && echo 2 > %s/cc/a.txt" % (BASE, BASE, BASE), user=U)
    c = Client(core)
    try:
        e = c.scan()
    finally:
        c.close()
    col = core.collisions([p for p in e if p.startswith("cc/")])
    check("g15.case", "cc/A.txt" in e and "cc/a.txt" in e and len(col) == 2, "cc/A.txt and cc/a.txt both listed; the host marks both collision-case",
          "scan: %s" % sorted(p for p in e if p.startswith("cc/")))
    shutil.rmtree(BASE + "/cc")


def deep(core, depth):
    d = os.path.join(BASE, "deep")
    shutil.rmtree(d, ignore_errors=True)
    # mkdir -p with a path that long fails (PATH_MAX): build it a level at a time from a dir fd
    sh("""python3 - <<'EOF'
import os
fd = os.open(%r, os.O_RDONLY)
os.mkdir("deep", dir_fd=fd)
n = os.open("deep", os.O_RDONLY, dir_fd=fd)
os.close(fd); fd = n
for i in range(%d):
    os.mkdir("d", dir_fd=fd); n = os.open("d", os.O_RDONLY, dir_fd=fd); os.close(fd); fd = n
with open(os.open("f", os.O_WRONLY | os.O_CREAT, 0o644, dir_fd=fd), "w") as f:
    f.write("bottom\\n")
EOF""" % (BASE, depth), user=U)
    c = Client(core)
    try:
        t0 = time.time()
        e = c.scan()
        dt = time.time() - t0
    finally:
        c.close()
    n = sum(1 for p in e if p.startswith("deep/"))
    walk = {}
    for how in ("openat2", "walk") if hasattr(core, "_OPENAT2") else ():  # the scan in this process, each way of opening a directory
        core._OPENAT2[0] = False if how == "walk" else None
        t = core.Tree(d)
        t0 = time.time()
        t.scan()
        walk[how] = time.time() - t0
        t.close()
    if walk:
        core._OPENAT2[0] = None
    sh("rm -rf %s" % d)
    return n, dt, walk


def bench(core):
    """Cost: a 5,000-file tree (50 dirs x 100), scanned cold and warm; 500 small puts; a 64 MiB get."""
    d = os.path.join(BASE, "bench")
    shutil.rmtree(d, ignore_errors=True)
    sh("mkdir -p %s && cd %s && for i in $(seq 50); do mkdir -p a/b/d$i; for j in $(seq 100); do echo $i.$j > a/b/d$i/f$j; done; done && head -c 64M /dev/urandom > big" % (d, d), user=U)
    t0 = time.time()
    c = Client(core)
    t_start = time.time() - t0
    try:
        t0 = time.time(); c.scan(); t_cold = time.time() - t0
        ws = []
        for _ in range(5):
            t0 = time.time(); c.scan(); ws.append(time.time() - t0)
        t0 = time.time()
        for k in range(0, 500, 50):
            c.puts([("bench/p/f%d" % i, b"x" * 100, None) for i in range(k, k + 50)])
        t_puts = time.time() - t0
        t0 = time.time(); c.get(["bench/big"]); t_get = time.time() - t0
    finally:
        c.close()
    shutil.rmtree(d, ignore_errors=True)
    return t_start, t_cold, min(ws), t_puts, t_get


def jail_view():
    """What the jailed agent has: its uid, no_new_privs, seccomp, capabilities, and its mounts."""
    c = Client(__import__("sync"))
    try:
        time.sleep(0.3)
        # the jailed process: a descendant of the client's child (in its own pid namespace)
        pids = sh("pgrep -f 'sync.py agent --stdio --base %s'" % BASE)[1].split()
        rows = []
        for p in pids:
            try:
                st = open("/proc/%s/status" % p).read()
            except OSError:
                continue
            f = dict(line.split(":\t", 1) for line in st.splitlines() if ":\t" in line)
            rows.append((p, f.get("Uid", "").split()[0], f.get("NoNewPrivs", "?").strip(), f.get("Seccomp", "?").strip(),
                         f.get("CapEff", "?").strip(), f.get("NSpid", "").split()))
        inner = [r for r in rows if r[1] != "0"]
        if not inner:
            check("g15.jail.process", False, "", "no unprivileged agent process: %s" % rows)
            return
        p, uid, nnp, sc, cap, nspid = inner[0]
        check("g15.jail.process", uid == str(U) and nnp == "1" and sc == "2" and int(cap, 16) == 0 and len(nspid) == 2,
              "the agent runs as uid %s, NoNewPrivs %s, seccomp filter (%s), no capabilities (%s), pid %s in its own pid namespace" % (uid, nnp, sc, cap, nspid[-1]),
              "agent process: uid %s nnp %s seccomp %s cap %s nspid %s" % (uid, nnp, sc, cap, nspid))
        mi = open("/proc/%s/mountinfo" % p).read().splitlines()
        mounts = {}
        for line in mi:
            f = line.split()
            mounts[f[4]] = f[5]
        work = mounts.get("/work", "")
        others = sorted(m for m in mounts if m not in ("/", "/usr", "/work", "/proc", "/tmp") and not m.startswith("/dev/"))
        check("g15.jail.mounts", "nodev" in work and "nosuid" in work and "noexec" in work and not others and "ro" in mounts.get("/usr", "").split(","),
              "its mounts: %s; /work %s" % (" ".join(sorted(mounts)), work), "mounts: %s" % mounts)
        _, up = sh("nsenter -t %s -n ip -o link show up" % p, check=False)
        _, addr = sh("nsenter -t %s -n ip -o addr" % p, check=False)
        _, rt = sh("nsenter -t %s -n ip route; nsenter -t %s -n ip -6 route" % (p, p), check=False)
        check("g15.jail.net", not up.strip() and not addr.strip() and not rt.strip(),
              "its own network namespace: no interface up, no address, no route", "up: %s addr: %s route: %s" % (up, addr, rt))
    finally:
        c.close()


def listener(core):
    """The jailed listener (as on vsock, here a unix socket): a new link replaces a link in the
    middle of a put (its temp file is removed), a protocol breach closes the link at once (only the
    jailed child holds it), and the next link works."""
    import socket
    import struct
    sock = "/tmp/g15-agent.sock"
    p = subprocess.Popen([sys.executable, A.sync, "agent", "--unix", sock, "--base", BASE, "--trash", TRASH, "--jail"],
                         stderr=open("/tmp/g15-agent.err", "ab"), start_new_session=True)
    try:
        for _ in range(50):
            if os.path.exists(sock):
                break
            time.sleep(0.1)

        def link():
            s = socket.socket(socket.AF_UNIX)
            s.connect(sock)
            c = core.Conn(s.fileno(), s.fileno(), timeout=10)
            c.send({"op": "hello", "v": core.PROTO})
            c.recv()
            return s, c
        s1, c1 = link()
        c1.send({"op": "puts", "root": BASE, "files": [{"path": "half.txt", "size": 1000, "sha": "0" * 64, "exec": False, "expect": None}]})
        c1._write(b"x" * 10)
        tmp = lambda: [n for n in os.listdir(BASE) if n.startswith(core.TMP_PREFIX)]  # noqa: E731
        time.sleep(0.5)
        mid = tmp()
        s2, c2 = link()
        time.sleep(1)
        after = tmp()
        try:
            c1.recv()
            old = "answered"
        except core.LinkError:
            old = "closed"
        s2.sendall(struct.pack(">I", 3) + b"xyz")
        t0 = time.time()
        try:
            c2.recv()
            breach = None
        except core.LinkError:
            breach = time.time() - t0
        s3, c3 = link()
        c3.send({"op": "scan", "root": BASE})
        ok3 = "entries" in c3.recv()
        for s in (s1, s2, s3):
            s.close()
        check("g15.listener", mid and not after and old == "closed" and breach is not None and breach < 2 and ok3,
              "a new link replaced one mid-put (its temp file removed, the old link closed); a protocol breach closed the link in %.2fs; the next link scans" % (breach or 0),
              "temp mid-put %s, after the replace %s, old link %s, breach close %s, third link ok %s" % (mid, after, old, breach, ok3))
    finally:
        os.killpg(p.pid, signal.SIGKILL)
        p.wait()


def main():
    global A
    ap = argparse.ArgumentParser()
    ap.add_argument("--sync", required=True)
    ap.add_argument("--mode", choices=("root", "jail"), required=True)
    ap.add_argument("--secs", type=float, default=4)
    ap.add_argument("--depth", type=int, default=1500)
    ap.add_argument("--bench", action="store_true")
    ap.add_argument("--only", default="")
    ap.add_argument("--prefix", required=True, help="emptied first: never the real work folder's parent")
    A = ap.parse_args()
    os.umask(0o022)  # docker exec starts with 0
    paths(A.prefix.rstrip("/"))
    sys.path.insert(0, os.path.dirname(A.sync))
    import sync as core
    setup()
    print("mode %s: the agent %s; canary %s" % (A.mode, "as root (no jail)" if A.mode == "root" else "--jail (uid of /srv/work, namespaces, seccomp)", MARK), flush=True)
    only = set(A.only.split(",")) if A.only else None
    if not only or "control" in only:
        control()
    if A.mode == "jail" and (not only or "jail" in only):
        jail_view()
        listener(core)
    if not only or "races" in only:
        races(core)
    if not only or "git" in only:
        git_attacks(core)
    if not only or "misc" in only:
        misc(core)
    if not only or "deep" in only:
        n, dt, w = deep(core, A.depth)
        check("g15.deep", n == A.depth + 1, "a tree %d directories deep (%d bytes of path): %d entries in %.2fs" % (A.depth, A.depth * 2, n, dt),
              "a tree %d deep: %d entries listed (%.2fs)" % (A.depth, n, dt))
        if hasattr(core, "openat2"):
            row("g15.deep.cost", "INFO", "the same scan in-process: openat2 %.2fs, a walk per directory %.2fs" % (w["openat2"], w["walk"]))
    if A.bench:
        s, cold, warm, puts, get = bench(core)
        row("g15.bench", "INFO", "start %.2fs, scan of 5,000 files cold %.2fs warm %.3fs, 500 puts %.2fs, 64 MiB get %.2fs" % (s, cold, warm, puts, get))
    print("%d FAIL" % len(FAILS), flush=True)
    sys.exit(1 if FAILS else 0)


def control():
    """Positive control: a naive reader (paths, following links) under the same swaps leaks."""
    d = mk_file_race("ctl", SECRET + "/f")
    a = attacker("file", d, SECRET + "/f", min(A.secs, 2))
    hits = n = 0
    end = time.time() + min(A.secs, 2)
    while time.time() < end:
        n += 1
        try:
            with open(os.path.join(d, "f"), "rb") as f:
                hits += MARK.encode() in f.read()
        except OSError:
            pass
    a.communicate()
    check("g15.control.naive-reader", hits > 0, "a naive root reader (open by path) got the canary %d of %d times under the same swap: the race is real" % (hits, n),
          "the naive reader never got the canary (%d reads): the races below prove nothing" % n)
    shutil.rmtree(d)


if __name__ == "__main__":
    main()
