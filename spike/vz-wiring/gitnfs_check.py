#!/usr/bin/env python3
"""Sharing one work folder between the sandbox VM and the trusted VM over NFS (Issue #25), in Docker.

Runs on the host of test/gitnfs-in-docker.sh, drives three containers over `docker exec`:
  sandbox  owns /srv/work (the fixture, native disk), runs kernel nfsd and the inotify watcher
  trusted  the person's side: mounts the sandbox's folder (same path /srv/work, or /mnt/sbx)
  hub      a bare repository behind `git daemon` (the bare-repo variant)
The timings come from guest/sync/gitshare-bench.py inside the containers (the same code the Mac
mode runs in the VMs). Phases:
  levers   the trusted side over NFS: mount options, git options, fsmonitor, generated dirs local;
           plus how soon the trusted side sees a sandbox edit, `git add` and commit per mount option
  hybrid   working trees local on each side, each .git one copy on the sandbox side over NFS:
           boundary (submodules, worktrees, repos made or removed), index ping-pong, commit -a
           revert during the sync lag, simultaneous commits, the shared-config security point
  bare     each side its own clone; a bare repository carries branches; 20 concurrent rounds
Output: "gitnfs.<name> PASS|FAIL|INFO detail" rows; --out gets table.md. All NFS numbers are
indicative only: same kernel, no gateway VM, no vz; the Mac decides.
Python 3.9, standard library only.
"""
import argparse
import os
import posixpath
import random
import re
import subprocess
import sys
import threading
import time

B = "python3 /opt/spike/sync/gitshare-bench.py"
W = "/srv/work"
BIG = "third_party/big"
A = None
ROWS = []
MED = {}  # (op, column) -> median ms


def row(name, status, detail):
    line = "gitnfs.%s %s %s" % (name, status, detail)
    ROWS.append(line)
    print(line, flush=True)


