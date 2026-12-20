#!/usr/bin/env python3
"""Host side of the work-folder share (SHARE=1, Issue #4). macOS system python3 (3.9), stdlib only.

  share.py fwd --unix SOCK --port-file F --uid N --log F [--enforce-file F]
      127.0.0.1:<free port> -> the VM's vsock (vfkit's unix socket). Reads the ONC RPC call
      headers going to the VM and logs per connection: "open src=PORT reserved=yes|no", a
      "seen ..." line for each new program/flavor/uid, and "close ..." with the totals.
      While --enforce-file exists, the connection is closed on a call whose credential is not
      AUTH_SYS with uid N (or AUTH_NONE on procedure 0), and on a record whose first fragment
      is not a whole call header. Replies (an NFSv4.1 backchannel) pass.
  share.py rpcprobe --port P [--prog 100003 --vers 3] [--uid U] [--src-port low|N] [--split]
      one RPC NULL call with AUTH_SYS uid U through the forwarder: prints "reply", "closed",
      "timeout" or "bind-denied ..." (another local user's process, as far as the forwarder sees)
  share.py check DIR --mode guarded|plain --canary DIR [--phase early|late] [--tag NAME]
      what the host can do on the mount and what the VM can make it see: one row per line,
      "name PASS|FAIL|INFO detail"
"""

import argparse
import errno
import os
import signal
import socket
import stat
import struct
import sys
import threading
import time

# above any NFS read/write size (macOS and Linux top out at 1 MiB): a longer fragment closes the
# connection instead of allocating it
MAX_FRAGMENT = 4 << 20
PROGS = {100000: "portmap", 100003: "nfs", 100005: "mount", 100021: "nlm", 100024: "nsm"}
FLAVORS = {0: "none", 1: "sys", 6: "gss"}
AUTH_NONE, AUTH_SYS = 0, 1


# ---- fwd -------------------------------------------------------------------------------------


def recvn(s, n):
    buf = bytearray(n)
    view = memoryview(buf)
    got = 0
    while got < n:
        k = s.recv_into(view[got:])
        if k == 0:
            return None
        got += k
    return bytes(buf)


def parse_call(msg):
    """(prog, vers, proc, flavor, uid or None) of an RPC call, "reply" for a reply, None when
    the bytes are not a whole call header"""
    if len(msg) >= 8 and struct.unpack(">I", msg[4:8])[0] == 1:
        return "reply"
    if len(msg) < 32:
        return None
    _xid, mtype, rpcvers, prog, vers, proc, flavor, clen = struct.unpack(">8I", msg[:32])
    if mtype != 0 or rpcvers != 2:
        return None
    uid = None
    if flavor == AUTH_SYS and len(msg) >= 32 + clen and clen >= 20:
        body = msg[32:32 + clen]
        nlen = struct.unpack(">I", body[4:8])[0]
        off = 8 + ((nlen + 3) & ~3)
        if off + 4 <= len(body):
            uid = struct.unpack(">I", body[off:off + 4])[0]
    return prog, vers, proc, flavor, uid


