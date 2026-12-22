#!/usr/bin/env python3
"""The sync driver's shared core (Issue #14): the file tree, the wire protocol and the guest agent.

The same file runs in the VM (the agent) and is imported by the host process (folders.py). Python
3.9+, standard library only. It is a prototype in a shape the product can reimplement:

  * Tree: every file operation walks from one root directory fd with O_NOFOLLOW at each step, so a
    symlink anywhere under the root (planted by either side) is never followed, and nothing
    outside the root can be named. Writes are atomic (temp file in the same directory, fsync,
    hash check, compare-and-swap against what the caller decided on, rename); a replaced or
    deleted file is moved into a history directory, never unlinked.
  * Conn: length-prefixed JSON frames plus raw byte streams of a declared size, over any pair of
    fds (a vsock / unix socket, or a child's stdin/stdout), with a time limit on every read.
  * agent: serves one VM's folders to the host: scan (with sha256), get, puts, delete, mkdir, rmdir,
    and wait (answered on a change notification, a timeout, or the host's next request). It is
    untrusted by the host: folders.py validates everything it sends.
  * Inotify: change notifications on Linux (ctypes, no package), a hint to scan now: every decision
    still comes from a scan.

  * jail: started as root (the zone VM's guest agent), the process that serves a link jails itself
    first (G15, Issue #44): the folder owner's uid, its own namespaces with only /work, seccomp.

  sync.py agent --base /srv/work --trash /srv/sync-trash (--vsock PORT | --unix PATH | --stdio) [--timeout S]
                [--jail | --no-jail]
  sync.py manifest DIR [--exclude NAME ...]   JSON {path: [type, sha256, exec]} (the tests' oracle)
"""

import argparse
import contextlib
import ctypes
import errno
import functools
import hashlib
import json
import os
import secrets
import select
import signal
import socket
import stat
import struct
import subprocess
import sys
import threading
import time
import unicodedata

PROTO = 2
TMP_PREFIX = ".sekimore-sync-"
MAX_FRAME = 64 << 20
# deeper JSON is refused whether or not this Python's json can parse it (a protocol frame is at
# most 3 deep): later code that walks or prints a frame then never recurses on the peer's data
MAX_DEPTH = 16
CHUNK = 1 << 20
# never synced, on either side (any path component)
DEFAULT_EXCLUDE = (".git", "node_modules", ".DS_Store")
O_CLOEXEC = getattr(os, "O_CLOEXEC", 0)
O_DIR = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | O_CLOEXEC
# a file is opened without blocking (a FIFO) and without becoming the controlling terminal (a tty)
O_FILE = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | getattr(os, "O_NOCTTY", 0) | O_CLOEXEC
WIN_BAD = set('<>:"\\|?*')
WIN_RESERVED = {"CON", "PRN", "AUX", "NUL"} | {"COM%d" % i for i in range(1, 10)} | {"LPT%d" % i for i in range(1, 10)}


class ProtoError(Exception):
    """The peer broke the protocol: the host drops the connection."""


class LinkError(Exception):
    """The link to the peer timed out, closed or failed: the host drops the connection. (Not an
    OSError, so a host file error is never mistaken for it, nor it for one.)"""


class Changed(Exception):
    """The target is not what the caller decided on (compare-and-swap failed)."""


# ---- names ----------------------------------------------------------------------------------------

def name_problem(name):
    """Why a path component cannot land on a host (macOS, Windows, Linux), or None."""
    if not isinstance(name, str) or name in ("", ".", "..") or "/" in name or "\x00" in name:
        return "invalid-name"
    try:
        b = name.encode("utf-8")
    except UnicodeEncodeError:
        return "not-utf8"
    if len(b) > 255:
        return "name-too-long"
    if any(ord(c) < 32 or ord(c) == 127 for c in name):
        return "control-char"
    if any(c in WIN_BAD for c in name) or name[-1] in ". " \
            or name.split(".")[0].rstrip(" ").upper() in WIN_RESERVED:
        return "windows-name"
    return None


def path_problem(path):
    """Why a relative path ("a/b/c") cannot land on a host, or None."""
    if not isinstance(path, str) or not path or path.startswith("/"):
        return "invalid-path"
    if len(path.encode("utf-8", "surrogatepass")) > 1000:
        return "path-too-long"
    for c in path.split("/"):
        p = name_problem(c)
        if p:
            return p
    return None


# code points HFS+ ignores in names (".g\u200cit" is ".git" there)
IGNORABLE = dict.fromkeys(list(range(0x200B, 0x2010)) + list(range(0x202A, 0x202F)) + list(range(0x2060, 0x2065))
                          + list(range(0x206A, 0x2070)) + [0xFEFF])


def fold(name):
    """The key under which macOS / Windows see two names as the same file."""
    if name.isascii():
        return name.lower()
    return unicodedata.normalize("NFC", unicodedata.normalize("NFC", name.translate(IGNORABLE)).casefold())


def collisions(paths):
    """{path: "collision-case" | "collision-unicode"} for every path whose folded spelling another
    path shares (a pure function: the same answer on a case-sensitive Linux host)."""
    groups = {}
    for p in paths:
        groups.setdefault("/".join(fold(c) for c in p.split("/")), []).append(p)
    out = {}
    for g in groups.values():
        if len(g) > 1:
            nfc = {unicodedata.normalize("NFC", p) for p in g}
            why = "collision-unicode" if len(nfc) == 1 else "collision-case"
            for p in g:
                out[p] = why
    return out


@functools.lru_cache(maxsize=16)
def _folded(names):
    return frozenset(fold(n) for n in names)


def excluded_name(name, names=DEFAULT_EXCLUDE):
    """Compared folded: on a case-insensitive host ".GIT/hooks" is ".git/hooks"."""
    f = fold(name)
    return f in _folded(tuple(names)) or f.startswith(TMP_PREFIX) or f.startswith("._")


def excluded(path, names=DEFAULT_EXCLUDE, subtrees=()):
    for c in path.split("/"):
        if excluded_name(c, names):
            return True
    for s in subtrees:
        if path == s or path.startswith(s + "/"):
            return True
    return False


# ---- git directories (Issue #25, options.git = aware) -----------------------------------------------

# what a git directory holds at its top level (a submodule's name under modules/ ends before one)
GITDIR_NAMES = frozenset(("HEAD", "objects", "refs", "packed-refs", "index", "config", "hooks", "info", "logs",
                          "description", "modules", "worktrees", "branches", "FETCH_HEAD", "ORIG_HEAD",
                          "COMMIT_EDITMSG", "shallow", "commondir", "gitdir", "lfs", "MERGE_HEAD", "rebase-merge",
                          "rebase-apply", "sequencer", "AUTO_MERGE", "REBASE_HEAD", "CHERRY_PICK_HEAD"))
_HEX = frozenset("0123456789abcdef")


def _hex(s, n):
    return len(s) in n and set(s) <= _HEX


def git_class(path):
    """How the git-aware sync treats a path: None (not inside a .git directory: synced as any file),
    or (kind, root, top): root is the git directory holding it (".git", ".git/modules/<name>",
    ".git/worktrees/<id>", at any depth), top the outermost of those (".../.git"). Kinds:
      object  a loose object or a pack (.pack, .idx): immutable, copied to the side that lacks it
              (also after a gc there), never deleted (each side gc's its own), except when the
              repository itself goes
      ref     HEAD, refs/** (loose refs): synced only when the objects are and no lock is held; when
              both sides moved one, a fast-forward wins and anything else is reported, not
              overwritten; a loose ref gone on one side because it was packed there (gc) stays
      packed  packed-refs: copied only to a side that has none (a new clone); after that each side
              keeps its own (a whole-file sync of it moved refs back and let gc prune commits)
      meta    directories, a worktree's commondir and gitdir, shallow: synced as any file (the host
              syncs commondir only when it is "../..", any other meta file not at all)
      local   everything else (index, *.lock, config, hooks, logs, info, FETCH_HEAD, ORIG_HEAD, rebase
              state, temp objects, commit-graph, refs/sync-conflict/**, refs/stash): never synced,
              each side keeps its own. config and hooks never cross (at any depth): they run
              commands; nor does a submodule named like a part of a git directory (config, hooks...)
    A `.git` that is the last component is None: the directory is synced as any entry; the host
    syncs a .git file (a worktree's or submodule's) only when it points to a git directory in the
    folder."""
    comps = path.split("/")
    i = len(comps) - 2
    while i >= 0 and fold(comps[i]) != ".git":
        i -= 1
    if i < 0:
        return None
    top = "/".join(comps[:i + 1])
    root = list(comps[:i + 1])
    rest = comps[i + 1:]
    head = rest[:rest.index("refs")] if "refs" in rest else rest  # a branch may be named "config"
    if head and head[-1] in ("config", "config.worktree", "commondir") or "hooks" in head:
        if not (len(rest) == 3 and rest[0] == "worktrees" and rest[2] == "commondir"):
            return ("local", top, top)  # they run commands, or point git at another config
    while rest and rest[0] in ("modules", "worktrees"):
        if rest[0] == "worktrees":
            if len(rest) < 3:
                return ("meta", "/".join(root), top)
            root += rest[:2]
            rest = rest[2:]
            if rest in (["commondir"], ["gitdir"]):
                return ("meta", "/".join(root), top)
            break
        j = 1
        while j < len(rest) and rest[j] not in GITDIR_NAMES:
            j += 1
        if len(rest) == 1 or j == len(rest):
            return ("meta", "/".join(root), top)  # modules/, or a directory on the way to a module's
        if j == 1:
            return ("local", "/".join(root), top)  # a module named like a part of a git directory
        root += rest[:j]
        rest = rest[j:]
    r = "/".join(root)
    last = rest[-1]
    if last.endswith(".lock") or last.startswith("tmp_") or last.startswith("incoming-"):
        return ("local", r, top)
    if rest[0] == "objects":
        if len(rest) == 1:
            return ("meta", r, top)
        if _hex(rest[1], (2,)):
            return ("meta" if len(rest) == 2 else "object" if len(rest) == 3 and _hex(rest[2], (38, 62)) else "local", r, top)
        if rest[1] == "pack":
            if len(rest) == 2:
                return ("meta", r, top)
            if len(rest) == 3 and last.startswith("pack-") and (last.endswith(".pack") or last.endswith(".idx")):
                return ("object", r, top)
        return ("local", r, top)
    if rest[0] == "refs":
        if len(rest) > 1 and rest[1] == "sync-conflict" or rest == ["refs", "stash"]:
            return ("local", r, top)
        return ("ref", r, top)
    if rest == ["HEAD"]:
        return ("ref", r, top)
    if rest == ["packed-refs"]:
        return ("packed", r, top)
    if rest == ["shallow"]:
        return ("meta", r, top)
    return ("local", r, top)


