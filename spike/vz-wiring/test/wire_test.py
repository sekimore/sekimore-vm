#!/usr/bin/env python3
"""Unit checks for WIRE=1 (Issue #43): wire-attack.py's frames (checksums, the marker), kit.py's
WIRE=1 topology (the gw VM's spare NICs, the launcher's copies for a restart) and the launcher's
probe on a spare cable against a stand-in gateway. Standard library only: python3 test/wire_test.py"""
import base64
import importlib.util
import json
import os
import re
import socket
import struct
import subprocess
import sys
import threading
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
KIT = os.path.join(ROOT, "kit.py")


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


wa = load(os.path.join(ROOT, "guest", "wire", "wire-attack.py"), "wire_attack")


def kit_with(env):
    """kit.py imported under an environment (its topology is read at import)"""
    old = dict(os.environ)
    os.environ.update(env)
    try:
        return load(KIT, "kit_%d" % abs(hash(json.dumps(env, sort_keys=True))))
    finally:
        os.environ.clear()
        os.environ.update(old)


class Frames(unittest.TestCase):
    ME = "02:5e:c0:00:01:02"

    def test_icmp_checksums(self):
        f = wa.icmp_echo(self.ME, "02:5e:c0:00:01:01", "10.100.2.2", "10.100.1.1")
        self.assertEqual(f[12:14], b"\x08\x00")
        ip = f[14:34]
        self.assertEqual(wa.csum(ip), 0)
        self.assertEqual(wa.csum(f[34:]), 0)
        self.assertEqual(socket.inet_ntoa(ip[12:16]), "10.100.2.2")
        self.assertIn(wa.MARKER, f)

    def test_ra(self):
        f = wa.router_adv(self.ME)
        self.assertEqual(f[:6], bytes.fromhex("333300000001"))
        self.assertEqual(f[12:14], b"\x86\xdd")
        ip6 = f[14:54]
        self.assertEqual(ip6[7], 255)  # hop limit 255, or hosts drop it
        self.assertEqual(socket.inet_ntop(socket.AF_INET6, ip6[8:24]), wa.lladdr(self.ME))
        icmp = f[54:]
        self.assertEqual(icmp[0], 134)
        self.assertEqual(struct.unpack("!H", ip6[4:6])[0], len(icmp))
        self.assertEqual(wa.icmp6_csum(wa.lladdr(self.ME), "ff02::1", icmp), 0)
        self.assertEqual(len(icmp) % 8, 0)  # options in 8-octet units
        self.assertIn(wa.MARKER, f)
        self.assertIn(socket.inet_pton(socket.AF_INET6, wa.RA_PREFIX), icmp)

    def test_lladdr(self):
        self.assertEqual(wa.lladdr("02:5e:c0:00:01:01"), "fe80::5e:c0ff:fe00:101")

    def test_dhcp(self):
        f = wa.dhcp_ack(self.ME, "10.100.1.2", "10.100.1.66")
        self.assertEqual(f[:6], b"\xff" * 6)
        self.assertEqual(wa.csum(f[14:34]), 0)
        udp = f[34:]
        self.assertEqual(struct.unpack("!HH", udp[:4]), (67, 68))
        self.assertEqual(struct.unpack("!H", udp[4:6])[0], len(udp))
        self.assertIn(b"\x63\x82\x53\x63\x35\x01\x05", udp)
        self.assertIn(wa.MARKER, f)

    def test_arp(self):
        f = wa.arp(2, wa.BCAST, self.ME, "02:de:ad:00:00:01", "10.100.1.1", wa.BCAST, "10.100.1.1")
        self.assertEqual(f[12:14], b"\x08\x06")
        self.assertEqual(f[20:22], b"\x00\x02")
        self.assertEqual(wa.mac_s(f[22:28]), "02:de:ad:00:00:01")
        self.assertEqual(socket.inet_ntoa(f[28:32]), "10.100.1.1")


