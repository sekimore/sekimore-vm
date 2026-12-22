#!/usr/bin/env python3
"""Checks for the record logs (Issue #40): the store's gaps, duplicates, caps and rotation; what a
zone VM can and cannot do over its connection; the shipper's queue and restart; the gateway file
tails; the reader's output. Standard library only:  python3 test/records_test.py"""
import io
import json
import os
import shutil
import socket
import sys
import tempfile
import threading
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import recordd  # noqa: E402
import records  # noqa: E402
import relay  # noqa: E402
import shipper  # noqa: E402

FAKE_JOURNAL = os.path.join(HERE, "fake-journalctl.py")


def wait(cond, timeout=10):
    end = time.time() + timeout
    while time.time() < end:
        if cond():
            return True
        time.sleep(0.02)
    return False


class Rig:
    """recordd on a Unix socket, the host relay with one socket per zone VM."""

    def __init__(self, d, caps=None, zones=(("z1", "shop"), ("z2", "blog"))):
        self.d = d
        self.store = recordd.Store(os.path.join(d, "store"), caps or recordd.Caps())
        self.gw = os.path.join(d, "gw.sock")
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(self.gw)
        srv.listen(16)
        self.srv = srv

        def accept():
            while True:
                try:
                    c, _ = srv.accept()
                except OSError:
                    return
                threading.Thread(target=recordd.serve_conn, args=(self.store, c), daemon=True).start()
        threading.Thread(target=accept, daemon=True).start()
        self.zone_sock = {}
        for z, p in zones:
            path = os.path.join(d, z + ".sock")
            threading.Thread(target=relay.listen, args=(self.gw, z, p, path), daemon=True).start()
            self.zone_sock[z] = path
        wait(lambda: all(os.path.exists(p) for p in self.zone_sock.values()))

    def zone_conn(self, z):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(self.zone_sock[z])
        return s, s.makefile("rb")

    def stored(self, zone, stream=None):
        return [r for r in self.store.read(zone) if (stream is None or r["stream"] == stream) and "seq" in r]

    def close(self):
        self.srv.close()


def send(s, f, obj):
    s.sendall(((obj if isinstance(obj, str) else json.dumps(obj)) + "\n").encode())
    return json.loads(f.readline())


def rec(stream, seq, epoch="e1", data=None):
    return {"stream": stream, "epoch": epoch, "seq": seq, "ts": time.time(), "data": data or {"MESSAGE": "m%d" % seq}}


