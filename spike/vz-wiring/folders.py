#!/usr/bin/env python3
"""The host's view of a VM's folders (Issue #14): one process, a list of folder pairs, a driver each.

Runs on the macOS system python3 (3.9), standard library only. Config (JSON):

  {"folders": [{"name": "work", "vm": "/srv/work", "host": "~/sekimore-vm-spike/sync/app-a",
                "driver": "sync", "options": {"direction": "two-way"}}, ...]}

Drivers (only sync is built in this spike; the shape is the point):

  sync      the host keeps a normal folder; this process decides every write on the host.
            options.direction: two-way (default) | vm-to-host (host copy read-only; host edits are
            put back from the VM, the edited file kept in history) | host-to-vm (stub)
  virtiofs  the VM mounts a host directory; the host is the source (declared, not built)

Rules: host paths must not overlap (refused at start); a folder nested in another one's VM path
belongs to the inner pair (the outer one leaves that subtree alone). Each folder keeps its own
state under --state/<name>: base.json (the last synced version of every path), history/,
status.json, paused.json, approve.

  folders.py run --config C --state S --connect unix:PATH | cmd:COMMAND [--once] [...]
  folders.py check --config C --state S    validate only (exit 2 when refused)
  folders.py status --state S
  folders.py approve --state S --folder NAME [--restore]   after a pause for a mass delete/rewrite
  folders.py drivers                        the declared properties
"""

import argparse
import hashlib
import json
import os
import posixpath
import re
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unicodedata

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "guest", "sync"))
import sync as core  # noqa: E402  (guest/sync/sync.py: the tree, the wire, the agent)


def log(msg):
    sys.stderr.write("%s folders: %s\n" % (time.strftime("%H:%M:%S"), msg))
    sys.stderr.flush()


def write_json(path, obj):
    tmp = path + ".tmp"
    with open(tmp, "w") as f:
        json.dump(obj, f, sort_keys=True, ensure_ascii=True)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)
    d = os.open(os.path.dirname(path), os.O_RDONLY)
    try:
        os.fsync(d)
    finally:
        os.close(d)


def read_json(path, default):
    try:
        with open(path) as f:
            return json.load(f)
    except (OSError, ValueError):
        return default


# ---- drivers --------------------------------------------------------------------------------------

class Driver:
    """One folder pair. prepare() checks and sets up the host side, guest() says what the VM must
    run, start()/step()/stop() drive it, status() is what a UI shows."""

    NAME = ""
    PROPS = {}

    def __init__(self, folder, state, opts):
        self.folder, self.state, self.opts = folder, state, opts
        self.name = folder["name"]

    def prepare(self):
        raise NotImplementedError("%s: not built in this spike" % self.NAME)

    def guest(self):
        return ""

    def start(self, link):
        pass

    def step(self, hw=None):
        pass

    def stop(self):
        pass

    def status(self):
        return {}


class Virtiofs(Driver):
    NAME = "virtiofs"
    PROPS = {"source_of_truth": "host", "protects_host": False, "needs_admin": False,
             "oses": ["macOS", "Linux"], "doubles_disk": False}