def git_common(path):
    """The common git directory of a path's git directory (a worktree's is its repository's)."""
    _, root, top = git_class(path)
    return top if root.startswith(top + "/worktrees/") else root


def _packed(b):
    """{ref name: sha} of a packed-refs file's bytes (empty for None: missing or unreadable)."""
    out = {}
    for line in (b or b"").decode("utf-8", "replace").splitlines():
        parts = line.split(" ", 1)
        if len(parts) == 2 and _hex(parts[0], (40, 64)) and parts[1].startswith("refs/"):
            out[parts[1].strip()] = parts[0]
    return out


def _small(b, limit=4096):
    """A small text file's content (its bytes, None when missing), stripped; None when too big or
    not UTF-8."""
    try:
        return b.decode("utf-8").strip() if b is not None and len(b) <= limit else None
    except UnicodeDecodeError:
        return None


def _absent(dfd, name):
    try:
        os.stat(name, dir_fd=dfd, follow_symlinks=False)
        return False
    except FileNotFoundError:
        return True


def git_run(args, gitdir, worktree=None, timeout=60):
    """(rc, stdout) of git on one git directory, ignoring system and global config, with no
    fsmonitor (it would run a command named in the repository's config)."""
    env = dict(os.environ, GIT_DIR=gitdir, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null", LC_ALL="C")
    env.pop("GIT_WORK_TREE", None)
    if worktree:
        env["GIT_WORK_TREE"] = worktree
    try:
        p = subprocess.run(["git", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-c", "safe.directory=*"] + list(args),
                           stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                           env=env, timeout=timeout, cwd=worktree or gitdir)
        return p.returncode, p.stdout.decode("utf-8", "replace").strip()
    except (OSError, subprocess.TimeoutExpired):
        return 127, ""


# ---- the tree -------------------------------------------------------------------------------------

RESOLVE_NO_XDEV, RESOLVE_NO_MAGICLINKS, RESOLVE_NO_SYMLINKS, RESOLVE_BENEATH = 0x01, 0x02, 0x04, 0x08
RESOLVE = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS | RESOLVE_NO_XDEV
_OPENAT2 = [None]  # the syscall, False where there is none (macOS, Linux < 5.6, a seccomp that refuses it)


class _OpenHow(ctypes.Structure):
    _fields_ = [("flags", ctypes.c_uint64), ("mode", ctypes.c_uint64), ("resolve", ctypes.c_uint64)]


def openat2(dfd, path, flags, resolve=RESOLVE):
    """An fd of path under dfd, or None when this system has no openat2 (the caller walks instead).
    With RESOLVE: no link anywhere on the way (ELOOP), nothing above dfd, no other mount (EXDEV)."""
    if _OPENAT2[0] is None:
        _OPENAT2[0] = False
        if sys.platform.startswith("linux"):
            try:
                libc = ctypes.CDLL(None, use_errno=True)
                libc.syscall.restype = ctypes.c_long
                _OPENAT2[0] = libc.syscall
            except (OSError, AttributeError):
                pass
    if _OPENAT2[0] is False:
        return None
    how = _OpenHow(flags, 0, resolve)
    fd = _OPENAT2[0](ctypes.c_long(437), ctypes.c_int(dfd), ctypes.c_char_p(os.fsencode(path)),
                     ctypes.byref(how), ctypes.c_size_t(ctypes.sizeof(how)))  # 437: the same on every arch
    if fd >= 0:
        return fd
    e = ctypes.get_errno()
    if e in (errno.ENOSYS, errno.EPERM, errno.E2BIG):
        _OPENAT2[0] = False  # never there, or refused by a seccomp filter: walk from now on
        return None
    if e == errno.ENAMETOOLONG:
        return None  # deeper than PATH_MAX: the walk has no limit
    raise OSError(e, os.strerror(e), path)

def key_of(rec):
    """What two sides compare: (type, sha256, exec) or None (absent). Never mtimes."""
    if rec is None:
        return None
    if rec[0] == "d":
        return ("d", None, False)
    if rec[0] == "f":
        return ("f", rec[5], bool(rec[4]))
    return (rec[0], None, False)


def stamp():
    return time.strftime("%Y%m%d-%H%M%S")


class History:
    """Where replaced and deleted files go: <root>/<stamp>/<path>, never unlinked. With fd (a
    directory the caller opened; sub: the path under it), no path is resolved: the agent in its
    jail has the trash only as an fd (rename needs it on the same mount as the folder)."""

    def __init__(self, root, fd=None, sub=None):
        if fd is None:
            os.makedirs(root, exist_ok=True)
            fd, sub = os.open(root, O_DIR), None
        self.root = root
        self.tree = Tree(root, fd=fd)
        self.sub = sub.split("/") if sub else []

    def keep(self, dfd, name, path):
        st = os.stat(name, dir_fd=dfd, follow_symlinks=False)
        if stat.S_ISDIR(st.st_mode):
            raise OSError("refusing to keep a directory: %s" % path)
        comps = path.split("/")
        where = self.sub + [stamp()] + comps[:-1]
        hfd = self.tree.opendir(where, create=True)
        try:
            dst = comps[-1]
            i = 0
            while True:
                try:
                    os.stat(dst, dir_fd=hfd, follow_symlinks=False)
                except FileNotFoundError:
                    break
                i += 1
                dst = "%s.%d" % (comps[-1], i)
            os.rename(name, dst, src_dir_fd=dfd, dst_dir_fd=hfd)
        finally:
            os.close(hfd)
        return os.path.join(self.root, *(where + [dst]))


class Tree:
    """A directory tree reached only through its root fd. readonly: files 0444/0555 and
    directories 0555, made writable only for the moment of an operation (vm-to-host)."""

    def __init__(self, root, readonly=False, fsync=True, fd=None):
        """root: its path (for the git commands and as a key); fd: the directory, opened by the
        caller without following a link (then root is never opened by path), else root is."""
        self.root = root
        self.fd = os.open(root, O_DIR) if fd is None else fd
        self.readonly = readonly
        self.fsync = fsync
        self.cache = {}
        self.lock = None  # a lock file's path: every process that writes this tree holds it

    @contextlib.contextmanager
    def locked(self):
        """Check-then-replace as one step across processes (two host processes write one folder:
        the relay between two VMs)."""
        if self.lock is None:
            yield
            return
        import fcntl
        fd = os.open(self.lock, os.O_RDWR | os.O_CREAT | O_CLOEXEC, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            yield
        finally:
            os.close(fd)

    def close(self):
        os.close(self.fd)

    def opendir(self, comps, create=False):
        """An fd of the directory at comps, reached without following a link: one openat2 where
        there is one, else one openat(O_NOFOLLOW) per component from the root fd."""
        if comps:
            try:
                fd = openat2(self.fd, "/".join(comps), O_DIR)
            except FileNotFoundError:
                if not create:
                    raise
                fd = None
            if fd is not None:
                return fd
        fd = os.dup(self.fd)
        try:
            for c in comps:
                try:
                    nfd = os.open(c, O_DIR, dir_fd=fd)
                except FileNotFoundError:
                    if not create:
                        raise
                    with self.writable(fd):
                        os.mkdir(c, 0o555 if self.readonly else 0o755, dir_fd=fd)
                    nfd = os.open(c, O_DIR, dir_fd=fd)
                os.close(fd)
                fd = nfd
            return fd
        except BaseException:
            os.close(fd)
            raise

    class _Writable:
        def __init__(self, tree, fd):
            self.tree, self.fd = tree, fd

        def __enter__(self):
            if self.tree.readonly:
                os.fchmod(self.fd, 0o755)

        def __exit__(self, *a):
            if self.tree.readonly:
                os.fchmod(self.fd, 0o555)

    def writable(self, fd):
        return Tree._Writable(self, fd)

    # -- reading

    def _hash(self, dfd, name, st):
        """sha256 of a regular file, or None when it changed since st (the scan's stat) or while
        being read: its size, mtime and ctime must be the same before, at the open and after, so a
        record never pairs one version's ctime with another's contents. PermissionError when it
        cannot be read at all."""
        try:
            fd = os.open(name, O_FILE, dir_fd=dfd)
        except PermissionError:
            raise
        except OSError:
            return None
        try:
            st1 = os.fstat(fd)
            ver = (st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)
            if not stat.S_ISREG(st1.st_mode) or (st1.st_ino, st1.st_size, st1.st_mtime_ns, st1.st_ctime_ns) != ver:
                return None
            h = hashlib.sha256()
            while True:
                b = os.read(fd, CHUNK)
                if not b:
                    break
                h.update(b)
            st2 = os.fstat(fd)
            if (st2.st_ino, st2.st_size, st2.st_mtime_ns, st2.st_ctime_ns) != ver:
                return None
            return h.hexdigest()
        finally:
            os.close(fd)

    def _rec(self, dfd, name, path, st):
        m = st.st_mode
        if stat.S_ISDIR(m):
            return ["d", 0, 0, 0, False, None, 0]
        if stat.S_ISREG(m):
            ck = (st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)
            c = self.cache.get(path)
            if c and c[0] == ck:
                sha = c[1]
            else:
                try:
                    sha = self._hash(dfd, name, st)
                except PermissionError:
                    return ["u", 0, st.st_mtime_ns, st.st_ino, False, None, st.st_ctime_ns]
                if sha is not None:
                    self.cache[path] = (ck, sha)
            return ["f", st.st_size, st.st_mtime_ns, st.st_ino, bool(m & 0o100), sha, st.st_ctime_ns]
        if stat.S_ISLNK(m):
            return ["l", 0, st.st_mtime_ns, st.st_ino, False, None, st.st_ctime_ns]
        return ["o", 0, st.st_mtime_ns, st.st_ino, bool(m & 0o7000), None, st.st_ctime_ns]

    def scan(self, names=DEFAULT_EXCLUDE, subtrees=(), limit=2000000, on_dir=None):
        """{path: [type, size, mtime_ns, ino, exec, sha256, ctime_ns]}: f file, d dir, l link, o
        other, u unreadable. Links are listed, never followed; a file whose sha256 is None was
        changing. on_dir(dfd) is called for every directory listed (a change-notification watch)."""
        out = {}
        todo = [[]]
        while todo:
            comps = todo.pop()
            try:
                dfd = self.opendir(comps)
                if on_dir is not None:
                    on_dir(dfd)
            except OSError as e:
                if not comps:
                    raise
                if not (isinstance(e, FileNotFoundError) or e.errno in (errno.ENOTDIR, errno.ELOOP)):
                    # EACCES, EIO, EMFILE...: not "empty", that would delete its files on the other side
                    out["/".join(comps)][0] = "u"
                continue  # gone, or replaced by a link since it was listed
            try:
                try:
                    listing = sorted(os.listdir(dfd))
                except OSError:
                    if not comps:
                        raise
                    out["/".join(comps)][0] = "u"
                    continue
                for name in listing:
                    path = "/".join(comps + [name])
                    if excluded_name(name, names) or (subtrees and excluded(path, (), subtrees)):
                        continue
                    try:
                        st = os.stat(name, dir_fd=dfd, follow_symlinks=False)
                    except OSError:
                        continue
                    out[path] = self._rec(dfd, name, path, st)
                    if out[path][0] == "d":
                        todo.append(comps + [name])
                    if len(out) > limit:
                        raise OSError("more than %d entries" % limit)
            finally:
                os.close(dfd)
        for p in [p for p in self.cache if p not in out]:
            del self.cache[p]
        return out

    def current(self, dfd, name):
        """The key of what is at name now (hashing it), or None."""
        try:
            st = os.stat(name, dir_fd=dfd, follow_symlinks=False)
        except FileNotFoundError:
            return None
        if stat.S_ISREG(st.st_mode):
            return ("f", self._hash(dfd, name, st), bool(st.st_mode & 0o100))
        return key_of(self._rec(dfd, name, None, st))

    def open_read(self, path):
        """(fd, stat) of a regular file, opened without following a link anywhere."""
        comps = path.split("/")
        dfd = self.opendir(comps[:-1])
        try:
            fd = os.open(comps[-1], O_FILE, dir_fd=dfd)
        finally:
            os.close(dfd)
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            os.close(fd)
            raise OSError("not a regular file: %s" % path)
        return fd, st

    def read(self, path, limit=64 << 20):
        """Up to limit + 1 bytes of a regular file (a link anywhere on the way is not followed), or
        None."""
        try:
            fd, _ = self.open_read(path)
        except (OSError, ValueError):
            return None
        try:
            out = bytearray()
            while len(out) <= limit:
                b = os.read(fd, min(CHUNK, limit + 1 - len(out)))
                if not b:
                    break
                out += b
            return bytes(out)
        except OSError:
            return None
        finally:
            os.close(fd)

    def lstat(self, path):
        """The stat of path itself (a link is not followed, anywhere on the way), or None."""
        comps = path.split("/")
        try:
            dfd = self.opendir(comps[:-1])
        except (OSError, ValueError):
            return None
        try:
            return os.stat(comps[-1], dir_fd=dfd, follow_symlinks=False)
        except OSError:
            return None
        finally:
            os.close(dfd)

    def listdir(self, path):
        try:
            dfd = self.opendir(path.split("/") if path else [])
        except (OSError, ValueError):
            return []
        try:
            return os.listdir(dfd)
        finally:
            os.close(dfd)

    @staticmethod
    def chunks(fd, size):
        """Yields exactly size bytes from fd and closes it (zero-padded if the file shrank: the
        reader's hash check then fails), so a stream always keeps its framing."""
        try:
            left = size
            while left > 0:
                try:
                    b = os.read(fd, min(CHUNK, left))
                except OSError:
                    break  # EIO, an evicted cloud file: pad, the hash check fails
                if not b:
                    break
                left -= len(b)
                yield b
            while left > 0:
                n = min(CHUNK, left)
                left -= n
                yield b"\0" * n
        finally:
            os.close(fd)

    # -- writing (every one compare-and-swap against expect, a key or None)

    def write(self, path, chunks, size, sha, exe, expect, hist, dirs=None, replace=False):
        """Install a file atomically. chunks is consumed to the end in every case. With dirs (a
        set), the directory is not fsynced here but added to it: the caller fsyncs each once
        (fsync_dirs) before it reports the batch done. replace (a git ref, its lock held): renamed
        over the old one, as git does, so the ref is never missing; no copy kept."""
        comps = path.split("/")
        dfd = None
        tmp = None
        try:
            dfd = self.opendir(comps[:-1], create=True)
            tmp = TMP_PREFIX + secrets.token_hex(8) + ".tmp"
            with self.writable(dfd):
                fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | O_CLOEXEC, 0o600, dir_fd=dfd)
            h = hashlib.sha256()
            n = 0
            try:
                for b in chunks:
                    n += len(b)
                    h.update(b)
                    view = memoryview(b)
                    while view:
                        view = view[os.write(fd, view):]
                if self.readonly:
                    os.fchmod(fd, 0o555 if exe else 0o444)
                else:
                    os.fchmod(fd, 0o755 if exe else 0o644)
                if self.fsync:
                    os.fsync(fd)
            finally:
                os.close(fd)
            if n != size or h.hexdigest() != sha:
                raise Changed("content does not match its sha256 (%d of %d bytes)" % (n, size))
            with self.locked():  # check and replace as one step for every writer
                if self.current(dfd, comps[-1]) != expect:
                    raise Changed("the target changed since the scan")
                with self.writable(dfd):
                    if replace:
                        os.rename(tmp, comps[-1], src_dir_fd=dfd, dst_dir_fd=dfd)
                        tmp = None
                    elif expect is not None:
                        hist.keep(dfd, comps[-1], path)
                    # link, not rename: a file saved there since the check is never replaced
                    try:
                        if tmp is not None:
                            os.link(tmp, comps[-1], src_dir_fd=dfd, dst_dir_fd=dfd, follow_symlinks=False)
                            os.unlink(tmp, dir_fd=dfd)
                    except FileExistsError:
                        raise Changed("the target was written meanwhile")
                    except OSError as e:
                        if e.errno not in (errno.EPERM, errno.ENOTSUP, errno.EOPNOTSUPP, errno.EXDEV, errno.EMLINK):
                            raise
                        # no hard links on this file system: rename, after one more check
                        if self.current(dfd, comps[-1]) is not None:
                            raise Changed("the target was written meanwhile")
                        os.rename(tmp, comps[-1], src_dir_fd=dfd, dst_dir_fd=dfd)
            tmp = None
            if dirs is not None:
                dirs.add(tuple(comps[:-1]))
            elif self.fsync:
                os.fsync(dfd)
        finally:
            for _ in chunks:  # drain: the stream must stay in step
                pass
            if tmp is not None and dfd is not None:
                try:
                    with self.writable(dfd):
                        os.unlink(tmp, dir_fd=dfd)
                except OSError:
                    pass
            if dfd is not None:
                os.close(dfd)

    def fsync_dirs(self, dirs):
        """fsync each directory written by a batch (see write), once."""
        if self.fsync:
            for comps in dirs:
                try:
                    dfd = self.opendir(list(comps))
                except OSError:
                    continue  # gone since: nothing of it left to make durable
                try:
                    os.fsync(dfd)
                finally:
                    os.close(dfd)
        dirs.clear()

    def delete(self, path, expect, hist):
        comps = path.split("/")
        dfd = self.opendir(comps[:-1])
        try:
            with self.locked():
                if self.current(dfd, comps[-1]) != expect:
                    raise Changed("the target changed since the scan")
                with self.writable(dfd):
                    hist.keep(dfd, comps[-1], path)
        finally:
            os.close(dfd)

    def rename_conflict(self, path, expect, who):
        """path -> "<stem>.sync-conflict-<stamp>-<who><ext>" in the same directory."""
        comps = path.split("/")
        dfd = self.opendir(comps[:-1])
        lk = self.locked()
        lk.__enter__()
        try:
            if self.current(dfd, comps[-1]) != expect:
                raise Changed("the target changed since the scan")
            stem, ext = os.path.splitext(comps[-1])
            new = "%s.sync-conflict-%s-%s%s" % (stem, stamp(), who, ext)
            i = 1
            while True:
                try:
                    os.stat(new, dir_fd=dfd, follow_symlinks=False)
                except FileNotFoundError:
                    break
                i += 1
                new = "%s.sync-conflict-%s-%s-%d%s" % (stem, stamp(), who, i, ext)
            with self.writable(dfd):
                os.rename(comps[-1], new, src_dir_fd=dfd, dst_dir_fd=dfd)
            return "/".join(comps[:-1] + [new])
        finally:
            lk.__exit__(None, None, None)
            os.close(dfd)

    def mkdir(self, path):
        os.close(self.opendir(path.split("/"), create=True))

    def rmdir(self, path, hist=None):
        """True if gone (or never there); False if not empty. Finder's leftovers (.DS_Store, ._*)
        do not keep it: they go to history first."""
        comps = path.split("/")
        try:
            dfd = self.opendir(comps[:-1])
        except FileNotFoundError:
            return True
        try:
            for attempt in (1, 2):
                try:
                    with self.writable(dfd):
                        os.rmdir(comps[-1], dir_fd=dfd)
                    return True
                except FileNotFoundError:
                    return True
                except OSError:
                    if attempt == 2 or hist is None:
                        return False
                try:
                    cfd = self.opendir(comps)
                except OSError:
                    return False
                try:
                    left = os.listdir(cfd)
                    junk = [n for n in left if (fold(n) == ".ds_store" or fold(n).startswith("._"))
                            and stat.S_ISREG(os.stat(n, dir_fd=cfd, follow_symlinks=False).st_mode)]
                    if not junk or len(junk) != len(left):
                        return False
                    with self.writable(cfd):
                        for n in junk:
                            hist.keep(cfd, n, path + "/" + n)
                finally:
                    os.close(cfd)
            return False
        finally:
            os.close(dfd)

    def sweep_temp(self):
        """Remove temp files left by a crash (only regular files with our prefix)."""
        n = 0
        todo = [[]]
        while todo:
            comps = todo.pop()
            try:
                dfd = self.opendir(comps)
            except OSError:
                continue
            try:
                for name in os.listdir(dfd):
                    try:
                        st = os.stat(name, dir_fd=dfd, follow_symlinks=False)
                    except OSError:
                        continue
                    if stat.S_ISDIR(st.st_mode):
                        if not excluded_name(name, DEFAULT_EXCLUDE):
                            todo.append(comps + [name])
                    elif name.startswith(TMP_PREFIX) and stat.S_ISREG(st.st_mode):
                        with self.writable(dfd):
                            os.unlink(name, dir_fd=dfd)
                        n += 1
            finally:
                os.close(dfd)
        return n


# ---- the wire -------------------------------------------------------------------------------------

class Conn:
    """Frames: 4-byte big-endian length + a JSON object. A stream: a frame with "size", then
    exactly that many raw bytes. Every read waits at most timeout seconds; with idle_forever,
    waiting for the first byte of the next frame has no limit (the agent between requests)."""

    # a frame or a stream must also arrive at this rate overall: a peer that drips one byte per
    # timeout cannot hold the host forever
    MIN_RATE = 1 << 20

    def __init__(self, rfd, wfd, timeout=None, idle_forever=False):
        self.rfd, self.wfd, self.timeout, self.idle_forever = rfd, wfd, timeout, idle_forever
        self.buf = bytearray()
        self.deadline = None
        if timeout is not None:
            # a peer that stops reading must not block a write forever either
            os.set_blocking(rfd, False)
            os.set_blocking(wfd, False)

    def _start(self, n):
        if self.timeout is not None:
            self.deadline = time.monotonic() + self.timeout + n / self.MIN_RATE

    def _wait(self, fd, write, forever=False):
        t = None if forever else self.timeout
        if t is not None and self.deadline is not None:
            t = min(t, self.deadline - time.monotonic())
            if t <= 0:
                raise LinkError("too slow: the peer is below %d KiB/s" % (self.MIN_RATE >> 10))
        try:
            r, w, _ = select.select([] if write else [fd], [fd] if write else [], [], t)
        except (OSError, ValueError) as e:
            raise LinkError(str(e))
        if not (r or w):
            raise LinkError("peer not reading for %ss" % self.timeout if write else "no data for %ss" % self.timeout)

    def _fill(self, forever=False):
        while True:
            self._wait(self.rfd, False, forever)
            try:
                b = os.read(self.rfd, CHUNK)
                break
            except BlockingIOError:
                continue
            except OSError as e:
                raise LinkError(str(e))
        if not b:
            raise LinkError("connection closed")
        self.buf += b

    def read_exact(self, n):
        while len(self.buf) < n:
            self._fill()
        out = bytes(self.buf[:n])
        del self.buf[:n]
        return out

    def stream(self, n):
        """Yields n bytes in chunks (a generator: the caller must consume it)."""
        self._start(n)
        while n > 0:
            if not self.buf:
                self._fill()
            take = min(n, len(self.buf), CHUNK)
            out = bytes(self.buf[:take])
            del self.buf[:take]
            n -= take
            yield out

    def recv(self):
        self.deadline = None  # waiting for a reply: only the per-read timeout
        if not self.buf and self.idle_forever:
            self._fill(forever=True)
        n = struct.unpack(">I", self.read_exact(4))[0]
        if n > MAX_FRAME:
            raise ProtoError("frame of %d bytes" % n)
        self._start(n)
        try:
            obj = json.loads(self.read_exact(n).decode("utf-8", "surrogatepass"))
        except RecursionError:  # how deep json gets before this depends on the Python and its stack
            raise ProtoError("bad frame: nested too deep for json")
        except ValueError as e:
            raise ProtoError("bad frame: %s" % e)
        if not isinstance(obj, dict):
            raise ProtoError("frame is not an object")
        if not shallow(obj):
            raise ProtoError("bad frame: nested deeper than %d" % MAX_DEPTH)
        return obj

    def _write(self, b):
        view = memoryview(b)
        while view:
            self._wait(self.wfd, True)
            try:
                view = view[os.write(self.wfd, view):]
            except BlockingIOError:
                continue
            except OSError as e:
                raise LinkError(str(e))

    def send(self, obj, chunks=(), size=0):
        b = json.dumps(obj).encode("utf-8", "surrogatepass")
        self._start(len(b) + size)
        self._write(struct.pack(">I", len(b)) + b)
        for c in chunks:
            self._write(c)


def readable(conn, extra, timeout):
    """Which of conn and the fds in extra have input, waiting up to timeout seconds (None: no
    limit): (conn ready, [extra fds ready]). Bytes conn already buffered count as input."""
    if conn.buf:
        return True, []
    r = select.select([conn.rfd] + list(extra), [], [], timeout)[0]
    return conn.rfd in r, [fd for fd in extra if fd in r]


# ---- change notifications -------------------------------------------------------------------------

class Inotify:
    """Linux change notifications, through ctypes (no package to install). Only a hint that something
    changed: the caller then scans, and every decision comes from the scan. A watch is added for each
    directory a scan lists (through /proc/self/fd/N of the fd the scan opened without following a
    link, so the watch is on that very directory; IN_DONT_FOLLOW would refuse the /proc link itself),
    and removed when a scan no longer lists it. Events are kept per folder (key) until that folder's
    next scan: one folder's scan never swallows another's change. Excluded names (.git, temp files)
    do not count; IN_Q_OVERFLOW counts for every folder."""

    MASK = (0x2 | 0x4 | 0x8 | 0x40 | 0x80 | 0x100 | 0x200 | 0x400 | 0x800)  # MODIFY ATTRIB CLOSE_WRITE MOVED_FROM/TO CREATE DELETE DELETE_SELF MOVE_SELF
    ONLYDIR = 0x01000000
    OVERFLOW = 0x4000
    IGNORED = 0x8000
    EV = struct.Struct("iIII")
    ANY = None  # a pending event whose folder is not known (yet): any scan clears it

    def __init__(self, names=DEFAULT_EXCLUDE):
        self.libc = ctypes.CDLL(None, use_errno=True)
        self.libc.inotify_add_watch.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_uint32]
        fd = self.libc.inotify_init1(os.O_NONBLOCK | O_CLOEXEC)
        if fd < 0:
            raise OSError(ctypes.get_errno(), "inotify_init1")
        self.fd = fd
        self.names = tuple(names)
        self.key_names = {}  # key: the excluded names its scans use (a git-aware folder keeps .git)
        self.wds = {}  # key (a folder): set of watch descriptors its last scan listed
        self.owner = {}  # watch descriptor: keys
        self.pending = set()  # keys with an event since their last scan began
        self.scanning = None
        self.seen = None
        self.failed = {}  # key: a directory of its last scan got no watch (ENOSPC: keep polling)

    def close(self):
        os.close(self.fd)

    def begin(self, key):
        """Before a scan of key: what is queued for it happened before the scan, so the scan sees it."""
        self.drain()
        self.pending.discard(key)
        self.pending.discard(self.ANY)
        self.scanning = key
        self.seen = set()
        self.failed[key] = False

    def adder(self, key):
        def add(dfd):
            wd = self.libc.inotify_add_watch(self.fd, b"/proc/self/fd/%d" % dfd, self.MASK | self.ONLYDIR)
            if wd < 0:
                self.failed[key] = True
            else:
                self.seen.add(wd)
        return add

    @property
    def ok(self):
        """Every folder scanned so far has a watch on each of its directories."""
        return bool(self.wds) and not any(self.failed.values())

    def end(self, key):
        """After a scan of key: drop the watches of directories it no longer has."""
        self.drain()  # events of watches this scan added are attributed while it is the scanning one
        old = self.wds.get(key, set())
        self.wds[key] = self.seen
        self.owner = {}
        for k, v in self.wds.items():
            for wd in v:
                self.owner.setdefault(wd, set()).add(k)
        for wd in old - self.seen:
            if wd not in self.owner:
                self.libc.inotify_rm_watch(self.fd, wd)
        self.scanning = None
        self.seen = None

    def drain(self):
        """Reads the queued events; True when a folder has one pending."""
        while True:
            try:
                b = os.read(self.fd, 65536)
            except BlockingIOError:
                break
            if not b:
                break
            i = 0
            while i + self.EV.size <= len(b):
                wd, mask, _, n = self.EV.unpack_from(b, i)
                name = b[i + self.EV.size:i + self.EV.size + n].rstrip(b"\0").decode("utf-8", "surrogateescape")
                i += self.EV.size + n
                if mask & self.OVERFLOW:
                    self.pending |= set(self.wds) | {self.ANY}
                elif not mask & self.IGNORED:
                    keys = self.owner.get(wd)
                    if keys is None:
                        keys = {self.scanning} if self.scanning is not None else (set(self.wds) or {self.ANY})
                    self.pending |= {k for k in keys if not (name and excluded_name(name, self.key_names.get(k, self.names)))}
        return bool(self.pending)


def watcher(names=DEFAULT_EXCLUDE):
    """An Inotify on Linux, else None (the caller polls)."""
    if not sys.platform.startswith("linux"):
        return None
    try:
        return Inotify(names)
    except (OSError, AttributeError):
        return None


def shallow(obj, limit=MAX_DEPTH):
    """True when no list or dict in obj is nested deeper than limit (without recursing)."""
    todo = [(obj, 1)]
    while todo:
        o, d = todo.pop()
        if isinstance(o, dict):
            o = list(o.values())
        elif not isinstance(o, list):
            continue
        if d > limit:
            return False
        todo.extend((v, d + 1) for v in o)
    return True


# ---- the agent (in the VM) ------------------------------------------------------------------------

class Agent:
    """One connection's view of the VM's folders, all under --base."""

    MAX_WAIT = 300

    def __init__(self, base, trash, fsync=True, base_fd=None, trash_fd=None, path_base=None):
        """base: the folders' parent as the host names it; base_fd, trash_fd: opened by the caller
        (the jail: on one mount, which this process cannot name), else opened here; path_base: base
        in this process's mount namespace (git runs on paths: /work in the jail)."""
        self.base, self.trash, self.fsync = base, trash, fsync
        self.path_base = path_base or base
        if base_fd is None:
            base_fd = os.open(base, O_DIR)
        if trash_fd is None:
            os.makedirs(trash, exist_ok=True)
            trash_fd = os.open(trash, O_DIR)
        self.base_fd, self.trash_fd = base_fd, trash_fd
        self.trees = {}
        self.watch = watcher()
        self.stale = {}  # (git dir, work tree): HEAD before a ref write, while its index is not refreshed
        self.module_trees = {}
        self.packed = {}  # root: the packed-refs files its last git-aware scan listed

    def tree(self, root):
        if not isinstance(root, str) or not (root == self.base or root.startswith(self.base.rstrip("/") + "/")):
            raise ProtoError("folder outside %s: %r" % (self.base, root))
        if root not in self.trees:
            rel = root[len(self.base):].strip("/")
            if rel and path_problem(rel):
                raise ProtoError("bad folder %r" % root)
            # the folder's fd from this walk (no link followed) is the tree: its path is never
            # opened again (a link swapped in after the walk would be followed)
            base = Tree(self.path_base, fsync=self.fsync, fd=os.dup(self.base_fd))
            try:
                fd = base.opendir(rel.split("/") if rel else [], create=True)
            except OSError as e:
                raise ProtoError("folder %r: %s" % (root, e))
            finally:
                base.close()
            self.trees[root] = (Tree(os.path.join(self.path_base, rel) if rel else self.path_base, fsync=self.fsync, fd=fd),
                                History(self.trash, fd=os.dup(self.trash_fd), sub=rel or "_"), [None])
        return self.trees[root]

    def handle(self, conn, m):
        op = m.get("op")
        if op == "hello":
            return conn.send({"ok": True, "v": PROTO})
        if op == "wait":
            return self.wait(conn, m.get("timeout"))
        t, hist, last = self.tree(m.get("root"))
        path = m.get("path")
        if op not in ("scan", "get", "puts", "git-ancestor") and path_problem(path):
            raise ProtoError("bad path %r" % (path,))
        if op == "scan":
            if self.stale:
                self._refresh({}, {})
            if m.get("git") is True:
                self._loose_refs(t)
            w = self.watch
            if w is not None:
                w.begin(t.root)
                w.key_names[t.root] = tuple(m.get("names", DEFAULT_EXCLUDE))  # events in what is scanned count
            t0 = time.time_ns()  # before any stat: a file's age (t0 - ctime) is never overstated
            try:
                lst = t.scan(tuple(m.get("names", DEFAULT_EXCLUDE)), tuple(m.get("subtrees", ())),
                             on_dir=w.adder(t.root) if w is not None else None)
            finally:
                if w is not None:
                    w.end(t.root)
            if m.get("git") is True:
                self.packed[t.root] = sorted(p for p in lst if p.rsplit("/", 1)[-1] == "packed-refs" and lst[p][0] == "f"
                                             and (git_class(p) or ("",))[0] == "packed")
            d = hashlib.sha256(json.dumps(lst, sort_keys=True).encode("utf-8", "surrogatepass")).hexdigest()
            if m.get("prev") == d:
                return conn.send({"same": True, "digest": d, "t0": t0})
            return conn.send({"digest": d, "entries": lst, "t0": t0})
        if op == "puts":
            return self.puts(conn, t, hist, m.get("files"))
        if op == "git-ancestor":
            return self.git_ancestor(conn, t, m)
        if op == "get":
            for p in m.get("paths", []):
                try:
                    if path_problem(p):
                        raise OSError("bad path")
                    fd, st = t.open_read(p)
                except OSError as e:
                    conn.send({"path": p, "err": str(e)})
                    continue
                conn.send({"path": p, "size": st.st_size, "exec": bool(st.st_mode & 0o100)},
                          t.chunks(fd, st.st_size), st.st_size)
            return conn.send({"end": True})
        try:
            expect = m.get("expect")
            expect = tuple(expect) if expect is not None else None
            if op == "delete" and m.get("git") is True and (git_class(path) or ("",))[0] == "ref":
                return self.git_delete(conn, t, hist, path, expect)
            if op == "delete":
                t.delete(path, expect, hist)
            elif op == "mkdir":
                t.mkdir(path)
            elif op == "rmdir":
                if not t.rmdir(path, hist):
                    return conn.send({"r": "notempty"})
            else:
                raise ProtoError("unknown op %r" % op)
            conn.send({"r": "ok"})
        except Changed as e:
            conn.send({"r": "changed", "why": str(e)})
        except OSError as e:
            conn.send({"r": "error", "why": str(e)})

    def wait(self, conn, timeout):
        """Answer when a watched folder changes, after timeout, or as soon as the host sends its next
        request (it then reads this answer first): {"changed": bool, "watching": bool}."""
        if not isinstance(timeout, (int, float)) or timeout != timeout:
            raise ProtoError("wait: bad timeout")
        timeout = min(max(float(timeout), 0.0), self.MAX_WAIT)
        w = self.watch
        watching = w is not None and w.ok
        end = time.monotonic() + timeout
        while True:
            if w is not None and w.drain():
                return conn.send({"changed": True, "watching": watching})
            left = end - time.monotonic()
            if left <= 0:
                return conn.send({"changed": False, "watching": watching})
            host, _ = readable(conn, [w.fd] if w is not None else [], left)
            if host:
                return conn.send({"changed": False, "watching": watching})

    # -- git-aware writes (Issue #25): refs under git's own lock, then each worktree's index

    def _worktrees(self, t, common):
        """[(git dir, work tree)] (absolute) of a common git directory (path relative to t.root):
        the repository's own (the directory holding .git, or a submodule's core.worktree / the .git
        file that points to it) and each of its worktrees/<id> (their gitdir file). Only work trees
        inside the folder."""
        out = []
        gd = os.path.join(t.root, common)
        root = t.root.rstrip("/") + "/"
        if os.path.basename(common) == ".git":
            out.append((gd, os.path.dirname(gd)))
        else:
            wt = self.module_trees.get(gd)
            if wt is None:
                rc, v = git_run(["config", "--file", os.path.join(gd, "config"), "core.worktree"], gd)
                wt = os.path.normpath(os.path.join(gd, v)) if rc == 0 and v else self._find_gitfile(t, gd)
                self.module_trees[gd] = wt or ""
            if wt:
                out.append((gd, wt))
        for i in sorted(t.listdir(common + "/worktrees")):
            g = os.path.join(gd, "worktrees", i)
            if _small(t.read(common + "/worktrees/" + i + "/commondir", 4096)) not in ("../..", None):
                continue  # git would read another directory's config: never run git there
            wt = _small(t.read(common + "/worktrees/" + i + "/gitdir", 4096))
            if wt:
                out.append((g, os.path.dirname(wt)))
        real = os.path.realpath(root)
        return [(g, w) for g, w in out if w and os.path.isabs(w) and os.path.isdir(w)
                and os.path.commonpath([os.path.realpath(w), real]) == real
                and os.path.commonpath([os.path.realpath(g), real]) == real]

    def _find_gitfile(self, t, gd):
        """The work tree whose .git file points to gd (a submodule without core.worktree)."""
        for d, ds, fs in os.walk(t.root):
            if ".git" in ds:
                ds.remove(".git")
            if ".git" in fs:
                line = _small(t.read(os.path.relpath(os.path.join(d, ".git"), t.root), 4096)) or ""
                if line.startswith("gitdir:") and os.path.normpath(os.path.join(d, line[7:].strip())) == gd:
                    return d
        return None

    def _heads(self, t, commons):
        return {(g, w): git_run(["rev-parse", "-q", "--verify", "HEAD"], g)[1]
                for c in commons for g, w in self._worktrees(t, c)}

    def _refresh(self, before, after):
        """Each work tree whose HEAD moved: its index follows (a two-tree read-tree keeps what is staged
        and the stat data of unchanged files); a refresh that fails (git holds index.lock) is retried."""
        for k, new in after.items():
            old = before.get(k, "")
            if new and new != old:
                self.stale[k] = old
        for (g, w), old in list(self.stale.items()):
            new = git_run(["rev-parse", "-q", "--verify", "HEAD"], g)[1]
            if not new:
                continue
            has_index = os.path.exists(os.path.join(g, "index"))
            rc, _ = git_run(["read-tree", "-m", old, new] if old and has_index else ["read-tree", new], g, w)
            if rc != 0 and old and has_index and os.path.exists(os.path.join(g, "index.lock")) is False:
                rc, _ = git_run(["read-tree", new], g, w)  # staged changes in the way: the index follows HEAD
            if rc == 0:
                git_run(["update-index", "-q", "--refresh"], g, w)
                del self.stale[(g, w)]

    def _loose_refs(self, t):
        """Git-aware: every ref in a packed-refs also has its loose file (the same value: nothing
        changes for git), so a gc packing refs on one side never looks like deleting them to the
        sync. Under the ref's lock, checked again once it is held (git deletes a ref holding it)."""
        for pr in self.packed.get(t.root, ()):
            common = pr.rsplit("/", 1)[0]
            if t.lstat(common + "/packed-refs.lock") is not None:
                continue
            st0 = t.lstat(pr)
            if st0 is None or not stat.S_ISREG(st0.st_mode):
                continue
            for name, sha in _packed(t.read(pr)).items():
                p = common + "/" + name
                if path_problem(p) or (git_class(p) or ("",))[0] != "ref" or t.lstat(p) is not None:
                    continue
                c = p.split("/")
                try:
                    dfd = t.opendir(c[:-1], create=True)
                except OSError:
                    continue
                try:
                    lock = c[-1] + ".lock"
                    try:
                        fd = os.open(lock, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | O_CLOEXEC, 0o644, dir_fd=dfd)
                    except OSError:
                        continue
                    try:
                        os.write(fd, (sha + "\n").encode("ascii"))
                        os.close(fd)
                        fd = None
                        st1 = t.lstat(pr)
                        same = st1 is not None and (st1.st_ino, st1.st_size, st1.st_mtime_ns) == \
                            (st0.st_ino, st0.st_size, st0.st_mtime_ns)
                        if same and _absent(dfd, c[-1]):
                            os.rename(lock, c[-1], src_dir_fd=dfd, dst_dir_fd=dfd)
                    finally:
                        if fd is not None:
                            os.close(fd)
                        try:
                            os.unlink(lock, dir_fd=dfd)
                        except OSError:
                            pass
                finally:
                    os.close(dfd)

    def git_delete(self, conn, t, hist, path, expect):
        """A ref the other side deleted: git update-ref -d, which also takes it out of packed-refs
        (deleting the loose file alone would bring the packed value back)."""
        common = git_common(path)
        name = path[len(common) + 1:]
        gd = os.path.join(t.root, common)
        try:
            fd, st = t.open_read(path)
            try:
                b = os.read(fd, 4097)
            finally:
                os.close(fd)
        except FileNotFoundError:
            # no loose file: only packed here (a gc); deleted when it still holds what was synced
            v = _packed(t.read(common + "/packed-refs")).get(name)
            if not v or expect is None or hashlib.sha256((v + "\n").encode()).hexdigest() != expect[1]:
                return conn.send({"r": "changed"})
            rc, _ = git_run(["update-ref", "--no-deref", "-d", name, v], gd)
            return conn.send({"r": "ok" if rc == 0 else "changed"})
        except OSError:
            return conn.send({"r": "changed"})
        if expect is None or ("f", hashlib.sha256(b).hexdigest(), bool(st.st_mode & 0o100)) != tuple(expect):
            return conn.send({"r": "changed"})
        old = b.decode("ascii", "replace").strip()
        head = t.lstat(common + "/HEAD")
        if not name.startswith("refs/") or not _hex(old, (40, 64)) or \
                head is None or not stat.S_ISREG(head.st_mode):  # the repository is going whole
            t.delete(path, expect, hist)
            return conn.send({"r": "ok"})
        rc, _ = git_run(["update-ref", "--no-deref", "-d", name, old], os.path.join(t.root, common))
        return conn.send({"r": "ok" if rc == 0 else "changed"})

    def git_ancestor(self, conn, t, m):
        """{"op": "git-ancestor", "gitdir": rel, "a": sha, "b": sha}: is a an ancestor of b there."""
        g, a, b = m.get("gitdir"), m.get("a"), m.get("b")
        if path_problem(g) or not all(isinstance(x, str) and _hex(x, (40, 64)) for x in (a, b)):
            raise ProtoError("git-ancestor: bad request")
        rc, _ = git_run(["merge-base", "--is-ancestor", a, b], os.path.join(t.root, g))
        conn.send({"r": {0: "yes", 1: "no"}.get(rc, "unknown")})

    def puts(self, conn, t, hist, files):
        """A batch of files from the host: {"op": "puts", "files": [{path, size, sha, exec, expect}]},
        then each file's bytes in that order. Nothing is sent back until all of them are read (so
        neither side waits on the other's reading), then {"results": ["ok" | "changed" | "error"]}."""
        if not isinstance(files, list) or not files or len(files) > 4096:
            raise ProtoError("puts: bad files")
        for f in files:
            if not (isinstance(f, dict) and not path_problem(f.get("path")) and isinstance(f.get("size"), int)
                    and 0 <= f["size"] and isinstance(f.get("sha"), str) and isinstance(f.get("exec"), bool)
                    and (f.get("expect") is None or isinstance(f["expect"], list))):
                raise ProtoError("puts: bad entry %r" % (f.get("path") if isinstance(f, dict) else None,))
        out = []
        dirs = set()
        # refs (git: true) are written under git's lock (<ref>.lock, created exclusively), and not
        # while git holds a lock on an index of that repository; then the indexes follow HEAD
        commons = sorted({git_common(f["path"]) for f in files if f.get("git") and git_class(f["path"])})
        before = self._heads(t, commons) if commons else {}
        busy = {c for c in commons for g, _ in self._worktrees(t, c) if os.path.exists(os.path.join(g, "index.lock"))}
        for f in files:
            expect = tuple(f["expect"]) if f.get("expect") is not None else None
            lock = None
            data = conn.stream(f["size"])
            try:
                g = git_class(f["path"]) if f.get("git") else None
                if g is not None:
                    if git_common(f["path"]) in busy:
                        raise Changed("git holds an index lock")
                    lock = f["path"] + ".lock"
                    lc = lock.split("/")
                    dfd = t.opendir(lc[:-1], create=True)
                    try:
                        os.close(os.open(lc[-1], os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | O_CLOEXEC, 0o644, dir_fd=dfd))
                    except FileExistsError:
                        lock = None
                        raise Changed("git holds the ref's lock")
                    finally:
                        os.close(dfd)
                t.write(f["path"], data, f["size"], f["sha"], f["exec"], expect, hist, dirs, replace=lock is not None)
                out.append("ok")
            except Changed:
                out.append("changed")
            except OSError:
                out.append("error")
            finally:
                for _ in data:  # a file not written is still read off the link
                    pass
                if lock is not None:
                    lc = lock.split("/")
                    try:
                        dfd = t.opendir(lc[:-1])
                        try:
                            os.unlink(lc[-1], dir_fd=dfd)
                        finally:
                            os.close(dfd)
                    except OSError:
                        pass
        try:
            t.fsync_dirs(dirs)
        except OSError:
            out = ["error" if r == "ok" else r for r in out]
        if commons or self.stale:
            self._refresh(before, self._heads(t, commons) if commons else {})
        conn.send({"results": out})


def serve(base, trash, rfd, wfd, fsync=True, timeout=30.0, fds=None):
    # a host that stops mid-frame or mid-file (it gave up, the link dropped without a close
    # reaching the VM) times out here, so a put's temp file is removed instead of left behind
    conn = Conn(rfd, wfd, timeout, idle_forever=True)
    agent = Agent(base, trash, fsync, **(fds or {}))
    try:
        while True:
            agent.handle(conn, conn.recv())
    except LinkError:
        pass
    except ProtoError as e:
        sys.stderr.write("agent: %s\n" % e)
    finally:
        for t, h, _ in agent.trees.values():
            t.close()
            h.tree.close()
        os.close(agent.base_fd)
        os.close(agent.trash_fd)
        if agent.watch is not None:
            agent.watch.close()


# ---- the jail (G15: the agent started as root in the zone VM) -------------------------------------
#
# The agent walks /work, which the sandbox writes, and runs git on the repositories in it (git-aware
# sync): a repository's config and attributes can make git run a command (a clean filter). So the
# process that serves a link has nothing the sandbox does not have already: the folder's owner's
# uid (the containers' dev through the idmapped mount), no capabilities, no_new_privs; its own
# mount, pid, network, ipc and uts namespaces; a root with /usr read-only, the folder at /work
# (nosuid, nodev, noexec), its own /proc, /tmp and a few /dev nodes; the folder and the trash
# also as fds of one detached mount of their parent (rename between them); a seccomp filter
# that refuses AF_VSOCK sockets (vsock is not per network namespace) and io_uring.

JAIL_WORK = "/work"
CLONE_NEWNS, CLONE_NEWUTS, CLONE_NEWIPC, CLONE_NEWPID, CLONE_NEWNET = 0x20000, 0x4000000, 0x8000000, 0x20000000, 0x40000000
MS_RDONLY, MS_NOSUID, MS_NODEV, MS_NOEXEC, MS_REMOUNT, MS_BIND, MS_REC, MS_PRIVATE = 1, 2, 4, 8, 32, 4096, 16384, 1 << 18
# machine: (AUDIT_ARCH_*, socket, io_uring_setup, pivot_root)
SYSCALLS = {"x86_64": (0xC000003E, 41, 425, 155), "aarch64": (0xC00000B7, 198, 425, 41)}


def _check(r, what):
    if r != 0:
        e = ctypes.get_errno()
        raise OSError(e, "%s: %s" % (what, os.strerror(e)))


def _mount(libc, src, dst, fstype, flags, data=None):
    enc = (lambda v: None if v is None else os.fsencode(v))
    _check(libc.mount(enc(src), enc(dst), enc(fstype), ctypes.c_ulong(flags), enc(data)), "mount %s" % dst)


def seccomp_filter(machine):
    """A classic BPF program: another architecture (x32 included) is killed, socket(AF_VSOCK)
    fails with EAFNOSUPPORT, io_uring_setup with ENOSYS (its socket op would pass the filter)."""
    arch, nr_socket, nr_uring, _ = SYSCALLS[machine]
    ld, jeq, jge, ret = 0x20, 0x15, 0x35, 0x06
    allow, kill, err = 0x7FFF0000, 0x80000000, 0x00050000
    return [(ld, 0, 0, 4),                      # 0 arch
            (jeq, 1, 0, arch),                  # 1
            (ret, 0, 0, kill),                  # 2
            (ld, 0, 0, 0),                      # 3 nr
            (jge, 7, 0, 0x40000000),            # 4 x32 -> 12
            (jeq, 5, 0, nr_uring),              # 5 -> 11
            (jeq, 0, 3, nr_socket),             # 6 -> 7, else 10
            (ld, 0, 0, 16),                     # 7 args[0] (low half)
            (jeq, 0, 1, socket.AF_VSOCK if hasattr(socket, "AF_VSOCK") else 40),  # 8 -> 9, else 10
            (ret, 0, 0, err | errno.EAFNOSUPPORT),  # 9
            (ret, 0, 0, allow),                 # 10
            (ret, 0, 0, err | errno.ENOSYS),    # 11
            (ret, 0, 0, kill)]                  # 12


def _seccomp(libc, machine):
    class Filter(ctypes.Structure):
        _fields_ = [("code", ctypes.c_uint16), ("jt", ctypes.c_uint8), ("jf", ctypes.c_uint8), ("k", ctypes.c_uint32)]

    class Prog(ctypes.Structure):
        _fields_ = [("len", ctypes.c_ushort), ("filter", ctypes.POINTER(Filter))]

    ins = seccomp_filter(machine)
    arr = (Filter * len(ins))(*[Filter(*i) for i in ins])
    prog = Prog(len(ins), arr)
    _check(libc.prctl(38, 1, 0, 0, 0), "PR_SET_NO_NEW_PRIVS")
    _check(libc.prctl(22, 2, ctypes.byref(prog), 0, 0), "PR_SET_SECCOMP")


def jail(base, trash):
    """Enter the jail (above). Returns (fd of base, fd of trash) in the first process of a new pid
    namespace; the caller's process stays outside and waits for it (and exits with its status),
    and the jailed one dies with it. Linux, as root; base must belong to a user that is not root."""
    machine = os.uname().machine
    if machine not in SYSCALLS:
        raise OSError(errno.ENOSYS, "jail: no seccomp filter for %s" % machine)
    base, trash = os.path.realpath(base), os.path.realpath(trash)
    st = os.stat(base)
    if st.st_uid == 0:
        raise OSError(errno.EPERM, "jail: %s belongs to root: the agent runs as the folder's owner" % base)
    uid, gid = st.st_uid, st.st_gid
    os.makedirs(trash, exist_ok=True)
    top = os.path.commonpath([base, trash])
    if top == "/" or top in (base, trash):
        raise OSError(errno.EINVAL, "jail: %s and %s need a common parent other than / (and neither in the other)" % (base, trash))
    try:
        with open("/etc/localtime", "rb") as f:
            localtime = f.read(1 << 20)
    except OSError:
        localtime = None
    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    _check(libc.unshare(CLONE_NEWNS | CLONE_NEWUTS | CLONE_NEWIPC | CLONE_NEWPID | CLONE_NEWNET), "unshare")
    sys.stdout.flush()
    sys.stderr.flush()
    pid = os.fork()
    if pid:
        # outside: wait for the jailed process, pass a SIGTERM on to it (it ends its link cleanly);
        # if this one dies, the jailed one gets SIGKILL (its parent-death signal)
        signal.signal(signal.SIGTERM, lambda *_: os.kill(pid, signal.SIGTERM))
        while True:
            try:
                _, status = os.waitpid(pid, 0)
                break
            except InterruptedError:
                continue
        os._exit(os.waitstatus_to_exitcode(status) & 0xFF)
    # pid 1 of the new namespace: it ignores signals it has no handler for
    _check(libc.prctl(1, signal.SIGKILL, 0, 0, 0), "PR_SET_PDEATHSIG")
    signal.signal(signal.SIGTERM, lambda *_: os._exit(143))
    _mount(libc, None, "/", None, MS_REC | MS_PRIVATE)
    new = "/run/sekimore-sync-jail"
    os.makedirs(new, exist_ok=True)
    _mount(libc, "jail", new, "tmpfs", MS_NOSUID | MS_NODEV, "size=4m,mode=755")
    for d in ("usr", "work", "proc", "dev", "tmp", "etc", ".old", ".top"):
        os.mkdir(os.path.join(new, d))
    ro = MS_BIND | MS_REMOUNT | MS_RDONLY | MS_NOSUID | MS_NODEV
    _mount(libc, "/usr", new + "/usr", None, MS_BIND | MS_REC)
    _mount(libc, None, new + "/usr", None, ro)
    for d in ("bin", "sbin", "lib", "lib32", "lib64"):  # merged /usr: links; else read-only binds
        if os.path.islink("/" + d):
            os.symlink(os.readlink("/" + d), os.path.join(new, d))
        elif os.path.isdir("/" + d):
            os.mkdir(os.path.join(new, d))
            _mount(libc, "/" + d, os.path.join(new, d), None, MS_BIND | MS_REC)
            _mount(libc, None, os.path.join(new, d), None, ro)
    # the folder and the trash: fds of one mount of their parent (rename from one to the other),
    # which is then detached; /work: the folder again, for git (it runs on paths)
    jw = MS_BIND | MS_REMOUNT | MS_NOSUID | MS_NODEV | MS_NOEXEC
    _mount(libc, top, new + "/.top", None, MS_BIND)
    _mount(libc, None, new + "/.top", None, jw)
    base_fd = os.open(os.path.join(new + "/.top", os.path.relpath(base, top)), O_DIR)
    trash_fd = os.open(os.path.join(new + "/.top", os.path.relpath(trash, top)), O_DIR)
    _mount(libc, os.path.join(new + "/.top", os.path.relpath(base, top)), new + JAIL_WORK, None, MS_BIND)
    _mount(libc, None, new + JAIL_WORK, None, jw)
    _check(libc.umount2(os.fsencode(new + "/.top"), 2), "umount .top")  # MNT_DETACH
    os.rmdir(new + "/.top")
    for n in ("null", "zero", "full", "random", "urandom"):
        open(os.path.join(new, "dev", n), "w").close()
        _mount(libc, "/dev/" + n, os.path.join(new, "dev", n), None, MS_BIND)
    _mount(libc, "tmp", new + "/tmp", "tmpfs", MS_NOSUID | MS_NODEV, "size=64m,mode=1777")
    _mount(libc, "proc", new + "/proc", "proc", MS_NOSUID | MS_NODEV | MS_NOEXEC)
    with open(new + "/etc/passwd", "w") as f:
        f.write("root:x:0:0::/:/usr/sbin/nologin\nsync:x:%d:%d::/tmp:/usr/sbin/nologin\n" % (uid, gid))
    with open(new + "/etc/group", "w") as f:
        f.write("root:x:0:\nsync:x:%d:\n" % gid)
    if localtime is not None:
        with open(new + "/etc/localtime", "wb") as f:
            f.write(localtime)
    os.chdir(new)
    _check(libc.syscall(ctypes.c_long(SYSCALLS[machine][3]), b".", b".old"), "pivot_root")
    os.chdir("/")
    _check(libc.umount2(b"/.old", 2), "umount the old root")
    os.rmdir("/.old")
    _mount(libc, None, "/", None, MS_REMOUNT | MS_RDONLY | MS_NOSUID | MS_NODEV)
    os.setgroups([])
    os.setresgid(gid, gid, gid)
    os.setresuid(uid, uid, uid)  # every uid not 0: the capabilities go
    os.environ.update(HOME="/tmp", PATH="/usr/bin:/bin", USER="sync")
    _seccomp(libc, machine)
    return base_fd, trash_fd


def agent_main(a):
    base = os.path.abspath(a.base)
    jailed = not a.no_jail and os.geteuid() == 0 and sys.platform.startswith("linux")
    if a.jail and not jailed:
        sys.stderr.write("agent: --jail needs root on Linux (and no --no-jail)\n")
        sys.exit(2)

    def sweep(tree):
        # the only agent process: temp files are of puts it never finished (killed, the VM stopped)
        try:
            n = tree.sweep_temp()
        finally:
            tree.close()
        if n:
            sys.stderr.write("agent: removed %d temp files left by an earlier run\n" % n)

    def run(rfd, wfd, first=False):
        if jailed:
            b, t = jail(base, a.trash)
            # SIGTERM (a newer link replaces this one): shut the link down, so serve ends as on a
            # dropped link and a put in progress removes its temp file
            signal.signal(signal.SIGTERM, lambda *_: _shutdown(rfd))
            if first:  # in the jail: root never walks /work
                sweep(Tree(JAIL_WORK, fsync=False, fd=os.dup(b)))
            serve(base, a.trash, rfd, wfd, not a.no_fsync, a.timeout,
                  fds={"base_fd": b, "trash_fd": t, "path_base": JAIL_WORK})
        else:
            serve(base, a.trash, rfd, wfd, not a.no_fsync, a.timeout)

    if a.stdio:
        # one process per link: another one may be in the middle of a put (it cleans up after
        # itself when its link ends or stalls)
        return run(0, 1)
    if os.path.isdir(base) and not jailed:
        sweep(Tree(base, fsync=False))
    if a.vsock is not None:
        ls = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
        ls.bind((socket.VMADDR_CID_ANY, a.vsock))
    else:
        if os.path.exists(a.unix):
            os.unlink(a.unix)
        ls = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        ls.bind(a.unix)
    ls.listen(4)
    if jailed:
        return listen_jailed(ls, run)
    # one host process per VM: a new connection replaces the one before it, whose thread may be
    # waiting on a link the host already gave up on (shutdown wakes it; close would not)
    lock = threading.Lock()
    current = [None]
    while True:
        c, _ = ls.accept()
        with lock:
            if current[0] is not None:
                sys.stderr.write("agent: a new link replaces the previous one\n")
                try:
                    current[0].shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
            current[0] = c

        def serve_thread(c=c):
            try:
                serve(base, a.trash, c.fileno(), c.fileno(), not a.no_fsync, a.timeout)
            finally:
                with lock:
                    c.close()
                    if current[0] is c:
                        current[0] = None

        threading.Thread(target=serve_thread, daemon=True).start()


def _shutdown(fd):
    try:
        socket.socket(fileno=os.dup(fd)).shutdown(socket.SHUT_RDWR)
    except OSError:
        os._exit(143)  # not a socket (stdio): nothing to wake, end now


def listen_jailed(ls, run):
    """The listener stays root (vsock); each link is served by a jailed child, and only the child
    holds the link (the host sees it close when the child ends). A new link replaces the one
    before it: a SIGTERM makes that child shut its link down, clean up and exit."""
    current = None  # the pid of the child serving the newest link
    first = True  # its child sweeps the temp files (see agent_main)
    while True:
        c, _ = ls.accept()
        while True:  # reap the children that ended (a reaped pid is never signalled again)
            try:
                pid, _ = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                break
            if not pid:
                break
            if pid == current:
                current = None
        if current is not None:
            sys.stderr.write("agent: a new link replaces the previous one\n")
            try:
                os.kill(current, signal.SIGTERM)
            except ProcessLookupError:
                pass
        pid = os.fork()
        if pid == 0:
            ls.close()
            try:
                run(c.fileno(), c.fileno(), first)
            except BaseException as e:  # noqa: BLE001 - the child reports and ends, the listener stays
                sys.stderr.write("agent: %s\n" % e)
                os._exit(1)
            os._exit(0)
        c.close()
        current = pid
        first = False


def manifest_main(a):
    t = Tree(os.path.abspath(a.dir))
    names = tuple(a.exclude) if a.exclude else DEFAULT_EXCLUDE
    out = {p: list(key_of(r)) for p, r in t.scan(names).items()}
    json.dump(out, sys.stdout, sort_keys=True)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    g = sub.add_parser("agent")
    g.add_argument("--base", required=True)
    g.add_argument("--trash", required=True)
    g.add_argument("--no-fsync", action="store_true")
    j = g.add_mutually_exclusive_group()
    j.add_argument("--jail", action="store_true", help="fail unless the agent can jail itself (the default as root on Linux)")
    j.add_argument("--no-jail", action="store_true", help="as root: serve without the jail (tests only)")
    g.add_argument("--timeout", type=float, default=30.0,
                   help="seconds a frame or a file may stall (or the host not read) before the link is dropped")
    x = g.add_mutually_exclusive_group(required=True)
    x.add_argument("--vsock", type=int)
    x.add_argument("--unix")
    x.add_argument("--stdio", action="store_true")
    m = sub.add_parser("manifest")
    m.add_argument("dir")
    m.add_argument("--exclude", action="append")
    a = ap.parse_args()
    if a.cmd == "agent":
        agent_main(a)
    elif a.cmd == "manifest":
        manifest_main(a)
    else:
        ap.print_help()
        sys.exit(2)


if __name__ == "__main__":
    main()