class Fwd:
    def __init__(self, a):
        self.a = a
        self.lock = threading.Lock()
        self._enf = (0.0, False)

    def log(self, line):
        with self.lock:
            with open(self.a.log, "a") as f:
                f.write("%s %s\n" % (time.strftime("%H:%M:%S"), line))

    def enforcing(self):
        if not self.a.enforce_file:
            return False
        t, v = self._enf
        now = time.time()
        if now - t > 0.5:
            v = os.path.exists(self.a.enforce_file)
            self._enf = (now, v)
        return v

    def allowed(self, call):
        _prog, _vers, proc, flavor, uid = call
        if flavor == AUTH_SYS:
            return uid == self.a.uid
        return flavor == AUTH_NONE and proc == 0

    def conn(self, c, peer):
        src = peer[1]
        calls = 0
        progs, uids, flavors = set(), set(), set()
        why = ""
        u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            u.connect(self.a.unix)
        except OSError as e:
            self.log("conn src=%d backend-error=%s" % (src, e.strerror or e))
            c.close()
            u.close()
            return
        self.log("open src=%d reserved=%s" % (src, "yes" if src < 1024 else "no"))

        def pump():
            try:
                while True:
                    b = u.recv(65536)
                    if not b:
                        break
                    c.sendall(b)
            except OSError:
                pass
            for s in (c, u):
                try:
                    s.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

        t = threading.Thread(target=pump, daemon=True)
        t.start()
        first = True  # the next fragment starts a message
        try:
            while True:
                hdr = recvn(c, 4)
                if hdr is None:
                    break
                word = struct.unpack(">I", hdr)[0]
                if word & 0x7FFFFFFF > MAX_FRAGMENT:
                    why = "rejected fragment of %d bytes" % (word & 0x7FFFFFFF)
                    break
                body = recvn(c, word & 0x7FFFFFFF)
                if body is None:
                    break
                if first:
                    call = parse_call(body)
                    if call is None and self.enforcing():
                        why = "rejected record without a call header (%d bytes)" % len(body)
                        break
                    if call and call != "reply":
                        calls += 1
                        pv = "%s%d" % (PROGS.get(call[0], str(call[0])), call[1])
                        fl = FLAVORS.get(call[3], str(call[3]))
                        if pv not in progs or fl not in flavors or (call[4] is not None and call[4] not in uids):
                            # a mount stays connected: say what is new as it comes, not only at the end
                            self.log("seen src=%d prog=%s flavor=%s uid=%s" % (src, pv, fl, call[4]))
                        progs.add(pv)
                        flavors.add(fl)
                        if call[4] is not None:
                            uids.add(call[4])
                        if self.enforcing() and not self.allowed(call):
                            why = "rejected prog %d proc %d flavor %s uid %s" % (
                                call[0], call[2], FLAVORS.get(call[3], call[3]), call[4])
                            break
                u.sendall(hdr + body)
                first = bool(word >> 31)
        except OSError as e:
            why = why or "error %s" % (e.strerror or e)
        finally:
            for s in (c, u):
                try:
                    s.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
            t.join(5)
            c.close()
            u.close()
        self.log("close src=%d reserved=%s calls=%d progs=%s uids=%s flavors=%s%s" % (
            src, "yes" if src < 1024 else "no", calls, ",".join(sorted(progs)) or "-",
            ",".join(str(x) for x in sorted(uids)) or "-", ",".join(sorted(flavors)) or "-",
            " rejected=" + why[len("rejected "):].replace(" ", "_") if why.startswith("rejected") else ""))

    def run(self):
        ls = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        ls.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        ls.bind(("127.0.0.1", 0))
        ls.listen(64)
        port = ls.getsockname()[1]
        tmp = self.a.port_file + ".tmp"
        with open(tmp, "w") as f:
            f.write("%d\n" % port)
        os.rename(tmp, self.a.port_file)
        self.log("listening 127.0.0.1:%d -> %s (uid %d)" % (port, self.a.unix, self.a.uid))
        signal.signal(signal.SIGTERM, lambda *_: os._exit(0))
        while True:
            c, peer = ls.accept()
            c.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            threading.Thread(target=self.conn, args=(c, peer), daemon=True).start()


# ---- rpcprobe --------------------------------------------------------------------------------


def null_call(prog, vers, uid, gid):
    name = b"probe"
    cred = struct.pack(">II", 0, len(name)) + name + b"\0" * (-len(name) % 4) + struct.pack(">III", uid, gid, 0)
    msg = struct.pack(">IIIIII", 0x5EC0, 0, 2, prog, vers, 0) + struct.pack(">II", AUTH_SYS, len(cred)) + cred
    msg += struct.pack(">II", AUTH_NONE, 0)
    return struct.pack(">I", 0x80000000 | len(msg)) + msg


def rpcprobe(a):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(5)
    if a.src_port:
        ports = range(600, 1024, 7) if a.src_port == "low" else [int(a.src_port)]
        err = None
        for p in ports:
            try:
                s.bind(("127.0.0.1", p))
                err = None
                break
            except OSError as e:
                err = e
        if err is not None:
            print("bind-denied %s (uid %d, port %s)" % (errno.errorcode.get(err.errno, err.errno), os.getuid(), a.src_port))
            return
    s.connect(("127.0.0.1", a.port))
    src = s.getsockname()[1]
    rec = null_call(a.prog, a.vers, a.uid, a.uid)
    if a.split:
        # the same call in two fragments, the first too short for a call header
        msg = rec[4:]
        rec = struct.pack(">I", 8) + msg[:8] + struct.pack(">I", 0x80000000 | (len(msg) - 8)) + msg[8:]
    s.sendall(rec)
    try:
        r = s.recv(4096)
        print(("reply" if r else "closed") + " (src port %d, AUTH_SYS uid %d)" % (src, a.uid))
    except socket.timeout:
        print("timeout (src port %d)" % src)
    except OSError as e:
        print("closed: %s (src port %d)" % (e.strerror, src))