class Sync(Driver):
    """Two-way (or vm-to-host) sync of a VM folder with a normal host folder, over the agent."""

    NAME = "sync"
    PROPS = {"source_of_truth": "vm", "protects_host": True, "needs_admin": False,
             "oses": ["macOS", "Windows", "Linux"], "doubles_disk": True}
    DIRECTIONS = ("two-way", "vm-to-host", "host-to-vm")
    GIT_MODES = ("exclude", "plain", "aware")

    def __init__(self, folder, state, opts):
        Driver.__init__(self, folder, state, opts)
        self.direction = folder.get("options", {}).get("direction", "two-way")
        if self.direction not in self.DIRECTIONS:
            raise ValueError("%s: direction must be one of %s" % (self.name, ", ".join(self.DIRECTIONS)))
        if self.direction == "host-to-vm":
            raise ValueError("%s: direction host-to-vm is a stub in this spike" % self.name)
        self.vm = folder["vm"]
        self.subtrees = tuple(folder.get("_inner", ()))
        # options.git (Issue #25): exclude (default: .git is never synced), plain (.git synced as
        # any other folder) or aware (see core.git_class: objects add-only, refs only when settled)
        self.git = folder.get("options", {}).get("git", "exclude")
        if self.git not in self.GIT_MODES:
            raise ValueError("%s: git must be one of %s" % (self.name, ", ".join(self.GIT_MODES)))
        names = tuple(opts.get("exclude") or core.DEFAULT_EXCLUDE)
        self.names = names if self.git == "exclude" else tuple(n for n in names if core.fold(n) != ".git")
        self.max_file = opts.get("max_file", 2 << 30)
        self.mass = opts.get("mass", 200)
        # a change is acted on once it has looked the same for this long (see step)
        self.quiet = opts.get("quiet", 1.0)
        self.interval = opts.get("interval", 1.0)
        self.since = {}  # path: ((vm record, host record), first seen (monotonic), scan number)
        self.scans = 0
        self.next_due = None  # when a pending change needs the next scan (monotonic), or None
        self.scan_time = 0.0  # seconds the last scan of both sides took
        self.watching = {}
        self.tree = None
        self.link = None
        self.base = {}
        self.prev_host = None
        self.vm_list = {}
        self.digest = None
        self.dirty = True
        self.report = {}
        self.reported = set()
        self.conflicts = []
        self.pending = 0
        self.paused = None
        self.window = {"host": {}, "vm": {}}  # side: {path: when it was deleted or replaced}
        self.gone = {"host": set(), "vm": set()}
        self._done = set()
        # path: what was sent to the VM (key, None for a delete) and not answered yet: a link cut
        # mid-request (a suspend, a stopped VM) loses the answer of a write that may have landed
        self.unacked = {}
        self.last_status = None
        self.last_sync = None
        self._src = {}  # git-aware: a VM path written from another host path (refs/sync-conflict/)
        self._ff_tries = {}
        self.pending_paths = []  # some of what is pending, for status.json
        self._ff = {}  # git-aware: (path, vm key, host key) -> the act a fast-forward check gave, or None
        self.git_diverged = []

    def guest(self):
        return "sync.py agent (vsock): %s" % self.vm

    def prepare(self):
        os.makedirs(self.state, exist_ok=True)
        os.makedirs(self.folder["host"], exist_ok=True)
        if os.stat(self.state).st_dev != os.stat(self.folder["host"]).st_dev:
            raise ValueError("%s: the state dir must be on the host folder's file system (history is a rename)" % self.name)
        self.tree = core.Tree(self.folder["host"], readonly=self.direction == "vm-to-host", fsync=self.opts.get("fsync", True))
        # other host processes may write this folder too (a relay between two VMs): one lock
        self.tree.lock = os.path.join(tempfile.gettempdir(), "sekimore-sync-%s.lock" % hashlib.sha256(
            os.path.realpath(self.folder["host"]).encode("utf-8", "surrogateescape")).hexdigest()[:16])
        if self.tree.readonly:
            os.fchmod(self.tree.fd, 0o555)
        self.hist = core.History(os.path.join(self.state, "history"))
        n = self.tree.sweep_temp()
        if n:
            log("%s: removed %d temp files left by an earlier run" % (self.name, n))
        bf = os.path.join(self.state, "base.json")
        base = read_json(bf, None)
        if base is None and os.path.exists(bf):
            # an empty base would bring deleted files back and make every edit a conflict
            raise ValueError("%s: %s cannot be read; not starting (move it away to start over)" % (self.name, bf))
        if base is not None and not isinstance(base, dict):
            raise ValueError("%s: %s is not a JSON object; not starting" % (self.name, bf))
        self.base = {p: tuple(v) for p, v in (base or {}).items()}
        self.paused = read_json(os.path.join(self.state, "paused.json"), None)

    def start(self, link):
        self.link = link
        self.digest = None
        self.dirty = True
        self.since = {}

    def stop(self):
        self.link = None

    # -- one cycle

    def _note(self, path, why):
        self.report[path] = why
        if (path, why) not in self.reported:
            self.reported.add((path, why))
            log("%s: skip %r: %s" % (self.name, path, why))

    def _ask_vm(self):
        """Send the scan request and read its answer on a thread while the host scans its side:
        returns a function that gives (entries, new, t0) or raises what the reading raised."""
        self.link.send({"op": "scan", "root": self.vm, "names": list(self.names), "git": self.git == "aware",
                        "subtrees": list(self.subtrees), "prev": self.digest})
        box = {}

        def read():
            try:
                box["r"] = self._read_vm()
            except BaseException as e:  # handed to the main thread as is
                box["e"] = e

        th = threading.Thread(target=read, daemon=True)
        th.start()

        def result():
            th.join()
            if "e" in box:
                raise box["e"]
            return box["r"]
        return result

    def _read_vm(self):
        m = self.link.recv()
        t0 = m.get("t0")
        if not isinstance(t0, int) or isinstance(t0, bool):
            raise core.ProtoError("scan: bad t0")
        if m.get("same") and self.digest is not None and m.get("digest") == self.digest:
            return self.vm_list, False, t0
        ent = m.get("entries")
        if not isinstance(ent, dict):
            raise core.ProtoError("scan: no entries")
        # the agent was asked to leave these out; it may not have
        ent = {p: r for p, r in ent.items() if not (isinstance(p, str) and core.excluded(p, self.names, self.subtrees))}
        for p, r in ent.items():
            if not (isinstance(r, list) and len(r) == 7 and r[0] in ("f", "d", "l", "o", "u")
                    and all(isinstance(r[i], int) for i in (1, 2, 3, 6)) and r[1] >= 0 and isinstance(r[4], bool)
                    and (r[5] is None or (isinstance(r[5], str) and re.fullmatch(r"[0-9a-f]{64}", r[5])))):
                raise core.ProtoError("scan: bad entry for %r" % (p,))
        d = m.get("digest")
        if not (isinstance(d, str) and len(d) <= 128):
            raise core.ProtoError("scan: bad digest")
        self.digest = d
        return ent, True, t0

    def _scan_host(self, hw):
        if isinstance(hw, core.Inotify):
            hw.key_names[self.name] = self.names
            hw.begin(self.name)
            try:
                return self.tree.scan(self.names, self.subtrees, on_dir=hw.adder(self.name))
            finally:
                hw.end(self.name)
        return self.tree.scan(self.names, self.subtrees)

    def _skipped(self, p, skip):
        while p:
            if p in skip:
                return True
            p = p.rpartition("/")[0]
        return False

    WINDOW = 600  # seconds over which deletes and rewrites add up toward --mass

    def step(self, hw=None):
        """One scan of both sides (the VM scans while the host does) and what follows from it."""
        t = time.monotonic()
        reply = self._ask_vm()
        th0 = time.time_ns()  # before any stat: a file's age (th0 - ctime) is never overstated
        try:
            host = self._scan_host(hw)
        finally:
            vm, vm_new, tv0 = reply()
        mono = time.monotonic()
        self.scan_time = mono - t
        self.scans += 1
        prev_host = self.prev_host
        self.prev_host, self.vm_list = host, vm
        approve = self._approval()
        if not vm_new and host == prev_host and not self.dirty and not approve:
            self.next_due = None
            return
        self.report = {}
        for p, r in vm.items():
            why = core.path_problem(p) or {"l": "vm-symlink", "o": "vm-special", "u": "vm-unreadable"}.get(r[0])
            if not why and r[0] == "f" and r[1] > self.max_file:
                why = "too-large"
            if why:
                self._note(p, why)
        for p, r in host.items():
            why = core.path_problem(p) or {"l": "host-symlink", "o": "host-special", "u": "host-unreadable"}.get(r[0])
            if why:
                self._note(p, why)
        names = [p for p in set(vm) | set(host) if p not in self.report]
        for p, why in core.collisions(names).items():
            self._note(p, why)
        skip = set(self.report)
        gv = self._git_view(vm, host) if self.git == "aware" else None
        if gv:
            vm, host = gv["vm"], gv["host"]

        quiet_ns = int(self.quiet * 1e9)

        def settled(p):
            """The path has not changed for --quiet seconds on either side, by the clock of that
            side: it is a file whose inode (ctime, which no tool can set back) is that old where it
            exists, and absent only where it was never synced (a deletion always waits). A ctime in
            whole seconds may be a coarse file system's (FAT, SMB): two seconds more."""
            for r, t0 in zip(self.since[p][0], (tv0, th0)):
                if r is None:
                    if p in self.base:
                        return False
                elif r[0] != "f" or t0 - r[6] < quiet_ns + (2 * 10**9 if r[6] % 10**9 == 0 else 0):
                    return False
            return True

        def stable(p):
            """Acted on only when a writer is done with it: a file that changed while being hashed
            never is; otherwise the path must look the same in two scans in a row (MIN_GAP apart
            at least) and have looked so for --quiet seconds, or have settled (above) already."""
            cur, t, n = self.since[p]
            if any(r is not None and r[0] == "f" and r[5] is None for r in cur):
                return False
            return n < self.scans and (mono - t >= self.quiet or settled(p))

        # an approval covers exactly the paths its pause listed
        allowed = set(self.paused.get("paths", [])) if approve is not None else set()
        restore = approve is not None and approve["mode"] == "restore" and self.direction == "two-way"
        acts = []
        base_changed = False
        if self.unacked:
            # a write the link lost the answer of, now in the VM as sent: the host's own version
            # (not a change made in the VM, which would be a conflict with a later host edit)
            for p, k in self.unacked.items():
                if core.key_of(vm.get(p)) == k and self.base.get(p) != k:
                    self._set_base(p, k)
                    base_changed = True
            self.unacked = {}
        for p in sorted(set(vm) | set(host) | set(self.base)):
            if self._skipped(p, skip):
                continue
            V, H, B = core.key_of(vm.get(p)), core.key_of(host.get(p)), self.base.get(p)
            if V == H and V is None and gv and B is not None and B[0] == "f" and self._git_packed_only(p, gv):
                acts.append(("vm", p, None, B))  # deleted on the host, packed (not gone) in the VM
                continue
            if V == H:
                if V != B:
                    self._set_base(p, V)
                    base_changed = True
                continue
            g = gv["cls"].get(p) if gv else None
            if g and g[0] == "object" and not self._git_gone(p, gv):
                # objects are immutable: the same name holds the same object, whatever its bytes.
                # A union: one missing on a side is copied there, also after a gc deleted it (packed
                # or pruned it): a ref on its way may still need it (a gc --prune=now there before
                # the ref arrived). The copy is harmless; that side's next gc drops it again.
                if V is not None and H is not None:
                    continue
                if V is not None and V[0] == "f":
                    acts.append(("host", p, V, None))
                elif H is not None and H[0] == "f" and self.direction != "vm-to-host":
                    acts.append(("vm", p, H, None))
                continue
            if g and g[0] == "packed" and not self._git_gone(p, gv) and (V is not None and H is not None or B is not None):
                continue  # each side's own, once both have one
            if self.direction == "vm-to-host":
                acts.append(("host", p, V, H))
                continue
            vc, hc = V != B, H != B
            if restore and p in allowed and B is not None and vc != hc:
                # undo what the paused side did: the side that still has the synced version wins
                # (deleted files come back, rewritten ones go to history / the VM's trash)
                acts.append(("vm", p, H, V) if vc else ("host", p, V, H))
            elif vc and not hc:
                acts.append(("host", p, V, H))
            elif hc and not vc:
                acts.append(("vm", p, H, V))
            elif V is None:
                acts.append(("vm", p, H, V))  # deleted in the VM, changed on the host: keep it
            elif H is None:
                acts.append(("host", p, V, H))
            elif V[0] == "f" and H[0] == "f":
                acts.append(("conflict", p, V, H))
            else:
                self._note(p, "type-conflict")
        deferred = 0
        if gv:
            here = {a[1] for a in acts}  # a wait counts from when its path last had nothing to do
            self._ff_tries = {k: v for k, v in self._ff_tries.items() if k[1] in here or k[0] in here}
            acts, deferred = self._git_order(acts, gv)

        since = {}
        for a in acts:
            cur = (vm.get(a[1]), host.get(a[1]))
            s = self.since.get(a[1])
            since[a[1]] = s if s is not None and s[0] == cur else (cur, mono, self.scans)
        self.since = since

        # a mass delete or rewrite aimed at one side (in one pass, or added up over WINDOW
        # seconds, counting each path once) pauses the folder until approved for those paths
        now = time.time()
        self.window = {k: {p: t for p, t in w.items() if now - t < self.WINDOW} for k, w in self.window.items()}
        hits = self._destructive(acts)
        unapproved = {k: {p for p in v if p not in allowed} for k, v in hits.items()}
        total = {k: unapproved[k] | set(self.window[k]) for k in hits}
        if max(len(v) for v in total.values()) > self.mass:
            # list every path the change touches, approved or not: an approval of this pause then
            # covers the whole change, not only what arrived since the last one
            total = {k: hits[k] | set(self.window[k]) for k in hits}
            paths = sorted(total["host"] | total["vm"])
            if not self.paused or set(paths) - set(self.paused.get("paths", [])):
                # a new or a larger change: a new pause (an approval of the old one is void)
                self.paused = {"since": now, "deletes_or_rewrites_on_host": len(total["host"]),
                               "deletes_or_rewrites_in_vm": len(total["vm"]), "paths": paths,
                               "ask": "folders.py approve --state %s --folder %s [--restore]" % (os.path.dirname(self.state), self.name)}
                write_json(os.path.join(self.state, "paused.json"), self.paused)
                log("%s: paused: %d deletes or rewrites on the host, %d in the VM" % (
                    self.name, len(total["host"]), len(total["vm"])))
            self.pending = len(acts)
            self.pending_paths = sorted(a[1] for a in acts)[:10]
            self.dirty = True
            self.next_due = mono + self.interval  # to see the approval
            self._write_status()
            return
        if self.paused and approve is None:
            self._unpause()  # back under the limit without an approval (the user undid it)

        ready = [a for a in acts if stable(a[1])]
        if gv:
            ready, extra = self._git_resolve(ready, acts, gv)
            deferred += extra  # diverged refs are a reported state, not pending: negative here
        done, gone = self._apply(ready)
        self.pending = max(0, len(acts) - done + deferred)
        self.pending_paths = sorted(a[1] for a in acts if a[1] not in self._done)[:10]
        self.dirty = self.pending > 0
        # the next scan: when the first pending change has been quiet long enough; a change that
        # was ready but failed (retry later) after an interval
        due = []
        ready_paths = {a[1] for a in ready}
        for a in acts:
            if a[1] in self._done:
                continue
            _, t, _ = self.since[a[1]]
            # a settled path needs only the second scan (the loop keeps MIN_GAP)
            due.append(mono + self.interval if a[1] in ready_paths else mono if settled(a[1]) else max(t + self.quiet, mono))
        if deferred:
            due.append(mono + self.interval)
        self.next_due = min(due) if due else None
        if approve is not None and not any(a[1] in allowed and a[1] not in self._done and a[1] not in self.report for a in acts):
            # (a path reported instead of synced, a diverged ref, is not waited for)
            self._unpause()
            self.window = {"host": {}, "vm": {}}
        for k in gone:
            for p in gone[k]:
                if p not in allowed:
                    self.window[k][p] = now
        if done or base_changed:
            self._save_base()
        if not self.dirty:
            self.last_sync = time.time()
        self._write_status()

    # -- git-aware (options.git = aware, Issue #25; the kinds are core.git_class's)

    def _git_view(self, vm, host):
        """Both sides' lists without what stays local, and what the rules below need: each path's
        class, the git directories with a lock held on either side, and those removed on one side
        (their HEAD was synced and is gone there): {root: side it went from}."""
        cls = {}
        for p in set(vm) | set(host) | set(self.base):
            g = core.git_class(p)
            types = {r[0] for r in (vm.get(p), host.get(p)) if r is not None}
            if g and g[0] == "meta" and types - {"d"}:
                c = p.split("/")
                if not (c[-1] == "shallow" or len(c) >= 3 and c[-3] == "worktrees" and c[-1] in ("gitdir", "commondir")):
                    g = ("local", g[1], g[2])  # only directories on the way: no file of git's crosses
            elif not g and core.fold(p.rsplit("/", 1)[-1]) == ".git" and types - {"d"}:
                g = ("gitfile", p, p)
            if g:
                cls[p] = g
        locked = {g[2] for p, g in cls.items() if g[0] == "local" and p.endswith(".lock")}
        removed = {}
        for p, g in cls.items():
            if g[0] == "gitfile":
                continue
            # by its HEAD, or by the git directory itself (one removed before its HEAD got across)
            for k in ((p, g[1] + "/HEAD"), (g[1], g[1])):
                if k[0] == k[1] and k[0] in self.base:
                    if k[0] not in vm and k[0] in host:
                        removed[g[1]] = "vm"
                    elif k[0] not in host and k[0] in vm:
                        removed[g[1]] = "host"
        # a removed git directory goes whole: what is local in it goes too (into history / trash)
        local = {}
        for side, lst in (("vm", vm), ("host", host)):
            for p, r in lst.items():
                g = cls.get(p)
                if g and g[0] == "local" and self._git_gone(p, {"removed": removed}) and \
                        removed.get(self._git_root_of(p, removed)) != side:
                    local[p] = (side, core.key_of(r))
        keep = lambda lst: {p: r for p, r in lst.items() if cls.get(p, ("",))[0] != "local"}
        return {"cls": cls, "locked": locked, "removed": removed, "local_gone": local,
                "vm": keep(vm), "host": keep(host), "vm_raw": vm, "host_raw": host}

    @staticmethod
    def _git_root_of(p, removed):
        for r in removed:
            if p.startswith(r + "/"):
                return r
        return None

    @classmethod
    def _git_gone(cls, p, gv):
        return cls._git_root_of(p, gv["removed"]) is not None

    def _git_order(self, acts, gv):
        """Refs wait until every object of their repository is across and no lock is held on either
        side (a ref never names an object the other side lacks, and never moves under git); a pack's
        .idx waits for its .pack; a removed git directory's local files go too.
        Returns (acts, how many wait)."""
        cls = gv["cls"]
        objs = {cls[p][2] for p in [a[1] for a in acts] + list(self.report) if p in cls and cls[p][0] == "object"}
        paths = {a[1] for a in acts}
        out, wait = [], 0
        packed = {}  # (side, git dir): the ref names in its packed-refs
        for a in acts:
            p = a[1]
            g = cls.get(p)
            if g and not self._git_gone(p, gv):
                isfile = any(x is not None and x[0] == "f" for x in a[2:4])
                if a[0] != "conflict" and a[2] is not None and a[2][0] == "f" and \
                        (g[0] in ("gitfile", "ref") or g[0] == "meta" and p.rsplit("/", 1)[-1] in ("gitdir", "commondir")):
                    why = self._git_pointer_problem(a[0], p, g, a[2][1])
                    if why == "changed":
                        continue  # read again at the next scan
                    if why:
                        self._note(p, why)
                        continue
                if a[0] == "host" and g[0] == "ref" and a[2] is None and a[3] is not None and a[3][0] == "f" and \
                        p != g[1] + "/HEAD":
                    # a loose ref gone in the VM: deleted, or only packed there (a gc since its guest
                    # agent last made it loose again)
                    other = "vm"
                    gd = core.git_common(p)
                    k = (other, gd)
                    if k not in packed:
                        packed[k] = self._packed_names(other, gd + "/packed-refs")
                    if p[len(gd) + 1:] in packed[k]:
                        continue
                if a[0] == "vm" and g[0] == "ref" and a[3] is None and self.base.get(p) is not None and \
                        p != g[1] + "/HEAD" and self._vm_packed_has(p, gv) and self._try(("loose-again", p)):
                    # gone in the VM only because a gc packed it there: the packed value may be a
                    # commit of the VM's own; its guest agent makes it loose again at the next scan
                    wait += 1
                    continue
                if g[0] in ("ref", "packed") and isfile and (g[2] in gv["locked"] or g[2] in objs):
                    wait += 1
                    continue
                if a[2] is None and a[3] is not None and a[3][0] == "d" and "/refs/" in p + "/" and \
                        any(q.startswith(p + "/") and q not in paths for q in gv[a[0] + "_raw"]):
                    continue  # a refs/ directory emptied by a pack-refs there, a kept loose ref in it here
                if g[0] == "object" and p.endswith(".idx") and p[:-4] + ".pack" in paths:
                    wait += 1
                    continue
            out.append(a)
        for p, (side, k) in sorted(gv["local_gone"].items()):
            out.append((side, p, None, k))
        return out, wait

    def _git_pointer_problem(self, dst, p, g, sha):
        """Why a file that points git somewhere may not cross (None: it may; "changed": not what
        the scan saw): a ref must hold a commit id or "ref: refs/..."; a worktree's commondir must
        be "../..", its gitdir a .git file in the folder; a .git file must point to a git directory
        in the folder (else git there would read a config the other side wrote)."""
        src = "vm" if dst == "host" else "host"
        b = self._vm_read(p) if src == "vm" else self._host_read(p)
        if b is not None and hashlib.sha256(b).hexdigest() != sha:
            return "changed"
        try:
            v = b.decode("utf-8").strip() if b is not None else None
        except UnicodeDecodeError:
            v = None
        if v is None:
            return "changed" if b is None and g[0] == "ref" else "git-pointer-unreadable"  # a ref gone meanwhile
        if g[0] == "ref":
            ok = "\n" not in v and (core._hex(v, (40, 64)) or v.startswith("ref: refs/") and not core.path_problem(v[5:]))
            return None if ok else "git-ref-not-a-ref"
        name = p.rsplit("/", 1)[-1]
        if name == "commondir":
            return None if v == "../.." else "git-pointer-outside"
        vm_root = self.vm.rstrip("/") + "/"
        if name == "gitdir":
            ok = v.startswith(vm_root) and v.endswith("/.git") and posixpath.normpath(v) == v
            return None if ok else "git-pointer-outside"
        if not v.startswith("gitdir:"):
            return "git-pointer-outside"
        t = v[7:].strip()
        if t.startswith("/"):
            rel = t[len(vm_root):] if t.startswith(vm_root) else None
        else:
            rel = posixpath.normpath(posixpath.join(posixpath.dirname(p), t))
        if not rel or rel.startswith("../") or rel == ".." or posixpath.normpath(rel) != rel or core.path_problem(rel):
            return "git-pointer-outside"
        h = core.git_class(rel + "/HEAD")
        return None if h and h[1] == rel else "git-pointer-outside"

    def _try(self, key, limit=20):
        """True for the first `limit` passes that ask for key (a wait that must not last forever)."""
        n = self._ff_tries.get(key, 0) + 1
        self._ff_tries[key] = n
        return n <= limit

    def _vm_packed_has(self, p, gv):
        gd = core.git_common(p)
        if gd + "/packed-refs" not in gv["vm_raw"]:
            return False
        names = gv.setdefault("vm_packed", {})
        if gd not in names:
            names[gd] = self._packed_names("vm", gd + "/packed-refs")
        return p[len(gd) + 1:] in names[gd]

    def _git_packed_only(self, p, gv):
        """A loose ref gone on both sides since base: in the VM it may only be packed (a gc there)."""
        g = gv["cls"].get(p)
        if not g or g[0] != "ref" or p == g[1] + "/HEAD" or self._git_gone(p, gv):
            return False
        gd = core.git_common(p)
        if gd + "/packed-refs" not in gv["vm_raw"] or gd + "/HEAD" not in gv["vm_raw"]:
            return False  # no packed-refs, or a repository on its way out
        if not self._vm_packed_has(p, gv):
            return False
        if not self._try(("packed-only", p)):  # a delete the guest agent keeps refusing
            self._note(p, "git-ref-packed-delete-failed")
            return False
        return True

    def _packed_names(self, side, p):
        """The ref names in one side's packed-refs (a set; empty when there is none)."""
        b = self._vm_read(p, 64 << 20) if side == "vm" else self._host_read(p, 64 << 20)
        out = set()
        for line in (b or b"").decode("utf-8", "replace").splitlines():
            parts = line.split(" ", 1)
            if len(parts) == 2 and not line.startswith(("#", "^")):
                out.add(parts[1].strip())
        return out

    def _vm_read(self, p, limit=4096):
        self.link.send({"op": "get", "root": self.vm, "paths": [p]})
        m = self.link.recv()
        data = None
        if "err" not in m:
            n = m.get("size")
            if m.get("path") != p or not isinstance(n, int) or n < 0 or n > self.max_file:
                raise core.ProtoError("get %r: size %r" % (p, n))
            if n <= limit:
                data = b"".join(self.link.stream(n))
            else:
                for _ in self.link.stream(n):  # too big for what it is: read off, not kept
                    pass
        if not self.link.recv().get("end"):
            raise core.ProtoError("get: no end")
        return data

    def _host_read(self, p, limit=4096):
        try:
            fd, st = self.tree.open_read(p)
        except OSError:
            return None
        try:
            return os.read(fd, limit + 1) if st.st_size <= limit else None
        finally:
            os.close(fd)

    def _git_resolve(self, ready, acts, gv):
        """A ref both sides moved: a fast-forward wins (the guest agent asks git whether one commit
        is the other's ancestor); otherwise nothing is overwritten: the VM gets the host's commit as
        refs/sync-conflict/<ref> (git keeps its objects; the person can merge it), and the status
        lists it. A loose ref's deletion waits while packed-refs is still on its way.
        Returns (ready, a correction of the pending count)."""
        cls = gv["cls"]
        out, wait = [], 0
        packing = {cls[a[1]][2] for a in acts if a[1] in cls and cls[a[1]][0] == "packed" and a not in ready}
        diverged = []
        for a in ready:
            side, p, V, H = a
            g = cls.get(p)
            if not g or g[0] != "ref" or self._git_gone(p, gv):
                out.append(a)
                continue
            if side != "conflict":
                if a[2] is None and g[2] in packing:
                    continue  # still in acts: pending counts it
                out.append(a)
                continue
            key = (p, V, H)
            r = self._ff[key] if key in self._ff else self._fast_forward(p, V, H)
            if r == "unknown":
                if self._try(key):
                    continue  # still in acts: pending counts it
                r = None  # git cannot tell: reported as diverged
            self._ff[key] = r
            if r is not None:
                out.append(r)
                continue
            wait -= 1  # in acts, but nothing to do until a side moves it again
            diverged.append(p)
            self._note(p, "git-ref-diverged")
            vb, hb = self._vm_read(p), self._host_read(p)
            if vb and hb and core._hex(vb.strip().decode("ascii", "replace"), (40, 64)) and \
                    core._hex(hb.strip().decode("ascii", "replace"), (40, 64)):
                rel = p[len(g[1]) + 1:]
                rel = rel[5:] if rel.startswith("refs/") else rel
                if g[1] != core.git_common(p):
                    rel = g[1][len(core.git_common(p)) + 1:] + "/" + rel  # worktrees/<id>/HEAD
                dst = core.git_common(p) + "/refs/sync-conflict/" + rel
                cur = core.key_of(gv["vm_raw"].get(dst))
                if cur != H:
                    self._src[dst] = p
                    out.append(("vm", dst, H, cur))
                    wait += 1  # not in acts; done counts it
        self.git_diverged = diverged[:50]
        if len(self._ff) > 10000:
            self._ff, self._ff_tries = {}, {}
        return out, wait

    def _fast_forward(self, p, V, H):
        """("host", p, V, H) when the VM's commit descends from the host's, ("vm", p, H, V) for the
        reverse, else None (diverged, or not a commit: a symbolic HEAD, packed-refs)."""
        vb, hb = self._vm_read(p), self._host_read(p)
        if not vb or not hb:
            return None
        v, h = vb.strip().decode("ascii", "replace"), hb.strip().decode("ascii", "replace")
        if not (core._hex(v, (40, 64)) and core._hex(h, (40, 64))):
            return None
        g = core.git_common(p)
        for a, b, act in ((h, v, ("host", p, V, H)), (v, h, ("vm", p, H, V))):
            self.link.send({"op": "git-ancestor", "root": self.vm, "gitdir": g, "a": a, "b": b})
            r = self.link.recv().get("r")
            if r not in ("yes", "no", "unknown"):
                raise core.ProtoError("git-ancestor: %r" % (r,))
            if r == "yes":
                return act
            if r == "unknown":
                return "unknown"  # an object not there yet, or git failed: asked again next pass
        return None

    @staticmethod
    def _destructive(acts):
        """{side: paths} whose file on that side would be deleted or replaced"""
        n = {"host": set(), "vm": set()}
        for side, p, new, old in acts:
            if side != "conflict" and old is not None and old[0] == "f" and new != old:
                n[side].add(p)
        return n

    def _unpause(self):
        self.paused = None
        for f in ("paused.json", "approve"):
            try:
                os.unlink(os.path.join(self.state, f))
            except FileNotFoundError:
                pass

    def _approval(self):
        """The approval for the current pause, or None (a stale one is removed)."""
        f = os.path.join(self.state, "approve")
        a = read_json(f, None)
        if a is None:
            return None
        if not (self.paused and isinstance(a, dict) and a.get("since") == self.paused.get("since")
                and a.get("mode") in ("apply", "restore")):
            try:
                os.unlink(f)
            except OSError:
                pass
            return None
        return {"mode": a["mode"]}

    def _set_base(self, p, k):
        if k is None:
            self.base.pop(p, None)
        else:
            self.base[p] = k

    def _save_base(self):
        write_json(os.path.join(self.state, "base.json"), self.base)

    # -- applying

    def _apply(self, acts):
        """Returns (how many acts completed, deletes/rewrites done per side). Order: directories and files that appear (parents
        first), then file deletions, then directories that go (children first)."""
        first, files_out, dirs_out = [], [], []
        for a in acts:
            side, p, new, old = a
            if old is not None and old[0] == "d" and (new is None or new[0] != "d"):
                dirs_out.append(a)
            elif new is None:
                files_out.append(a)
            else:
                first.append(a)
        done = 0
        self.gone = {"host": set(), "vm": set()}  # paths deleted / replaced (into history or trash)
        self._done = set()
        gets, puts = [], []
        for a in first:
            side, p, new, old = a
            if new[0] == "d":
                done += self._did(a, self._do(a))
            elif side == "vm":
                puts.append(a)
            else:
                gets.append(a)
        done += self._fetch(gets)
        done += self._put(puts)
        for a in files_out:
            done += self._did(a, self._do(a))
        for a in sorted(dirs_out, key=lambda a: a[1], reverse=True):
            done += self._did(a, self._do(a))
        return done, self.gone


    def _did(self, a, n):
        if n:
            self._done.add(a[1])
        return n

    def _do(self, a):
        side, p, new, old = a
        if side == "vm":
            self.unacked[p] = new
        n = self._do_one(a)  # a LinkError leaves the entry: its answer was lost
        self.unacked.pop(p, None)
        return n

    def _do_one(self, a):
        side, p, new, old = a
        try:
            if side == "host":
                if old is not None and old[0] == "f":
                    self.tree.delete(p, old, self.hist)
                    self.gone["host"].add(p)
                elif old is not None and old[0] == "d" and not self.tree.rmdir(p, self.hist):
                    return 0
                if new is not None and new[0] == "d":
                    self.tree.mkdir(p)
                elif new is not None:
                    return self._fetch([("host", p, new, None)])
                self._set_base(p, new)
                return 1
            # to the VM
            if old is not None and old[0] == "d" and (new is None or new[0] != "d"):
                if self._vm({"op": "rmdir", "path": p}) != "ok":
                    return 0
                old = None
                if new is None:
                    self._set_base(p, None)
                    return 1
            if new is None:
                m = {"op": "delete", "path": p, "expect": list(old)}
                g = core.git_class(p) if self.git == "aware" else None
                if g and g[0] == "ref" and old[0] == "f":
                    m["git"] = True  # git update-ref -d there: also out of its packed-refs
                if self._vm(m) != "ok":
                    return 0
                self.gone["vm"].add(p)
            elif new[0] == "d":
                if self._vm({"op": "mkdir", "path": p}) != "ok":
                    return 0
            else:
                return self._put([("vm", p, new, old)])
            self._set_base(p, new)
            return 1
        except core.Changed as e:
            log("%s: %s %r: retry later (%s)" % (self.name, side, p, e))
        except OSError as e:
            self._note(p, "host-error: %s" % e)
        return 0

    def _vm(self, m, chunks=(), size=0):
        m["root"] = self.vm
        self.link.send(m, chunks, size)
        r = self.link.recv().get("r")
        if r != "ok":
            log("%s: vm %s %r: %s" % (self.name, m["op"], m.get("path"), r))
        return r

    def _put(self, acts):
        """host -> VM file writes, sent in batches (128 files / 64 MiB) of one "puts" each: the
        files' bytes follow the request back to back and the agent answers once, after reading them
        all, so neither side ever waits for the other to read. A file is sent at the size and sha256
        its scan saw (it is read again here: a file that changed since fails the agent's check and
        is retried)."""
        done = 0
        i = 0
        while i < len(acts):
            batch, size = [], 0
            while i < len(acts) and len(batch) < 128 and size < (64 << 20):
                n = self.prev_host[self._src.get(acts[i][1], acts[i][1])][1]
                batch.append((acts[i], n))
                size += n
                i += 1
            files = [{"path": p, "size": n, "sha": new[1], "exec": new[2], "expect": list(old) if old else None}
                     for (side, p, new, old), n in batch]
            if self.git == "aware":
                for f in files:
                    g = core.git_class(f["path"])
                    if g and (g[0] in ("ref", "packed") or f["path"] in self._src):
                        f["git"] = True  # written under git's lock, then the indexes follow HEAD

            def chunks(batch=batch):
                for (side, p, new, old), n in batch:
                    try:
                        fd, _ = self.tree.open_read(self._src.get(p, p))
                    except OSError as e:
                        log("%s: vm put %r: %s (sent as zeros: the agent refuses it)" % (self.name, p, e))
                        fd = os.open(os.devnull, os.O_RDONLY)
                    for c in core.Tree.chunks(fd, n):  # exactly n bytes, whatever the file holds now
                        yield c

            for (side, p, new, old), n in batch:
                self.unacked[p] = new
            try:
                self.link.send({"op": "puts", "root": self.vm, "files": files}, chunks(), size)
                res = self.link.recv().get("results")
            except core.LinkError as e:
                raise core.LinkError("puts: %s" % e)
            for (side, p, new, old), n in batch:
                self.unacked.pop(p, None)
            if not (isinstance(res, list) and len(res) == len(batch) and all(r in ("ok", "changed", "error") for r in res)):
                raise core.ProtoError("puts: bad reply")
            for ((side, p, new, old), n), r in zip(batch, res):
                if r != "ok":
                    log("%s: vm put %r: %s" % (self.name, p, r))
                    continue
                self._set_base(p, new)
                self._done.add(p)
                done += 1
                if old is not None:
                    self.gone["vm"].add(p)
        return done

    def _fetch(self, acts):
        """VM -> host file writes (and conflicts), fetched in batches over one get each."""
        dirs = set()  # written to: fsynced once per batch, before base.json says so
        try:
            return self._fetch_batches(acts, dirs)
        finally:
            # also when the link broke mid-batch: base (saved later) already has those files
            try:
                self.tree.fsync_dirs(dirs)
            except OSError as e:
                log("%s: fsync of the written directories: %s" % (self.name, e))
                raise

    def _fetch_batches(self, acts, dirs):
        done = 0
        i = 0
        while i < len(acts):
            batch, size = [], 0
            while i < len(acts) and len(batch) < 128 and size < (64 << 20):
                batch.append(acts[i])
                size += self.vm_list.get(acts[i][1], [0, 0])[1]
                i += 1
            ready = []
            for a in batch:
                side, p, new, old = a
                if side == "conflict":
                    try:
                        cp = self.tree.rename_conflict(p, old, "host")
                        self.conflicts = (self.conflicts + [[p, cp, time.time()]])[-50:]
                        log("%s: conflict %r: the host's version is now %r" % (self.name, p, cp))
                        a = ("host", p, new, None)
                    except core.Changed as e:
                        log("%s: conflict %r: retry later (%s)" % (self.name, p, e))
                        continue
                    except OSError as e:
                        self._note(p, "host-error: %s" % e)
                        continue
                ready.append(a)
            if not ready:
                continue
            self.link.send({"op": "get", "root": self.vm, "paths": [a[1] for a in ready]})
            for side, p, new, old in ready:
                m = self.link.recv()
                if m.get("path") != p:
                    raise core.ProtoError("get: expected %r, got %r" % (p, m.get("path")))
                if "err" in m:
                    log("%s: get %r: %s" % (self.name, p, m["err"]))
                    continue
                n = m.get("size")
                if not isinstance(n, int) or n < 0 or n > self.max_file:
                    raise core.ProtoError("get %r: size %r" % (p, n))
                want = self.vm_list[p][1]
                try:
                    if n != want:
                        for _ in self.link.stream(n):
                            pass
                        raise core.Changed("size %d, the scan said %d" % (n, want))
                    self.tree.write(p, self.link.stream(n), n, new[1], new[2], old, self.hist, dirs)
                    self._set_base(p, new)
                    self._done.add(p)
                    done += 1
                    if old is not None:
                        self.gone["host"].add(p)
                except core.Changed as e:
                    log("%s: host %r: retry later (%s)" % (self.name, p, e))
                except OSError as e:
                    self._note(p, "host-error: %s" % e)
            if not self.link.recv().get("end"):
                raise core.ProtoError("get: no end")
            self.tree.fsync_dirs(dirs)
        return done

    def status(self):
        return {"driver": self.NAME, "direction": self.direction, "vm": self.vm, "host": self.folder["host"],
                "connected": self.link is not None, "paused": self.paused, "pending": self.pending,
                "last_sync": self.last_sync, "conflicts": self.conflicts,
                "skipped": dict(sorted(self.report.items())[:500]), "files": len(self.base), "watch": self.watching,
                "git": self.git, "git_diverged": self.git_diverged, "pending_paths": self.pending_paths}

    def _write_status(self):
        s = self.status()
        if s != self.last_status:
            write_json(os.path.join(self.state, "status.json"), s)
            self.last_status = s


