#!/usr/bin/env python3
"""relay.py against a fake vhost-user frontend (what QEMU and cloud-hypervisor do: memory by fd,
split rings, eventfds), and against QEMU's stream framing. No VM, no root.
    python3 test/relay_test.py
"""
import json
import mmap
import os
import socket
import struct
import subprocess
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
RELAY = os.path.join(HERE, "..", "relay.py")
QSIZE = 64
MEM = 1 << 20
BASE_GPA = 0x40000000
FAKE_UADDR = 0x7F0000000000   # the "VMM's" address of the memory; rings are given in it


def eventfd():
    if hasattr(os, "eventfd"):
        return os.eventfd(0, os.EFD_NONBLOCK)
    r, w = os.pipe()   # python < 3.10: any fd the relay can read 8 bytes from / write 8 bytes to
    return r, w


class Frontend:
    """a VMM's side of one vhost-user-net device, enough to move frames"""

    def __init__(self, path, version1=True, resume=None):
        """resume: a Frontend whose memory and ring positions this one takes over (a VMM restored
        from a snapshot: the same guest memory, the rings' bases sent back with SET_VRING_BASE)"""
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        for _ in range(100):
            try:
                self.s.connect(path)
                break
            except (FileNotFoundError, ConnectionRefusedError):
                time.sleep(0.05)
        self.s.settimeout(5)
        if resume:
            self.fd, self.m = resume.fd, resume.m
            self.last_used, self.avail_idx = resume.last_used, resume.avail_idx
            self.next_buf, self.rx_addrs = resume.next_buf, getattr(resume, "rx_addrs", {})
        else:
            self.fd = os.memfd_create("guest")
            os.ftruncate(self.fd, MEM)
            self.m = mmap.mmap(self.fd, MEM)
            self.last_used = [0, 0]
            self.avail_idx = [0, 0]
            self.next_buf = 0x10000
        # layout: queue q's desc at q*0x4000, avail +0x1000, used +0x2000; buffers from 0x10000
        self.kick = [eventfd(), eventfd()]
        self.call = [eventfd(), eventfd()]
        self.hdr = 12 if version1 else 10
        feats = self.rpc(1)
        want = feats & ((1 << 32) | (1 << 30)) if version1 else feats & (1 << 30)
        self.send(2, struct.pack("<Q", want))
        self.rpc(15)
        self.send(16, struct.pack("<Q", 0))
        self.send(3)
        self.send(5, struct.pack("<II", 1, 0) + struct.pack("<QQQQ", BASE_GPA, MEM, FAKE_UADDR, 0), [self.fd])
        for q in (0, 1):
            b = q * 0x4000
            self.send(8, struct.pack("<II", q, QSIZE))
            self.send(9, struct.pack("<IIQQQQ", q, 0, FAKE_UADDR + b, FAKE_UADDR + b + 0x2000,
                                     FAKE_UADDR + b + 0x1000, 0))
            # the used index is where the next buffer the device takes starts
            base = struct.unpack_from("<H", self.m, b + 0x2000 + 2)[0] if resume else 0
            self.send(10, struct.pack("<II", q, base))
            self.send(13, struct.pack("<Q", q), [self._w(self.call[q])])
            self.send(12, struct.pack("<Q", q), [self._r(self.kick[q])])
            self.send(18, struct.pack("<II", q, 1))

    @staticmethod
    def _r(e):
        return e[0] if isinstance(e, tuple) else e

    @staticmethod
    def _w(e):
        return e[1] if isinstance(e, tuple) else e

    def send(self, req, payload=b"", fds=()):
        msg = struct.pack("<III", req, 1, len(payload)) + payload
        if fds:
            self.s.sendmsg([msg], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, struct.pack("%di" % len(fds), *fds))])
        else:
            self.s.sendall(msg)

    def rpc(self, req, payload=b""):
        self.send(req, payload)
        h = self.s.recv(12)
        _, flags, size = struct.unpack("<III", h)
        assert flags & 4
        data = self.s.recv(size)
        return struct.unpack("<Q", data)[0] if size == 8 else data

    def _post(self, q, chain):
        """chain: [(length, writable)] -> the head; the buffers are fresh each time"""
        b = q * 0x4000
        head = self.avail_idx[q] % QSIZE   # one descriptor per chain is enough for these tests
        assert len(chain) == 1
        ln, w = chain[0]
        addr = self.next_buf
        self.next_buf += (ln + 63) & ~63
        if self.next_buf > MEM - 0x10000:
            self.next_buf = 0x10000
        struct.pack_into("<QIHH", self.m, b + 16 * head, BASE_GPA + addr, ln, 2 if w else 0, 0)
        idx = self.avail_idx[q]
        struct.pack_into("<H", self.m, b + 0x1000 + 4 + 2 * (idx % QSIZE), head)
        self.avail_idx[q] = (idx + 1) & 0xFFFF
        struct.pack_into("<H", self.m, b + 0x1000 + 2, self.avail_idx[q])
        return addr

    def kick_q(self, q):
        os.write(self._w(self.kick[q]), struct.pack("<Q", 1))

    def transmit(self, frame):
        addr = self._post(1, [(self.hdr + len(frame), False)])
        self.m[addr:addr + self.hdr] = b"\0" * self.hdr
        self.m[addr + self.hdr:addr + self.hdr + len(frame)] = frame
        self.kick_q(1)

    def give_rx(self, n=8):
        self.rx_addrs = getattr(self, "rx_addrs", {})
        for _ in range(n):
            head = self.avail_idx[0] % QSIZE
            self.rx_addrs[head] = self._post(0, [(2048, True)])
        self.kick_q(0)

    def used(self, q):
        b = q * 0x4000 + 0x2000
        out = []
        idx = struct.unpack_from("<H", self.m, b + 2)[0]
        while self.last_used[q] != idx:
            out.append(struct.unpack_from("<II", self.m, b + 4 + 8 * (self.last_used[q] % QSIZE)))
            self.last_used[q] = (self.last_used[q] + 1) & 0xFFFF
        return out

    def receive(self, want, timeout=5):
        got, end = [], time.time() + timeout
        while len(got) < want and time.time() < end:
            for head, ln in self.used(0):
                a = self.rx_addrs[head]
                got.append(bytes(self.m[a + self.hdr:a + ln]))
            time.sleep(0.01)
        return got

    def vring_base(self, q):
        self.send(11, struct.pack("<II", q, 0))
        h = self.s.recv(12)
        return struct.unpack("<II", self.s.recv(struct.unpack("<III", h)[2]))

    def close(self, keep_memory=False):
        self.s.close()
        for e in self.kick + self.call:
            for fd in (e if isinstance(e, tuple) else (e,)):
                os.close(fd)
        if not keep_memory:
            self.m.close()
            os.close(self.fd)


