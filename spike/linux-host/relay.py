#!/usr/bin/env python3
"""The cable between two VMs, in user space (Issue #39).

Each end is a vhost-user-net backend: the VMM (cloud-hypervisor, QEMU) connects to a unix socket
here and gives the relay its guest's memory and rings. Frames the guest sends on one end go to the
other end's guest, and nowhere else: no host network stack, no TAP, no root.

    relay.py --a vhost-user:<sock> --b vhost-user:<sock> [--stats <json>]
    relay.py --a vhost-user:<sock> --b stream-to:<sock>  (stream: QEMU's netdev stream framing,
                                                         a 4-byte big-endian length, then the frame;
                                                         stream: listens, stream-to: connects, e.g.
                                                         to passt --socket)

The gw VM's WAN goes through here too (vhost-user to passt's stream socket), not to passt's own
vhost-user mode: passt 2025_05_03 there marks every frame "checksum valid" and leaves TCP
checksums out (tcp_vu.c, `no_tcp_csum`), which breaks every flow the gw VM forwards.

- An end that reconnects (a VMM restarted, a VM restored) replaces its old connection.
- Frames sent while the other end is down or has no receive buffer are queued (at most BACKLOG),
  then dropped and counted, like an unplugged cable.
- Frames shorter than an Ethernet header or longer than 65535 bytes are dropped and counted.
- Standard library only. Split virtqueues, no offloads (the guests checksum their own frames), no
  multiqueue, no indirect descriptors, no event index: what a two-VM cable needs and no more.

The product's relay would be Rust (rust-vmm's vhost-user-backend and virtio-queue crates); this
one is the spike's stand-in, to learn whether the wiring works without root.
"""
import argparse
import collections
import json
import mmap
import os
import selectors
import signal
import socket
import struct
import sys
import time

# vhost-user requests (the frontend's), docs/interop/vhost-user.rst in QEMU
GET_FEATURES, SET_FEATURES, SET_OWNER, RESET_OWNER, SET_MEM_TABLE = 1, 2, 3, 4, 5
SET_LOG_BASE, SET_LOG_FD = 6, 7
SET_VRING_NUM, SET_VRING_ADDR, SET_VRING_BASE, GET_VRING_BASE = 8, 9, 10, 11
SET_VRING_KICK, SET_VRING_CALL, SET_VRING_ERR = 12, 13, 14
GET_PROTOCOL_FEATURES, SET_PROTOCOL_FEATURES, GET_QUEUE_NUM, SET_VRING_ENABLE = 15, 16, 17, 18
SEND_RARP, NET_SET_MTU = 19, 20
NAMES = {1: "GET_FEATURES", 2: "SET_FEATURES", 3: "SET_OWNER", 4: "RESET_OWNER", 5: "SET_MEM_TABLE",
         6: "SET_LOG_BASE", 7: "SET_LOG_FD", 8: "SET_VRING_NUM", 9: "SET_VRING_ADDR",
         10: "SET_VRING_BASE", 11: "GET_VRING_BASE", 12: "SET_VRING_KICK", 13: "SET_VRING_CALL",
         14: "SET_VRING_ERR", 15: "GET_PROTOCOL_FEATURES", 16: "SET_PROTOCOL_FEATURES",
         17: "GET_QUEUE_NUM", 18: "SET_VRING_ENABLE", 19: "SEND_RARP", 20: "NET_SET_MTU"}
VERSION, REPLY, NEED_REPLY = 0x1, 0x4, 0x8

F_MRG_RXBUF = 1 << 15
F_PROTOCOL_FEATURES = 1 << 30
F_VERSION_1 = 1 << 32
FEATURES = F_VERSION_1 | F_PROTOCOL_FEATURES
PF_REPLY_ACK = 1 << 3
PROTOCOL_FEATURES = PF_REPLY_ACK

