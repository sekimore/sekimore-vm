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
  * agent: serves one VM's folders to the host: scan (with sha256), get, put, delete, mkdir, rmdir.
    It is untrusted by the host: folders.py validates everything it sends.

  sync.py agent --base /srv/work --trash /srv/sync-trash (--vsock PORT | --unix PATH | --stdio) [--timeout S]
  sync.py manifest DIR [--exclude NAME ...]   JSON {path: [type, sha256, exec]} (the tests' oracle)
"""

import argparse
import errno
import functools
import hashlib
import json
import os
import secrets
import select
import socket
import stat
import struct
import sys
import threading
import time
import unicodedata

PROTO = 1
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


# ---- the tree -------------------------------------------------------------------------------------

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
    """Where replaced and deleted files go: <root>/<stamp>/<path>, never unlinked."""

    def __init__(self, root):
        os.makedirs(root, exist_ok=True)
        self.root = root

    def keep(self, dfd, name, path):
        d = os.path.join(self.root, stamp(), os.path.dirname(path))
        os.makedirs(d, exist_ok=True)
        dst = os.path.join(d, os.path.basename(path))
        i = 0
        while os.path.lexists(dst + ("" if i == 0 else ".%d" % i)):
            i += 1
        dst += "" if i == 0 else ".%d" % i
        st = os.stat(name, dir_fd=dfd, follow_symlinks=False)
        if stat.S_ISDIR(st.st_mode):
            raise OSError("refusing to keep a directory: %s" % path)
        os.rename(name, dst, src_dir_fd=dfd)
        return dst


class Tree:
    """A directory tree reached only through its root fd. readonly: files 0444/0555 and
    directories 0555, made writable only for the moment of an operation (vm-to-host)."""

    def __init__(self, root, readonly=False, fsync=True):
        self.root = root
        self.fd = os.open(root, O_DIR)
        self.readonly = readonly
        self.fsync = fsync
        self.cache = {}

    def close(self):
        os.close(self.fd)

    def opendir(self, comps, create=False):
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
        """sha256 of a regular file, or None when it changed while being read. PermissionError
        when it cannot be read at all."""
        try:
            fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | O_CLOEXEC, dir_fd=dfd)
        except PermissionError:
            raise
        except OSError:
            return None
        try:
            st1 = os.fstat(fd)
            if not stat.S_ISREG(st1.st_mode) or st1.st_ino != st.st_ino:
                return None
            h = hashlib.sha256()
            while True:
                b = os.read(fd, CHUNK)
                if not b:
                    break
                h.update(b)
            st2 = os.fstat(fd)
            if (st2.st_size, st2.st_mtime_ns) != (st1.st_size, st1.st_mtime_ns):
                return None
            return h.hexdigest()
        finally:
            os.close(fd)

    def _rec(self, dfd, name, path, st):
        m = st.st_mode
        if stat.S_ISDIR(m):
            return ["d", 0, 0, 0, False, None]
        if stat.S_ISREG(m):
            ck = (st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)
            c = self.cache.get(path)
            if c and c[0] == ck:
                sha = c[1]
            else:
                try:
                    sha = self._hash(dfd, name, st)
                except PermissionError:
                    return ["u", 0, st.st_mtime_ns, st.st_ino, False, None]
                if sha is not None:
                    self.cache[path] = (ck, sha)
            return ["f", st.st_size, st.st_mtime_ns, st.st_ino, bool(m & 0o100), sha]
        if stat.S_ISLNK(m):
            return ["l", 0, st.st_mtime_ns, st.st_ino, False, None]
        return ["o", 0, st.st_mtime_ns, st.st_ino, bool(m & 0o7000), None]

    def scan(self, names=DEFAULT_EXCLUDE, subtrees=(), limit=2000000):
        """{path: [type, size, mtime_ns, ino, exec, sha256]}: f file, d dir, l link, o other,
        u unreadable. Links are listed, never followed; a file whose sha256 is None was changing."""
        out = {}
        todo = [[]]
        while todo:
            comps = todo.pop()
            try:
                dfd = self.opendir(comps)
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
            fd = os.open(comps[-1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | O_CLOEXEC, dir_fd=dfd)
        finally:
            os.close(dfd)
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            os.close(fd)
            raise OSError("not a regular file: %s" % path)
        return fd, st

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

    def write(self, path, chunks, size, sha, exe, expect, hist):
        """Install a file atomically. chunks is consumed to the end in every case."""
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
            if self.current(dfd, comps[-1]) != expect:
                raise Changed("the target changed since the scan")
            with self.writable(dfd):
                if expect is not None:
                    hist.keep(dfd, comps[-1], path)
                # link, not rename: a file saved there since the check is never replaced
                try:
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
            if self.fsync:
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

    def delete(self, path, expect, hist):
        comps = path.split("/")
        dfd = self.opendir(comps[:-1])
        try:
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

    def __init__(self, base, trash, fsync=True):
        self.base, self.trash, self.fsync = base, trash, fsync
        self.trees = {}

    def tree(self, root):
        if not isinstance(root, str) or not (root == self.base or root.startswith(self.base.rstrip("/") + "/")):
            raise ProtoError("folder outside %s: %r" % (self.base, root))
        if root not in self.trees:
            rel = root[len(self.base):].strip("/")
            if rel and path_problem(rel):
                raise ProtoError("bad folder %r" % root)
            base = Tree(self.base, fsync=self.fsync)
            try:
                os.close(base.opendir(rel.split("/") if rel else [], create=True))
            finally:
                base.close()
            self.trees[root] = (Tree(root, fsync=self.fsync), History(os.path.join(self.trash, rel or "_")), [None])
        return self.trees[root]

    def handle(self, conn, m):
        op = m.get("op")
        if op == "hello":
            return conn.send({"ok": True, "v": PROTO})
        t, hist, last = self.tree(m.get("root"))
        path = m.get("path")
        if op not in ("scan", "get") and path_problem(path):
            raise ProtoError("bad path %r" % (path,))
        if op == "scan":
            lst = t.scan(tuple(m.get("names", DEFAULT_EXCLUDE)), tuple(m.get("subtrees", ())))
            d = hashlib.sha256(json.dumps(lst, sort_keys=True).encode("utf-8", "surrogatepass")).hexdigest()
            if m.get("prev") == d:
                return conn.send({"same": True, "digest": d})
            return conn.send({"digest": d, "entries": lst})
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
            if op == "put":
                size = int(m["size"])
                t.write(path, conn.stream(size), size, m["sha"], bool(m.get("exec")), expect, hist)
            elif op == "delete":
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


def serve(base, trash, rfd, wfd, fsync=True, timeout=30.0):
    # a host that stops mid-frame or mid-file (it gave up, the link dropped without a close
    # reaching the VM) times out here, so a put's temp file is removed instead of left behind
    conn = Conn(rfd, wfd, timeout, idle_forever=True)
    agent = Agent(base, trash, fsync)
    try:
        while True:
            agent.handle(conn, conn.recv())
    except LinkError:
        pass
    except ProtoError as e:
        sys.stderr.write("agent: %s\n" % e)
    finally:
        for t, _, _ in agent.trees.values():
            t.close()


def agent_main(a):
    base = os.path.abspath(a.base)
    if a.stdio:
        # one process per link: another one may be in the middle of a put (it cleans up after
        # itself when its link ends or stalls)
        return serve(base, a.trash, 0, 1, not a.no_fsync, a.timeout)
    if os.path.isdir(base):
        # the only agent process: temp files are of puts it never finished (killed, the VM stopped)
        t = Tree(base, fsync=False)
        try:
            n = t.sweep_temp()
        finally:
            t.close()
        if n:
            sys.stderr.write("agent: removed %d temp files left by an earlier run\n" % n)
    if a.vsock is not None:
        ls = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
        ls.bind((socket.VMADDR_CID_ANY, a.vsock))
    else:
        if os.path.exists(a.unix):
            os.unlink(a.unix)
        ls = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        ls.bind(a.unix)
    ls.listen(4)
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

        def run(c=c):
            try:
                serve(base, a.trash, c.fileno(), c.fileno(), not a.no_fsync, a.timeout)
            finally:
                with lock:
                    c.close()
                    if current[0] is c:
                        current[0] = None

        threading.Thread(target=run, daemon=True).start()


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
