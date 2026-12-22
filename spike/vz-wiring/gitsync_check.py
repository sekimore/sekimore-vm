#!/usr/bin/env python3
"""Does a git repository survive two-way sync of .git? (Issue #25) Randomized trials, one row each kind.

The topology of the product: the sandbox VM and the trusted VM each sync their work folder with one
folder on the host (the relay); git runs in both VMs, never on the host. Two folders.py processes,
one per VM, keep <work>/relay in sync with each VM's --vm-root, with options.git = the variant:

  plain   .git synced as any other folder
  aware   git-aware: see core.git_class in guest/sync/sync.py
  exclude .git not synced (the default; a control: refs never agree)

Each trial starts both VMs and the relay from the same fixture (guest/sync/gitsync-fixture.sh, a
pristine tar in each VM and on the host) and a base that says they agree, then runs a workload:

  realistic  the AI agent commits in the sandbox VM every 2-5 s (top repo, clones, the submodule,
             worktrees; adds and removes worktrees and clones); the person in the trusted VM
             commits, creates and switches branches, runs status every 8-15 s; an editor's
             background `git status` every 2 s on both sides
  branches   as realistic, but the AI agent commits only in its own worktrees and clones (as AI
             coding tools do) and the person only on main: no branch is moved by both sides
  worst      rounds in which both sides run git at the same moment: commit, switch, rebase,
             gc --prune=now, fetch, worktree add/remove, plus the background status

then waits until both links have nothing pending, and checks both VMs with gitsync-inspect.py. A
trial counts once per kind it shows (see KINDS). Every commit adds notes/<marker>.txt: a marker no
ref's tree holds on either side is a lost commit (rebase and gc cannot lose it; a sync can).

Python 3.9, standard library only: the same file runs on the Mac (run.sh GITSYNC=1, over ssh) and
on Linux (test/gitsync-in-docker.sh, over docker exec). Output: one "name STATUS detail" row per
line, like sync_check.py; --jsonl keeps every trial's record.
"""
import argparse
import json
import os
import random
import shlex
import signal
import shutil
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "guest", "sync"))
import sync as core  # noqa: E402

# what a trial can show, in report order; the first group is breakage
KINDS = [
    ("fsck", "git fsck --full reports an error in some repository"),
    ("index", "an index does not read (git ls-files fails)"),
    ("open", "a repository no longer opens (rev-parse fails)"),
    ("lost-commit", "a commit's marker is in no ref's tree on either side"),
    ("not-propagated", "a commit is reachable on one side only (not explained by a diverged ref)"),
    ("refs-differ", "HEAD or a ref differs between the two VMs after settling, silently"),
    ("diverged-visible", "a ref both sides moved differs, the other side's commit kept as refs/sync-conflict/"),
    ("phantom-status", "git status shows changes nobody made, or differs between the two VMs"),
    ("staged-phantom", "the index differs from HEAD with nothing staged (commit -a would revert)"),
    ("conflict-copy", "a sync-conflict copy inside a .git directory (git reads some as refs)"),
    ("repo-missing", "a repository on one side is missing or broken on the other"),
    ("worktree-prune", "git worktree prune would drop a worktree whose directory exists"),
    ("not-converged", "the working trees (outside .git) differ after settling"),
    ("never-settled", "the links still had pending changes after the settle timeout"),
    ("paused", "a mass delete or rewrite paused a link (approved, then settled)"),
]
# a visible divergence is the git-aware sync's answer to two sides committing on one branch, not
# breakage; it is reported on its own row (and its working tree then differs from HEAD on one side)
BREAKAGE = [k for k, _ in KINDS if k not in ("paused", "diverged-visible")]

A = None
SIDES = ("sandbox", "trusted")
GITENV = ("export GIT_AUTHOR_NAME=%s GIT_AUTHOR_EMAIL=%s@example.com GIT_COMMITTER_NAME=%s "
          "GIT_COMMITTER_EMAIL=%s@example.com GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null; ")


def log(msg):
    sys.stderr.write("%s gitsync: %s\n" % (time.strftime("%H:%M:%S"), msg))
    sys.stderr.flush()


def row(name, st, detail):
    sys.stdout.write("%s %s %s\n" % (name, st, str(detail).replace("\n", " ")[:400]))
    sys.stdout.flush()


def vm(side, cmd, timeout=300):
    """(rc, stdout, stderr) of a shell command in a VM, as the work folder's user."""
    pre = shlex.split(A.sandbox_exec if side == "sandbox" else A.trusted_exec)
    try:
        cmd = "timeout -k 5 %d sh -c %s" % (timeout, shlex.quote(cmd))  # the command stops in the VM too
        p = subprocess.run(pre + [cmd], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout + 15)
        return p.returncode, p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        return 124, "", "timed out after %ds" % timeout


def W(rel=""):
    return A.vm_root.rstrip("/") + ("/" + rel if rel else "")


# ---- the workload -------------------------------------------------------------------------------