D_NEXT, D_WRITE, D_INDIRECT = 1, 2, 4
AVAIL_F_NO_INTERRUPT = 1
RXQ, TXQ = 0, 1
MIN_FRAME, MAX_FRAME = 14, 65535
BACKLOG = 1024
DEBUG = os.environ.get("RELAY_DEBUG") == "1"
HDR = struct.Struct("<III")


def log(*a):
    sys.stderr.write("relay: %s %s\n" % (time.strftime("%H:%M:%S"), " ".join(str(x) for x in a)))
    sys.stderr.flush()


class Mem:
    """the guest's memory as the VMM gave it (SET_MEM_TABLE): regions by guest address and by the
    VMM's own address (the ring addresses are the VMM's)"""

    def __init__(self):
        self.regions = []   # (gpa, size, uaddr, mmap, offset into the mmap)

    def close(self):
        for r in self.regions:
            try:
                r[3].close()
            except (BufferError, ValueError):
                pass
        self.regions = []

    def gpa(self, addr, length):
        for gpa, size, _, mm, off in self.regions:
            if gpa <= addr and addr + length <= gpa + size:
                return mm, off + addr - gpa
        raise ValueError("guest address %#x+%d outside the memory table" % (addr, length))

    def ua(self, addr):
        for _, size, uaddr, mm, off in self.regions:
            if uaddr <= addr < uaddr + size:
                return mm, off + addr - uaddr
        raise ValueError("ring address %#x outside the memory table" % addr)


class Vring:
    def __init__(self):
        self.num = 0
        self.desc = self.avail = self.used = None   # (mmap, offset)
        self.last_avail = 0
        self.kick = self.call = None
        self.enabled = False
        # started by SET_VRING_KICK, stopped by GET_VRING_BASE (vhost-user spec, "Starting and
        # stopping rings"). SET_VRING_ENABLE alone does not start it: QEMU sends it on `cont`
        # before the new base and addresses, and a frame put on the ring then was handed to the
        # guest twice (the guest: "input.0:id N is not a head")
        self.started = False

    def ready(self):
        return self.started and self.enabled and self.desc is not None and self.num > 0

    def pop(self):
        """the next available descriptor chain: (head, [(mmap, offset, length, writable)]) or None"""
        mm, o = self.avail
        if struct.unpack_from("<H", mm, o + 2)[0] == self.last_avail:
            return None
        head = struct.unpack_from("<H", mm, o + 4 + 2 * (self.last_avail % self.num))[0]
        self.last_avail = (self.last_avail + 1) & 0xFFFF
        return head

    def chain(self, mem, head):
        dm, do = self.desc
        out, i = [], head
        for _ in range(self.num):
            addr, ln, flags, nxt = struct.unpack_from("<QIHH", dm, do + 16 * (i % self.num))
            if flags & D_INDIRECT:
                raise ValueError("indirect descriptor (not offered)")
            mm, off = mem.gpa(addr, ln)
            out.append((mm, off, ln, bool(flags & D_WRITE)))
            if not flags & D_NEXT:
                return out
            i = nxt
        raise ValueError("descriptor chain loops")

    def push(self, head, length):
        mm, o = self.used
        idx = struct.unpack_from("<H", mm, o + 2)[0]
        struct.pack_into("<II", mm, o + 4 + 8 * (idx % self.num), head, length)
        struct.pack_into("<H", mm, o + 2, (idx + 1) & 0xFFFF)

    def notify(self):
        am, ao = self.avail
        if self.call is not None and not struct.unpack_from("<H", am, ao)[0] & AVAIL_F_NO_INTERRUPT:
            try:
                os.write(self.call, struct.pack("<Q", 1))
            except OSError:
                pass


