#!/usr/bin/env python3
"""What git says about every repository under a folder (Issue #25), as one JSON object on stdout.

Runs in a VM (or a container standing in for one) as the folder's user; gitsync_check.py compares
two of these, one per side. Python 3.9+, standard library only.

  gitsync-inspect.py ROOT [--markers]    (--markers: read {repo: [marker, ...]} JSON on stdin)

Repositories: every `.git` directory or file found outside any `.git` directory (top repos, nested
clones, submodules, worktrees). For each: fsck (once per git directory), whether the index reads,
HEAD, the refs, `git status --porcelain`, staged changes, which markers (notes/<marker>.txt in any
ref's tree) are reachable, and the worktrees git would prune. Also: files with "sync-conflict" in
their name inside any `.git` directory.
"""
import json
import os
import subprocess
import sys

ENV = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null", LC_ALL="C",
           GIT_OPTIONAL_LOCKS="0")  # status must not rewrite the index while we look


def git(cwd, *args, timeout=300):
    try:
        p = subprocess.run(["git", "-c", "core.fsmonitor=false", "-c", "safe.directory=*"] + list(args), cwd=cwd,
                           stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout, env=ENV)
        return p.returncode, p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        return 124, "", "timed out"
    except OSError as e:
        return 127, "", str(e)


def first(s, n=200):
    s = " ".join(l for l in s.splitlines() if l.strip())
    return s[:n]


def repos(root):
    """Paths (relative) of directories with a .git entry, and every .git directory's path."""
    out, gitdirs = [], []
    for d, ds, fs in os.walk(root):
        rel = os.path.relpath(d, root)
        if ".git" in ds or ".git" in fs:
            out.append("" if rel == "." else rel)
        if ".git" in ds:
            gitdirs.append(os.path.join(rel, ".git") if rel != "." else ".git")
            ds.remove(".git")
    return sorted(out), sorted(gitdirs)


def conflict_copies(root, gitdirs):
    out = []
    for g in gitdirs:
        for d, _, fs in os.walk(os.path.join(root, g)):
            out += [os.path.relpath(os.path.join(d, f), root) for f in fs if "sync-conflict" in f]
    return out


def inspect(root, markers):
    rs, gitdirs = repos(root)
    res = {"repos": {}, "conflict_copies": conflict_copies(root, gitdirs)}
    fscked = {}
    for r in rs:
        cwd = os.path.join(root, r)
        e = {}
        rc, out, err = git(cwd, "rev-parse", "--git-common-dir", "--absolute-git-dir")
        if rc != 0:
            e["open"] = first(err) or "rc %d" % rc
            res["repos"][r] = e
            continue
        common, gdir = [os.path.realpath(os.path.join(cwd, x)) for x in out.split("\n")[:2]]
        e["common"] = os.path.relpath(common, root)
        if common not in fscked:
            rc, out, err = git(cwd, "fsck", "--full", "--no-dangling", "--no-progress", timeout=900)
            fscked[common] = None if rc == 0 else first(err + " " + out, 300) or "rc %d" % rc
            e["fsck"] = fscked[common]
            if e["fsck"]:
                # which packs do not verify (a .pack and an .idx of different gc runs)
                bad = []
                pd = os.path.join(common, "objects", "pack")
                for f in sorted(os.listdir(pd)) if os.path.isdir(pd) else []:
                    if f.endswith(".idx"):
                        rc2, _, err2 = git(cwd, "verify-pack", os.path.join(pd, f))
                        if rc2 != 0:
                            bad.append("%s: %s" % (f[:16], first(err2, 80)))
                e["packs_bad"] = bad
                e["packs"] = sorted(os.listdir(pd)) if os.path.isdir(pd) else []
            rc, out, err = git(cwd, "worktree", "prune", "--dry-run", "-v")
            e["prune"] = first(out + err, 300)
        rc, out, err = git(cwd, "ls-files", "-s")
        e["index"] = None if rc == 0 else first(err) or "rc %d" % rc
        rc, out, _ = git(cwd, "symbolic-ref", "-q", "HEAD")
        head = out.strip() if rc == 0 else None
        rc, out, err = git(cwd, "rev-parse", "-q", "--verify", "HEAD")
        e["head"] = [head, out.strip() if rc == 0 else None]
        rc, out, err = git(cwd, "for-each-ref", "--format=%(refname) %(objectname)")
        e["refs"] = dict(l.split(" ", 1) for l in out.splitlines() if " " in l) if rc == 0 else {"error": first(err)}
        rc, out, err = git(cwd, "status", "--porcelain", "--ignore-submodules=none")
        e["status"] = out.splitlines()[:50] if rc == 0 else ["error: " + first(err)]
        rc, _, err = git(cwd, "diff", "--cached", "--quiet")
        e["staged"] = rc != 0
        want = markers.get(e["common"])
        if want:
            tips = set(e["refs"].values()) | ({e["head"][1]} if e["head"][1] else set())
            tips.discard("error")
            have = set()
            for t in tips:
                rc, out, _ = git(cwd, "ls-tree", "-r", "--name-only", t, "notes/")
                have |= {l[len("notes/"):-len(".txt")] for l in out.splitlines() if l.endswith(".txt")}
            e["markers"] = sorted(set(want) & have)
        res["repos"][r] = e
    return res


def main():
    root = os.path.abspath(sys.argv[1])
    markers = json.load(sys.stdin) if "--markers" in sys.argv[2:] else {}
    json.dump(inspect(root, markers), sys.stdout, sort_keys=True)


if __name__ == "__main__":
    main()