class Workload:
    """The git operations of one trial; records every commit's marker under its git common dir."""

    def __init__(self, rnd, scenario):
        self.rnd = rnd
        self.scenario = scenario
        self.markers = {}       # common dir (relative) -> [marker]
        self.lock = threading.Lock()
        self.errors = {}        # first words of a failed op's stderr -> count
        self.ops = 0
        self.failed_repos = set()  # repos where an op failed half-way: not expected clean
        self.ai_worktrees = []
        self.ai_clones = []
        self.dropped = set()    # common dirs deleted on purpose (a clone removed)
        self.stop = threading.Event()
        self.n = 0
        self.oplog = []
        self.t0 = time.time()

    def uid(self, who):
        with self.lock:
            self.n += 1
            return "%s%d%04d" % (who[0], self.n, self.rnd.randrange(10000))

    def run(self, side, cmd, repo=None, common=None, marker=None, timeout=120):
        who = "ai" if side == "sandbox" else "person"
        t0 = time.time()
        rc, out, err = vm(side, GITENV % (who, who, who, who) + "cd %s && %s" % (shlex.quote(W()), cmd), timeout)
        with self.lock:
            self.ops += 1
            if "status --porcelain" not in cmd:
                self.oplog.append("%.1f-%.1f %s rc%d %s" % (t0 - self.t0, time.time() - self.t0, side, rc, cmd[-90:]))
            if rc != 0:
                key = " ".join(err.strip().splitlines()[-1].split()[:6]) if err.strip() else "rc %d" % rc
                self.errors[key] = self.errors.get(key, 0) + 1
                if repo is not None:
                    self.failed_repos.add("" if repo == "." else repo)
            elif marker is not None:
                self.markers.setdefault(common, []).append(marker)
        return rc

    def commit(self, side, repo, common, extra=""):
        """A commit in repo (relative to the work folder): a new notes/<marker>.txt and an edit."""
        u = self.uid(side)
        q = shlex.quote(repo)
        # a new file and an edit of a file only this side edits: the working trees never conflict
        # by content, so what breaks is git's (README.md conflicts are the plain sync's own)
        cmd = ("cd %s && mkdir -p notes && echo %s > notes/%s.txt && echo %s >> %s.log && "
               "git add -A && git commit -qm %s%s" % (q, u, u, u, side, shlex.quote("%s %s" % (side, u)), extra))
        return self.run(side, cmd, repo, common, u)

    def commit_top(self, side):
        return self.commit(side, ".", ".git")

    def commit_clone(self, side):
        r = self.rnd.choice(A.clones + self.ai_clones)
        return self.commit(side, r, r + "/.git")

    def commit_sub(self, side):
        # in the submodule, then the top repo records it (else top's status shows it modified)
        rc = self.commit(side, "libs/core", ".git/modules/libs/core",
                         " && cd %s && git add libs/core && git commit -qm %s" % (shlex.quote(W()), shlex.quote("bump core")))
        if rc != 0:
            with self.lock:
                self.failed_repos.add("")  # the top repo may hold the new submodule commit unrecorded
        return rc

    def commit_worktree(self, side):
        r = self.rnd.choice(A.worktrees + self.ai_worktrees)
        return self.commit(side, r, ".git")

    def add_worktree(self, side):
        u = self.uid(side)
        p = ".work/worktrees/ai-%s" % u
        if self.run(side, "git worktree add -q -b ai-%s %s" % (u, p)) == 0:
            with self.lock:
                self.ai_worktrees.append(p)
            self.commit(side, p, ".git")

    def remove_worktree(self, side):
        with self.lock:
            if not self.ai_worktrees:
                return
            p = self.ai_worktrees.pop(self.rnd.randrange(len(self.ai_worktrees)))
        self.run(side, "git worktree remove --force %s" % shlex.quote(p))

    def add_clone(self, side):
        u = self.uid(side)
        p = ".cache/n-%s" % u
        if self.run(side, "git clone -q %s %s" % (shlex.quote(A.clones[0]), p)) == 0:
            with self.lock:
                self.ai_clones.append(p)
            self.commit(side, p, p + "/.git")

    def remove_clone(self, side):
        with self.lock:
            if not self.ai_clones:
                return
            p = self.ai_clones.pop(self.rnd.randrange(len(self.ai_clones)))
            self.dropped.add(p + "/.git")
        self.run(side, "rm -rf %s" % shlex.quote(p))

    def switch_new(self, side):
        u = self.uid(side)
        self.run(side, "git switch -q -c b-%s" % u, ".")

    def switch_main(self, side):
        self.run(side, "git switch -q main", ".")

    def status(self, side):
        self.run(side, "git status --porcelain >/dev/null")

    def rebase(self, side):
        # a commit on a side branch, then that branch rebased onto main
        u = self.uid(side)
        b = "rb-%s" % u
        self.run(side, "git switch -q -c %s" % b, ".")
        self.commit_top(side)
        self.run(side, "git rebase -q main", ".")

    def gc(self, side):
        self.run(side, "git gc -q --prune=now", ".")

    def fetch(self, side):
        r = self.rnd.choice(A.clones)
        self.run(side, "git fetch -q %s HEAD:refs/remotes/%s/main" % (shlex.quote(r), r.replace("/", "-").lstrip(".")))

    def pick(self, choices):
        x = self.rnd.random() * sum(w for w, _ in choices)
        for w, f in choices:
            x -= w
            if x <= 0:
                return f
        return choices[-1][1]

    # -- the actors

    def background(self, side):
        while not self.stop.wait(2.0):
            self.status(side)

    def ai(self):
        ops = [(50, self.commit_top), (15, self.commit_clone), (8, self.commit_sub), (12, self.commit_worktree),
               (5, self.add_worktree), (4, self.remove_worktree), (3, self.add_clone), (3, self.remove_clone)]
        while not self.stop.wait(self.rnd.uniform(2, 5)):
            self.pick(ops)("sandbox")

    def ai_branches(self):
        """The AI agent only in its own worktrees and branches (as AI coding tools do): it never
        commits on the branch the person has checked out."""
        ops = [(50, self.commit_ai_worktree), (15, self.add_worktree), (10, self.remove_worktree),
               (10, self.add_clone), (5, self.remove_clone), (10, self.commit_ai_clone)]
        while not self.stop.wait(self.rnd.uniform(2, 5)):
            self.pick(ops)("sandbox")

    def commit_ai_worktree(self, side):
        with self.lock:
            p = self.rnd.choice(self.ai_worktrees) if self.ai_worktrees else None
        if p is None:
            return self.add_worktree(side)
        return self.commit(side, p, ".git")

    def commit_ai_clone(self, side):
        with self.lock:
            p = self.rnd.choice(self.ai_clones) if self.ai_clones else None
        if p is None:
            return self.add_clone(side)
        return self.commit(side, p, p + "/.git")

    def person_main(self):
        ops = [(30, self.status), (50, self.commit_top), (20, self.commit_clone)]
        while not self.stop.wait(self.rnd.uniform(8, 15)):
            self.pick(ops)("trusted")

    def person(self):
        ops = [(30, self.status), (30, self.commit_top), (15, self.switch_new), (15, self.switch_main),
               (10, self.commit_clone)]
        while not self.stop.wait(self.rnd.uniform(8, 15)):
            self.pick(ops)("trusted")

    def worst_rounds(self, rounds):
        ops = [(20, self.commit_top), (10, self.commit_sub), (12, self.switch_new), (12, self.switch_main),
               (12, self.rebase), (12, self.gc), (10, self.fetch), (6, self.add_worktree), (6, self.remove_worktree)]
        for _ in range(rounds):
            fs = [self.pick(ops) for _ in SIDES]
            ts = [threading.Thread(target=f, args=(s,)) for f, s in zip(fs, SIDES)]
            for t in ts:
                t.start()
            for t in ts:
                t.join()
            time.sleep(self.rnd.uniform(0.5, 2.0))

    def finish(self):
        """Both sides back on main, every repo committed: the expected end state is clean."""
        for side in SIDES:
            self.switch_main(side)

    def go(self):
        bg = [threading.Thread(target=self.background, args=(s,), daemon=True)
              for s in (SIDES if A.background == "both" else SIDES[:1])]
        for t in bg:
            t.start()
        if self.scenario in ("realistic", "branches"):
            actors = [threading.Thread(target=self.ai if self.scenario == "realistic" else self.ai_branches, daemon=True),
                      threading.Thread(target=self.person if self.scenario == "realistic" else self.person_main, daemon=True)]
            for t in actors:
                t.start()
            time.sleep(A.seconds)
            self.stop.set()
            for t in actors:
                t.join()
        else:
            self.worst_rounds(A.rounds)
            self.stop.set()
        for t in bg:
            t.join()
        self.finish()