class StoreSeq(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.s = recordd.Store(self.d)
        self.s.register("z1", "shop")

    def tearDown(self):
        shutil.rmtree(self.d)

    def test_gap_is_reported_with_its_range(self):
        for n in (1, 2, 6):
            self.s.append("z1", "journal", "e1", n, 0, {})
        gaps = [r["gap"] for r in self.s.read("z1") if "gap" in r]
        self.assertEqual(gaps, [{"epoch": "e1", "from": 3, "to": 5}])

    def test_duplicate_is_dropped(self):
        self.assertEqual(self.s.append("z1", "journal", "e1", 1, 0, {}), "stored")
        self.assertEqual(self.s.append("z1", "journal", "e1", 1, 0, {}), "duplicate")
        self.assertEqual(len([r for r in self.s.read("z1") if "seq" in r]), 1)

    def test_new_epoch_from_1_is_not_a_gap(self):
        for n in (1, 2, 3):
            self.s.append("z1", "journal", "e1", n, 0, {})
        self.s.append("z1", "journal", "e2", 1, 0, {})
        self.assertFalse([r for r in self.s.read("z1") if "gap" in r])

    def test_new_epoch_not_from_1_is_a_gap(self):
        self.s.append("z1", "journal", "e2", 4, 0, {})
        self.assertEqual([r["gap"] for r in self.s.read("z1") if "gap" in r], [{"epoch": "e2", "from": 1, "to": 3}])

    def test_store_restart_keeps_numbering(self):
        for n in (1, 2):
            self.s.append("z1", "journal", "e1", n, 0, {})
        s2 = recordd.Store(self.d)
        self.assertEqual(s2.append("z1", "journal", "e1", 2, 0, {}), "duplicate")
        self.assertEqual(s2.append("z1", "journal", "e1", 3, 0, {}), "stored")
        self.assertEqual([r["rseq"] for r in s2.read("z1")], [1, 2, 3])

    def test_restart_with_gateway_records(self):
        # the gateway's records carry no sender seq
        self.s.append("z1", "net.sandbox.squid", "gw", None, 0, {"line": "a"})
        s2 = recordd.Store(self.d)
        s2.append("z1", "net.sandbox.squid", "gw", None, 0, {"line": "b"})
        self.assertEqual([r["rseq"] for r in s2.read("z1")], [1, 2])

    def test_torn_last_line_is_skipped_on_restart(self):
        self.s.append("z1", "journal", "e1", 1, 0, {})
        seg = os.path.join(self.d, "zones", "z1", "journal", "00000001.jsonl")
        with open(seg, "ab") as f:
            f.write(b'{"rseq":2,"rts":')
        s2 = recordd.Store(self.d)
        self.assertEqual(s2.append("z1", "journal", "e1", 2, 0, {}), "stored")


class Caps(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()

    def tearDown(self):
        shutil.rmtree(self.d)

    def fill(self, s, zone, stream, n, epoch="e1", size=200):
        for i in range(1, n + 1):
            s.append(zone, stream, epoch, i, 0, {"MESSAGE": "x" * size})

    def test_stream_cap_rotates_oldest_and_is_not_a_gap(self):
        s = recordd.Store(self.d, recordd.Caps(segment=2000, stream=6000, total=10 ** 9))
        s.register("z1", "shop")
        self.fill(s, "z1", "journal", 200)
        size = s.streams[("z1", "journal")].size()
        self.assertLessEqual(size, 6000 + 2000)
        out = s.read("z1")
        self.assertTrue(out[0].get("rotated"), out[0])
        self.assertFalse([r for r in out if "gap" in r])
        seqs = [r["seq"] for r in out if "seq" in r]
        self.assertEqual(seqs, list(range(seqs[0], 201)))   # what is kept is contiguous and the newest

    def test_flood_on_one_stream_keeps_the_others(self):
        # the sandbox floods its wire's network records (or the zone VM's journal): the zone's
        # incus records and the other zone's records stay
        s = recordd.Store(self.d, recordd.Caps(segment=2000, stream=6000, total=10 ** 9))
        s.register("z1", "shop")
        s.register("z2", "blog")
        self.fill(s, "z1", "incus", 5)
        self.fill(s, "z2", "journal", 5)
        for i in range(2000):
            s.append("z1", "net.sandbox.squid", "gw", None, 0, {"line": "y" * 200})
        self.assertEqual(len([r for r in s.read("z1", ["incus"]) if "seq" in r]), 5)
        self.assertEqual(len([r for r in s.read("z2") if "seq" in r]), 5)

    def test_total_cap_takes_destroyed_projects_first(self):
        s = recordd.Store(self.d, recordd.Caps(segment=2000, stream=40000, total=40000))
        s.register("old", "shop")
        s.register("z2", "blog")
        self.fill(s, "old", "journal", 60)
        s.destroyed("old")
        time.sleep(0.05)
        self.fill(s, "z2", "journal", 60)
        self.fill(s, "z2", "journal", 120)   # duplicates 1..60 are dropped; 61..120 added
        total = sum(st.size() for st in s.streams.values())
        self.assertLessEqual(total, 40000)
        z2 = [r["seq"] for r in s.read("z2") if "seq" in r]
        self.assertEqual(z2[0], 1, "the live project lost records while a destroyed one had some")
        self.assertTrue(s.read("old")[0].get("rotated"))

    def test_destroyed_project_is_kept_and_listed(self):
        s = recordd.Store(self.d)
        s.register("a1", "shop")
        self.fill(s, "a1", "journal", 3)
        s.destroyed("a1")
        s.register("a2", "shop")                    # re-created under the same name: a new instance
        self.fill(s, "a2", "journal", 2)
        zs = s.zones("shop")
        self.assertEqual([z["zone"] for z in zs], ["a1", "a2"])
        self.assertTrue(zs[0]["destroyed"])
        self.assertEqual(len([r for r in s.read("a1") if "seq" in r]), 3)
        self.assertEqual(len([r for r in s.read("a2") if "seq" in r]), 2)


class ZoneConnection(unittest.TestCase):
    """What a zone VM (its root, or whatever got there from a container) can send."""

    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.rig = Rig(self.d)

    def tearDown(self):
        self.rig.close()
        shutil.rmtree(self.d)

    def test_records_land_under_the_zone_the_host_names(self):
        s, f = self.rig.zone_conn("z1")
        r = rec("journal", 1)
        r["zone"] = "z2"                       # a claim in the payload is ignored
        r["project"] = "blog"
        self.assertIn("ack", send(s, f, r))
        self.assertEqual(len(self.rig.stored("z1")), 1)
        self.assertEqual(self.rig.stored("z2"), [])

    def test_second_hello_is_refused(self):
        s, f = self.rig.zone_conn("z1")
        self.assertIn("error", send(s, f, {"hello": {"zone": "z2", "project": "blog"}}))
        send(s, f, rec("journal", 1))
        self.assertEqual(self.rig.stored("z2"), [])
        self.assertEqual(len(self.rig.stored("z1")), 1)

    def test_no_delete_no_read_no_forged_streams(self):
        s, f = self.rig.zone_conn("z1")
        send(s, f, rec("journal", 1))
        for bad in ({"op": "delete", "zone": "z1"}, {"op": "read", "zone": "z2"}, {"op": "destroyed", "zone": "z2"},
                    rec("net.sandbox.audit", 1), rec("net.trusted.squid", 1), rec("../../z2/journal", 1)):
            self.assertIn("error", send(s, f, bad), bad)
        self.assertEqual(len(self.rig.stored("z1")), 1)
        self.assertEqual(sorted(os.listdir(os.path.join(self.d, "store", "zones", "z1"))), ["journal", "meta.json"])
        self.assertFalse(self.rig.store.meta("z2") and self.rig.store.meta("z2").get("destroyed"))

    def test_rewind_cannot_overwrite(self):
        s, f = self.rig.zone_conn("z1")
        send(s, f, rec("journal", 1, data={"MESSAGE": "real"}))
        self.assertEqual(send(s, f, rec("journal", 1, data={"MESSAGE": "forged"}))["result"], "duplicate")
        self.assertEqual(self.rig.stored("z1")[0]["data"]["MESSAGE"], "real")

    def test_bad_fields_refused(self):
        s, f = self.rig.zone_conn("z1")
        for bad in (dict(rec("journal", 1), seq="1"), dict(rec("journal", 1), seq=0), dict(rec("journal", 1), seq=True),
                    dict(rec("journal", 1), epoch="a/b"), dict(rec("journal", 1), ts="now"), "not json"):
            self.assertIn("error", send(s, f, bad), bad)
        self.assertEqual(self.rig.stored("z1"), [])

    def test_big_data_is_cut_and_long_line_drops_the_connection(self):
        s, f = self.rig.zone_conn("z1")
        self.assertIn("ack", send(s, f, rec("agent", 1, data={"msg": "x" * 30000})))
        d = self.rig.stored("z1")[0]["data"]
        self.assertIn("truncated", d)
        self.assertEqual(d["bytes"], 30000 + len('{"msg": ""}'))
        self.assertIn("error", send(s, f, rec("agent", 2, data={"msg": "x" * 70000})))
        self.assertEqual(f.readline(), b"")


class Shipping(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.journal = os.path.join(self.d, "journal.json")
        open(self.journal, "w").close()

    def tearDown(self):
        shutil.rmtree(self.d)

    def jwrite(self, a, b):
        with open(self.journal, "a") as f:
            for i in range(a, b + 1):
                f.write(json.dumps({"__CURSOR": "c%d" % i, "__REALTIME_TIMESTAMP": str(int(time.time() * 1e6)),
                                    "MESSAGE": "line %d" % i, "SYSLOG_IDENTIFIER": "kernel", "_BOOT_ID": "b1",
                                    "_HOSTNAME": "zone"}) + "\n")

    def start(self, state, rig_sock, max_pending=10000):
        sh = shipper.Shipper(state, max_pending)
        stop = threading.Event()
        threading.Thread(target=sh.read_source, args=("journal", "%s %s %s -f" % (sys.executable, FAKE_JOURNAL, self.journal)), daemon=True).start()
        threading.Thread(target=sh.run_link, args=(rig_sock, stop), daemon=True).start()
        self.addCleanup(sh.close)
        self.addCleanup(stop.set)
        return sh, stop

    def test_gw_down_then_up_delivers_everything_once(self):
        state = os.path.join(self.d, "state")
        sock = os.path.join(self.d, "z1.sock")         # nothing listens yet: the gw VM is down
        self.jwrite(1, 50)
        sh, stop = self.start(state, sock)
        time.sleep(0.5)
        rig = Rig(self.d, zones=(("z1", "shop"),))
        self.assertTrue(wait(lambda: len(rig.stored("z1")) == 50))
        self.jwrite(51, 60)
        self.assertTrue(wait(lambda: len(rig.stored("z1")) == 60))
        self.assertTrue(wait(sh.idle))
        out = rig.store.read("z1")
        self.assertFalse([r for r in out if "gap" in r])
        self.assertEqual([r["data"]["MESSAGE"] for r in out], ["line %d" % i for i in range(1, 61)])
        self.assertNotIn("_HOSTNAME", out[0]["data"])
        stop.set()
        sh.close()
        rig.close()

    def test_restart_resumes_after_the_acked_cursor(self):
        state = os.path.join(self.d, "state")
        rig = Rig(self.d, zones=(("z1", "shop"),))
        self.jwrite(1, 20)
        sh, stop = self.start(state, rig.zone_sock["z1"])
        self.assertTrue(wait(lambda: len(rig.stored("z1")) == 20 and sh.idle()))
        stop.set()
        sh.close()
        time.sleep(0.6)
        self.jwrite(21, 30)                            # written while the guest agent was down
        sh2, stop2 = self.start(state, rig.zone_sock["z1"])
        self.assertTrue(wait(lambda: len(rig.stored("z1")) == 30))
        time.sleep(0.3)
        out = rig.store.read("z1")
        self.assertEqual([r["seq"] for r in out], list(range(1, 31)))
        self.assertFalse([r for r in out if "gap" in r])
        stop2.set()
        sh2.close()
        rig.close()

    def test_full_queue_drops_oldest_and_the_store_reports_it(self):
        state = os.path.join(self.d, "state")
        sock = os.path.join(self.d, "z1.sock")
        sh = shipper.Shipper(state, max_pending=10)
        for i in range(25):                            # incus events while the gw VM is down
            sh.put("incus", time.time(), {"metadata": {"action": "instance-started", "source": "/1.0/instances/c%d" % i}})
        self.assertEqual(sh.dropped, 15)
        rig = Rig(self.d, zones=(("z1", "shop"),))
        stop = threading.Event()
        threading.Thread(target=sh.run_link, args=(sock, stop), daemon=True).start()
        self.assertTrue(wait(sh.idle))
        gaps = [r["gap"] for r in rig.store.read("z1") if "gap" in r]
        self.assertEqual([(g["from"], g["to"]) for g in gaps], [(1, 15)])
        stop.set()
        sh.close()
        rig.close()

    def test_journal_is_not_dropped_when_the_queue_is_full(self):
        state = os.path.join(self.d, "state")
        sock = os.path.join(self.d, "z1.sock")
        self.jwrite(1, 40)
        sh, stop = self.start(state, sock, max_pending=10)
        time.sleep(0.5)
        self.assertEqual(sh.dropped, 0)
        rig = Rig(self.d, zones=(("z1", "shop"),))
        self.assertTrue(wait(lambda: len(rig.stored("z1")) == 40))
        self.assertFalse([r for r in rig.store.read("z1") if "gap" in r])
        stop.set()
        sh.close()
        rig.close()


class GatewayTails(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.s = recordd.Store(os.path.join(self.d, "store"))
        self.s.register("z1", "shop")
        self.audit = os.path.join(self.d, "audit.jsonl")

    def tearDown(self):
        shutil.rmtree(self.d)

    def lines(self):
        return [r["data"] for r in self.s.read("z1") if "data" in r]

    def test_follows_rotation_and_restart_without_repeats(self):
        with open(self.audit, "w") as f:
            f.write('{"ts":"t","event":"push","actor":"agent-via-gateway"}\n{"event":"de')
        t = recordd.Tail(self.s, "z1", "net.sandbox.audit", self.audit)
        self.assertEqual(t.poll(), 1)                  # the half-written line waits
        with open(self.audit, "a") as f:
            f.write('ny","reason":"x"}\n')
        self.assertEqual(t.poll(), 1)
        os.rename(self.audit, self.audit + ".1")       # rotated: a new file
        with open(self.audit, "w") as f:
            f.write('{"event":"clone"}\n')
        t2 = recordd.Tail(self.s, "z1", "net.sandbox.audit", self.audit)   # recordd restarted
        self.assertEqual(t2.poll(), 1)
        self.assertEqual(t2.poll(), 0)
        self.assertEqual([d["event"] for d in self.lines()], ["push", "deny", "clone"])

    def test_non_json_lines_kept_as_text(self):
        squid = os.path.join(self.d, "access.log")
        with open(squid, "w") as f:
            f.write("1766400000.123    12 10.100.1.2 TCP_TUNNEL/200 5120 CONNECT pypi.org:443 - HIER_DIRECT/151.101.0.223 -\n")
        recordd.Tail(self.s, "z1", "net.sandbox.squid", squid).poll()
        self.assertIn("CONNECT pypi.org:443", self.lines()[0]["line"])

    def test_bad_stream_name_refused(self):
        with self.assertRaises(ValueError):
            recordd.Tail(self.s, "z1", "journal", self.audit)


class Reader(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.rig = Rig(self.d, caps=recordd.Caps(segment=600, stream=1500, total=10 ** 9))
        self.rig.store.register("z1", "shop")
        self.rig.store.register("z2", "blog")

    def tearDown(self):
        self.rig.close()
        shutil.rmtree(self.d)

    def run_cli(self, *args):
        out = io.StringIO()
        rc = records.main(["--gw", self.rig.gw] + list(args), out=out)
        return rc, out.getvalue().splitlines()

    def test_terse_lines_gaps_and_no_terminal_control(self):
        st = self.rig.store
        st.append("z1", "journal", "e1", 1, 1766400000, {"SYSLOG_IDENTIFIER": "sshd", "MESSAGE": "Accepted publickey"})
        st.append("z1", "incus", "e1", 1, 1766400001, {"type": "lifecycle", "metadata": {"action": "instance-started", "source": "/1.0/instances/sandbox"}})
        st.append("z1", "journal", "e1", 4, 1766400002, {"SYSLOG_IDENTIFIER": "x", "MESSAGE": "\x1b]0;owned\x07\x1b[31mred\x1b]52;c;cm0=\x07 ok"})
        st.append("z1", "net.sandbox.audit", "gw", None, 1766400003, {"ts": "t", "event": "deny", "actor": "agent-via-gateway", "via": "sekimore-gateway", "reason": "not allowed"})
        # the two lines below are from the sekimore-gw 0.3.2-beta.15 gateway (test/records-in-docker.sh)
        st.append("z1", "net.sandbox.squid", "gw", None, 1766400004, {"line": "1766415864.512    310 10.140.1.2 TCP_TUNNEL/200 6130 CONNECT pypi.org:443 - HIER_DIRECT/151.101.0.223 -"})
        st.append("z1", "net.sandbox.firewall", "gw", None, 1766400005, {"line": "Dec 22 15:22:49 3fc4a55e1aef [FIREWALL-BLOCK]  IN=lan0 OUT=eth0 MAC=e2:30 SRC=10.140.1.2 DST=1.1.1.1 LEN=60 TOS=00 PREC=0x00 TTL=63 ID=33813 DF PROTO=TCP SPT=55044 DPT=443 SEQ=1 ACK=0 WINDOW=64240 SYN URGP=0 MARK=0x0 "})
        rc, lines = self.run_cli("shop")
        self.assertEqual(rc, 0)
        self.assertEqual([ln.split(" ", 2)[2] if not ln.startswith("--") else ln for ln in lines], [
            "vm      sshd: Accepted publickey",
            "incus   instance-started sandbox",
            "-- 2 records missing (vm)",
            "vm      x: red ok",
            "sandbox deny reason=not allowed",
            "sandbox CONNECT pypi.org:443 TCP_TUNNEL/200",
            "sandbox blocked TCP 1.1.1.1:443",
        ])
        self.assertFalse(any("\x1b" in ln for ln in lines))
        _, only = self.run_cli("shop", "--only", "incus")
        self.assertEqual(len(only), 1)

    def test_rotated_line_and_instances(self):
        st = self.rig.store
        for i in range(1, 40):
            st.append("z2", "journal", "e1", i, 1766400000 + i, {"MESSAGE": "m%d" % i})
        _, lines = self.run_cli("blog")
        self.assertEqual(lines[0], "-- older records rotated out (vm)")
        self.assertTrue(lines[-1].endswith("m39"))
        _, last2 = self.run_cli("blog", "-n", "2")
        self.assertEqual(len(last2), 2)
        st.destroyed("z2")
        st.register("z3", "blog")
        st.append("z3", "journal", "e9", 1, 1766500000, {"MESSAGE": "again"})
        _, inst = self.run_cli("blog", "--instances")
        self.assertEqual(len(inst), 2)
        self.assertIn("destroyed", inst[0])
        self.assertTrue(inst[1].endswith("- now"))
        _, cur = self.run_cli("blog")
        self.assertEqual(len(cur), 1)
        _, old = self.run_cli("blog", "--instance", "1", "-n", "1")
        self.assertTrue(old[0].endswith("m39"))

    def test_read_refuses_a_path_as_zone(self):
        out = records.request(self.rig.gw, {"op": "read", "zone": "../z1"})
        self.assertIn("error", out[0])

    def test_gw_down(self):
        rc = records.main(["--gw", os.path.join(self.d, "none.sock"), "shop"], out=io.StringIO())
        self.assertEqual(rc, 1)

    def test_unknown_project(self):
        rc, _ = self.run_cli("nope")
        self.assertEqual(rc, 1)


if __name__ == "__main__":
    unittest.main(verbosity=1, warnings="ignore")