DRIVERS = {"sync": Sync, "virtiofs": Virtiofs}


# ---- config ---------------------------------------------------------------------------------------

def norm(p):
    return unicodedata.normalize("NFC", os.path.realpath(os.path.expanduser(p))).casefold().rstrip("/") + "/"


def load(config, state, opts):
    """The drivers, or ValueError for a config that must be refused."""
    with open(config) as f:
        cfg = json.load(f)
    folders = cfg.get("folders")
    if not isinstance(folders, list) or not folders:
        raise ValueError("no folders")
    seen = set()
    for i, fo in enumerate(folders):
        fo.setdefault("name", "f%d" % i)
        if not re.match(r"^[a-z0-9][a-z0-9-]{0,40}$", fo["name"]) or fo["name"] in seen:
            raise ValueError("bad or repeated folder name %r" % fo["name"])
        seen.add(fo["name"])
        if fo.get("driver") not in DRIVERS:
            raise ValueError("%s: driver must be one of %s" % (fo["name"], ", ".join(DRIVERS)))
        fo["host"] = os.path.abspath(os.path.expanduser(fo["host"]))
        if not str(fo.get("vm", "")).startswith("/") or not fo["vm"].strip("/"):
            raise ValueError("%s: vm must be an absolute path below /" % fo["name"])
        fo["vm"] = "/" + fo["vm"].strip("/")
    st = norm(state)
    for a in folders:
        ha = norm(a["host"])
        if ha.startswith(st) or st.startswith(ha):
            raise ValueError("%s: the host folder and the state dir overlap" % a["name"])
        for b in folders:
            if a is b:
                continue
            hb = norm(b["host"])
            if ha.startswith(hb) or hb.startswith(ha):
                raise ValueError("host folders overlap: %s (%s) and %s (%s)" % (a["name"], a["host"], b["name"], b["host"]))
            if a["vm"] == b["vm"]:
                raise ValueError("two folders for the same VM path %s" % a["vm"])
    # nested VM paths: the inner pair wins, the outer one leaves that subtree alone
    for a in folders:
        a["_inner"] = sorted(b["vm"][len(a["vm"]) + 1:] for b in folders
                             if b["vm"].startswith(a["vm"].rstrip("/") + "/"))
    return [DRIVERS[fo["driver"]](fo, os.path.join(state, fo["name"]), opts) for fo in folders]