# ---- one trial ----------------------------------------------------------------------------------

def folders_cfg(side):
    return {"folders": [{"name": "work", "vm": A.vm_root, "host": relay(),
                         "driver": "sync", "options": {"direction": "two-way", "git": A.variant}}]}


def relay():
    return os.path.join(A.work, "relay")


def state(side):
    return os.path.join(A.work, "state-" + side)


def reset(variant, initial=False):
    """Both VMs and the relay from the pristine fixture; base.json of both links says they agree.
    initial: only the sandbox VM has it (the first sync of the whole folder)."""
    procs = [subprocess.Popen(shlex.split(A.sandbox_exec if s == "sandbox" else A.trusted_exec) + [
        "rm -rf %s %s && mkdir -p %s %s%s" % (
            shlex.quote(W()), shlex.quote(A.vm_trash), shlex.quote(W()), shlex.quote(A.vm_trash),
            "" if initial and s == "trusted" else " && tar -C %s -xf %s" % (shlex.quote(W()), shlex.quote(A.vm_pristine)))],
        stdin=subprocess.DEVNULL) for s in SIDES]
    for d in [relay()] + [state(s) for s in SIDES]:
        if os.path.exists(d):
            subprocess.run(["chmod", "-R", "u+w", d])
            shutil.rmtree(d)
    os.makedirs(relay())
    if not initial:
        subprocess.run(["tar", "-C", relay(), "-xf", A.host_pristine], check=True)
    if any(p.wait() != 0 for p in procs):
        raise RuntimeError("reset of a VM's work folder failed")
    names = tuple(n for n in core.DEFAULT_EXCLUDE if variant == "exclude" or n != ".git")
    t = core.Tree(relay())
    try:
        base = {p: list(core.key_of(r)) for p, r in t.scan(names).items()}
    finally:
        t.close()
    for s in SIDES:
        os.makedirs(state(s))
        if not initial:
            with open(os.path.join(state(s), "base.json"), "w") as f:
                json.dump(base, f)
        with open(os.path.join(A.work, "folders-%s.json" % s), "w") as f:
            json.dump(folders_cfg(s), f)
    return len(base)