def frame(i, size=100):
    eth = b"\x02\x5e\xc0\x00\x01\x02" + b"\x02\x5e\xc0\x00\x01\x01" + b"\x08\x00"
    body = struct.pack(">I", i) + bytes((i + k) & 0xFF for k in range(size - 4))
    return eth + body


class RelayTest(unittest.TestCase):
    def start(self, a, b):
        self.d = tempfile.mkdtemp()
        self.pa, self.pb = os.path.join(self.d, "a.sock"), os.path.join(self.d, "b.sock")
        self.stats = os.path.join(self.d, "stats.json")
        self.p = subprocess.Popen([sys.executable, RELAY, "--a", "%s:%s" % (a, self.pa), "--b", "%s:%s" % (b, self.pb),
                                   "--stats", self.stats], stderr=open(os.path.join(self.d, "log"), "w"))
        for _ in range(100):
            if os.path.exists(self.pa) and os.path.exists(self.pb):
                break
            time.sleep(0.02)

    def tearDown(self):
        self.p.terminate()
        self.p.wait(5)

    def counters(self):
        self.p.send_signal(15)
        self.p.wait(5)
        with open(self.stats) as f:
            return json.load(f)

    def test_both_ways_intact(self):
        self.start("vhost-user", "vhost-user")
        a, b = Frontend(self.pa), Frontend(self.pb)
        a.give_rx(32)
        b.give_rx(32)
        sent_ab = [frame(i, 60 + i * 37) for i in range(20)]
        sent_ba = [frame(1000 + i, 1500) for i in range(20)]
        for f in sent_ab:
            a.transmit(f)
        for f in sent_ba:
            b.transmit(f)
        self.assertEqual(b.receive(20), sent_ab)
        self.assertEqual(a.receive(20), sent_ba)
        self.assertEqual(len(a.used(1)) + len(b.used(1)), 40)   # every transmit buffer given back
        # the base the VMM reads back when it stops a ring (pause, snapshot)
        self.assertEqual(a.vring_base(1), (1, 20))
        c = self.counters()
        self.assertEqual(c["a"]["frames_in"], 20)
        self.assertEqual(c["b"]["frames_out"], 20)

    def test_legacy_header(self):
        """without VIRTIO_F_VERSION_1 the header is 10 bytes"""
        self.start("vhost-user", "vhost-user")
        a, b = Frontend(self.pa, version1=False), Frontend(self.pb)
        b.give_rx(4)
        a.give_rx(4)
        a.transmit(frame(1))
        b.transmit(frame(2))
        self.assertEqual(b.receive(1), [frame(1)])
        self.assertEqual(a.receive(1), [frame(2)])

    def test_no_buffers_then_buffers(self):
        """frames wait in the backlog until the guest posts receive buffers"""
        self.start("vhost-user", "vhost-user")
        a, b = Frontend(self.pa), Frontend(self.pb)
        for i in range(5):
            a.transmit(frame(i))
        time.sleep(0.3)
        self.assertEqual(b.used(0), [])
        b.give_rx(8)
        self.assertEqual(b.receive(5), [frame(i) for i in range(5)])

    def test_unplugged_and_bad(self):
        self.start("vhost-user", "vhost-user")
        a = Frontend(self.pa)
        a.transmit(frame(1))        # nobody on b
        a.transmit(b"\x01" * 10)    # shorter than an Ethernet header
        time.sleep(0.3)
        c = self.counters()
        self.assertEqual(c["b"]["dropped_unplugged"], 1)
        self.assertEqual(c["a"]["bad_frames"], 1)

    def test_oversized_chain(self):
        """a transmit chain longer than the largest frame (the guest sets the lengths) is counted
        bad and its buffer given back (that it is not copied first is not visible from here)"""
        self.start("vhost-user", "vhost-user")
        a, b = Frontend(self.pa), Frontend(self.pb)
        b.give_rx(4)
        addr = a._post(1, [(12 + 65536, False)])
        a.m[addr:addr + 12] = b"\0" * 12
        a.kick_q(1)
        time.sleep(0.3)
        self.assertEqual(len(a.used(1)), 1)   # given back all the same
        c = self.counters()
        self.assertEqual(c["a"]["bad_frames"], 1)
        self.assertNotIn("frames_in", c["a"])

    def test_reconnect(self):
        """a VMM that comes back (restart, restore) replaces its old connection"""
        self.start("vhost-user", "vhost-user")
        a, b = Frontend(self.pa), Frontend(self.pb)
        b.give_rx(4)
        a.transmit(frame(1))
        self.assertEqual(b.receive(1), [frame(1)])
        b.close()
        b2 = Frontend(self.pb)
        b2.give_rx(4)
        a.transmit(frame(2))
        self.assertEqual(b2.receive(1), [frame(2)])
        c = self.counters()
        self.assertEqual(c["b"]["connects"], 2)

    def test_restore(self):
        """the VMM pauses (GET_VRING_BASE), goes away and a restored one reconnects with the same
        memory and the saved bases: nothing is sent twice, traffic goes on"""
        self.start("vhost-user", "vhost-user")
        a, b = Frontend(self.pa), Frontend(self.pb)
        b.give_rx(16)
        for i in range(3):
            a.transmit(frame(i))
        self.assertEqual(b.receive(3), [frame(i) for i in range(3)])
        self.assertEqual(a.vring_base(1), (1, 3))
        self.assertEqual(a.vring_base(0), (0, 0))
        a.close(keep_memory=True)
        a2 = Frontend(self.pa, resume=a)
        a2.transmit(frame(3))
        self.assertEqual(b.receive(1), [frame(3)])
        c = self.counters()
        self.assertEqual(c["a"]["frames_in"], 4)
        self.assertEqual(c["a"]["connects"], 2)

    def test_enable_after_stop_does_not_start(self):
        """QEMU on `cont`: GET_VRING_BASE stopped the ring, then SET_VRING_ENABLE 1 comes before the
        new base and addresses. A frame that arrives then must wait for SET_VRING_KICK, not go on
        the ring (it would be given to the guest a second time after the base is set back)"""
        self.start("vhost-user", "vhost-user")
        a, b = Frontend(self.pa), Frontend(self.pb)
        b.give_rx(8)
        a.transmit(frame(1))
        self.assertEqual(b.receive(1), [frame(1)])
        self.assertEqual(b.vring_base(0), (0, 1))
        b.send(18, struct.pack("<II", 0, 1))   # enable, while stopped
        a.transmit(frame(2))
        time.sleep(1.5)                        # past the relay's once-a-second flush too
        self.assertEqual(b.used(0), [])
        # the restart: base (as read back), addresses, kick
        b.send(10, struct.pack("<II", 0, 1))
        b.send(9, struct.pack("<IIQQQQ", 0, 0, FAKE_UADDR, FAKE_UADDR + 0x2000, FAKE_UADDR + 0x1000, 0))
        k = eventfd()
        b.send(12, struct.pack("<Q", 0), [Frontend._r(k)])
        got = b.receive(1)
        self.assertEqual(got, [frame(2)])

    def test_stream_to(self):
        """an end that connects (passt --socket listens); it dials again when the other side goes"""
        d = tempfile.mkdtemp()
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sp = os.path.join(d, "passt.sock")
        srv.bind(sp)
        srv.listen(1)
        srv.settimeout(5)
        self.d = d
        self.pb = os.path.join(d, "b.sock")
        self.stats = os.path.join(d, "stats.json")
        self.p = subprocess.Popen([sys.executable, RELAY, "--a", "stream-to:" + sp, "--b", "vhost-user:" + self.pb,
                                   "--stats", self.stats], stderr=subprocess.DEVNULL)
        c1, _ = srv.accept()
        b = Frontend(self.pb)
        b.transmit(frame(5))
        c1.settimeout(5)
        got = c1.recv(4 + len(frame(5)))
        self.assertEqual(got, struct.pack(">I", len(frame(5))) + frame(5))
        c1.close()
        c2, _ = srv.accept()   # dialled again
        b.give_rx(4)
        c2.sendall(struct.pack(">I", len(frame(6))) + frame(6))
        self.assertEqual(b.receive(1), [frame(6)])
        c2.close()
        srv.close()

    def test_stream_end(self):
        """an end in QEMU's stream framing (netdev stream, passt --socket)"""
        self.start("stream", "vhost-user")
        b = Frontend(self.pb)
        b.give_rx(8)
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(self.pa)
        s.settimeout(5)
        fs = [frame(i, 200) for i in range(4)]
        # split across writes at odd places, as a stream may be
        data = b"".join(struct.pack(">I", len(f)) + f for f in fs)
        for k in range(0, len(data), 77):
            s.sendall(data[k:k + 77])
            time.sleep(0.005)
        self.assertEqual(b.receive(4), fs)
        b.transmit(frame(9))
        hdr = b""
        while len(hdr) < 4:
            hdr += s.recv(4 - len(hdr))
        n = struct.unpack(">I", hdr)[0]
        body = b""
        while len(body) < n:
            body += s.recv(n - len(body))
        self.assertEqual(body, frame(9))
        s.sendall(struct.pack(">I", 3) + b"abc")   # a bad length closes that end
        time.sleep(0.3)
        self.assertEqual(s.recv(10), b"")

    def test_socket_mode(self):
        self.start("vhost-user", "vhost-user")
        self.assertEqual(os.stat(self.pa).st_mode & 0o777, 0o700)


if __name__ == "__main__":
    unittest.main(verbosity=2)