# ---- the link to the VM ---------------------------------------------------------------------------

def connect(spec, timeout):
    """unix:PATH (vfkit's vsock socket) or cmd:COMMAND (its stdin/stdout, e.g. a test stand-in)."""
    if spec.startswith("unix:"):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(timeout)
        s.connect(spec[5:])
        s.settimeout(None)
        return core.Conn(s.fileno(), s.fileno(), timeout), (lambda: s.close())
    if spec.startswith("cmd:"):
        a, b = socket.socketpair()
        p = subprocess.Popen(shlex.split(spec[4:]), stdin=b, stdout=b, start_new_session=True)
        b.close()

        def close():
            a.close()
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except OSError:
                pass
            p.wait()

        return core.Conn(a.fileno(), a.fileno(), timeout), close
    raise ValueError("--connect must be unix:PATH or cmd:COMMAND")


# ---- change notifications on the host ---------------------------------------------------------------

class FSEvents:
    """macOS change notifications for the host folders, through ctypes (standard library only): one
    FSEvents stream with per-file events, delivered on a dispatch queue; its callback only writes a
    byte to a pipe the main loop waits on. A hint to scan now, never a list of what to do: every
    decision comes from the scan, as with polling."""

    UTF8 = 0x08000100
    SINCE_NOW = 0xFFFFFFFFFFFFFFFF
    # kFSEventStreamCreateFlagNoDefer | IgnoreSelf (this process's own writes) | FileEvents
    FLAGS = 0x2 | 0x8 | 0x10
    LATENCY = 0.05

    def __init__(self, paths):
        import ctypes
        c = ctypes
        cf = c.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
        cs = c.CDLL("/System/Library/Frameworks/CoreServices.framework/CoreServices")
        libsys = c.CDLL("/usr/lib/libSystem.B.dylib")
        self.fd, self.w = os.pipe()
        os.set_blocking(self.fd, False)
        os.set_blocking(self.w, False)
        cb_t = c.CFUNCTYPE(None, c.c_void_p, c.c_void_p, c.c_size_t, c.c_void_p, c.c_void_p, c.c_void_p)

        def cb(*_):
            try:
                os.write(self.w, b"x")
            except OSError:
                pass  # the pipe is full: a wake-up is already waiting

        self._cb = cb_t(cb)  # kept: the stream calls it for as long as this process runs
        cf.CFStringCreateWithCString.restype = c.c_void_p
        cf.CFStringCreateWithCString.argtypes = [c.c_void_p, c.c_char_p, c.c_uint32]
        cf.CFArrayCreate.restype = c.c_void_p
        cf.CFArrayCreate.argtypes = [c.c_void_p, c.POINTER(c.c_void_p), c.c_long, c.c_void_p]
        cs.FSEventStreamCreate.restype = c.c_void_p
        cs.FSEventStreamCreate.argtypes = [c.c_void_p, cb_t, c.c_void_p, c.c_void_p, c.c_uint64, c.c_double, c.c_uint32]
        cs.FSEventStreamSetDispatchQueue.restype = None
        cs.FSEventStreamSetDispatchQueue.argtypes = [c.c_void_p, c.c_void_p]
        cs.FSEventStreamStart.restype = c.c_ubyte
        cs.FSEventStreamStart.argtypes = [c.c_void_p]
        for f in ("FSEventStreamStop", "FSEventStreamInvalidate", "FSEventStreamRelease"):
            getattr(cs, f).restype = None
            getattr(cs, f).argtypes = [c.c_void_p]
        self.cs = cs
        libsys.dispatch_queue_create.restype = c.c_void_p
        libsys.dispatch_queue_create.argtypes = [c.c_char_p, c.c_void_p]
        strs = [cf.CFStringCreateWithCString(None, os.path.realpath(p).encode("utf-8"), self.UTF8) for p in paths]
        if not all(strs):
            raise OSError("CFStringCreateWithCString failed")
        arr = cf.CFArrayCreate(None, (c.c_void_p * len(strs))(*strs), len(strs),
                               c.addressof(c.c_void_p.in_dll(cf, "kCFTypeArrayCallBacks")))
        if not arr:
            raise OSError("CFArrayCreate failed")
        stream = cs.FSEventStreamCreate(None, self._cb, None, arr, self.SINCE_NOW, self.LATENCY, self.FLAGS)
        if not stream:
            raise OSError("FSEventStreamCreate failed")
        queue = libsys.dispatch_queue_create(b"sekimore.sync.fsevents", None)
        if not queue:
            raise OSError("dispatch_queue_create failed")
        cs.FSEventStreamSetDispatchQueue(stream, queue)
        self.stream = stream
        if not cs.FSEventStreamStart(stream):
            self.close()
            raise OSError("FSEventStreamStart failed")
        self.ok = True

    def close(self):
        """Stop the callbacks before the interpreter goes away."""
        if self.stream:
            self.cs.FSEventStreamStop(self.stream)
            self.cs.FSEventStreamInvalidate(self.stream)
            self.cs.FSEventStreamRelease(self.stream)
            self.stream = None

    def drain(self):
        hit = False
        while True:
            try:
                b = os.read(self.fd, 4096)
            except BlockingIOError:
                return hit
            if not b:
                return hit
            hit = True


