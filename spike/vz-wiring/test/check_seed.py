"""Builds every seed with kit.py and checks them: user-data and network-config parse as
YAML, the embedded files are byte-identical to the sources, the env files source in sh.

  uv run -q --with pyyaml python test/check_seed.py
  (ONEVM=1, DISK=1 or CABLE=vsock in front: those modes' seeds; CABLE=vsock is WIRE=1's)
"""
import base64
import os
import subprocess
import sys
import tempfile

import yaml

HERE = os.path.dirname(os.path.abspath(__file__))
KIT = os.path.join(HERE, "..", "kit.py")
SRC = {
    "/opt/spike/common.sh": "guest/common.sh",
    "/opt/spike/gw-setup.sh": "guest/gw-setup.sh",
    "/opt/spike/gw-wire.sh": "guest/gw-wire.sh",
    "/opt/spike/app-setup.sh": "guest/app-setup.sh",
    "/opt/spike/dev/Dockerfile": "guest/dev/Dockerfile",
    "/opt/spike/dev/entry.sh": "guest/dev/entry.sh",
    "/opt/spike/dev/compose.yaml": "guest/dev/compose.yaml",
    "/opt/spike/gw-iperf.sh": "guest/gw-iperf.sh",
    "/opt/spike/net-download.sh": "guest/net-download.sh",
    "/opt/spike/wiring-test.sh": "../wiring/wiring-test.sh",
    "/opt/spike/mem-guest.sh": "guest/mem-guest.sh",  # MEM=1
}
# DISK=1 (run.sh sets ONEVM=1 too): the zone VM alone, with disk-check.sh
DISK = os.environ.get("DISK") == "1"
ONEVM = os.environ.get("ONEVM") == "1" or DISK
if DISK:
    os.environ["ONEVM"] = "1"  # as run.sh sets it, for kit.py
    SRC["/opt/spike/disk/disk-check.sh"] = "guest/disk/disk-check.sh"
for _f in ("zone-setup.sh", "zone-lib.sh", "zone-check.sh", "git-fixture.sh", "git-stress.sh", "git-state.sh", "bench.sh"):
    SRC["/opt/spike/onevm/" + _f] = "guest/onevm/" + _f  # ONEVM=1
# CABLE=vsock (run.sh sets WIRE=1 and ONEVM=1 too): cable-up.sh first, no NIC in the zone VM
CABLE = os.environ.get("CABLE") == "vsock"
WIRE = os.environ.get("WIRE") == "1" or CABLE
if CABLE or WIRE:
    os.environ.update(WIRE="1", ONEVM="1")
    ONEVM = True
if CABLE:
    SRC["/opt/spike/cable-up.sh"] = "guest/cable/cable-up.sh"
py = sys.argv[1] if len(sys.argv) > 1 else sys.executable