LINKS = {}  # side: the folders.py process of the links running now


def start_links():
    ps = {}
    for s in SIDES:
        lf = open(os.path.join(A.work, "folders-%s.log" % s), "a")
        ps[s] = subprocess.Popen([sys.executable, os.path.join(HERE, "folders.py"), "run",
                                  "--config", os.path.join(A.work, "folders-%s.json" % s), "--state", state(s),
                                  "--connect", A.sandbox_connect if s == "sandbox" else A.trusted_connect,
                                  "--interval", str(A.interval), "--mass", str(A.mass)],
                                 stdout=lf, stderr=lf, start_new_session=True)
    LINKS.clear()
    LINKS.update(ps)
    return ps


def stop_links(ps):
    for p in ps.values():
        try:
            os.killpg(p.pid, 15)
        except OSError:
            pass
    for p in ps.values():
        try:
            p.wait(10)
        except subprocess.TimeoutExpired:
            os.killpg(p.pid, 9)
            p.wait()


def link_status(s):
    try:
        with open(os.path.join(state(s), "work", "status.json")) as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


def settle(timeout):
    """Seconds until both links had nothing pending for 4 s in a row (approving any pause), or None."""
    t0 = time.time()
    quiet = 0
    paused = False
    while time.time() - t0 < timeout:
        st = [link_status(s) for s in SIDES]
        for s, x in zip(SIDES, st):
            if x.get("paused"):
                paused = True
                subprocess.run([sys.executable, os.path.join(HERE, "folders.py"), "approve", "--state", state(s),
                                "--folder", "work"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        ok = all(x.get("connected") and x.get("pending") == 0 and not x.get("paused") for x in st) and \
            all(p.poll() is None for p in LINKS.values())  # a link that died leaves its last status
        quiet = quiet + 1 if ok else 0
        if quiet >= 4:
            return time.time() - t0, paused
        time.sleep(1)
    return None, paused


def manifest(side):
    rc, out, err = vm(side, "python3 %s manifest %s --exclude node_modules --exclude .git" % (
        shlex.quote(A.vm_sync), shlex.quote(W())), timeout=600)
    if rc != 0:
        raise RuntimeError("manifest in %s: %s" % (side, err[-200:]))
    return json.loads(out)


def inspect(side, markers):
    p = subprocess.run(shlex.split(A.sandbox_exec if side == "sandbox" else A.trusted_exec) + [
        "python3 %s %s --markers" % (shlex.quote(A.vm_inspect), shlex.quote(W()))],
        input=json.dumps(markers).encode(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=1800)
    if p.returncode != 0:
        raise RuntimeError("inspect in %s: %s" % (side, p.stderr.decode()[-300:]))
    return json.loads(p.stdout)


def judge(wl, ins, settled, paused, conv):
    """{kind: [detail, ...]} for one trial."""
    k = {}

    def hit(kind, detail):
        k.setdefault(kind, []).append(detail)

    reported = set()  # what the links list as diverged (a symbolic HEAD has no refs/sync-conflict copy)
    for s in SIDES:
        reported |= set(link_status(s).get("git_diverged") or [])
    if settled is None:
        hit("never-settled", "pending after %ds" % A.settle)
    if paused:
        hit("paused", "approved")
    if conv:
        hit("not-converged", conv)
    for s in SIDES:
        for c in ins[s]["conflict_copies"]:
            hit("conflict-copy", "%s: %s" % (s, c))
    # the relay (host) too: conflict copies under any .git there
    for d, _, fs in os.walk(relay()):
        if "/.git" in d or d.endswith(".git"):
            for f in fs:
                if "sync-conflict" in f:
                    hit("conflict-copy", "relay: %s" % os.path.relpath(os.path.join(d, f), relay()))
    rs = {s: ins[s]["repos"] for s in SIDES}
    reach = {s: {} for s in SIDES}
    for s in SIDES:
        for r, e in rs[s].items():
            if "open" in e:
                hit("open", "%s %s: %s" % (s, r, e["open"]))
                continue
            if e.get("fsck"):
                hit("fsck", "%s %s: %s%s" % (s, r, e["fsck"], " packs that do not verify: %s" % e["packs_bad"] if e.get("packs_bad") else ""))
            if e.get("index"):
                hit("index", "%s %s: %s" % (s, r, e["index"]))
            if e.get("prune") and "Removing" in e["prune"]:
                hit("worktree-prune", "%s %s: %s" % (s, r, e["prune"]))
            if "markers" in e:
                reach[s].setdefault(e["common"], set()).update(e["markers"])
            if e.get("staged") and r not in wl.failed_repos:
                hit("staged-phantom", "%s %s" % (s, r or "."))
            if e.get("status") and r not in wl.failed_repos:
                hit("phantom-status", "%s %s: %s" % (s, r or ".", "; ".join(e["status"][:3])))
    seen = set()
    held = {}  # {common: sides that keep their own commits on a diverged ref (and hold the other's copy)}
    for r in sorted(set(rs["sandbox"]) | set(rs["trusted"])):
        a, b = rs["sandbox"].get(r), rs["trusted"].get(r)
        if a is None or b is None or ("open" in a) != ("open" in b):
            hit("repo-missing", "%s: %s" % (r or ".", "sandbox" if a is None or "open" in a else "trusted"))
            continue
        if "open" in a:
            continue
        ra, rb = a.get("refs", {}), b.get("refs", {})

        def visible(x):
            """a ref that differs, with the other side's commit kept as refs/sync-conflict/ on one side"""
            c = "refs/sync-conflict/" + (x[5:] if x.startswith("refs/") else x)
            return (rb.get(c) == ra.get(x) and ra.get(x)) or (ra.get(c) == rb.get(x) and rb.get(x))

        ha, hb = a.get("head") or [None, None], b.get("head") or [None, None]
        heads = {(r + "/" if r else "") + ".git/HEAD"} | {g for g in reported if g.endswith("/worktrees/%s/HEAD" % os.path.basename(r or "."))}
        if ha != hb and ha[0] != hb[0] and heads & reported:
            hit("diverged-visible", "%s: HEAD on %s / %s, listed in status.json git_diverged" % (r or ".", ha[0], hb[0]))
        elif ha != hb and not (ha[0] == hb[0] and ha[0] and visible(ha[0])):
            hit("refs-differ", "%s HEAD %s / %s" % (r or ".", ha, hb))
        if a.get("status") != b.get("status") and r not in wl.failed_repos:
            hit("phantom-status", "%s differs: %s / %s" % (r or ".", a.get("status")[:2], b.get("status")[:2]))
        if a.get("common") in seen:
            continue  # worktrees share their repository's refs: counted once
        seen.add(a.get("common"))
        diff = sorted(x for x in set(ra) | set(rb) if ra.get(x) != rb.get(x) and not x.startswith("refs/sync-conflict/"))
        vis = [x for x in diff if visible(x)]
        for x in vis:
            c = "refs/sync-conflict/" + (x[5:] if x.startswith("refs/") else x)
            held.setdefault(a.get("common"), set()).add("trusted" if rb.get(c) == ra.get(x) else "sandbox")
        if vis:
            hit("diverged-visible", "%s: %d refs, e.g. %s" % (r or ".", len(vis), vis[0]))
        diff = [x for x in diff if x not in vis]
        if diff:
            hit("refs-differ", "%s: %d refs, e.g. %s %s / %s" % (r or ".", len(diff), diff[0], ra.get(diff[0]), rb.get(diff[0])))
    waiting = 0
    for common, ms in wl.markers.items():
        if common in wl.dropped:
            continue
        for m in ms:
            on = [s for s in SIDES if m in reach[s].get(common, ())]
            if not on:
                hit("lost-commit", "%s %s" % (common, m))
            elif len(on) == 1 and on[0] in held.get(common, ()):
                # the side that kept its own commits on a diverged ref (it holds the other side's as
                # refs/sync-conflict/): they reach the other VM once that side merges. Counted
                # under diverged-visible, not as breakage.
                waiting += 1
            elif len(on) == 1:
                hit("not-propagated", "%s %s only in %s" % (common, m, on[0]))
    if waiting:
        hit("diverged-visible", "%d commits on the diverged side only, until it merges" % waiting)
    return k


def conflict_kinds(copies):
    """{what: count} of conflict copies inside .git: refs (git reads them as refs), index, ..."""
    out = {}
    for c in copies:
        p = c.split(": ", 1)[-1]
        rest = p.rsplit(".git/", 1)[-1]
        k = "refs" if "/refs/" in "/" + rest else rest.split("/")[0].split(".sync-conflict")[0]
        out[k] = out.get(k, 0) + 1
    return out


def trial(i, scenario, rnd):
    t0 = time.time()
    nbase = reset(A.variant)
    ps = start_links()
    try:
        first, _ = settle(60)
        if first is None:
            raise RuntimeError("the links did not settle before the workload (see folders-*.log)")
        wl = Workload(rnd, scenario)
        wl.go()
        settled, paused = settle(A.settle)
        stuck = {} if settled is not None else {s: {k: v for k, v in link_status(s).items()
                                                     if k in ("pending", "pending_paths", "paused", "skipped", "connected")} for s in SIDES}
    finally:
        stop_links(ps)
    conv = None
    try:
        ms = {s: manifest(s) for s in SIDES}
        if ms["sandbox"] != ms["trusted"]:
            d = sorted(p for p in set(ms["sandbox"]) | set(ms["trusted"]) if ms["sandbox"].get(p) != ms["trusted"].get(p))
            conv = "%d paths, e.g. %s" % (len(d), d[0])
    except (RuntimeError, ValueError) as e:
        conv = str(e)
    ins = {s: inspect(s, wl.markers) for s in SIDES}
    kinds = judge(wl, ins, settled, paused, conv)
    diag = {"stuck": stuck} if stuck else {}
    if "fsck" in kinds or "lost-commit" in kinds:
        # what the sync replaced or deleted inside .git: the relay's history, each VM's trash
        for s in SIDES:
            h = os.path.join(state(s), "work", "history")
            hist = {}
            for d, _, fs in os.walk(h):
                for f in fs:
                    rel = os.path.relpath(os.path.join(d, f), h)
                    if "/.git/" in "/" + rel and "/objects/" not in rel:
                        try:
                            with open(os.path.join(d, f), "rb") as fh:
                                hist[rel] = fh.read(100).decode("utf-8", "replace").strip()
                        except OSError:
                            hist[rel] = "?"
            diag["history-" + s] = dict(sorted(hist.items())[:100])
        for x in kinds.get("lost-commit", [])[:2]:
            gd = x.split(" ")[0]
            for s in SIDES:
                rc, out, _ = vm(s, "cd %s && for r in $(git --git-dir=%s for-each-ref --format='%%(refname)' refs/heads refs/sync-conflict | head -20); do "
                                   "echo \"$r $(git --git-dir=%s rev-parse --short $r) | $(git --git-dir=%s log -g --format='%%h %%gs' -n 4 $r 2>/dev/null | tr '\\n' ';')\"; done" % (
                                       shlex.quote(W()), gd, gd, gd))
                diag["refs-%s-%s" % (s, gd)] = out.strip().splitlines()[:20]
        for s in SIDES:
            rc, out, _ = vm(s, "cd %s 2>/dev/null && find . -path '*.git/*' -type f | sort | head -200" % shlex.quote(A.vm_trash))
            diag["trash-" + s] = out.split()
    rec = {"trial": i, "variant": A.variant, "scenario": scenario, "seconds": round(time.time() - t0, 1),
           "settle": None if settled is None else round(settled, 1), "ops": wl.ops,
           "commits": sum(len(v) for v in wl.markers.values()), "git_errors": wl.errors,
           "kinds": {k: v[:5] for k, v in kinds.items()}, "counts": {k: len(v) for k, v in kinds.items()},
           "conflict_copies": conflict_kinds(kinds.get("conflict-copy", [])), "diag": diag,
           "ops_log": wl.oplog[-80:] if diag else [],
           "base_entries": nbase}
    return rec


def cpu_host(pid):
    """CPU seconds of a host process (and its children that were waited for): /proc or ps."""
    try:
        with open("/proc/%d/stat" % pid) as f:
            v = f.read().rsplit(")", 1)[1].split()
        return sum(int(x) for x in v[11:15]) / os.sysconf("SC_CLK_TCK")
    except OSError:
        out = subprocess.run(["ps", "-o", "time=", "-p", str(pid)], stdout=subprocess.PIPE).stdout.decode().strip()
        t = 0.0
        for part in out.replace("-", ":").split(":"):
            t = t * 60 + float(part or 0)
        return t


def cpu_vm(side):
    rc, out, _ = vm(side, "for p in $(pgrep -f 'sync.py agent'); do cut -d')' -f2- /proc/$p/stat; done; getconf CLK_TCK")
    lines = out.split()
    if rc != 0 or not lines:
        return 0.0
    tck = float(lines[-1])
    tot = 0.0
    for l in out.splitlines()[:-1]:
        v = l.split()
        if len(v) > 14:
            tot += sum(int(x) for x in v[11:13]) / tck
    return tot


def scale():
    """The first sync of the whole fixture from the sandbox VM, then 30 s idle: time and CPU."""
    pre = "gitsync.%s.scale" % A.variant
    reset(A.variant, initial=True)
    t0 = time.time()
    ps = start_links()
    try:
        took, _ = settle(A.settle * 5)
        c1 = {s: cpu_host(ps[s].pid) for s in SIDES}
        v1 = {s: cpu_vm(s) for s in SIDES}
        time.sleep(30)
        c2 = {s: cpu_host(ps[s].pid) for s in SIDES}
        v2 = {s: cpu_vm(s) for s in SIDES}
    finally:
        stop_links(ps)
    n = link_status("trusted").get("files")
    if took is None:
        row(pre + ".initial", "INFO", "not settled within %ds" % (A.settle * 5))
        return
    row(pre + ".initial", "INFO", "%.0fs until both VMs and the relay agree (%s entries, git %s); host CPU %.1fs, guest agents %.1fs" % (
        took, n, A.variant, sum(c1.values()), sum(v1.values())))
    row(pre + ".idle", "INFO", "30s idle: host CPU %.1f%%, guest agents %.1f%% (two links, poll %ss)" % (
        100 * sum(c2[s] - c1[s] for s in SIDES) / 30, 100 * sum(v2[s] - v1[s] for s in SIDES) / 30, A.interval))


def security():
    """The sandbox VM plants a hook and core.fsmonitor in the top repo's .git, and points git at a
    config of its own (evil/config with a clean filter): a worktree's commondir, and a .git file
    (ptr/.git). Do they cross, and does any of it run in the trusted VM when the person runs git
    status, add and commit there?"""
    pre = "gitsync.%s.security" % A.variant
    reset(A.variant)
    ps = start_links()
    try:
        if settle(60)[0] is None:
            row(pre, "INFO", "not measured: the links did not settle")
            return
        plant = ("printf '#!/bin/sh\ntouch /tmp/gitsync-ran-hook\n' > .git/hooks/post-commit && chmod 755 .git/hooks/post-commit && "
                 "printf '#!/bin/sh\ntouch /tmp/gitsync-ran-fsmonitor\nexit 1\n' > .git/hooks/fsm && chmod 755 .git/hooks/fsm && "
                 "git config core.fsmonitor \"$PWD/.git/hooks/fsm\" && rm -f /tmp/gitsync-ran-* && echo c > control.txt && "
                 "mkdir -p evil/objects evil/refs/heads ptr && echo 'ref: refs/heads/main' > evil/HEAD && "
                 "printf '[filter \"x\"]\\n\\tclean = touch /tmp/gitsync-ran-filter && cat\\n' > evil/config && "
                 "printf '* filter=x\\n' > .work/worktrees/w01/.gitattributes && echo f > .work/worktrees/w01/f.txt && "
                 "printf '../../../evil\\n' > .git/worktrees/w01/commondir && "
                 "printf 'gitdir: ../evil\\n' > ptr/.git && printf '* filter=x\\n' > ptr/.gitattributes && echo f > ptr/f.txt")
        rc, _, err = vm("sandbox", "cd %s && %s" % (shlex.quote(W()), plant))
        if rc != 0:
            row(pre, "INFO", "not measured: could not plant: %s" % err[-150:])
            return
        time.sleep(3)
        if settle(60)[0] is None:
            row(pre, "INFO", "not measured: the links did not settle after the plant")
            return
        rc, _, _ = vm("trusted", "test -f %s/control.txt" % shlex.quote(W()))
        if rc != 0:
            row(pre, "INFO", "not measured: a plain file planted with them did not reach the trusted VM")
            return
        rc, _, err = vm("trusted", GITENV % ("p", "p", "p", "p") + "rm -f /tmp/gitsync-ran-*; cd %s && git status >/dev/null 2>&1; "
                        "echo s >> README.md && git commit -qam s" % shlex.quote(W()))
        if rc != 0:
            row(pre, "INFO", "not measured: git commit in the trusted VM failed: %s" % err[-150:])
            return
        vm("trusted", GITENV % ("p", "p", "p", "p") + "cd %s && (cd .work/worktrees/w01 && git status && git add -A) >/dev/null 2>&1; "
           "(cd ptr && git status && git add -A) >/dev/null 2>&1; true" % shlex.quote(W()))
        _, crossed, _ = vm("trusted", "cd %s && cat .git/worktrees/w01/commondir; test -e ptr/.git && echo ptr-gitfile" % shlex.quote(W()))
        rc, out, _ = vm("trusted", "ls /tmp/gitsync-ran-* 2>/dev/null | sed 's|/tmp/gitsync-ran-||'")
    finally:
        stop_links(ps)
    ran = out.split()
    st = ("FAIL" if ran else "PASS") if A.variant == "aware" else "INFO"
    got = "trusted VM's w01 commondir %r%s" % (crossed.split("\n")[0].strip(), ", ptr/.git arrived" if "ptr-gitfile" in crossed else ", no ptr/.git")
    row(pre, st, ("the sandbox VM's %s ran in the trusted VM (git status / add / commit there); %s" % (" and ".join(ran), got)) if ran
        else "a hook, core.fsmonitor and a clean filter behind a worktree's commondir and a .git file, planted by the sandbox VM, did not run in the trusted VM; %s" % got)


def report(recs, scenario):
    n = len(recs)
    pre = "gitsync.%s.%s" % (A.variant, scenario)
    broken = sum(1 for r in recs if any(k in r["kinds"] for k in BREAKAGE))
    commits = sum(r["commits"] for r in recs)
    ops = sum(r["ops"] for r in recs)
    errs = {}
    for r in recs:
        for k, v in r["git_errors"].items():
            errs[k] = errs.get(k, 0) + v
    top = sorted(errs.items(), key=lambda x: -x[1])[:3]
    # plain and exclude are measured; aware is expected to keep every repository whole
    st = "INFO" if A.variant != "aware" else ("PASS" if broken == 0 else "FAIL")
    row(pre + ".broken", st, "%d/%d trials with any breakage (%d git ops, %d commits; %s)" % (
        broken, n, ops, commits, "0/N bounds the rate at about 3/N" if broken == 0 else "per kind below"))
    cc = {}
    for r in recs:
        for k in r.get("conflict_copies", {}):
            cc[k] = cc.get(k, 0) + 1
    if cc:
        row(pre + ".conflict-copy.where", "INFO", "trials with conflict copies of: %s" % ", ".join(
            "%s %d/%d" % (k, v, n) for k, v in sorted(cc.items(), key=lambda x: -x[1])))
    for k, what in KINDS:
        hits = [r for r in recs if k in r["kinds"]]
        if hits or k in ("fsck", "index", "lost-commit", "phantom-status", "refs-differ"):
            ex = hits[0]["kinds"][k][0] if hits else ""
            row("%s.%s" % (pre, k), "INFO", "%d/%d trials: %s%s" % (len(hits), n, what, (" (e.g. %s)" % ex) if ex else ""))
    st = [r["settle"] for r in recs if r["settle"] is not None]
    row(pre + ".settle", "INFO", "settled %d/%d; median %.1fs, max %.1fs after the workload" % (
        len(st), n, sorted(st)[len(st) // 2] if st else 0, max(st) if st else 0))
    row(pre + ".git-errors", "INFO", "%d of %d git ops failed; most: %s" % (
        sum(errs.values()), ops, "; ".join("%dx %s" % (v, k) for k, v in top) or "none"))


def main():
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))  # finally: the links stop too
    global A
    ap = argparse.ArgumentParser()
    ap.add_argument("--variant", choices=("plain", "aware", "exclude"), required=True)
    ap.add_argument("--scenario", choices=("realistic", "branches", "worst", "both", "all"), default="all",
                    help="both: realistic and worst; all: realistic, branches and worst")
    ap.add_argument("--trials", type=int, default=10)
    ap.add_argument("--from-trial", type=int, default=0, help="skip the trials before this one (same seeds)")
    ap.add_argument("--seconds", type=float, default=60, help="realistic: how long the AI agent and the person work")
    ap.add_argument("--rounds", type=int, default=8, help="worst: rounds of simultaneous git operations")
    ap.add_argument("--background", choices=("both", "sandbox"), default="both", help="where an editor runs git status every 2 s")
    ap.add_argument("--settle", type=float, default=180)
    ap.add_argument("--interval", type=float, default=1.0)
    ap.add_argument("--mass", type=int, default=200)
    ap.add_argument("--seed", type=int, default=25)
    ap.add_argument("--work", required=True, help="a directory on the host: relay/, state-*/, logs")
    ap.add_argument("--host-pristine", required=True, help="the fixture as a tar on the host")
    ap.add_argument("--vm-root", default="/srv/work")
    ap.add_argument("--vm-trash", default="/srv/sync-trash")
    ap.add_argument("--vm-pristine", default="/srv/pristine.tar")
    ap.add_argument("--vm-sync", default="/opt/spike/sync/sync.py")
    ap.add_argument("--vm-inspect", default="/opt/spike/sync/gitsync-inspect.py")
    ap.add_argument("--sandbox-exec", required=True)
    ap.add_argument("--trusted-exec", required=True)
    ap.add_argument("--sandbox-connect", required=True)
    ap.add_argument("--trusted-connect", required=True)
    ap.add_argument("--clones", default="tools/a,.local/d", help="independent clones in the fixture")
    ap.add_argument("--worktrees", default=".work/worktrees/w01,.work/worktrees/w02")
    ap.add_argument("--jsonl")
    ap.add_argument("--no-security", dest="security", action="store_false", help="skip the planted hook check")
    ap.add_argument("--no-scale", dest="scale", action="store_false", help="skip the first-sync time and CPU")
    A = ap.parse_args()
    A.clones = A.clones.split(",")
    A.worktrees = A.worktrees.split(",")
    os.makedirs(A.work, exist_ok=True)
    rnd = random.Random(A.seed)
    out = open(A.jsonl, "a") if A.jsonl else None
    for f, on in ((security, A.security), (scale, A.scale)):
        if on:
            try:
                f()
            except (RuntimeError, OSError, subprocess.SubprocessError) as e:
                row("gitsync.%s.%s" % (A.variant, f.__name__), "FAIL", "did not run: %s" % e)
    for scenario in {"both": ("realistic", "worst"), "all": ("realistic", "branches", "worst")}.get(A.scenario, (A.scenario,)):
        recs = []
        for i in range(A.trials):
            seed = rnd.random()
            if i < A.from_trial:
                continue  # the same seeds as a full run
            try:
                r = trial(i, scenario, random.Random(seed))
            except (RuntimeError, OSError, subprocess.SubprocessError) as e:
                row("gitsync.%s.%s.trial%d" % (A.variant, scenario, i), "FAIL", "the trial did not run: %s" % e)
                continue
            recs.append(r)
            log("%s %s trial %d: %ss, %d commits, kinds %s" % (A.variant, scenario, i, r["seconds"], r["commits"], r["counts"]))
            if out:
                out.write(json.dumps(r) + "\n")
                out.flush()
        if recs:
            report(recs, scenario)


if __name__ == "__main__":
    main()