def host_watcher(drivers, mode="auto"):
    """(watcher, kind): FSEvents on macOS, inotify on Linux, or (None, "poll") (also with mode
    "poll", or when the notifier cannot start: any error from ctypes means poll, never a stop)."""
    if mode == "poll":
        return None, "poll"
    try:
        if sys.platform == "darwin":
            return FSEvents([d.folder["host"] for d in drivers]), "fsevents"
        # only names every folder leaves out are ignored (a folder that syncs .git hears it)
        w = core.watcher(tuple(set.intersection(*(set(getattr(d, "names", core.DEFAULT_EXCLUDE)) for d in drivers))) if drivers else core.DEFAULT_EXCLUDE)
        if w is not None:
            return w, "inotify"
    except Exception as e:  # ctypes.ArgumentError, a missing symbol...: poll instead
        log("change notifications unavailable, polling: %s: %s" % (type(e).__name__, e))
    return None, "poll"


MIN_GAP = 0.1  # seconds between two scans at least, however often a side says it changed


def wait_change(conn, hw, until, wake, io_timeout):
    """Until monotonic time until, or a change on either side: the agent is asked to wait (it answers
    on a change, at the timeout, or when the next request arrives), the host's watcher and the signal
    pipe are watched meanwhile. Returns the agent's "watching" (False when it cannot notify), or None
    when the host's notifier already holds a change (read during the last scan): no wait then."""
    if hw is not None and hw.drain():
        return None
    left = max(0.0, until - time.monotonic())
    conn.send({"op": "wait", "timeout": round(left, 3)})
    limit = time.monotonic() + left + io_timeout
    extra = [wake] + ([hw.fd] if hw is not None else [])
    while True:
        ready, fds = core.readable(conn, extra, max(0.0, limit - time.monotonic()))
        if ready:
            break
        if not fds:
            raise core.LinkError("no answer to wait for %.1fs" % (left + io_timeout))
        if wake in fds or hw.drain():
            if wake in fds:
                try:
                    os.read(wake, 512)
                except OSError:
                    pass
            # end the agent's wait: it answers it first, then this hello
            conn.send({"op": "hello", "v": core.PROTO})
            try:
                m = check_wait(conn.recv())
            except core.LinkError as e:
                raise core.LinkError("no answer to wait: %s" % e)
            if conn.recv().get("v") != core.PROTO:
                raise core.ProtoError("hello: bad reply")
            return m["watching"]
    return check_wait(conn.recv())["watching"]