with tempfile.TemporaryDirectory() as work:
    if CABLE:
        os.environ["CABLE_GUEST_BIN"] = os.path.join(work, "sekivm-cable")
        with open(os.environ["CABLE_GUEST_BIN"], "wb") as f:
            f.write(b"\x7fELF stand-in")
    key = os.path.join(work, "k.pub")
    with open(key, "w") as f:
        f.write("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTest spike\n")
    subprocess.check_call([py, KIT, "seed", "--work", work, "--vm", "gw", "--pubkey", key,
                           "--gw-image", "ghcr.io/amakata/sekimore-gw:0.3.2-beta.15"])
    vms = subprocess.check_output([py, KIT, "vms"]).decode().split()
    assert vms == (["gw", "zone"] if DISK or WIRE else ["gw", "zone", "solo"] if ONEVM else ["gw", "app-a", "app-b", "app-c"]), vms
    for vm in vms[1:]:
        subprocess.check_call([py, KIT, "seed", "--work", work, "--vm", vm, "--pubkey", key,
                               "--hosts", "192.168.64.1 192.168.64.5 172.31.1.1"])
    for vm in vms:
        d = os.path.join(work, "vm", vm, "seed")
        ud = open(os.path.join(d, "user-data")).read()
        assert ud.startswith("#cloud-config\n"), vm
        cfg = yaml.safe_load(ud)
        assert cfg["runcmd"][0][0] == "bash"
        assert cfg["ssh_authorized_keys"][0].startswith("ssh-ed25519 ")
        files = {f["path"]: base64.b64decode(f["content"]) for f in cfg["write_files"]}
        assert all(f["encoding"] == "b64" for f in cfg["write_files"])
        for path, data in files.items():
            if path in SRC:
                with open(os.path.join(HERE, "..", SRC[path]), "rb") as f:
                    assert f.read() == data, (vm, path)
        script = "/opt/spike/gw-setup.sh" if vm == "gw" else "/opt/spike/onevm/zone-setup.sh" if ONEVM else "/opt/spike/app-setup.sh"
        assert cfg["runcmd"][-1][1] == script and script in files, vm
        if CABLE:
            assert cfg["runcmd"][0] == ["bash", "/opt/spike/cable-up.sh"] and len(cfg["runcmd"]) == 2, cfg["runcmd"]
            cenv = files["/etc/spike/cable.env"].decode()
            subprocess.check_output(["sh", "-c", 'set -e; eval "$1"', "sh", cenv])
            assert cenv.count("wire-") == 2 and ("CABLE_BOOT='10.100.1.1'" in cenv) == (vm == "zone"), cenv
            with open(os.path.join(d, "sekivm-cable"), "rb") as f:
                assert f.read() == b"\x7fELF stand-in", vm
        else:
            assert len(cfg["runcmd"]) == 1, cfg["runcmd"]
        assert "/opt/spike/net-download.sh" in files or (ONEVM and vm != "gw"), vm
        if ONEVM and vm != "gw":
            # zone: sandbox on wire a, trusted on wire b; solo: wire c; the first wire bootstraps
            spec = {"zone": "sandbox,02:5e:c0:00:01:02,1 trusted,02:5e:c0:00:02:02,2", "solo": "solo,02:5e:c0:00:03:02,3"}[vm]
            assert set(SRC) - {"/opt/spike/gw-setup.sh", "/opt/spike/gw-wire.sh", "/opt/spike/app-setup.sh", "/opt/spike/gw-iperf.sh",
                               "/opt/spike/net-download.sh", "/opt/spike/mem-guest.sh"} - {p for p in SRC if p.startswith("/opt/spike/dev/")} <= set(files), vm
            assert files["/opt/spike/onevm/authorized_keys"].startswith(b"ssh-ed25519 ")
        elif vm != "gw":
            assert files["/opt/spike/dev/authorized_keys"].startswith(b"ssh-ed25519 ")
            assert "/opt/spike/dev/compose.yaml" in files, vm
        env = files["/etc/spike/env"].decode()
        out = subprocess.check_output(["sh", "-c", 'set -e; eval "$1"; set', "sh", env]).decode()
        if vm == "gw" and ONEVM:
            assert "registry.npmjs.org" in env and "WIRE_b_EXTRA='www.debian.org'" in env, env
        elif ONEVM:
            assert "ZONE_CONTAINERS='%s'" % spec in env and "GW='10.100.%s.1'" % spec.split(",")[2].split()[0] in env, env
            assert "DEV_VSOCK='%d'" % (vm == "zone") in env, env
            assert ("ZONE_CHECKS='0'" in env) == (DISK or WIRE) and ("/opt/spike/disk/disk-check.sh" in files) == DISK, env
        elif vm != "gw":
            # every other app and gateway, never its own
            n = vms.index(vm)
            assert "OTHER_APP='%s'" % " ".join("10.100.%d.2" % i for i in range(1, len(vms)) if i != n) in env, env
            assert "OTHER_GW='%s'" % " ".join("10.100.%d.1" % i for i in range(1, len(vms)) if i != n) in env, env
            assert "CLONE_URL='https://github.com/" in env, env
        net = yaml.safe_load(open(os.path.join(d, "network-config")))
        meta = yaml.safe_load(open(os.path.join(d, "meta-data")))
        assert meta["local-hostname"] == "spike-" + vm and meta["instance-id"]
        assert net["version"] == 2
        eth = list(net["ethernets"].values())
        if CABLE and vm != "gw":
            assert eth == [], net  # no NIC: cable-up.sh sets up the bootstrap wire's TAP
            eth = ["none (CABLE=vsock)"]
        assert len(eth) == 1, vm
        print("%s: %d files, env %s, network %s" % (vm, len(files),
              " ".join(l for l in env.splitlines() if l.split("=")[0] in ("SPIKE_VM", "GW", "OTHER_APP", "HOSTS", "DEV_VSOCK", "WIRE_c_MAC")),
              eth[0]))
print("seed checks passed")