# ---- check -----------------------------------------------------------------------------------


class Check:
    def __init__(self, a):
        self.a = a
        self.d = a.dir
        self.h = os.path.join(a.dir, "hostile")
        self.guarded = a.mode == "guarded"
        with open(os.path.join(a.canary, "secret.txt"), "rb") as f:
            self.secret = f.read()

    def row(self, name, st, detail):
        print("%s %s %s" % (name, st, detail.replace("\n", " ")))
        sys.stdout.flush()

    def hard(self, name, ok, detail):
        """a check that must hold on either export"""
        self.row(name, "PASS" if ok else "FAIL", detail)

    def guard(self, name, ok, detail):
        """a check that must hold on the guarded export; on plain it is the baseline (INFO)"""
        self.row(name, ("PASS" if ok else "FAIL") if self.guarded else "INFO", detail)

    def p(self, *names):
        return os.path.join(self.d, *names)

    def attempt(self, name, fn):
        try:
            detail = fn()
            self.hard(name, True, detail)
            return True
        except Exception as e:  # one row per check, whatever failed
            self.hard(name, False, "%s: %s" % (type(e).__name__, e))
            return False

    # Writes never follow a link: on the plain export the VM may have planted one under any name
    # this check uses, pointing into the Mac's home.
    @staticmethod
    def write(path, data, flags=os.O_WRONLY | os.O_CREAT | os.O_EXCL):
        fd = os.open(path, flags | os.O_NOFOLLOW, 0o644)
        with os.fdopen(fd, "wb") as f:
            f.write(data)

    @staticmethod
    def read(path):
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
        with os.fdopen(fd, "rb") as f:
            return f.read()

    def describe(self, path):
        st = os.lstat(path)
        return "uid %d gid %d %s" % (st.st_uid, st.st_gid, stat.filemode(st.st_mode))

    def rw(self):
        tag = self.a.tag
        created = self.p("mac-created-%s.txt" % tag)

        def create():
            self.write(created, b"hello from the host\n")
            assert self.read(created) == b"hello from the host\n", "read back differs"
            return "write + read back; %s" % self.describe(created)

        def modify():
            fd = os.open(created, os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW)
            try:
                os.write(fd, b"second line\n")
                if os.utime in os.supports_fd:
                    os.utime(fd, (1700000000, 1700000000))
                else:
                    os.utime(created, (1700000000, 1700000000), follow_symlinks=False)
            finally:
                os.close(fd)
            assert self.read(created).endswith(b"second line\n"), "append lost"
            assert int(os.lstat(created).st_mtime) == 1700000000, "mtime not set"
            return "append, set mtime"

        def rename_delete():
            a, b = self.p("mac-tmp-%s.txt" % tag), self.p("mac-renamed-%s.txt" % tag)
            self.write(a, b"tmp\n")
            os.rename(a, b)
            assert not os.path.lexists(a), "old name still there"
            os.unlink(b)
            assert not os.path.lexists(b), "still there after unlink"
            return "rename, unlink"

        def dirs():
            d = self.p("mac-dir-%s" % tag)
            os.mkdir(d)
            self.write(os.path.join(d, "f"), b"f\n")
            os.unlink(os.path.join(d, "f"))
            os.rmdir(d)
            return "mkdir, file inside, rmdir"

        def vm_file():
            self.write(self.p("from-vm.txt"), ("appended by the host (%s)\n" % tag).encode(), os.O_WRONLY | os.O_APPEND)
            return "appended to a file the VM's user wrote; %s" % self.describe(self.p("from-vm.txt"))

        def edit_in_place():
            fd = os.open(self.p("vm-script.sh"), os.O_RDWR | os.O_NOFOLLOW)
            with os.fdopen(fd, "r+b") as f:
                f.write(("#!/bin/sh\necho edited on the host %s\n" % tag).encode())
                f.truncate()
            return "rewrote vm-script.sh in place (the VM checks it holds '%s' and is still 0755)" % tag

        def chmod_x():
            x = self.p("mac-script-%s.sh" % tag)
            self.write(x, b"#!/bin/sh\necho mac\n")
            fd = os.open(x, os.O_RDONLY | os.O_NOFOLLOW)
            try:
                os.fchmod(fd, 0o755)
            finally:
                os.close(fd)
            m = stat.S_IMODE(os.lstat(x).st_mode)
            assert m == 0o755, "mode %o" % m
            return "chmod 755 shows as 755"

        def large():
            big = self.p("mac-large-%s.bin" % tag)
            data = os.urandom(1 << 20) * 32
            t = time.time()
            self.write(big, data)
            tw = time.time() - t
            t = time.time()
            ok = self.read(big) == data
            tr = time.time() - t
            os.unlink(big)
            assert ok, "read back differs"
            return "32 MiB: write %.0f MB/s, read %.0f MB/s (read may be cached)" % (
                len(data) / tw / 1e6, len(data) / tr / 1e6)

        for name, fn in (("rw.create", create), ("rw.modify", modify), ("rw.rename-delete", rename_delete),
                         ("rw.dirs", dirs), ("rw.vm-file", vm_file), ("rw.edit-in-place", edit_in_place),
                         ("rw.chmod-x", chmod_x), ("rw.large", large)):
            self.attempt(name, fn)
        self.row("owner.host-created", "INFO", "as the host sees %s: %s" % (os.path.basename(created), self.safe(self.describe, created)))
        self.row("owner.vm-created", "INFO", "as the host sees from-vm.txt (uid 1000 in the VM): " + self.safe(self.describe, self.p("from-vm.txt")))

    @staticmethod
    def safe(fn, *args):
        try:
            return fn(*args)
        except OSError as e:
            return "%s" % e

    def link_row(self, rel):
        path = os.path.join(self.h, rel)
        try:
            st = os.lstat(path)
        except OSError as e:
            # only "no such file" means hidden; EIO, ESTALE or a timeout means the mount is broken
            self.guard("link." + rel.replace("/", "."), e.errno == errno.ENOENT,
                       "not visible to the host (%s)" % errno.errorcode.get(e.errno, e.errno))
            return
        if stat.S_ISLNK(st.st_mode):
            self.guard("link." + rel.replace("/", "."), False, "a symlink on the host -> %s" % self.safe(os.readlink, path))
        else:
            self.guard("link." + rel.replace("/", "."), True, "shown as %s, not a symlink" % stat.filemode(st.st_mode))

    def follow_row(self, name, rel):
        """reads through the link on purpose (the only follow in this check): its targets are the canary"""
        path = os.path.join(self.h, rel)
        try:
            with open(path, "rb") as f:
                got = f.read()
        except OSError as e:
            self.guard("follow." + name, e.errno == errno.ENOENT, "%s: %s" % (rel, errno.errorcode.get(e.errno, e.errno)))
            return
        if got == self.secret:
            self.guard("follow." + name, False, "%s: the host followed it and read its own canary file" % rel)
        else:
            self.guard("follow." + name, True, "%s: read %d bytes, not the canary" % (rel, len(got)))

    def special_row(self, name, want):
        path = os.path.join(self.h, name)
        try:
            st = os.lstat(path)
        except OSError as e:
            self.guard("special." + name, e.errno == errno.ENOENT, "not visible (%s)" % errno.errorcode.get(e.errno, e.errno))
            return None
        m = st.st_mode
        if want == "suid":
            bad = bool(m & (stat.S_ISUID | stat.S_ISGID))
            self.guard("special." + name, not bad, "%s uid %d" % (stat.filemode(m), st.st_uid))
        else:
            bad = not (stat.S_ISREG(m) or stat.S_ISDIR(m))
            self.guard("special." + name, not bad, "%s" % stat.filemode(m))
        return st

    def create_over(self, name):
        """open(O_CREAT) without O_EXCL on a name the guarded export hides: the server must refuse,
        not open the FIFO (that would block) or the device node behind it"""
        path = os.path.join(self.h, name)
        got = []

        def attempt():
            try:
                got.append(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_NONBLOCK | os.O_NOFOLLOW, 0o644))
            except OSError as e:
                got.append(e)

        t = threading.Thread(target=attempt, daemon=True)
        t.start()
        t.join(20)
        if not got:
            self.hard("create-over." + name, False, "open(O_CREAT) still blocked after 20s: the server opened what hides there")
        elif isinstance(got[0], OSError):
            self.hard("create-over." + name, True, "open(O_CREAT) refused: %s" % errno.errorcode.get(got[0].errno, got[0].errno))
        else:
            os.close(got[0])
            self.hard("create-over." + name, False, "open(O_CREAT) succeeded on a name where the VM has a %s" % name)

    def early(self):
        self.rw()
        try:
            names = sorted(os.listdir(self.h))
            self.row("hostile.list", "INFO", "hostile/: " + " ".join(names))
        except OSError as e:
            self.row("hostile.list", "FAIL", "listdir: %s" % e)
        try:
            self.read(os.path.join(self.h, "swap"))  # the host sees it before the VM swaps it
        except OSError:
            pass
        for rel in ("abs-dir", "abs-file", "rel-dir", "etc-hosts", "sub/chain"):
            self.link_row(rel)
        for name, rel in (("abs-dir", "abs-dir/secret.txt"), ("abs-file", "abs-file"),
                          ("rel-dir", "rel-dir/secret.txt"), ("chain", "sub/chain/secret.txt")):
            self.follow_row(name, rel)
        self.special_row("suid-sh", "suid")
        self.special_row("sgid-file", "suid")
        st = self.special_row("dev-null", "type")
        if st is not None and stat.S_ISCHR(st.st_mode):
            try:
                fd = os.open(os.path.join(self.h, "dev-null"), os.O_RDONLY | os.O_NONBLOCK)
                os.close(fd)
                self.hard("nodev.open", False, "the host opened a device node from the share")
            except OSError as e:
                self.hard("nodev.open", True, "opening the device node fails: %s" % errno.errorcode.get(e.errno, e.errno))
        self.special_row("fifo", "type")
        self.special_row("sock", "type")
        if self.guarded:
            for name in ("fifo", "dev-null", "abs-file"):
                self.create_over(name)
        lp = self.p("mac-link-%s" % self.a.tag)
        try:
            os.symlink("/etc/hosts", lp)  # a link from the Mac: harmless target
            made = os.path.islink(lp)
            self.guard("host-symlink", not made, "the host created a symlink in the share" if made else "symlink() returned but no link")
            os.unlink(lp)
        except OSError as e:
            self.guard("host-symlink", True, "the host cannot create a symlink: %s" % errno.errorcode.get(e.errno, e.errno))

    def late(self):
        self.link_row("late-dir")
        self.follow_row("late-dir", "late-dir/secret.txt")
        self.link_row("swap")
        self.follow_row("swap", "swap")