def check_wait(m):
    if not (isinstance(m.get("changed"), bool) and isinstance(m.get("watching"), bool)):
        raise core.ProtoError("wait: bad reply")
    return m


def run(a):
    if min(a.interval, a.poll, a.interval if a.quiet is None else a.quiet) < MIN_GAP:
        log("refused: --interval, --poll and --quiet must be at least %.1fs" % MIN_GAP)
        return 2
    opts = {"max_file": a.max_file_mb << 20, "mass": a.mass, "fsync": not a.no_fsync,
            "interval": a.interval, "quiet": a.interval if a.quiet is None else a.quiet}
    try:
        drivers = load(a.config, a.state, opts)
        for d in drivers:
            d.prepare()
    except (ValueError, NotImplementedError, OSError) as e:
        log("refused: %s" % e)
        return 2
    write_json(os.path.join(a.state, "drivers.json"),
               {d.name: dict(d.PROPS, driver=d.NAME, guest=d.guest()) for d in drivers})
    stop = []
    signal.signal(signal.SIGTERM, lambda *_: stop.append(1))
    wake, wake_w = os.pipe()  # a signal ends a wait at once
    os.set_blocking(wake, False)
    os.set_blocking(wake_w, False)
    signal.set_wakeup_fd(wake_w)
    hw, kind = host_watcher(drivers, a.watch)
    try:
        return loop(a, drivers, hw, kind, opts, stop, wake)
    finally:
        if hw is not None:
            hw.close()