class End:
    """one end of the cable: its listening socket, its connection, its counters"""

    def __init__(self, relay, name, spec):
        self.relay, self.name = relay, name
        self.kind, _, self.path = spec.partition(":")
        if self.kind not in ("vhost-user", "stream", "stream-to") or not self.path:
            raise SystemExit("bad end %r: vhost-user:<sock>, stream:<sock> or stream-to:<sock>" % spec)
        self.peer = None
        self.conn = None
        self.backlog = collections.deque()
        self.c = collections.Counter()
        self.reset()
        self.next_dial = 0
        if self.kind == "stream-to":
            self.lsock = None
            return
        try:
            os.unlink(self.path)
        except FileNotFoundError:
            pass
        self.lsock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        old = os.umask(0o077)   # only this user may connect (the socket is the cable)
        try:
            self.lsock.bind(self.path)
        finally:
            os.umask(old)
        self.lsock.listen(1)
        self.lsock.setblocking(False)
        relay.sel.register(self.lsock, selectors.EVENT_READ, ("accept", self))

    def reset(self):
        self.mem = Mem()
        self.vq = [Vring(), Vring()]
        self.features = 0
        self.protocol = 0
        self.inbuf = b""

    def drop_conn(self, why):
        if self.conn is None:
            return
        log(self.name, "disconnected:", why)
        self.c["disconnects"] += 1
        sel = self.relay.sel
        for q in self.vq:
            for fd in (q.kick,):
                if fd is not None:
                    try:
                        sel.unregister(fd)
                    except (KeyError, ValueError):
                        pass
            for fd in (q.kick, q.call):
                if fd is not None:
                    os.close(fd)
        try:
            sel.unregister(self.conn)
        except (KeyError, ValueError):
            pass
        self.conn.close()
        self.conn = None
        self.mem.close()
        self.reset()

    def dial(self):
        """stream-to: (re)connect, at most once a second"""
        if self.conn is not None or time.time() < self.next_dial:
            return
        self.next_dial = time.time() + 1
        c = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            c.connect(self.path)
        except OSError:
            c.close()
            return
        self.attach(c)

    def accept(self):
        c, _ = self.lsock.accept()
        if self.conn is not None:
            self.drop_conn("replaced by a new connection")
        self.attach(c)

    def attach(self, c):
        self.conn = c
        self.c["connects"] += 1
        log(self.name, "connected (%s)" % self.kind)
        c.setblocking(self.kind == "vhost-user")   # vhost-user: one message at a time, blocking
        self.relay.sel.register(c, selectors.EVENT_READ, ("conn", self))
        if self.kind != "vhost-user":
            self.flush()

    # ---- frames in and out --------------------------------------------------------------------

    def hdr_len(self):
        return 12 if self.features & (F_VERSION_1 | F_MRG_RXBUF) else 10

    def send(self, frame):
        """a frame from the other end, for this end's guest"""
        if len(self.backlog) >= BACKLOG:
            self.c["dropped_backlog_full"] += 1
            return
        self.backlog.append(frame)

    def flush(self):
        if not self.backlog or self.conn is None:
            return
        if self.kind != "vhost-user":
            data = b"".join(struct.pack(">I", len(f)) + f for f in self.backlog)
            n = len(self.backlog)
            self.backlog.clear()
            try:
                self.conn.setblocking(True)
                self.conn.sendall(data)
                self.conn.setblocking(False)
                self.c["frames_out"] += n
            except OSError as e:
                self.drop_conn("write: %s" % e)
            return
        q = self.vq[RXQ]
        if not q.ready():
            return
        hl = self.hdr_len()
        used = 0
        while self.backlog:
            head = q.pop()
            if head is None:
                self.c["rx_no_buffer_waits"] += 1
                break
            frame = self.backlog.popleft()
            data = struct.pack("<BBHHHH", 0, 0, 0, 0, 0, 0)[:10] + (struct.pack("<H", 1) if hl == 12 else b"") + frame
            pos = 0
            try:
                for mm, off, ln, w in q.chain(self.mem, head):
                    if not w or pos >= len(data):
                        continue
                    n = min(ln, len(data) - pos)
                    mm[off:off + n] = data[pos:pos + n]
                    pos += n
            except ValueError as e:
                self.c["bad_descriptors"] += 1
                log(self.name, "rx:", e)
            if pos < len(data):
                self.c["dropped_short_buffer"] += 1
                pos = 0
            else:
                self.c["frames_out"] += 1
            q.push(head, pos)
            used += 1
        if used:
            q.notify()

    def deliver(self, frame):
        if not MIN_FRAME <= len(frame) <= MAX_FRAME:
            self.c["bad_frames"] += 1
            return
        self.c["frames_in"] += 1
        if self.peer.conn is None:
            self.peer.c["dropped_unplugged"] += 1
            return
        self.peer.send(frame)

    def tx(self):
        """the guest's transmit queue: every frame waiting, to the other end"""
        q = self.vq[TXQ]
        if not q.ready():
            return
        hl = self.hdr_len()
        n = 0
        while True:
            head = q.pop()
            if head is None:
                break
            try:
                parts = [(mm, off, ln) for mm, off, ln, w in q.chain(self.mem, head) if not w]
                # the guest sets the lengths: refuse before copying (up to all its memory otherwise)
                if sum(ln for _, _, ln in parts) > hl + MAX_FRAME:
                    self.c["bad_frames"] += 1
                else:
                    self.deliver(b"".join(bytes(mm[off:off + ln]) for mm, off, ln in parts)[hl:])
            except ValueError as e:
                self.c["bad_descriptors"] += 1
                log(self.name, "tx:", e)
            q.push(head, 0)
            n += 1
        if n:
            q.notify()
            self.peer.flush()

    def stream_in(self):
        try:
            b = self.conn.recv(1 << 18)
        except BlockingIOError:
            return
        except OSError as e:
            self.drop_conn("read: %s" % e)
            return
        if not b:
            self.drop_conn("closed")
            return
        self.inbuf += b
        while len(self.inbuf) >= 4:
            n = struct.unpack(">I", self.inbuf[:4])[0]
            if not MIN_FRAME <= n <= MAX_FRAME:
                self.c["bad_frames"] += 1
                self.drop_conn("bad frame length %d" % n)
                return
            if len(self.inbuf) < 4 + n:
                break
            self.deliver(self.inbuf[4:4 + n])
            self.inbuf = self.inbuf[4 + n:]
        self.peer.flush()

    # ---- vhost-user ---------------------------------------------------------------------------

    def recv_msg(self):
        fds = []
        data, anc, _, _ = self.conn.recvmsg(HDR.size, socket.CMSG_SPACE(8 * 4))
        for level, typ, cd in anc:
            if level == socket.SOL_SOCKET and typ == socket.SCM_RIGHTS:
                fds += list(struct.unpack("%di" % (len(cd) // 4), cd[:len(cd) - len(cd) % 4]))
        if not data:
            return None
        while len(data) < HDR.size:
            more = self.conn.recv(HDR.size - len(data))
            if not more:
                return None
            data += more
        req, flags, size = HDR.unpack(data)
        payload = b""
        while len(payload) < size:
            more, anc, _, _ = self.conn.recvmsg(size - len(payload), socket.CMSG_SPACE(8 * 4))
            for level, typ, cd in anc:
                if level == socket.SOL_SOCKET and typ == socket.SCM_RIGHTS:
                    fds += list(struct.unpack("%di" % (len(cd) // 4), cd[:len(cd) - len(cd) % 4]))
            if not more:
                return None
            payload += more
        return req, flags, payload, fds

    def reply(self, req, payload):
        self.conn.sendall(HDR.pack(req, VERSION | REPLY, len(payload)) + payload)

    def vhost_in(self):
        try:
            m = self.recv_msg()
        except OSError as e:
            self.drop_conn("read: %s" % e)
            return
        if m is None:
            self.drop_conn("closed")
            return
        req, flags, p, fds = m
        self.c["msg." + NAMES.get(req, str(req))] += 1
        if DEBUG:
            st = ["q%d en=%d la=%d used=%s avail=%s" % (i, q.enabled, q.last_avail,
                  struct.unpack_from("<H", *q.used[:1], q.used[1] + 2)[0] if q.used else "-",
                  struct.unpack_from("<H", *q.avail[:1], q.avail[1] + 2)[0] if q.avail else "-") for i, q in enumerate(self.vq)]
            log(self.name, NAMES.get(req, req), p[:16].hex(), len(fds), "|", "; ".join(st))
        replied = False
        try:
            replied = self.handle(req, p, fds)
        except (ValueError, struct.error, OSError) as e:
            log(self.name, "request %s failed: %s" % (NAMES.get(req, req), e))
            self.c["bad_requests"] += 1
            if flags & NEED_REPLY and self.protocol & PF_REPLY_ACK:
                self.reply(req, struct.pack("<Q", 1))
            return
        if flags & NEED_REPLY and self.protocol & PF_REPLY_ACK and not replied:
            self.reply(req, struct.pack("<Q", 0))

    def set_fd(self, attr, p, fds):
        idx = struct.unpack_from("<Q", p)[0]
        vq = self.vq[idx & 0xFF]
        old = getattr(vq, attr)
        if old is not None:
            if attr == "kick":
                try:
                    self.relay.sel.unregister(old)
                except (KeyError, ValueError):
                    pass
            os.close(old)
        fd = None if idx & 0x100 or not fds else fds.pop(0)
        setattr(vq, attr, fd)
        if attr == "kick":
            vq.started = True
        if attr == "kick" and fd is not None:
            os.set_blocking(fd, False)
            self.relay.sel.register(fd, selectors.EVENT_READ, ("kick", (self, idx & 0xFF)))
            # without protocol features a ring starts with its kick; with them, SET_VRING_ENABLE
            if not self.features & F_PROTOCOL_FEATURES:
                vq.enabled = True
            self.service(idx & 0xFF)

    def handle(self, req, p, fds):
        """one request; True when it already replied"""
        try:
            if req == GET_FEATURES:
                self.reply(req, struct.pack("<Q", FEATURES))
                return True
            if req == SET_FEATURES:
                self.features = struct.unpack_from("<Q", p)[0]
            elif req == GET_PROTOCOL_FEATURES:
                self.reply(req, struct.pack("<Q", PROTOCOL_FEATURES))
                return True
            elif req == SET_PROTOCOL_FEATURES:
                self.protocol = struct.unpack_from("<Q", p)[0] & PROTOCOL_FEATURES
            elif req == GET_QUEUE_NUM:
                self.reply(req, struct.pack("<Q", 2))
                return True
            elif req in (SET_OWNER, RESET_OWNER, SEND_RARP, NET_SET_MTU):
                pass
            elif req == SET_MEM_TABLE:
                n = struct.unpack_from("<I", p)[0]
                if len(fds) < n:
                    raise ValueError("memory table: %d regions, %d fds" % (n, len(fds)))
                self.mem.close()
                self.mem = Mem()
                for i in range(n):
                    gpa, size, uaddr, off = struct.unpack_from("<QQQQ", p, 8 + 32 * i)
                    fd = fds.pop(0)
                    try:
                        mm = mmap.mmap(fd, off + size, mmap.MAP_SHARED, mmap.PROT_READ | mmap.PROT_WRITE)
                    finally:
                        os.close(fd)
                    self.mem.regions.append((gpa, size, uaddr, mm, off))
                # ring addresses are re-sent after a new table; the old ones point into old maps
                for q in self.vq:
                    q.desc = q.avail = q.used = None
            elif req == SET_VRING_NUM:
                i, num = struct.unpack_from("<II", p)
                self.vq[i].num = num
            elif req == SET_VRING_ADDR:
                i, _fl, d, u, a, _log = struct.unpack_from("<IIQQQQ", p)
                q = self.vq[i]
                q.desc, q.used, q.avail = self.mem.ua(d), self.mem.ua(u), self.mem.ua(a)
            elif req == SET_VRING_BASE:
                i, base = struct.unpack_from("<II", p)
                self.vq[i].last_avail = base & 0xFFFF
            elif req == GET_VRING_BASE:
                i = struct.unpack_from("<I", p)[0]
                q = self.vq[i]
                q.started = False
                if q.kick is not None:
                    try:
                        self.relay.sel.unregister(q.kick)
                    except (KeyError, ValueError):
                        pass
                    os.close(q.kick)
                    q.kick = None
                self.reply(req, struct.pack("<II", i, q.last_avail))
                return True
            elif req == SET_VRING_KICK:
                self.set_fd("kick", p, fds)
            elif req == SET_VRING_CALL:
                self.set_fd("call", p, fds)
            elif req == SET_VRING_ERR:
                idx = struct.unpack_from("<Q", p)[0]
                if not idx & 0x100 and fds:
                    os.close(fds.pop(0))
            elif req == SET_VRING_ENABLE:
                i, on = struct.unpack_from("<II", p)
                self.vq[i].enabled = bool(on)
                if on:
                    self.service(i)
            elif req in (SET_LOG_BASE, SET_LOG_FD):
                raise ValueError("dirty logging (live migration) is not offered")
            else:
                raise ValueError("request %d not handled" % req)
            return False
        finally:
            for fd in fds:
                os.close(fd)

    def service(self, qi):
        q = self.vq[qi]
        if not q.ready():
            return
        if qi == TXQ:
            self.tx()
        else:
            self.flush()

    def counters(self):
        d = dict(self.c)
        d["connected"] = self.conn is not None
        d["backlog"] = len(self.backlog)
        return d


class Relay:
    def __init__(self, a, b, stats):
        self.sel = selectors.DefaultSelector()
        self.a = End(self, "a", a)
        self.b = End(self, "b", b)
        self.a.peer, self.b.peer = self.b, self.a
        self.stats = stats
        self.t0 = time.time()

    def write_stats(self):
        if not self.stats:
            return
        tmp = self.stats + ".tmp"
        with open(tmp, "w") as f:
            json.dump({"uptime": round(time.time() - self.t0, 1), "a": self.a.counters(),
                       "b": self.b.counters()}, f, indent=1, sort_keys=True)
        os.replace(tmp, self.stats)

    def run(self):
        stop = []
        for s in (signal.SIGTERM, signal.SIGINT):
            signal.signal(s, lambda *_: stop.append(1))
        last = 0
        while not stop:
            for e in (self.a, self.b):
                if e.kind == "stream-to":
                    e.dial()
            for key, _ in self.sel.select(timeout=0.5):
                what, obj = key.data
                if what == "accept":
                    obj.accept()
                elif what == "conn":
                    if obj.conn is None or key.fileobj is not obj.conn:
                        continue
                    if obj.kind == "vhost-user":
                        obj.vhost_in()
                    else:
                        obj.stream_in()
                elif what == "kick":
                    end, qi = obj
                    try:
                        os.read(key.fd, 8)
                    except (BlockingIOError, OSError):
                        pass
                    end.service(qi)
            if time.time() - last >= 1:
                # a receive queue the guest refilled without a kick we saw: try again
                for e in (self.a, self.b):
                    e.flush()
                self.write_stats()
                last = time.time()
        self.write_stats()


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--a", required=True, help="vhost-user:<sock> or stream:<sock>")
    ap.add_argument("--b", required=True, help="vhost-user:<sock> or stream:<sock>")
    ap.add_argument("--stats", help="write the counters here (JSON) every second and at exit")
    args = ap.parse_args()
    if os.geteuid() == 0:
        sys.exit("relay.py: refusing to run as root (the cable needs no privileges)")
    r = Relay(args.a, args.b, args.stats)
    log("listening:", args.a, args.b)
    r.run()


if __name__ == "__main__":
    main()