class Topology(unittest.TestCase):
    def test_vms_wires_spares(self):
        k = kit_with({"WIRE": "1", "ONEVM": "1", "WIRE_SPARES": "3", "SPIKE_WIRES": ""})
        self.assertEqual(k.vm_names(), ["gw", "zone"])
        self.assertEqual(sorted(k.WIRES), ["a", "b"])
        self.assertEqual(k.SPARES, {"s1": 11, "s2": 12, "s3": 13})
        self.assertEqual(k.mac_gw("s1"), "02:5e:c0:00:0b:01")
        self.assertEqual(k.mac_app("s3"), "02:5e:c0:00:0d:02")
        self.assertEqual(k.restart_vm(), "gw")
        env = dict(k.gw_env("img"))
        self.assertEqual(env["WIRE_SPARES"], "02:5e:c0:00:0b:01 02:5e:c0:00:0c:01 02:5e:c0:00:0d:01")
        self.assertEqual(env["WIRE_GUARD"], "count")

    def test_gw_ends_and_dup(self):
        k = kit_with({"WIRE": "1", "ONEVM": "1", "WIRE_SPARES": "2", "SPIKE_WIRES": ""})
        cables = {w: k.cable() for w in k.WIRES}
        spares = {w: k.cable() for w in k.SPARES}
        ends = k.gw_ends(cables, spares)
        self.assertEqual([m for m, _ in ends], [k.MAC_WAN, "02:5e:c0:00:01:01", "02:5e:c0:00:02:01",
                                                 "02:5e:c0:00:0b:01", "02:5e:c0:00:0c:01"])
        self.assertIsNone(ends[0][1])
        held = k.gw_ends(cables, spares, dup=True)
        self.assertNotEqual(held[1][1].fileno(), cables["a"][0].fileno())
        argv = k.vfkit_argv("vfkit", "/w", "gw", [(m, None if s is None else s.fileno()) for m, s in ends])
        self.assertEqual(sum(1 for a in argv if a.startswith("virtio-net,fd=")), 4)
        for pair in list(cables.values()) + list(spares.values()):
            for s in pair:
                s.close()
        for _, s in held[1:]:
            s.close()

    def test_off_without_wire(self):
        k = kit_with({"WIRE": "0", "ONEVM": "1", "SPIKE_WIRES": ""})
        self.assertEqual(k.SPARES, {})
        self.assertNotIn("WIRE_SPARES", dict(k.gw_env("img")))
        self.assertEqual(k.vm_names(), ["gw", "zone", "solo"])

    def test_seed_files(self):
        import tempfile
        k = kit_with({"WIRE": "1", "ONEVM": "1", "SPIKE_WIRES": ""})
        with tempfile.TemporaryDirectory() as d:
            pub = os.path.join(d, "k.pub")
            with open(pub, "w") as f:
                f.write("ssh-ed25519 AAAA test\n")
            for vm in ("gw", "zone"):
                subprocess.run([sys.executable, KIT, "seed", "--work", d, "--vm", vm, "--pubkey", pub,
                                "--gw-image", "img", "--hosts", "192.0.2.1", "--listen-port", "1"],
                               check=True, env=dict(os.environ, WIRE="1", ONEVM="1", SPIKE_WIRES=""))
            with open(os.path.join(d, "vm", "gw", "seed", "user-data")) as f:
                gw = f.read()
            for p in ("/opt/spike/gw-wire.sh", "/opt/spike/wire/wire-guard.sh", "/opt/spike/wire/wire-add.sh",
                      "/opt/spike/wire/gwns.sh", "/opt/spike/wire/wire-attack.py"):
                self.assertIn(p, gw)
            with open(os.path.join(d, "vm", "zone", "seed", "user-data")) as f:
                zone = f.read()
            self.assertIn("/opt/spike/wire/wire-attack.py", zone)
            self.assertIn("/opt/spike/wire/udp-probe.py", zone)
            # the env file is one of the base64 contents
            envs = [base64.b64decode(c).decode() for c in re.findall(r'"content": "([A-Za-z0-9+/=]{8,})"', zone)]
            self.assertTrue(any("ZONE_CT_EXTRA='python3,iperf3'" in e and "ZONE_CHECKS='0'" in e for e in envs))
            # socketpair cables: no cable-up.sh, the zone VM's bootstrap NIC in its network-config
            self.assertNotIn("cable-up.sh", zone + gw)
            with open(os.path.join(d, "vm", "zone", "seed", "network-config")) as f:
                self.assertIn("lan", json.load(f)["ethernets"])
        del k