def loop(a, drivers, hw, kind, opts, stop, wake):
    log("host change notifications: %s; poll every %.1fs (%.1fs while both sides notify), quiet %.1fs" % (
        kind, a.interval, a.poll, opts["quiet"]))
    cycles = 0
    while not stop:
        close = None
        try:
            conn, close = connect(a.connect, a.io_timeout)
            conn.send({"op": "hello", "v": core.PROTO})
            if conn.recv().get("v") != core.PROTO:
                raise core.ProtoError("agent speaks another protocol")
            log("connected")
            for d in drivers:
                d.start(conn)
            vm_watch = False
            while not stop:
                for d in drivers:
                    d.watching = {"host": kind, "vm": "inotify" if vm_watch else "poll"}
                    d.step(hw)
                cycles += 1
                if a.once and (cycles >= a.max_cycles or (cycles > 1 and not any(d.dirty for d in drivers))):
                    return 0 if not any(d.dirty for d in drivers) else 4
                now = time.monotonic()
                # scanning at most half the time, however often a side says it changed (the time
                # spent moving files does not count)
                gap = max(MIN_GAP, sum(d.scan_time for d in drivers))
                # without a notifier on both sides, poll every --interval; with them, only as a
                # fallback (a missed event) every --poll
                until = now + (a.poll if hw is not None and hw.ok and vm_watch else a.interval)
                for d in drivers:
                    if d.next_due is not None:
                        until = min(until, d.next_due)
                w = wait_change(conn, hw, max(until, now + gap), wake, a.io_timeout)
                if w is not None:
                    vm_watch = w
                time.sleep(max(0.0, now + gap - time.monotonic()))
        except (OSError, core.LinkError, core.ProtoError) as e:
            log("link: %s: %s" % (type(e).__name__, e))
            for d in drivers:
                d.stop()
                d._write_status()
            if a.once:
                return 3
            time.sleep(a.retry)
        finally:
            if close:
                close()
    return 0


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    r = sub.add_parser("run")
    c = sub.add_parser("check")
    for p in (r, c):
        p.add_argument("--config", required=True)
        p.add_argument("--state", required=True)
    r.add_argument("--connect", required=True)
    r.add_argument("--interval", type=float, default=1.0,
                   help="seconds between scans when a side has no change notifications")
    r.add_argument("--poll", type=float, default=10.0,
                   help="seconds between scans while both sides notify (a fallback for a missed event)")
    r.add_argument("--watch", choices=("auto", "poll"), default="auto",
                   help="host change notifications: auto (FSEvents / inotify) or poll (none)")
    r.add_argument("--quiet", type=float, default=None,
                   help="seconds a change must look the same before it is synced (default: --interval)")
    r.add_argument("--io-timeout", type=float, default=20.0)
    r.add_argument("--retry", type=float, default=2.0)
    r.add_argument("--mass", type=int, default=200, help="deletes or rewrites on one side that pause the folder")
    r.add_argument("--max-file-mb", type=int, default=2048)
    r.add_argument("--no-fsync", action="store_true")
    r.add_argument("--once", action="store_true", help="exit once in sync (0), not (4), or on a link error (3)")
    r.add_argument("--max-cycles", type=int, default=10)
    s = sub.add_parser("status")
    s.add_argument("--state", required=True)
    ap_ = sub.add_parser("approve")
    ap_.add_argument("--state", required=True)
    ap_.add_argument("--folder", required=True)
    ap_.add_argument("--restore", action="store_true", help="put deleted files back instead of deleting them")
    sub.add_parser("drivers")
    a = ap.parse_args()
    if a.cmd == "run":
        sys.exit(run(a))
    if a.cmd == "check":
        try:
            for d in load(a.config, a.state, {}):
                print("%s: %s %s -> %s %s" % (d.name, d.NAME, d.folder["vm"], d.folder["host"], d.folder.get("options", {})))
        except (ValueError, OSError) as e:
            print("refused: %s" % e)
            sys.exit(2)
    elif a.cmd == "status":
        for n in sorted(os.listdir(a.state)):
            s = read_json(os.path.join(a.state, n, "status.json"), None)
            if s:
                print(n, json.dumps(s, sort_keys=True))
    elif a.cmd == "approve":
        if not re.match(r"^[a-z0-9-]+$", a.folder):
            sys.exit("bad folder name")
        paused = read_json(os.path.join(a.state, a.folder, "paused.json"), None)
        if not paused:
            sys.exit("%s is not paused: nothing to approve" % a.folder)
        # bound to this pause and its counts: a later, larger change pauses again
        write_json(os.path.join(a.state, a.folder, "approve"),
                   {"mode": "restore" if a.restore else "apply", "since": paused["since"]})
        print("%s: %s approved for %d paths (%d on the host, %d in the VM)" % (
            a.folder, "restore" if a.restore else "apply", len(paused.get("paths", [])),
            paused["deletes_or_rewrites_on_host"], paused["deletes_or_rewrites_in_vm"]))
    elif a.cmd == "drivers":
        for n, d in sorted(DRIVERS.items()):
            print(n, json.dumps(d.PROPS, sort_keys=True))
    else:
        ap.print_help()
        sys.exit(2)


if __name__ == "__main__":
    main()