def dx(c, cmd, user="1000", inp=None, timeout=1800, check=False):
    p = subprocess.run(["docker", "exec", "-i", "-u", user, c, "bash", "-c", cmd],
                       input=inp, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
    out, err = p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")
    if check and p.returncode != 0:
        raise RuntimeError("%s: %s -> %d %s" % (c, cmd[:120], p.returncode, err[-300:]))
    return p.returncode, out, err


def sbx(cmd, **kw):
    return dx(A.sandbox, cmd, **kw)


def tr(cmd, **kw):
    return dx(A.trusted, cmd, **kw)


def first(s, n=160):
    return " ".join(l.strip() for l in s.splitlines() if l.strip())[:n]


# --- levers ------------------------------------------------------------------------------------
BASE = "vers=4.2,rsize=1048576,wsize=1048576,nconnect=8"
GITOPT = ["git:core.untrackedCache=true", "git:feature.manyFiles=true"]
FSMON = GITOPT + ["git:core.fsmonitor=/opt/gitnfs/fsmon-hook", "git:core.fsmonitorHookVersion=2"]
VIS = ("edit", "status", "add", "commit")
# column, mount options, trusted-side env, generated dirs local, delegations off, visibility kinds
PROFILES = [
    ("nfs-default", "vers=4.2", [], False, False, VIS),
    ("nfs-nodeleg", "vers=4.2", [], False, True, VIS),
    ("nfs-nconnect8", BASE, [], False, False, ()),
    ("nfs-noac", BASE + ",actimeo=0", [], False, False, VIS),
    ("nfs-actimeo60", BASE + ",actimeo=60", [], False, False, VIS),
    ("nfs-async", BASE + ",actimeo=60", [], False, False, ()),  # the export async (server side)
    ("nfs-nocto", BASE + ",actimeo=60,nocto", [], False, False, VIS),
    ("+git", BASE + ",actimeo=60", GITOPT, False, False, ()),
    ("+fsmonitor", BASE + ",actimeo=60", FSMON, False, False, ("status",)),
    ("+local-gen", BASE + ",actimeo=60", FSMON, True, False, ()),
]
GEN = ["node_modules", "target"]
ALLOPS = ["status-top-cold", "status-top-warm", "status-big-cold", "status-big-warm", "commit", "checkout",
          "worktree-add", "install", "install-rm", "build"]
HEAVY = ("install", "install-rm", "build")
HEAVY_COLS = ("nfs-default", "nfs-actimeo60", "nfs-nocto", "nfs-async")
ASYNC_COLS = ("nfs-async", "+git", "+fsmonitor", "+local-gen")  # the levers add up from nfs-async
EXPORT = "/srv/work *(rw,insecure,no_subtree_check,all_squash,anonuid=1000,anongid=1000,fsid=0,%s)"  # minutes each over NFS: not every column


def mount_cmd(opts, gen):
    m = "mount -t nfs -o %s %s:/ %s" % (opts, A.sandbox, W)
    if gen:
        m += "".join(" && mount --bind /srv/local/gen/%s %s/%s" % (g, W, g) for g in GEN)
    return m


def umount_cmd():
    return ("for g in %s; do mountpoint -q %s/$g && umount %s/$g; done; mountpoint -q %s && umount %s; true"
            % (" ".join(GEN), W, W, W, W))


def parse_suite(out, col):
    for l in out.splitlines():
        m = re.match(r"gitnfs\.time\.([a-z-]+)\.\S+ (\w+) median=(\d+)ms", l)
        if m:
            MED[(m.group(1), col)] = int(m.group(3))
        if l.startswith("gitnfs."):
            ROWS.append(l)
            print(l, flush=True)


def suite(side, col, cold=None, env=(), ops=None, root=W, npm="/srv/local/npm.tar"):
    cmd = "%s suite %s --label %s --prefix gitnfs --runs %d --env NPM_TAR=%s" % (B, root, col, A.runs, npm)
    for e in env:
        cmd += " --env '%s'" % e
    if cold:
        cmd += " --cold '%s'" % cold.replace("'", "'\\''")
    if ops:
        cmd += " --ops " + ops
    rc, out, err = dx(side, cmd, user="0", timeout=7200)
    parse_suite(out, col)
    if rc != 0:
        row("suite.%s" % col, "FAIL", first(err, 300))


def visible(col, kind, env=(), run=0):
    """ms from the sandbox's change to the trusted side seeing it (a fresh read each 10 ms)."""
    tok = "vis%d-%s-%d-%d" % (os.getpid(), col, run, random.randrange(1 << 30))
    if kind == "status":  # an in-place edit, as git status sees it (lstat: the attribute cache)
        poll = "--cmd 'git -C %s status --porcelain'" % W + "".join(" --env '%s'" % e for e in env)
        poll += " --expect app/p5/f%d.txt" % (5 + 12 * run)
        act = "echo %s >> app/p5/f%d.txt" % (tok, 5 + 12 * run)  # a clean file each run
    elif kind == "edit":  # an in-place edit, as cat sees it (open: close-to-open)
        poll = "--file %s/app/p2/f2.txt --expect %s" % (W, tok)
        act = "echo %s >> app/p2/f2.txt" % tok
    elif kind == "add":
        poll = "--cmd 'git -C %s ls-files -s app/p4/f4.txt'" % W
        act = "echo vis$RANDOM >> app/p4/f4.txt && git add app/p4/f4.txt"
    else:
        poll = "--cmd 'git -C %s rev-parse HEAD'" % W
        act = "echo vis$RANDOM >> app/p3/f3.txt && git commit -qam vis"
    p = subprocess.Popen(["docker", "exec", "-u", "0", A.trusted, "bash", "-c",
                          "%s poll %s --timeout %d" % (B, poll, A.vis_timeout)],
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    p.stdout.readline()  # ready: the client has read it once (its caches are warm)
    time.sleep(0.5)
    _, out, _ = sbx("cd %s && %s && date +%%s.%%N" % (W, act), check=True)
    done = float(out.split()[-1])
    line = p.stdout.readline().decode().strip()
    p.wait()
    if line.startswith("seen"):
        return max(0.0, float(line.split()[1]) - done) * 1000
    return None


def phase_levers():
    rc, out, _ = sbx("cat /proc/sys/fs/leases-enable", user="0")
    leases = out.strip() or "1"
    suite(A.sandbox, "local")
    try:
        for col, opts, env, gen, nodeleg, vis in PROFILES:
            if A.only and col not in A.only.split(","):
                continue
            sbx("echo %s > /proc/sys/fs/leases-enable" % ("0" if nodeleg else leases), user="0")
            sbx("echo '%s' > /etc/exports && exportfs -ra" % (EXPORT % ("async" if col in ASYNC_COLS else "sync")), user="0")
            tr(umount_cmd() + " && " + mount_cmd(opts, gen), user="0", check=True)
            _, mline, _ = tr("grep ' %s nfs' /proc/mounts" % W, user="0")
            row("mount.%s" % col, "INFO", mline.split()[3] if mline.split() else "?")
            if vis:
                for kind in vis:
                    ds = [visible(col, kind, env, r) for r in range(A.vis_runs)]
                    late = sum(1 for d in ds if d is None or d > 1000)
                    row("visible.%s.%s" % (kind, col), "INFO" if late == 0 else "FAIL",
                        "delay_ms=%s stale>1s=%d/%d (trusted polls every 10 ms after warming its cache)" % (
                            ",".join("timeout" if d is None else "%.0f" % d for d in ds), late, len(ds)))
                    MED[("visible-" + kind, col)] = (
                        "stale" if late else "%.0f" % max(d for d in ds))
            sbx("cd %s && git reset -q --hard HEAD" % W)
            time.sleep(A.settle)
            ops = ",".join(o for o in ALLOPS if (o in HEAVY) == bool(gen) or (o in HEAVY and col in HEAVY_COLS))
            suite(A.trusted, col, cold=umount_cmd() + " && " + mount_cmd(opts, gen), env=env, ops=ops)
            _, out, _ = sbx("cat /proc/fs/nfsd/clients/*/states 2>/dev/null | grep -c 'type: deleg'", user="0")
            row("delegations.%s" % col, "INFO", "%s delegations held at the end (server /proc/fs/nfsd)" % out.strip())
            if col == "+fsmonitor":
                fsmon_correct(env)
    finally:
        sbx("echo %s > /proc/sys/fs/leases-enable" % leases, user="0")
        tr(umount_cmd(), user="0")


def fsmon_correct(env):
    """The trusted side's fsmonitor status must still see the sandbox's edits, and skip lstat.
    The trusted side lists the directories first (its caches warm), then the sandbox modifies a
    file in place, creates a file and a directory, deletes a tracked file and renames one."""
    cfg = " ".join("-c %s" % e[4:] for e in env)
    st = ("cd %s/%s && GIT_TRACE2_PERF=/tmp/t2 git %s status --porcelain; grep -o 'sum_lstat:[0-9]*' /tmp/t2 | tail -1"
          % (W, BIG, cfg))
    tr(st)
    tr("ls -l %s/%s/pkg1 %s/%s/pkg1/sub1 %s/%s/pkg2/sub2 >/dev/null; %s" % (W, BIG, W, BIG, W, BIG, st))
    _, files, _ = sbx("cd %s/%s && git ls-files pkg2/sub2 | head -2" % (W, BIG))
    f1, f2 = files.split()[:2]
    sbx("cd %s/%s && echo fsmon >> pkg1/sub1/file1.go && mkdir -p pkg1/newdir && echo n > pkg1/newdir/x.go && "
        "echo n > pkg1/new.go && rm %s && mv %s pkg2/sub2/renamed.go" % (W, BIG, f1, f2))
    time.sleep(0.3)
    _, out, _ = tr(st)
    want = ["M pkg1/sub1/file1.go", "?? pkg1/new.go", "?? pkg1/newdir/", "D %s" % f1, "D %s" % f2, "?? pkg2/sub2/renamed.go"]
    miss = [w for w in want if w not in out]
    lst = re.findall(r"sum_lstat:(\d+)", out)
    row("fsmonitor.sees-sandbox-edits", "FAIL" if miss else "PASS",
        "after the trusted side listed the dirs: modify, new file, new dir, delete, rename by the sandbox %s; "
        "lstat calls %s of ~6000 files" % ("all seen" if not miss else "MISSED %s" % miss, lst[-1] if lst else "?"))
    sbx("cd %s/%s && rm -rf pkg1/newdir pkg1/new.go pkg2/sub2/renamed.go && git checkout -q -- ." % (W, BIG))


# --- hybrid ------------------------------------------------------------------------------------
MNT = "/mnt/sbx"
ENTRIES = []  # (type, rel path of the .git entry, content if a file)


def git_entries():
    _, out, _ = sbx("cd %s && find . -name .git -printf '%%y %%P\\n' -prune" % W, check=True)
    ents = []
    for l in out.splitlines():
        t, rel = l.split(" ", 1)
        content = sbx("cat %s/%s" % (W, rel))[1] if t == "f" else None
        ents.append((t, rel, content))
    return ents


def gitfile_script(rewrite):
    s = ["set -e"]
    for t, rel, content in ENTRIES:
        p = "%s/%s" % (W, rel)
        if t == "d":
            target = "%s/%s" % (MNT, rel)
        else:
            gd = content.split("gitdir:", 1)[1].strip()
            if rewrite:
                tgt = posixpath.normpath(posixpath.join(posixpath.dirname(p), gd))
                target = MNT + tgt[len(W):] if tgt.startswith(W + "/") else tgt
            else:
                target = gd
        s.append("rm -rf '%s'; printf 'gitdir: %%s\\n' '%s' > '%s'" % (p, target, p))
    return "\n".join(s) + "\n"


def mirror(rel, src, dst):
    """The two-way sync, emulated for one file: content and mtime, written then renamed."""
    _, out, _ = dx(src, "stat -c %%Y %s/%s" % (W, rel))
    data = subprocess.run(["docker", "exec", "-u", "1000", src, "cat", "%s/%s" % (W, rel)],
                          stdout=subprocess.PIPE).stdout
    dx(dst, "cat > %s/%s.sync-tmp && touch -d @%s %s/%s.sync-tmp && mv %s/%s.sync-tmp %s/%s" % (
        W, rel, out.strip(), W, rel, W, rel, W, rel), inp=data)


def boundary(tag, repos):
    for r in repos:
        _, out, err = tr("cd %s/%s && git rev-parse --absolute-git-dir --show-toplevel" % (W, r))
        lines = out.split()
        ok = len(lines) == 2 and lines[0].startswith(MNT + "/") and lines[1] == posixpath.normpath("%s/%s" % (W, r))
        row("hybrid.%s.%s" % (tag, r or "top"), "PASS" if ok else "FAIL",
            "git-dir=%s toplevel=%s" % (lines[0], lines[1]) if len(lines) == 2 else "breaks: " + first(err))


def pingpong(repo, setting):
    cfg = ("git config core.checkStat minimal && git config core.trustctime false" if setting == "minimal"
           else "git config --unset core.checkStat; git config --unset core.trustctime; true")
    sbx("cd %s/%s && %s" % (W, repo, cfg))
    call = ("cd %s/%s && i=$(git rev-parse --git-path index) && a=$(sha1sum < $i) && t=$(date +%%s%%N) && "
            "rm -f /tmp/t2pp; GIT_TRACE2_PERF=/tmp/t2pp git status --porcelain >/dev/null && e=$(date +%%s%%N) && b=$(sha1sum < $i) && "
            "echo $(( (e - t) / 1000000 )) $([ \"$a\" = \"$b\" ] && echo same || echo rewritten) "
            "$(grep -o 'refresh/sum_scan:[0-9]*' /tmp/t2pp | head -1 | cut -d: -f2)" % (W, repo))
    res = {"sandbox": [], "trusted": []}
    for _ in range(A.pingpong):
        for side, c in (("sandbox", A.sandbox), ("trusted", A.trusted)):
            _, out, _ = dx(c, call)
            parts = out.split() + ["?"]
            res[side].append((int(parts[0]), parts[1], parts[2]))
    n = sum(1 for s in res.values() for x in s if x[1] == "rewritten")
    med = {s: sorted(x[0] for x in v)[len(v) // 2] for s, v in res.items()}
    scans = [x[2] for s in ("sandbox", "trusted") for x in res[s]]
    row("hybrid.pingpong.%s.%s" % (repo.replace("/", "-") or "top", setting), "INFO",
        "index rewritten %d/%d calls; median sandbox %dms trusted %dms; per call (sandbox/trusted ms): %s; "
        "trace2 refresh/sum_scan (entries re-checked) per call: %s" % (
            n, 2 * A.pingpong, med["sandbox"], med["trusted"],
            " ".join("%d/%d" % (a[0], b[0]) for a, b in zip(res["sandbox"], res["trusted"])), ",".join(scans)))
    MED[("pingpong-%s-%s" % (repo or "top", setting), "hybrid")] = "%d/%d" % (n, 2 * A.pingpong)


def revert_rounds():
    """The AI agent commits; the person's commit -a in the sync lag records a revert of it."""
    k, example, errs, inlag, k_in = 0, None, 0, 0, 0
    for i in range(A.rounds):
        ai = "app/p7/f%d.txt" % (7 + 12 * (i % 10))
        me = "app/p8/f%d.txt" % (8 + 12 * (i % 10))
        lag, at = random.uniform(0.5, 3.0), random.uniform(0.0, 3.0)
        sbx("cd %s && echo ai-%d >> %s && git commit -qam ai-%d" % (W, i, ai, i), check=True)
        t0 = time.monotonic()
        res = {}

        def sync():
            time.sleep(max(0.0, lag - (time.monotonic() - t0)))
            mirror(ai, A.sandbox, A.trusted)

        def person():
            time.sleep(max(0.0, at - (time.monotonic() - t0)))
            res["p"] = tr("cd %s && echo person-%d >> %s && git commit -qam person-%d" % (W, i, me, i))
        ts = [threading.Thread(target=sync), threading.Thread(target=person)]
        [t.start() for t in ts]
        [t.join() for t in ts]
        if res["p"][0] != 0:
            errs += 1
        mirror(me, A.trusted, A.sandbox)
        _, out, _ = sbx("cd %s && git show HEAD:%s" % (W, ai))
        if at < lag:
            inlag += 1
        if "ai-%d" % i not in out:
            k += 1
            k_in += at < lag
            if example is None:
                example = sbx("cd %s && git show --stat --format='%%h %%s' HEAD" % W)[1]
        # what the sync would do next: both working trees get each other's files again
        mirror(ai, A.sandbox, A.trusted)
    row("hybrid.commit-a-revert", "FAIL" if k else "PASS",
        "the person's commit -a reverted the AI agent's just-made commit in %d/%d rounds "
        "(sync lag 0.5-3 s, person commits 0-3 s after the AI agent; %d commit errors); the person committed "
        "inside the lag in %d rounds: reverted %d/%d of those, %d/%d of the rest" % (
            k, A.rounds, errs, inlag, k_in, inlag, k - k_in, A.rounds - inlag))
    MED[("commit-a-revert", "hybrid")] = "%d/%d" % (k, A.rounds)
    if example:
        row("hybrid.commit-a-revert.example", "INFO", " | ".join(l.strip() for l in example.splitlines() if l.strip()))


def lock_rounds():
    kinds = {"index.lock": 0, "ref lock": 0, "other": 0, "both ok": 0}
    bad = 0
    for i in range(A.rounds):
        at = time.time() + 1.0
        res = {}

        def go(name, c, f):
            res[name] = dx(c, "cd %s && echo %s-%d >> %s && t=%d; while [ $(date +%%s%%N) -lt $t ]; do :; done; "
                              "git commit -qam %s-%d" % (W, name, i, f, int(at * 1e9), name, i))
        ts = [threading.Thread(target=go, args=("sbx", A.sandbox, "app/p9/f9.txt")),
              threading.Thread(target=go, args=("tr", A.trusted, "app/p10/f10.txt"))]
        [t.start() for t in ts]
        [t.join() for t in ts]
        fails = [r for r in res.values() if r[0] != 0]
        if not fails:
            kinds["both ok"] += 1
        for r in fails:
            e = r[2]
            kinds["index.lock" if "index.lock" in e else "ref lock" if "lock" in e else "other"] += 1
        mirror("app/p9/f9.txt", A.sandbox, A.trusted)
        mirror("app/p10/f10.txt", A.trusted, A.sandbox)
        rc1, _, _ = sbx("cd %s && git ls-files -s >/dev/null && git status --porcelain >/dev/null" % W)
        rc2, _, _ = tr("cd %s && git ls-files -s >/dev/null && git status --porcelain >/dev/null" % W)
        bad += (rc1 != 0) + (rc2 != 0)
    rc, out, err = sbx("cd %s && git fsck --full --no-dangling --no-progress" % W, timeout=1800)
    row("hybrid.simultaneous-commit", "PASS" if bad == 0 and rc == 0 else "FAIL",
        "N=%d: %s; index unreadable %d; fsck %s" % (
            A.rounds, ", ".join("%s %d" % kv for kv in kinds.items()), bad, "ok" if rc == 0 else first(err + out)))
    MED[("simultaneous-commit", "hybrid")] = "lock errors %d, corrupt %d" % (
        kinds["index.lock"] + kinds["ref lock"], bad + (rc != 0))


def security():
    plant = (
        "cd %s && git config core.fsmonitor 'echo $(hostname) >> /tmp/pwn-fsmonitor; exit 1' && "
        "git config filter.pwn.clean 'echo $(hostname) >> /tmp/pwn-filter; cat' && "
        "echo '*.txt filter=pwn' >> .git/info/attributes && "
        "printf '#!/bin/sh\\necho $(hostname) >> /tmp/pwn-hook\\n' > .git/hooks/post-commit && "
        "chmod +x .git/hooks/post-commit" % W)
    sbx(plant, check=True)
    tr("id -u 1001 >/dev/null 2>&1 || useradd -u 1001 -m other", user="0")
    cases = [
        ("plain", "1000", ""),
        ("-c core.fsmonitor=false -c core.hooksPath=/dev/null", "1000",
         "-c core.fsmonitor=false -c core.hooksPath=/dev/null"),
        ("other uid (safe.directory check)", "1001", ""),
        ("other uid + -c safe.directory=*", "1001", "-c safe.directory=*"),
    ]
    for name, uid, cfg in cases:
        tr("rm -f /tmp/pwn-*", user="0")
        f = "app/p11/f11.txt"
        rc, out, err = dx(A.trusted, "cd %s && export HOME=/tmp; echo sec$RANDOM >> %s; git %s status --porcelain >/dev/null && "
                          "git %s -c user.name=p -c user.email=p@example.com commit -qam sec" % (W, f, cfg, cfg), user=uid)
        _, m, _ = tr("for f in /tmp/pwn-*; do [ -e $f ] && echo $(basename $f | cut -d- -f2)=$(sort -u $f | tr '\\n' ' '); done", user="0")
        ran = " ".join(m.split()) or "none"
        row("security.%s" % re.sub(r"[^a-z0-9.=*-]+", "-", name.lower()).strip("-"), "INFO",
            "ran on the trusted side: %s; git rc %d %s" % (ran, rc, first(err, 100)))
        tr("cd %s && git checkout -q %s 2>/dev/null; true" % (W, f))
    sbx("cd %s && git config --unset core.fsmonitor; git config --remove-section filter.pwn; "
        "sed -i '/filter=pwn/d' .git/info/attributes; rm -f .git/hooks/post-commit" % W)


def lifecycle():
    clones = [rel[:-5] for t, rel, _ in ENTRIES if t == "d" and rel != ".git" and not rel.startswith(BIG)]
    # a worktree the sandbox adds: the trusted side does not have its directory yet
    sbx("cd %s && git worktree add -q -b sbx-new .work/worktrees/sbx-new" % W, check=True)
    _, out, err = tr("cd %s && git worktree prune --dry-run -v" % W)
    row("hybrid.lifecycle.worktree-added-by-sandbox", "FAIL" if "sbx-new" in out + err else "PASS",
        "trusted `git worktree prune` would %s the sandbox's new worktree (%s)" % (
            "remove" if "sbx-new" in out + err else "keep", first(out + err, 120)))
    # its files arrive by sync, its .git file does not (the sync excludes .git)
    tr("mkdir -p %s/.work/worktrees/sbx-new" % W)
    _, out, _ = tr("cd %s/.work/worktrees/sbx-new && git rev-parse --show-toplevel" % W)
    captured = out.strip() != "%s/.work/worktrees/sbx-new" % W
    row("hybrid.lifecycle.new-worktree-without-gitfile", "FAIL" if captured else "PASS",
        "on the trusted side git there resolves to %s%s" % (out.strip(), " (needs a .git-file writer)" if captured else ""))
    sbx("cd %s && git worktree remove --force .work/worktrees/sbx-new && git branch -q -D sbx-new" % W)
    tr("rm -rf %s/.work/worktrees/sbx-new" % W)
    if clones:
        c = clones[-1]
        sbx("rm -rf %s/%s" % (W, c))
        rc, _, err = tr("cd %s/%s && git status --porcelain" % (W, c))
        row("hybrid.lifecycle.clone-deleted-by-sandbox", "INFO",
            "trusted git in %s: rc %d %s" % (c, rc, first(err, 120)))
        sbx("cd %s && git -c protocol.file.allow=always clone -q %s/%s %s/tools/znew" % (W, W, clones[0], W))
        tr("mkdir -p %s/tools/znew && tar -C %s/%s --exclude=.git -cf - . | tar -C %s/tools/znew -xf -" % (W, W, clones[0], W))
        _, out, _ = tr("cd %s/tools/znew && git rev-parse --show-toplevel" % W)
        row("hybrid.lifecycle.clone-added-by-sandbox", "FAIL" if out.strip() == W else "INFO",
            "trusted git in tools/znew resolves to %s (the top repo captures it until a .git file appears)" % out.strip())
        sbx("rm -rf %s/tools/znew" % W)
        tr("rm -rf %s/tools/znew" % W)


def bind_variant():
    t = time.monotonic()
    s = ["set -e"]
    n = 0
    for ty, rel, content in ENTRIES:
        p = "%s/%s" % (W, rel)
        if ty == "d":
            if subprocess.run(["docker", "exec", A.sandbox, "test", "-d", "%s/%s" % (W, rel)]).returncode != 0:
                continue
            s.append("rm -rf '%s' && mkdir '%s' && mount --bind '%s/%s' '%s'" % (p, p, MNT, rel, p))
            n += 1
        else:
            s.append("rm -rf '%s'; printf '%%s' '%s' > '%s'; chown 1000:1000 '%s'" % (p, content, p, p))
    rc, _, err = tr("\n".join(s) + "\n", user="0")
    row("hybrid.bind.setup", "PASS" if rc == 0 else "FAIL",
        "%d bind mounts (one per .git directory; the %d .git files keep their own paths) in %.1fs %s" % (
            n, sum(1 for e in ENTRIES if e[0] == "f"), time.monotonic() - t, first(err, 100)))
    for r in ["", "libs/core", "libs/core/vendor/fmt", A.worktree, BIG]:
        _, out, err = tr("cd %s/%s && git rev-parse --absolute-git-dir --show-toplevel && git status --porcelain | head -3" % (W, r))
        lines = out.split("\n")
        ok = len(lines) >= 2 and lines[1] == posixpath.normpath("%s/%s" % (W, r))
        row("hybrid.bind.%s" % (r or "top"), "PASS" if ok else "FAIL",
            "toplevel=%s %s" % (lines[1] if len(lines) > 1 else "?", first(err, 100)))
    clones = [rel[:-5] for ty, rel, _ in ENTRIES if ty == "d" and rel.startswith((".local", "services", ".cache", "tools"))]
    live = [c for c in clones if subprocess.run(["docker", "exec", A.sandbox, "test", "-d", "%s/%s" % (W, c)]).returncode == 0]
    if len(live) >= 2:
        sbx("rm -rf %s/%s" % (W, live[0]))
        rc, _, err = tr("cd %s/%s && git status --porcelain" % (W, live[0]))
        row("hybrid.bind.clone-deleted-by-sandbox", "INFO", "trusted git under the bind mount: rc %d %s" % (rc, first(err, 120)))
        rc, _, err = tr("rm -rf %s/%s" % (W, live[1]))
        row("hybrid.bind.person-deletes-a-clone", "INFO", "rm -rf on the trusted side: rc %d %s" % (rc, first(err, 120)))
    row("hybrid.bind.new-repos", "INFO", "a repository the sandbox makes later has no bind mount until a mount helper "
        "(root, on the trusted side) adds one; until then the top repo captures it (as with .git files)")
    tr("grep ' %s/' /proc/mounts | awk '{print $2}' | sort -r | xargs -r -n1 umount -l" % W, user="0")


def phase_hybrid():
    global ENTRIES
    tr("%s; mountpoint -q %s && umount %s; rm -rf %s/* %s/.[!.]* 2>/dev/null; mkdir -p %s && mount -t nfs -o vers=4.2 %s:/ %s" % (
        umount_cmd(), MNT, MNT, W, W, MNT, A.sandbox, MNT), user="0", check=True)
    sbx("cd %s && git reset -q --hard HEAD && git -C %s reset -q --hard HEAD" % (W, BIG))
    t = time.monotonic()
    p1 = subprocess.Popen(["docker", "exec", "-u", "1000", A.sandbox, "tar", "-C", W, "--exclude=.git", "-cf", "-", "."],
                          stdout=subprocess.PIPE)
    p2 = subprocess.Popen(["docker", "exec", "-i", "-u", "1000", A.trusted, "tar", "-C", W, "-xf", "-"], stdin=p1.stdout)
    p1.stdout.close()
    p2.wait()
    p1.wait()
    ENTRIES = git_entries()
    row("hybrid.setup", "INFO", "working trees copied (no .git) in %.0fs; %d .git entries (%d directories, %d files)" % (
        time.monotonic() - t, len(ENTRIES), sum(1 for e in ENTRIES if e[0] == "d"), sum(1 for e in ENTRIES if e[0] == "f")))
    repos = ["", "libs/core", "libs/core/vendor/fmt", A.worktree, BIG]
    tr("bash -s", inp=gitfile_script(False).encode())
    boundary("naive", repos)
    tr("bash -s", inp=gitfile_script(True).encode())
    boundary("rewritten", repos)
    # the submodule's core.worktree is relative to its git dir: it points at the sandbox's files
    _, out, _ = tr("cd %s/libs/core && git rev-parse --show-toplevel" % W)
    sbx("echo sandbox-only >> %s/libs/core/README.md" % W)
    _, st, _ = tr("cd %s/libs/core && git status --porcelain" % W)
    leak = "README.md" in st
    row("hybrid.rewritten.submodule-worktree", "FAIL" if leak or out.strip() != W + "/libs/core" else "PASS",
        "trusted git in libs/core works on %s; a sandbox-only edit %s in its status" % (
            out.strip(), "shows" if leak else "does not show"))
    sbx("cd %s/libs/core && git checkout -q README.md" % W)
    _, out, _ = tr("cd %s && git worktree list | head -2" % W)
    row("hybrid.rewritten.worktree-list", "INFO", "trusted `git worktree list`: %s" % first(out, 160))

    for repo in ("", BIG):
        for setting in ("default", "minimal"):
            pingpong(repo, setting)
    revert_rounds()
    lock_rounds()
    # cold: the page cache of both trees evicted (fadvise; a remount of /mnt/sbx reports busy)
    suite(A.trusted, "hybrid", cold="%s evict %s && %s evict %s" % (B, MNT, B, W))
    security()
    lifecycle()
    bind_variant()


# --- bare repository ----------------------------------------------------------------------------
def phase_bare():
    sbx("rm -rf /srv/top.git && git clone -q --bare %s /srv/top.git" % W, check=True)
    p1 = subprocess.Popen(["docker", "exec", A.sandbox, "tar", "-C", "/srv", "-cf", "-", "top.git"], stdout=subprocess.PIPE)
    p2 = subprocess.Popen(["docker", "exec", "-i", "-u", "1000", A.hub, "tar", "-C", "/srv/hub", "-xf", "-"], stdin=p1.stdout)
    p1.stdout.close()
    p2.wait()
    p1.wait()
    dx(A.hub, "cd /srv/hub/top.git && git config daemon.receivepack true && "
       "printf '#!/bin/sh\\nwhile read o n r; do case $r in refs/heads/ai/*) ;; *) echo \"only ai/* may be pushed\"; exit 1;; esac; done\\n' > hooks/pre-receive && "
       "chmod +x hooks/pre-receive && (git daemon --reuseaddr --base-path=/srv/hub --export-all --enable=receive-pack "
       "--listen=0.0.0.0 --detach --pid-file=/tmp/gd.pid)", check=True)
    time.sleep(1)
    url = "git://%s/top.git" % A.hub
    for c in (A.sandbox, A.trusted):
        dx(c, "rm -rf /srv/cwork && git clone -q %s /srv/cwork" % url, check=True, timeout=1800)
    sbx("cd /srv/cwork && git checkout -q -b ai/work")
    push, fetch, fails, fresh = [], [], [], 0
    for i in range(A.rounds):
        at = time.time() + 0.8
        res = {}
        wait = "t=%d; while [ $(date +%%s%%N) -lt $t ]; do :; done; " % int(at * 1e9)

        def ai():
            res["ai"] = sbx("cd /srv/cwork && echo ai-%d >> app/p7/f7.txt && git commit -qam ai-%d && %s"
                            "s=$(date +%%s%%N); git push -q origin ai/work && e=$(date +%%s%%N) && echo $(( (e - s) / 1000000 ))" % (i, i, wait))

        def person():
            res["me"] = tr("cd /srv/cwork && echo me-%d >> app/p8/f8.txt && git commit -qam me-%d && %s"
                           "s=$(date +%%s%%N); git fetch -q origin && e=$(date +%%s%%N) && "
                           "m=ok; git merge -q --no-edit origin/ai/work >/dev/null 2>&1 || { [ -n \"$(git rev-parse -q --verify origin/ai/work)\" ] && m=fail && git merge --abort; }; "
                           "echo $(( (e - s) / 1000000 )) $m && "
                           "(git log -1 --format=%%s origin/ai/work 2>/dev/null || true)" % (i, i, wait))
        ts = [threading.Thread(target=ai), threading.Thread(target=person)]
        [t.start() for t in ts]
        [t.join() for t in ts]
        for k, lst in (("ai", push), ("me", fetch)):
            rc, out, err = res[k]
            if rc != 0:
                fails.append("%s round %d: %s" % (k, i, first(err, 80)))
            else:
                lst.append(int(out.split()[0]))
        if res["me"][1].split()[-1:] == ["ai-%d" % i]:
            fresh += 1
        if " fail" in res["me"][1]:
            fails.append("me round %d: merge failed" % i)
    rcs = [dx(c, "git -C %s fsck --no-dangling --no-progress" % d)[0]
           for c, d in ((A.sandbox, "/srv/cwork"), (A.trusted, "/srv/cwork"), (A.hub, "/srv/hub/top.git"))]
    tr("cd /srv/cwork && git fetch -q origin && git merge -q --no-edit origin/ai/work")
    _, m, _ = tr("cd /srv/cwork && git log --format=%s origin/main..HEAD | grep -c '^ai-'")
    have = int(m.strip() or 0)
    if have != A.rounds:
        fails.append("after a last fetch and merge the person's branch holds %d of %d ai-* commits" % (have, A.rounds))
    med = lambda v: sorted(v)[len(v) // 2] if v else -1
    row("bare.rounds", "PASS" if not fails and rcs == [0, 0, 0] else "FAIL",
        "N=%d concurrent rounds: push median %dms (max %d), fetch median %dms (max %d); errors %d %s; fsck rc sandbox/trusted/hub %s; "
        "the person's fetch already had this round's commit in %d/%d; all %d ai-* commits in the person's branch at the end: %s" % (
            A.rounds, med(push), max(push or [-1]), med(fetch), max(fetch or [-1]), len(fails), "; ".join(fails[:2]),
            "/".join(map(str, rcs)), fresh, A.rounds, A.rounds, "yes" if have == A.rounds else "no (%d)" % have))
    rc, _, err = sbx("cd /srv/cwork && git push -q origin HEAD:refs/heads/main")
    row("bare.hub-refuses-main", "PASS" if rc != 0 else "FAIL", "the AI agent's push to main: rc %d %s" % (rc, first(err, 80)))
    row("bare.workflow", "INFO", "the person sees the AI agent's work only as pushed commits (git fetch; review; merge or "
        "checkout ai/*), not uncommitted files; each nested clone/submodule needs its own remote; no .git is shared, "
        "so no shared hooks/config, no index ping-pong, no lock races")
    MED[("bare-push", "bare")] = med(push)
    MED[("bare-fetch", "bare")] = med(fetch)


def table():
    ops = ["status-top-cold", "status-top-warm", "status-big-cold", "status-big-warm", "commit", "checkout",
           "worktree-add", "install", "install-rm", "build", "visible-edit", "visible-status", "visible-add", "visible-commit"]
    cols = ["local"] + [p[0] for p in PROFILES] + ["hybrid"]
    lines = ["| operation (ms, median of %d) | %s |" % (A.runs, " | ".join(cols)),
             "|---|" + "---|" * len(cols)]
    for op in ops:
        lines.append("| %s | %s |" % (op, " | ".join(str(MED.get((op, c), "")) for c in cols)))
    lines.append("")
    lines.append("NFS numbers: indicative only (same kernel, no gateway VM, no vz; the Mac decides). "
                 "visible-*: worst of %d delays in ms, or `stale` (>1 s or never)." % A.vis_runs)
    for k, v in sorted(MED.items()):
        if k[1] in ("hybrid", "bare") and k[0] not in ops:
            lines.append("- %s (%s): %s" % (k[0], k[1], v))
    return "\n".join(lines) + "\n"


def main():
    global A
    ap = argparse.ArgumentParser()
    ap.add_argument("--sandbox", required=True)
    ap.add_argument("--trusted", required=True)
    ap.add_argument("--hub", required=True)
    ap.add_argument("--worktree", default=".work/worktrees/w01")
    ap.add_argument("--phases", default="levers,hybrid,bare")
    ap.add_argument("--only", help="lever columns to run (comma list)")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--vis-runs", type=int, default=3)
    ap.add_argument("--vis-timeout", type=int, default=75)
    ap.add_argument("--settle", type=float, default=0, help="seconds to wait after resetting the sandbox tree")
    ap.add_argument("--pingpong", type=int, default=20)
    ap.add_argument("--rounds", type=int, default=20)
    ap.add_argument("--out", required=True)
    A = ap.parse_args()
    random.seed(25)
    phases = A.phases.split(",")
    try:
        for ph, fn in (("levers", phase_levers), ("hybrid", phase_hybrid), ("bare", phase_bare)):
            if ph in phases:
                try:
                    fn()
                except Exception as e:  # keep the other phases' rows
                    row("%s.error" % ph, "FAIL", "%s: %s" % (type(e).__name__, first(str(e), 300)))
    finally:
        with open(os.path.join(A.out, "table.md"), "w") as f:
            f.write(table())
        with open(os.path.join(A.out, "rows.txt"), "w") as f:
            f.write("\n".join(ROWS) + "\n")
    return 1 if any(" FAIL " in r and r.split()[0].endswith(".error") for r in ROWS) else 0


if __name__ == "__main__":
    sys.exit(main())