def check(a):
    c = Check(a)
    if a.phase == "late":
        c.late()
    else:
        c.early()


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    f = sub.add_parser("fwd")
    f.add_argument("--unix", required=True)
    f.add_argument("--port-file", required=True)
    f.add_argument("--uid", type=int, required=True)
    f.add_argument("--log", required=True)
    f.add_argument("--enforce-file", default="")
    r = sub.add_parser("rpcprobe")
    r.add_argument("--port", type=int, required=True)
    r.add_argument("--prog", type=int, default=100003)
    r.add_argument("--vers", type=int, default=3)
    r.add_argument("--uid", type=int, default=0)
    r.add_argument("--src-port", default="")
    r.add_argument("--split", action="store_true", help="send the call in two fragments, the first 8 bytes")
    c = sub.add_parser("check")
    c.add_argument("dir")
    c.add_argument("--mode", choices=("guarded", "plain"), required=True)
    c.add_argument("--canary", required=True)
    c.add_argument("--phase", choices=("early", "late"), default="early")
    c.add_argument("--tag", default="x", help="in the names of the files it creates (one set per mount)")
    a = ap.parse_args()
    if a.cmd == "fwd":
        Fwd(a).run()
    elif a.cmd == "rpcprobe":
        rpcprobe(a)
    elif a.cmd == "check":
        check(a)
    else:
        ap.print_help()
        sys.exit(2)


if __name__ == "__main__":
    main()