class Vsock(unittest.TestCase):
    """CABLE=vsock (Issues #43, #59): no socketpair cables, a vsock port per wire"""
    ENV = {"WIRE": "1", "ONEVM": "1", "CABLE": "vsock", "SPIKE_WIRES": ""}

    def test_topology(self):
        k = kit_with(self.ENV)
        self.assertEqual(k.SPARES, {})
        self.assertEqual(k.vm_names(), ["gw", "zone"])
        self.assertEqual([k.cable_port(w) for w in ("a", "b")], [1024, 1026])
        self.assertEqual(k.cable_wires("gw"), ["a", "b"])
        self.assertEqual(k.cable_wires("zone"), ["a", "b"])
        self.assertEqual(k.gw_ends({}, {}), [(k.MAC_WAN, None)])
        self.assertEqual(dict(k.gw_env("img"))["WIRE_SPARES"], "")
        for vm in ("gw", "zone"):
            argv = k.vfkit_argv("vfkit", "/w", vm, [(k.MAC_WAN, None)] if vm == "gw" else [])
            devs = [argv[i + 1] for i, a in enumerate(argv) if a == "--device"]
            self.assertEqual([d for d in devs if d.startswith("virtio-net")], ["virtio-net,nat,mac=" + k.MAC_WAN] if vm == "gw" else [])
            # listen (vfkit's default): no ",connect" on the cable ports
            self.assertIn("virtio-vsock,port=1024,socketURL=/w/run/cable-%s-a.sock" % vm, devs)
            self.assertIn("virtio-vsock,port=1026,socketURL=/w/run/cable-%s-b.sock" % vm, devs)
        out = subprocess.run([sys.executable, KIT, "cables", "--work", "/w"], check=True, stdout=subprocess.PIPE,
                             env=dict(os.environ, **self.ENV)).stdout.decode()
        self.assertEqual(out, "a 1024 /w/run/cable-gw-a.sock /w/run/cable-zone-a.sock zone\n"
                              "b 1026 /w/run/cable-gw-b.sock /w/run/cable-zone-b.sock zone\n")

    def test_socketpair_has_no_cable_ports(self):
        k = kit_with({"WIRE": "1", "ONEVM": "1", "SPIKE_WIRES": ""})
        self.assertEqual(k.cable_wires("gw"), [])
        out = subprocess.run([sys.executable, KIT, "cables", "--work", "/w"], check=True, stdout=subprocess.PIPE,
                             env=dict(os.environ, WIRE="1", ONEVM="1", SPIKE_WIRES="", CABLE="")).stdout.decode()
        self.assertEqual(out, "")

    def test_seed(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            pub = os.path.join(d, "k.pub")
            with open(pub, "w") as f:
                f.write("ssh-ed25519 AAAA test\n")
            env = dict(os.environ, **self.ENV)
            env.pop("CABLE_GUEST_BIN", None)
            r = subprocess.run([sys.executable, KIT, "seed", "--work", d, "--vm", "gw", "--pubkey", pub, "--gw-image", "img"],
                               env=env, stderr=subprocess.PIPE)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn(b"--cable-bin", r.stderr)
            binf = os.path.join(d, "sekivm-cable")
            with open(binf, "wb") as f:
                f.write(b"\x7fELF stand-in")
            env["CABLE_GUEST_BIN"] = binf
            for vm in ("gw", "zone"):
                subprocess.run([sys.executable, KIT, "seed", "--work", d, "--vm", vm, "--pubkey", pub,
                                "--gw-image", "img", "--hosts", "192.0.2.1", "--listen-port", "1"], check=True, env=env)
                seed = os.path.join(d, "vm", vm, "seed")
                with open(os.path.join(seed, "sekivm-cable"), "rb") as f:
                    self.assertEqual(f.read(), b"\x7fELF stand-in")
                with open(os.path.join(seed, "user-data")) as f:
                    ud = json.loads(f.read().split("\n", 1)[1])
                self.assertEqual(ud["runcmd"][0], ["bash", "/opt/spike/cable-up.sh"])
                files = {x["path"]: base64.b64decode(x["content"]).decode() for x in ud["write_files"]}
                self.assertIn("/opt/spike/cable-up.sh", files)
                cenv = files["/etc/spike/cable.env"]
                side = "01" if vm == "gw" else "02"
                addr, boot = ("", "") if vm == "gw" else ("10.100.1.2/24", "10.100.1.1")
                self.assertIn("CABLE_WIRES='wire-a,1024,02:5e:c0:00:01:%s,%s wire-b,1026,02:5e:c0:00:02:%s,'" % (side, addr, side), cenv)
                self.assertIn("CABLE_BOOT='%s'" % boot, cenv)
            with open(os.path.join(d, "vm", "zone", "seed", "network-config")) as f:
                self.assertEqual(json.load(f)["ethernets"], {})


class Probe(unittest.TestCase):
    def test_ping_against_a_stand_in_gateway(self):
        k = kit_with({"WIRE": "1", "ONEVM": "1", "WIRE_SPARES": "1", "SPIKE_WIRES": ""})
        gw_end, far = k.cable()
        gw_mac = "02:5e:c0:00:0b:01"

        def gateway():
            # answers the ARP request, then the echo request, as gw-s1's lan0 would
            for _ in range(2):
                f = gw_end.recv(65536)
                if f[12:14] == b"\x08\x06":
                    sha, spa, tpa = f[22:28], f[28:32], f[38:42]
                    rep = struct.pack("!HHBBH6s4s6s4s", 1, 0x0800, 6, 4, 2, bytes.fromhex(gw_mac.replace(":", "")), tpa, sha, spa)
                    gw_end.send(sha + bytes.fromhex(gw_mac.replace(":", "")) + b"\x08\x06" + rep)
                elif f[12:14] == b"\x08\x00" and f[23] == 1:
                    ip = f[14:34]
                    body = bytearray(f[34:])
                    body[0] = 0
                    body[2:4] = b"\0\0"
                    body[2:4] = struct.pack("!H", wa.csum(bytes(body)))
                    gw_end.send(f[6:12] + f[0:6] + f[12:14] + wa.ipv4(socket.inet_ntoa(ip[16:20]), socket.inet_ntoa(ip[12:16]), 1, bytes(body)))

        t = threading.Thread(target=gateway, daemon=True)
        t.start()
        out = k.probe(far, "s1", "ping")
        self.assertTrue(out.startswith("ok 10.100.11.1 is at 02:5e:c0:00:0b:01"), out)
        self.assertEqual(k.probe(far, "s1", "ra"), "sent 3 ra")
        self.assertTrue(k.probe(far, "s1", "nope").startswith("fail"))
        gw_end.close()
        far.close()

    def test_ping_without_a_gateway(self):
        k = kit_with({"WIRE": "1", "ONEVM": "1", "WIRE_SPARES": "1", "SPIKE_WIRES": ""})
        gw_end, far = k.cable()
        out = k.probe(far, "s1", "ping")
        self.assertTrue(out.startswith("fail no ARP reply"), out)
        gw_end.close()
        far.close()


if __name__ == "__main__":
    unittest.main()
