#!/usr/bin/env python3
"""Helpers for run.sh: the topology, cloud-init seeds, disk growth and the vfkit launcher.

Runs on the macOS system python3 (3.9), standard library only.

  kit.py seed --work W --vm gw    --pubkey F --gw-image IMG
  kit.py seed --work W --vm app-a --pubkey F --hosts "IP IP ..."
  kit.py grow FILE GIB
  kit.py listen ADDR PORT
  kit.py gvproxy-config --sock S --token F --log-file F
  kit.py gvproxy-addrs   192.168.127.1 192.168.127.2 192.168.127.254 (gateway, gw VM, host)
  kit.py launch --work W --vfkit PATH [--wan-sock S] [--balloon-vfkit PATH] [--suspend-vfkit PATH]
  kit.py vms      gw app-a app-b ...
  kit.py wires    a:1 b:2 ... (wire:N, LAN 10.100.N.0/24)
  kit.py cables --work W   CABLE=vsock: "wire port gw-socket far-socket far-vm", one line per wire

SPIKE_WIRES="a" (env) keeps only those wires. SHARE=1 (env, Issue #4): app-a also gets the work
folder share: vsock 2049 (nfsd) and 20048 (mountd), a virtio-fs dir (vm/app-a/vfs) for the timing
comparison (not with SHARE_VIRTIOFS=0), guest/share/ and SHARE_* in its env. SYNC=1 (env, Issue
#14): app-a also gets the sync agent on vsock 7000, guest/sync/ (and guest/share/hostile.sh) and
SYNC_* in its env. NAMES=1 (env, Issue #5): every app VM also gets names-agent.py on vsock
NAMES_VSOCK (7100), guest/names/ and NAMES_* in its env. MEM=1 (env, Issue #8): app-a gets a virtio-balloon device (and, with
--balloon-vfkit, that vfkit and its REST socket run/app-a-rest.sock to set the balloon's target),
app-b stays as it is (the control), app-c gets MEM_SMALL_MEM MiB and swap on zram; every app VM
gets guest/mem-guest.sh; the launcher starts the VMs one at a time and writes the pid of each
one's VirtualMachine process to run/<vm>.xpc.
ONEVM=1 (env, Issue #29): no app VMs; the zone VM gets wires a (its sandbox container) and b (its
trusted container), the solo VM wire c (one container: the baseline); guest/onevm/ and ONEVM's
env; wire b's gateway also allows TRUSTED_ONLY; the VirtualMachine processes are recorded as with
MEM=1. SUSPEND=1 (env, Issue #26): app-a runs the patched
vfkit (--suspend-vfkit, vfkit-suspend.patch) with its REST socket run/app-a-rest.sock (POST
/vm/save), its machine identifier in vm/app-a/machine-id and no virtio-rng (tart leaves the
entropy device out of a VM it suspends; SUSPEND_RNG=1 keeps it); the launcher records each VM's
VirtualMachine process as MEM=1 does.

The gw VM's WAN NIC (Issue #12) is either gvproxy's user-space NAT (launch --wan-sock: vfkit
virtio-net,unixSocketPath= to gvproxy's unixgram socket) or vz NAT (no --wan-sock).

The launcher is the one parent of every vfkit. A cable is one socketpair(AF_UNIX, SOCK_DGRAM):
one end goes to the gw VM's vfkit as virtio-net fd=, the other to the app VM's vfkit. It starts
the gw VM at once and the app VMs when run.sh creates run/start-apps; until then it holds the
app ends of the cables. SIGTERM / SIGINT / SIGHUP stop every VM.

SUSPEND=1: the launcher keeps its own copy of app-a's cable end. When app-a's vfkit has exited
after a save and run/restore-app-a holds the path of the saved state, it starts app-a again with
the same arguments (no ",create" on the EFI variable store), --restore-from that path and the same
cable end, so the gw VM's NIC never sees a new cable. While app-a is suspended the launcher reads
and drops what the gw VM sends on that cable (a cable with nobody at the far end).

DISK=1 (env, Issue #34): ONEVM=1 with the zone VM only (wires a and b), two more disks on it
(data_disks: virtio-blk and NVMe), ZONE_CHECKS=0 (no zone-check.sh checks), guest/disk/. The
launcher keeps the zone VM's cable ends as SUSPEND=1 keeps app-a's: when the zone VM's vfkit has
exited and run/restore-zone holds "boot", it starts it again on the same cables without
",create" (a restart after the guest powered off); a path restores a saved state (the zone VM
runs the suspend vfkit when launch gets --suspend-vfkit).

CABLE=vsock (env, Issues #43, #59; WIRE=1 only): no socketpair cables. Each VM gets one
virtio-vsock device, with a port per wire (a 1024, b 1026) in vfkit's default "listen" mode:
the guest's forwarder (guest/cable/cable-up.sh, spike/win-cable's sekivm-fwd) connects to the
host's CID 2 on that port, and vfkit dials run/cable-<vm>-<wire>.sock, where run.sh's relay
(sekivm-cable relay, one per wire) listens and copies frames between the gw VM's end and the
zone VM's. The gw VM keeps only its WAN NIC, the zone VM has no NIC at all, and WIRE=1 has no
spare NICs. seed --cable-bin puts the guest's sekivm-cable on the seed ISO.
"""

import argparse
import base64
import json
import os
import signal
import socket
import subprocess
import sys
import time
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
GUEST = os.path.join(HERE, "guest")
WIRING_TEST = os.path.join(HERE, "..", "wiring", "wiring-test.sh")

# Wire x: LAN 10.100.N.0/24, gateway 10.100.N.1 (lan0 in gw-x), app 10.100.N.2.
ALL_WIRES = {"a": 1, "b": 2, "c": 3}
# DISK=1 (Issue #34): ONEVM=1's zone VM alone (wires a and b), no solo VM
DISK = os.environ.get("DISK") == "1"
# WIRE=1 (Issue #43): ONEVM=1's zone VM alone (wires a and b, no checks of its own) and a gw VM
# with WIRE_SPARES more NICs (spare cables s1, s2, ...: n 11, 12, ...) whose far ends the launcher
# holds. The launcher can also start the gw VM again on the same cables (run/restore-gw "boot")
# and send frames on a spare cable's far end (run/probe-<spare>: "ra", "dhcp" or "ping").
WIRE = os.environ.get("WIRE") == "1"
SPARES = {"s%d" % i: 10 + i for i in range(1, int(os.environ.get("WIRE_SPARES", "4")) + 1)} if WIRE else {}
_only = os.environ.get("SPIKE_WIRES", "").split() or (["a", "b"] if DISK or WIRE else [])
# CABLE=vsock (Issues #43, #59): the wires over vsock and a host relay instead of socketpair NICs
CABLE = os.environ.get("CABLE", "socketpair")
VSOCK = CABLE == "vsock"
if VSOCK:
    SPARES = {}
WIRES = {w: n for w, n in ALL_WIRES.items() if not _only or w in _only}
SHARE = os.environ.get("SHARE") == "1"
SHARE_VM = "app-a"
SHARE_PORTS = [2049, 20048]
SYNC = os.environ.get("SYNC") == "1"
SYNC_VM = "app-a"
SYNC_PORT = 7000
NAMES = os.environ.get("NAMES") == "1"
# GITSYNC=1 (Issue #25): app-a is the sandbox VM, app-b the trusted VM; both get guest/sync/ (the
# guest agent runs over ssh, --stdio) and one Mac folder over virtio-fs (vm/gitsync-vfs, mounted at
# the same path in both); the sandbox VM serves NFS on vsock 2049 and the trusted VM reaches it
# through the Mac (its own vsock 2049, guest-initiated, relayed to app-a's).
GITSYNC = os.environ.get("GITSYNC") == "1"
GITSYNC_ROLES = {"app-a": "sandbox", "app-b": "trusted"}
GITSYNC_NFS = 2049
GITSYNC_WATCH = 7999  # the fsmonitor hook's watcher in the sandbox VM, relayed the same way
NAMES_VSOCK = int(os.environ.get("NAMES_VSOCK", "7100"))
SYNC_REPO_URL = os.environ.get("SYNC_REPO_URL", "https://github.com/git/git.git")
MEM = os.environ.get("MEM") == "1"
# MEM=1: one VM per way of giving memory back, compared in the same run
MEM_BALLOON_VM = "app-a"   # virtio-balloon (and free page reporting, if vz offers it)
MEM_CONTROL_VM = "app-b"   # nothing: what the host keeps today
MEM_SMALL_VM = "app-c"     # less memory, swap on zram in the guest
# SUSPEND=1 (Issue #26): the zone VM that is suspended and resumed
SUSPEND = os.environ.get("SUSPEND") == "1"
SUSPEND_VM = "app-a"
# the macOS process that holds a vz VM's memory (one per VM, child of launchd)
XPC_PATTERN = "com.apple.Virtualization.VirtualMachine"
# HUMAN=1 (Issue #9): wire b is the human VM's; its gateway also allows the person's domains
HUMAN = os.environ.get("HUMAN") == "1"
HUMAN_WIRE = "b"
HUMAN_DOMAINS = os.environ.get("HUMAN_PERSON_DOMAINS", "www.debian.org").split()
# IMAGE=1 (Issue #24): the VMs boot the tuned image directly (kernel + initrd from the image
# cache, IMAGE_KERNEL and IMAGE_INITRD): root disk, config disk (a tar), data disk; no cloud-init.
# Every VM gets the guest agent's vsock port.
IMAGE = os.environ.get("IMAGE") == "1"
GUEST_AGENT_VSOCK = 1024
IMAGE_CMDLINE = "console=hvc0 root=/dev/vda rw quiet"
# ONEVM=1 (Issue #29): one zone VM with two containers (one wire each) and a solo VM with one
ONEVM = os.environ.get("ONEVM") == "1"
ONEVM_VMS = {"zone": [("sandbox", "a"), ("trusted", "b")], "solo": [("solo", "c")]}
# allowed on the trusted container's wire only: the gw VM tells the wires apart
TRUSTED_WIRE = "b"
TRUSTED_ONLY = os.environ.get("TRUSTED_ONLY", "www.debian.org")
# the bench's npm install (guest/onevm/bench.sh)
ONEVM_DOMAINS = ["registry.npmjs.org"]
# Mid-size, for the stat walk and git status timings (~4,700 entries at depth 1).
SHARE_REPO_URL = os.environ.get("SHARE_REPO_URL", "https://github.com/git/git.git")
# Locally administered, fixed, so each guest finds its NICs by MAC.
MAC_WAN = "02:5e:c0:00:00:01"

# gvproxy's virtual network for the gw VM's WAN (its defaults, written out). The gateway answers
# DHCP and DNS and forwards every other TCP/UDP flow from a socket of the gvproxy process on the
# Mac. GV_HOST is the address gvproxy by default maps to the Mac's 127.0.0.1; gvproxy_config()
# turns that mapping off.
GV_SUBNET = "192.168.127.0/24"
GV_GATEWAY = "192.168.127.1"
GV_GW_VM = "192.168.127.2"
GV_HOST = "192.168.127.254"


def mac_gw(wire):
    return "02:5e:c0:00:%02x:01" % (WIRES.get(wire) or SPARES[wire])


def mac_app(wire):
    return "02:5e:c0:00:%02x:02" % (WIRES.get(wire) or SPARES[wire])


ALLOW_DOMAINS = [
    "deb.debian.org",
    "security.debian.org",
    "registry-1.docker.io",
    "auth.docker.io",
    "production.cloudflare.docker.com",
    # Image configs and some layers come from here (seen on the first Mac run).
    "production.cloudfront.docker.com",
    # Docker Hub also serves layers from this R2 bucket (listed in Docker's allowlist docs).
    "docker-images-prod.6aa30f8b08e16409b46e0173d6de2f56.r2.cloudflarestorage.com",
    "pypi.org",
    ".pythonhosted.org",
    # git clone over https (smart HTTP): github.com only, no codeload.github.com.
    "github.com",
]
ALLOWED = "pypi.org"
# A small public repository that dev clones through the gateway (its README is served by the
# compose project's web service).
CLONE_URL = "https://github.com/octocat/Hello-World.git"
DENIED = "cloud.debian.org"  # resolvable and reachable without the gateway


def vm_names():
    if ONEVM:
        return ["gw"] + [vm for vm in ONEVM_VMS if not (DISK or WIRE) or vm == "zone"]
    return ["gw"] + ["app-%s" % w for w in WIRES]


def vm_wires(vm):
    """the wires of a non-gw VM, in NIC order"""
    if ONEVM:
        return [w for _, w in ONEVM_VMS[vm]]
    return [vm.split("-", 1)[1]]


def sock_path(work, vm, port):
    return os.path.join(work, "run", "%s-%d.sock" % (vm, port))


def cable_port(wire):
    """CABLE=vsock: wire x's vsock port, in both VMs (a 1024, b 1026, as spike/win-cable's
    -Mode onevm; the odd ports stay free)"""
    return 1024 + 2 * (WIRES[wire] - 1)


def cable_sock(work, vm, wire):
    """CABLE=vsock: where vfkit dials the relay for this VM's end of the wire"""
    return os.path.join(work, "run", "cable-%s-%s.sock" % (vm, wire))


def cable_wires(vm):
    """CABLE=vsock: the wires this VM's forwarders carry (none with socketpair cables)"""
    if not VSOCK:
        return []
    return list(WIRES) if vm == "gw" else vm_wires(vm)


def data_disks(work, vm):
    """DISK=1: the zone VM's data disks, sparse raw files on the Mac: one on virtio-blk (the root
    disk's device type), one on NVMe (vfkit 0.6.4's --device nvme), for the TRIM and the online
    grow measurements side by side; DISK_CACHE=1: a third on virtio-blk, uncached"""
    if not (DISK and vm == "zone"):
        return []
    d = os.path.join(work, "vm", vm)
    disks = [("virtio-blk,path=%s,deviceId=sekimore-blk" % os.path.join(d, "data-blk.raw")),
             ("nvme,path=%s" % os.path.join(d, "data-nvme.raw"))]
    if os.environ.get("DISK_CACHE") == "1":
        # vfkit-diskcache.patch (disk.sh exports DISK_CACHE=1 only with that build)
        disks.append("virtio-blk,path=%s,deviceId=sekimore-unc,cache=uncached" % os.path.join(d, "data-unc.raw"))
    return disks


def restart_vm():
    """the VM the launcher can start again on the same cables (SUSPEND=1: app-a, restored from
    its saved state; DISK=1: the zone VM, after the guest powered off or a save)"""
    if SUSPEND:
        return SUSPEND_VM
    if DISK:
        return "zone"
    if WIRE:
        return "gw"
    return ""


def restore_trigger(work, vm):
    return os.path.join(work, "run", "restore-%s" % vm)


def rest_sock(work, vm):
    return os.path.join(work, "run", "%s-rest.sock" % vm)


def vm_mem(vm):
    if vm == "gw":
        return os.environ.get("GW_MEM", "2048")
    if MEM and vm == MEM_SMALL_VM:
        return os.environ.get("MEM_SMALL_MEM", "1536")
    if ONEVM:
        return os.environ.get("ZONE_MEM" if vm == "zone" else "SOLO_MEM", "4096")
    return os.environ.get("APP_MEM", "3072")


def vsock_ports(vm):
    if IMAGE:
        return [22, GUEST_AGENT_VSOCK]
    if vm == "gw":
        return [22]  # ssh to the gw VM whatever its WAN is (gvproxy's network is not routable from the Mac)
    ports = [22, 2222] if vm in ("app-a", "zone") else [22]
    if SHARE and vm == SHARE_VM:
        ports += SHARE_PORTS
    if SYNC and vm == SYNC_VM:
        ports += [SYNC_PORT]
    if NAMES:
        ports += [NAMES_VSOCK]
    if GITSYNC and vm == "app-a":
        ports += [GITSYNC_NFS, GITSYNC_WATCH]
    return ports


def gitsync_vfs(work):
    """The one Mac folder both GITSYNC VMs mount over virtio-fs."""
    return os.path.join(work, "vm", "gitsync-vfs")


def gitsync_relay_sock(work):
    """Where the trusted VM's guest-initiated vsock 2049 arrives on the Mac (run.sh relays it)."""
    return os.path.join(work, "run", "app-b-nfs.sock")


def shell_env(pairs):
    out = []
    for k, v in pairs:
        out.append("%s='%s'" % (k, str(v).replace("'", "'\\''")))
    return "\n".join(out) + "\n"


def read(path):
    with open(path, "rb") as f:
        return f.read()


def file_entry(path, data, mode):
    return {
        "path": path,
        "permissions": mode,
        "encoding": "b64",
        "content": base64.b64encode(data).decode("ascii"),
    }


def user_data(vm, pubkey, files, script, first=""):
    """first: a script run before script (CABLE=vsock: guest/cable/cable-up.sh)"""
    cfg = {
        "hostname": "spike-" + vm,
        "ssh_pwauth": False,
        "ssh_authorized_keys": [pubkey],
        "write_files": files,
        # Everything cloud-init runs also goes to the serial console (/dev/hvc0 under vz).
        "output": {"all": "| tee -a /var/log/cloud-init-output.log /dev/hvc0"},
        "runcmd": ([["bash", first]] if first else []) + [["bash", script]],
    }
    # JSON is YAML: no hand-written indentation.
    return "#cloud-config\n" + json.dumps(cfg, indent=1) + "\n"


def gw_env(gw_image):
    """gw-setup.sh's env (/etc/spike/env)"""
    env = [("SPIKE_VM", "gw"), ("GW_IMAGE", gw_image), ("WAN_MAC", MAC_WAN),
           ("WIRES", " ".join(WIRES)), ("ALLOW_DOMAINS", " ".join(ALLOW_DOMAINS))]
    for w, n in WIRES.items():
        env += [("WIRE_%s_N" % w, n), ("WIRE_%s_MAC" % w, mac_gw(w))]
    if HUMAN and HUMAN_WIRE in WIRES:
        env += [("WIRE_%s_EXTRA" % HUMAN_WIRE, " ".join(HUMAN_DOMAINS))]
    if ONEVM:
        env = [(k, v + " " + " ".join(ONEVM_DOMAINS) if k == "ALLOW_DOMAINS" else v) for k, v in env]
        env += [("WIRE_%s_EXTRA" % TRUSTED_WIRE, TRUSTED_ONLY)]
    if WIRE:
        env += [("WIRE_SPARES", " ".join(mac_gw(w) for w in SPARES)), ("WIRE_GUARD", "count")]
    return env


def image_config(args):
    """IMAGE=1: the VM's config disk (vm/<vm>/config.tar), the tuned image's stand-in for the
    cloud-init seed. vm.env: role, hostname, NICs by MAC (dhcp or a static address), DNS;
    role.env: the role script's env; authorized_keys. See README "The contract"."""
    vm = args.vm
    if vm not in vm_names():
        sys.exit("unknown vm %s" % vm)
    d = os.path.join(args.work, "vm", vm, "config")
    os.makedirs(d, exist_ok=True)
    if vm == "gw":
        # the WAN by DHCP (gvproxy or vz NAT); the cable NICs stay down until gw-setup.sh moves them
        venv = [("SEKIMORE_ROLE", "gw"), ("SEKIMORE_HOSTNAME", "spike-gw"), ("SEKIMORE_NICS", "wan"),
                ("SEKIMORE_NIC_wan_MAC", MAC_WAN), ("SEKIMORE_NIC_wan_ADDR", "dhcp"), ("SEKIMORE_DNS", "")]
        renv = gw_env(args.gw_image)
    else:
        w = vm.split("-", 1)[1]
        n = WIRES[w]
        gw = "10.100.%d.1" % n
        venv = [("SEKIMORE_ROLE", "app"), ("SEKIMORE_HOSTNAME", "spike-" + vm), ("SEKIMORE_NICS", "lan"),
                ("SEKIMORE_NIC_lan_MAC", mac_app(w)), ("SEKIMORE_NIC_lan_ADDR", "10.100.%d.2/24" % n),
                ("SEKIMORE_NIC_lan_GW", gw), ("SEKIMORE_DNS", gw)]
        renv = [("SPIKE_VM", vm), ("LAN_MAC", mac_app(w)), ("GW", gw), ("ALLOWED", ALLOWED), ("DENIED", DENIED)]
    with open(args.pubkey) as f:
        pubkey = f.read().strip()
    for name, data in (("vm.env", shell_env(venv)), ("role.env", shell_env(renv)), ("authorized_keys", pubkey + "\n")):
        with open(os.path.join(d, name), "w") as f:
            f.write(data)
    sys.path.insert(0, HERE)
    import image  # noqa: E402 (only IMAGE=1 needs it)
    image.write_config_disk(os.path.join(args.work, "vm", vm, "config.tar"),
                            [(n, os.path.join(d, n)) for n in ("vm.env", "role.env", "authorized_keys")])


def seed(args):
    vm = args.vm
    if vm not in vm_names():
        sys.exit("unknown vm %s" % vm)
    out = os.path.join(args.work, "vm", vm, "seed")
    os.makedirs(out, exist_ok=True)
    with open(args.pubkey) as f:
        pubkey = f.read().strip()
    common = file_entry("/opt/spike/common.sh", read(os.path.join(GUEST, "common.sh")), "0644")
    netdl = file_entry("/opt/spike/net-download.sh", read(os.path.join(GUEST, "net-download.sh")), "0755")
    if vm == "gw":
        env = gw_env(args.gw_image)
        files = [common, netdl,
                 file_entry("/opt/spike/gw-setup.sh", read(os.path.join(GUEST, "gw-setup.sh")), "0755"),
                 file_entry("/opt/spike/gw-wire.sh", read(os.path.join(GUEST, "gw-wire.sh")), "0644"),
                 file_entry("/opt/spike/gw-iperf.sh", read(os.path.join(GUEST, "gw-iperf.sh")), "0755"),
                 file_entry("/etc/spike/env", shell_env(env).encode(), "0644")]
        if WIRE:
            for name in WIRE_FILES:
                files.append(file_entry("/opt/spike/wire/" + name, read(os.path.join(GUEST, "wire", name)), "0755"))
        files += cable_files(vm, args)
        ud = user_data(vm, pubkey, files, "/opt/spike/gw-setup.sh", CABLE_UP if VSOCK else "")
        net = {"version": 2, "ethernets": {
            # Only the WAN NIC: the cable NICs stay unconfigured until gw-setup.sh moves them.
            "wan": {"match": {"macaddress": MAC_WAN}, "dhcp4": True}}}
    elif ONEVM:
        if not args.hosts:
            sys.exit("--hosts is required for the zone and solo VMs")
        ud, net = onevm_seed(vm, pubkey, args, common)
    else:
        if not args.hosts:
            sys.exit("--hosts is required for app VMs")
        w = vm.split("-", 1)[1]
        n = WIRES[w]
        others = [WIRES[x] for x in WIRES if x != w]
        gw = "10.100.%d.1" % n
        env = [("SPIKE_VM", vm), ("LAN_MAC", mac_app(w)), ("GW", gw),
               ("OTHER_APP", " ".join("10.100.%d.2" % o for o in others)),
               ("OTHER_GW", " ".join("10.100.%d.1" % o for o in others)),
               ("CLONE_URL", CLONE_URL),
               ("HOSTS", args.hosts), ("MAC_LISTEN_PORT", args.listen_port),
               ("ALLOWED", ALLOWED), ("DENIED", DENIED),
               ("DEV_VSOCK", "1" if 2222 in vsock_ports(vm) else "0"),
               # compose in app-a only: every VM pulls from Docker Hub through the Mac's one
               # address, and anonymous pulls are rate-limited per address
               ("COMPOSE", "1" if vm == "app-a" else "0")]
        share = SHARE and vm == SHARE_VM
        if share:
            if not args.share_canary:
                sys.exit("--share-canary is required with SHARE=1")
            env += [("SHARE", "1"), ("SHARE_CANARY", args.share_canary),
                    ("SHARE_CANARY_REL", args.share_canary_rel),
                    ("SHARE_REPO_URL", SHARE_REPO_URL),
                    ("SHARE_FILES", os.environ.get("SHARE_FILES", "2000"))]
        sync = SYNC and vm == SYNC_VM
        if sync:
            if not args.sync_canary:
                sys.exit("--sync-canary is required with SYNC=1")
            env += [("SYNC", "1"), ("SYNC_PORT", SYNC_PORT), ("SYNC_CANARY", args.sync_canary),
                    ("SYNC_CANARY_REL", args.sync_canary_rel), ("SYNC_REPO_URL", SYNC_REPO_URL),
                    ("SYNC_JAIL", os.environ.get("SYNC_JAIL", "1"))]
        if GITSYNC and vm in GITSYNC_ROLES:
            env += [("GITSYNC", "1"), ("GITSYNC_ROLE", GITSYNC_ROLES[vm]), ("GITSYNC_NFS", GITSYNC_NFS),
                    ("GITSYNC_FIXTURE", os.environ.get("GITSYNC_FIXTURE", "real"))]
        if NAMES:
            env += [("NAMES", "1"), ("NAMES_VSOCK", NAMES_VSOCK), ("NAMES_PORTS", os.environ.get("NAMES_PORTS", "")),
                    ("NAMES_POLL", os.environ.get("NAMES_POLL", "0.25"))]
        if MEM:
            env += [("MEM", "1"), ("MEM_ZRAM", "1" if vm == MEM_SMALL_VM else "0"),
                    ("MEM_ZRAM_MIB", os.environ.get("MEM_ZRAM_MIB", "1024"))]
        files = [common, netdl,
                 file_entry("/opt/spike/app-setup.sh", read(os.path.join(GUEST, "app-setup.sh")), "0755"),
                 file_entry("/opt/spike/wiring-test.sh", read(WIRING_TEST), "0755"),
                 file_entry("/opt/spike/dev/Dockerfile", read(os.path.join(GUEST, "dev", "Dockerfile")), "0644"),
                 file_entry("/opt/spike/dev/entry.sh", read(os.path.join(GUEST, "dev", "entry.sh")), "0755"),
                 file_entry("/opt/spike/dev/compose.yaml", read(os.path.join(GUEST, "dev", "compose.yaml")), "0644"),
                 file_entry("/opt/spike/dev/authorized_keys", (pubkey + "\n").encode(), "0644"),
                 file_entry("/etc/spike/env", shell_env(env).encode(), "0644")]
        if NAMES:
            for name, mode in (("names-agent.py", "0755"), ("names-setup.sh", "0755"), ("tiny-http.pl", "0644"),
                               ("web.conf", "0644"), ("set.html", "0644")):
                files.append(file_entry("/opt/spike/names/" + name, read(os.path.join(GUEST, "names", name)), mode))
        if share:
            for name, mode in (("share-setup.sh", "0755"), ("share-server.sh", "0755"), ("hostile.sh", "0755"),
                               ("workfs.c", "0644"), ("bench.py", "0755")):
                files.append(file_entry("/opt/spike/share/" + name, read(os.path.join(GUEST, "share", name)), mode))
        if sync:
            for name, mode in (("sync.py", "0755"), ("evil.py", "0755"), ("sync-setup.sh", "0755"), ("g15-guest.py", "0755")):
                files.append(file_entry("/opt/spike/sync/" + name, read(os.path.join(GUEST, "sync", name)), mode))
            if not share:
                files.append(file_entry("/opt/spike/share/hostile.sh", read(os.path.join(GUEST, "share", "hostile.sh")), "0755"))
        if GITSYNC and vm in GITSYNC_ROLES:
            for name in sorted(os.listdir(os.path.join(GUEST, "sync"))):
                if name == "sync.py" or name.startswith("gitsync") or name.startswith("gitshare"):
                    files.append(file_entry("/opt/spike/sync/" + name, read(os.path.join(GUEST, "sync", name)), "0755"))
        if MEM:
            files.append(file_entry("/opt/spike/mem-guest.sh", read(os.path.join(GUEST, "mem-guest.sh")), "0755"))
        ud = user_data(vm, pubkey, files, "/opt/spike/app-setup.sh")
        net = {"version": 2, "ethernets": {
            "lan": {"match": {"macaddress": mac_app(w)},
                    "addresses": ["10.100.%d.2/24" % n],
                    "routes": [{"to": "default", "via": gw}],
                    "nameservers": {"addresses": [gw]}}}}
    with open(os.path.join(out, "user-data"), "w") as f:
        f.write(ud)
    with open(os.path.join(out, "meta-data"), "w") as f:
        f.write("instance-id: spike-%s-%s\nlocal-hostname: spike-%s\n" % (vm, uuid.uuid4().hex[:8], vm))
    with open(os.path.join(out, "network-config"), "w") as f:
        f.write(json.dumps(net, indent=1) + "\n")


def onevm_seed(vm, pubkey, args, common):
    """ONEVM=1: the zone VM (or the solo VM) and the containers it makes (guest/onevm/)"""
    conts = ONEVM_VMS[vm]
    w0 = conts[0][1]
    n0 = WIRES[w0]
    spec = " ".join("%s,%s,%d" % (c, mac_app(w), WIRES[w]) for c, w in conts)
    env = [("SPIKE_VM", vm), ("ZONE_CONTAINERS", spec), ("GW", "10.100.%d.1" % n0),
           ("ALL_WIRES", " ".join(str(n) for n in WIRES.values())),
           ("HOSTS", args.hosts), ("MAC_LISTEN_PORT", args.listen_port),
           ("ALLOWED", ALLOWED), ("DENIED", DENIED), ("TRUSTED_ONLY", TRUSTED_ONLY),
           ("DEV_VSOCK", "1" if 2222 in vsock_ports(vm) else "0"),
           ("NESTED_IMAGE", os.environ.get("NESTED_IMAGE", "alpine:3.20")),
           ("STRESS_SECS", os.environ.get("STRESS_SECS", "60")),
           ("ZONE_IDMAP", os.environ.get("ZONE_IDMAP", "isolated"))]
    if WIRE:
        # no zone-check.sh checks (WIRE=1 attacks the wires); python3 in the containers' image
        # for wire-attack.py, iperf3 for the cable rows (cable.sh)
        env += [("ZONE_CHECKS", "0"), ("ZONE_CT_EXTRA", "python3,iperf3")]
    if DISK:
        # no zone-check.sh checks (DISK=1 measures the disks); growpart for the online grow
        env += [("ZONE_CHECKS", "0"), ("ZONE_EXTRA_PKGS", "cloud-guest-utils")]
        env += [(k, os.environ[k]) for k in DISK_ENV if k in os.environ]
    # each container's limits (the solo one's too, so the bench compares like with like)
    env += [(k, os.environ.get(k, d)) for k, d in CT_LIMITS]
    files = [common, file_entry("/opt/spike/wiring-test.sh", read(WIRING_TEST), "0755"),
             file_entry("/opt/spike/onevm/authorized_keys", (pubkey + "\n").encode(), "0644"),
             file_entry("/etc/spike/env", shell_env(env).encode(), "0644")]
    for name in ONEVM_FILES:
        files.append(file_entry("/opt/spike/onevm/" + name, read(os.path.join(GUEST, "onevm", name)), "0755"))
    if WIRE:
        for name in ("wire-attack.py", "udp-probe.py"):
            files.append(file_entry("/opt/spike/wire/" + name, read(os.path.join(GUEST, "wire", name)), "0755"))
    if DISK:
        files.append(file_entry("/opt/spike/disk/disk-check.sh", read(os.path.join(GUEST, "disk", "disk-check.sh")), "0755"))
    files += cable_files(vm, args)
    ud = user_data(vm, pubkey, files, "/opt/spike/onevm/zone-setup.sh", CABLE_UP if VSOCK else "")
    if VSOCK:
        # no NIC: cable-up.sh gives the bootstrap wire's TAP its address, route and resolver
        return ud, {"version": 2, "ethernets": {}}
    # only the bootstrap wire: zone-setup.sh passes every wire's NIC to its container
    net = {"version": 2, "ethernets": {
        "lan": {"match": {"macaddress": mac_app(w0)},
                "addresses": ["10.100.%d.2/24" % n0],
                "routes": [{"to": "default", "via": "10.100.%d.1" % n0}],
                "nameservers": {"addresses": ["10.100.%d.1" % n0]}}}}
    return ud, net


CABLE_UP = "/opt/spike/cable-up.sh"


def cable_files(vm, args):
    """CABLE=vsock: cable-up.sh and its env for the VM's write_files; the guest's sekivm-cable
    (--cable-bin) goes onto the seed ISO next to user-data"""
    if not VSOCK:
        return []
    if not args.cable_bin or not os.path.isfile(args.cable_bin):
        sys.exit("--cable-bin (the guest's sekivm-cable, linux/arm64) is required with CABLE=vsock")
    out = os.path.join(args.work, "vm", vm, "seed")
    with open(os.path.join(out, "sekivm-cable"), "wb") as f:
        f.write(read(args.cable_bin))
    items = []
    boot = ""
    for i, w in enumerate(cable_wires(vm)):
        mac = mac_gw(w) if vm == "gw" else mac_app(w)
        addr = ""
        if vm != "gw" and i == 0:
            # the zone VM's bootstrap wire (zone-setup.sh's first container), as netplan set it
            addr, boot = "10.100.%d.2/24" % WIRES[w], "10.100.%d.1" % WIRES[w]
        items.append("wire-%s,%d,%s,%s" % (w, cable_port(w), mac, addr))
    env = [("CABLE_WIRES", " ".join(items)), ("CABLE_MTU", os.environ.get("CABLE_MTU", "65520")), ("CABLE_BOOT", boot)]
    return [file_entry(CABLE_UP, read(os.path.join(GUEST, "cable", "cable-up.sh")), "0755"),
            file_entry("/etc/spike/cable.env", shell_env(env).encode(), "0644")]


# vCPUs of the zone and solo VMs; each container may use all of them (the same on all three, so
# the bench compares the setups, not the CPU shares)
ONEVM_CPUS = os.environ.get("ONEVM_CPUS", "4")
CT_LIMITS = [("CT_MEM", "1536MiB"), ("CT_CPUS", ONEVM_CPUS), ("CT_PROCS", "4096"), ("CT_DISK", "4GiB")]
# DISK=1: disk-check.sh's knobs, passed into the zone VM's env when set
DISK_ENV = ["DISK_CHATTY_LINES", "DISK_JOURNAL_MAX", "DISK_OVERFLOW_SECS", "DISK_BLOB_MIB", "DISK_ASYNC_WAIT"]
WIRE_FILES = ["wire-attack.py", "wire-guard.sh", "wire-add.sh", "gwns.sh"]
ONEVM_FILES = ["zone-setup.sh", "zone-lib.sh", "zone-check.sh", "git-fixture.sh", "git-stress.sh",
               "git-state.sh", "bench.sh"]


def grow(args):
    size = int(args.gib) * (1 << 30)
    if os.path.getsize(args.file) < size:
        os.truncate(args.file, size)


def listen(args):
    """Accepts and closes connections on ADDR:PORT until killed (run.sh's positive control)."""
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind((args.addr, int(args.port)))
    s.listen(16)
    log("listening on %s:%s" % (args.addr, args.port))
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    while True:
        c, peer = s.accept()
        log("connection from %s:%d" % peer)
        c.close()


def gvproxy_config(sock, token, log_file):
    """gvproxy -config: JSON (valid YAML), checked against gvproxy v0.9.1 cmd/gvproxy/config.go.

    With a config file gvproxy adds no ssh forward (127.0.0.1:2222 on the Mac), no DNS zones and
    no static lease of its own. nat and gatewayVirtualIPs fall back to their defaults
    (GV_HOST -> 127.0.0.1, ARP for GV_HOST) only when empty, so both get a harmless entry: GV_HOST
    maps to itself and gets no ARP reply, which leaves the gw VM no path to the Mac's loopback.
    The token closes the API gvproxy serves to the guest on GV_GATEWAY:80 (/services/forwarder/
    expose would let the gw VM open listeners on the Mac)."""
    return {
        "log-level": "info",
        "stack": {
            "mtu": 1500,
            "subnet": GV_SUBNET,
            "gatewayIP": GV_GATEWAY,
            "deviceIP": GV_GW_VM,
            "hostIP": GV_HOST,
            "gatewayMacAddress": "5a:94:ef:e4:0c:dd",
            "nat": {GV_HOST: GV_HOST},
            "gatewayVirtualIPs": [GV_GATEWAY],
            "dhcpStaticLeases": {GV_GW_VM: MAC_WAN},
        },
        "interfaces": {"vfkit": "unixgram://" + sock},
        "log-file": log_file,
        "api-token-file": token,
    }


def vfkit_argv(vfkit, work, vm, nic_fds, wan_sock="", balloon_vfkit="", suspend_vfkit="", restore=""):
    """nic_fds: [(mac, fd or None)] in NIC order; None is the WAN: gvproxy's socket (wan_sock)
    or else vz NAT. balloon_vfkit (MEM=1): the patched vfkit for the balloon VM. suspend_vfkit
    (SUSPEND=1): the patched vfkit for the VM that is suspended; restore: its saved state."""
    d = os.path.join(work, "vm", vm)
    is_gw = vm == "gw"
    cpus = os.environ.get("GW_CPUS" if is_gw else "APP_CPUS", "2")
    if ONEVM and not is_gw:
        cpus = ONEVM_CPUS
    mem = vm_mem(vm)
    balloon = MEM and vm == MEM_BALLOON_VM
    if balloon and balloon_vfkit:
        vfkit = balloon_vfkit
    # DISK=1: the zone VM runs the suspend vfkit when there is one (DISK_SUSPEND)
    suspend = (SUSPEND and vm == SUSPEND_VM) or (DISK and vm == "zone" and bool(suspend_vfkit))
    if suspend and suspend_vfkit:
        vfkit = suspend_vfkit
    if IMAGE:
        # the kernel directly (no EFI, no GRUB); the disks in the contract's order, named for the guest
        argv = [vfkit, "--cpus", cpus, "--memory", mem,
                "--bootloader", "linux,kernel=%s,initrd=%s,cmdline=%s" % (
                    os.environ["IMAGE_KERNEL"], os.environ["IMAGE_INITRD"], IMAGE_CMDLINE),
                "--device", "virtio-blk,path=%s,deviceId=sekimore-root" % os.path.join(d, "root.raw"),
                "--device", "virtio-blk,path=%s,deviceId=sekimore-config" % os.path.join(d, "config.tar"),
                "--device", "virtio-blk,path=%s,deviceId=sekimore-data" % os.path.join(d, "data.raw")]
    else:
        # ",create" overwrites the store: a restore (or a restart, restore="boot") keeps the one
        # the VM booted with
        argv = [vfkit, "--cpus", cpus, "--memory", mem,
                "--bootloader", "efi,variable-store=%s%s" % (os.path.join(d, "efi-vars"), "" if restore else ",create"),
                "--device", "virtio-blk,path=%s" % os.path.join(d, "disk.raw"),
                "--device", "virtio-blk,path=%s" % os.path.join(d, "seed.iso")]
        for dev in data_disks(work, vm):
            argv += ["--device", dev]
    for mac, fd in nic_fds:
        if fd is None and wan_sock:
            # vfkit binds its own end (vfkit-<pid>-<rand>.sock) next to wan_sock and sends "VFKT"
            argv += ["--device", "virtio-net,unixSocketPath=%s,mac=%s" % (wan_sock, mac)]
        elif fd is None:
            argv += ["--device", "virtio-net,nat,mac=%s" % mac]
        else:
            argv += ["--device", "virtio-net,fd=%d,mac=%s" % (fd, mac)]
    argv += ["--device", "virtio-serial,logFilePath=%s" % os.path.join(d, "serial.log")]
    if not suspend or os.environ.get("SUSPEND_RNG") == "1":
        argv += ["--device", "virtio-rng"]
    for port in vsock_ports(vm):
        # connect: the host connects to the unix socket, vfkit connects to the guest's port.
        argv += ["--device", "virtio-vsock,port=%d,socketURL=%s,connect" % (port, sock_path(work, vm, port))]
    for w in cable_wires(vm):
        # CABLE=vsock: no "connect" (vfkit's default, listen): the guest's forwarder connects to
        # CID 2 on this port and vfkit dials the relay's socket for each connection
        argv += ["--device", "virtio-vsock,port=%d,socketURL=%s" % (cable_port(w), cable_sock(work, vm, w))]
    if SHARE and vm == SHARE_VM and os.environ.get("SHARE_VIRTIOFS", "1") == "1":
        # only for the timing comparison: a Mac directory the VM mounts with virtio-fs
        # (vfkit's syntax from memory; SHARE_VIRTIOFS=0 leaves it out if app-a will not start)
        argv += ["--device", "virtio-fs,sharedDir=%s,mountTag=spike-vfs" % os.path.join(d, "vfs")]
    if GITSYNC and vm in GITSYNC_ROLES:
        # one Mac folder in both VMs (the single-copy candidate); vfkit's syntax as SHARE=1 uses it
        argv += ["--device", "virtio-fs,sharedDir=%s,mountTag=spike-gitvfs" % gitsync_vfs(work)]
        if vm == "app-b" and os.environ.get("GITSYNC_NFS_RELAY", "1") == "1":
            # no "connect": the guest connects to the host's CID 2 port 2049 and vfkit connects to
            # this socket, which run.sh relays to app-a's (from memory: the Mac run tells;
            # GITSYNC_NFS_RELAY=0 leaves it out if app-b will not start)
            argv += ["--device", "virtio-vsock,port=%d,socketURL=%s" % (GITSYNC_NFS, gitsync_relay_sock(work)),
                     "--device", "virtio-vsock,port=%d,socketURL=%s" % (GITSYNC_WATCH, os.path.join(work, "run", "app-b-watch.sock"))]
    if balloon:
        # vfkit 0.6.4 adds the device but cannot change its target; the patched build
        # (vfkit-balloon.patch) can, through its REST socket
        argv += ["--device", "virtio-balloon"]
        if balloon_vfkit:
            argv += ["--restful-uri", "unix://" + rest_sock(work, vm)]
    if suspend and suspend_vfkit:
        # the patched vfkit (vfkit-suspend.patch): POST /vm/save on its REST socket; the same
        # machine identifier at every start, which a restore needs
        argv += ["--restful-uri", "unix://" + rest_sock(work, vm), "--machine-id", os.path.join(d, "machine-id")]
        if restore and restore != "boot":
            argv += ["--restore-from", restore]
    if os.environ.get("SPIKE_GUI") == "1":
        argv += ["--device", "virtio-gpu,width=1024,height=768",
                 "--device", "virtio-input,keyboard", "--gui"]
    return argv


def xpc_pids():
    try:
        out = subprocess.run(["pgrep", "-f", XPC_PATTERN], stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL, timeout=10).stdout.decode()
    except (OSError, subprocess.TimeoutExpired):
        return set()
    return set(int(x) for x in out.split() if x.isdigit())


def record_xpc(run, vm, before, proc, claimed, timeout=30):
    """MEM=1, SUSPEND=1: the VirtualMachine process that appeared after starting this VM's vfkit (VMs are
    started one at a time) -> run/<vm>.xpc and claimed. Nothing is written when none or several
    appear (False)."""
    deadline = time.time() + timeout
    while time.time() < deadline and proc.poll() is None:
        new = sorted(xpc_pids() - before)
        if len(new) == 1:
            time.sleep(1)  # a second one appearing too makes it ambiguous
            new = sorted(xpc_pids() - before)
        if len(new) == 1:
            with open(os.path.join(run, vm + ".xpc"), "w") as f:
                f.write("%d\n" % new[0])
            claimed.add(new[0])
            log("%s: VirtualMachine process %d" % (vm, new[0]))
            return True
        if len(new) > 1:
            log("%s: several new VirtualMachine processes %s, none recorded" % (vm, new))
            return False
        time.sleep(0.5)
    log("%s: no new VirtualMachine process within %ds" % (vm, timeout))
    return False


def cable():
    a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)
    # The macOS defaults (a few KiB) drop frames under load.
    for s in (a, b):
        for opt, size in ((socket.SO_SNDBUF, 1 << 20), (socket.SO_RCVBUF, 4 << 20)):
            try:
                s.setsockopt(socket.SOL_SOCKET, opt, size)
            except OSError as e:
                log("setsockopt %d=%d: %s" % (opt, size, e))
    return a, b


def drain(s):
    """Reads and drops every frame waiting on the socket s, without blocking (MSG_DONTWAIT: the
    socket's own flags stay as they are, its other copies are a vfkit's): the count."""
    n = 0
    while n < 100000:
        try:
            s.recv(65536, socket.MSG_DONTWAIT)
        except (BlockingIOError, InterruptedError):
            break
        except OSError:
            break
        n += 1
    return n


def gw_ends(cables, spares, dup=False):
    """the gw VM's NICs in order: the WAN (None), the wires, the spares; dup: the launcher's copies"""
    ends = [(MAC_WAN, None)] + [(mac_gw(w), cables[w][0]) for w in cables] + [(mac_gw(w), spares[w][0]) for w in SPARES]
    return [(m, s.dup() if dup and s is not None else s) for m, s in ends]


def _attack():
    """guest/wire/wire-attack.py as a module (its frame builders)"""
    import importlib.util
    spec = importlib.util.spec_from_file_location("wire_attack", os.path.join(GUEST, "wire", "wire-attack.py"))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def probe(sock, wire, what):
    """WIRE=1: frames on a spare cable's far end, as a zone there would send them. ra / dhcp: sent,
    nothing awaited. ping: ARP for 10.100.n.1 from 10.100.n.2, then an ICMP echo; "ok ..." or
    "fail ..." with what came back."""
    wa = _attack()
    n = SPARES[wire]
    me, ip, gw = mac_app(wire), "10.100.%d.2" % n, "10.100.%d.1" % n
    if what == "ra":
        frames = [wa.router_adv(me)] * 3
    elif what == "dhcp":
        frames = [wa.dhcp_ack(me, ip, "10.100.%d.66" % n)] * 3
    elif what == "ping":
        gw_mac = None
        t0 = time.time()
        sock.send(wa.arp(1, wa.BCAST, me, me, ip, "00:00:00:00:00:00", gw))
        end = t0 + 5
        while time.time() < end and gw_mac is None:
            try:
                f = sock.recv(65536, socket.MSG_DONTWAIT)
            except (BlockingIOError, InterruptedError):
                time.sleep(0.05)
                continue
            if f[12:14] == b"\x08\x06" and f[20:22] == b"\x00\x02" and f[28:32] == socket.inet_aton(gw):
                gw_mac = wa.mac_s(f[22:28])
        if gw_mac is None:
            return "fail no ARP reply for %s within 5s" % gw
        t1 = time.time()
        sock.send(wa.icmp_echo(me, gw_mac, ip, gw))
        while time.time() < t1 + 5:
            try:
                f = sock.recv(65536, socket.MSG_DONTWAIT)
            except (BlockingIOError, InterruptedError):
                time.sleep(0.02)
                continue
            if f[12:14] == b"\x08\x00" and f[23] == 1 and f[26:30] == socket.inet_aton(gw) and f[34] == 0:
                return "ok %s is at %s (ARP %.0f ms), echo reply in %.1f ms" % (gw, gw_mac, (t1 - t0) * 1000, (time.time() - t1) * 1000)
        return "fail %s is at %s but no echo reply within 5s" % (gw, gw_mac)
    else:
        return "fail unknown probe %s" % what
    for f in frames:
        sock.send(f)
        time.sleep(0.05)
    return "sent %d %s" % (len(frames), what)


def unlink_quiet(path):
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass


def log(msg):
    sys.stdout.write("%s kit.py: %s\n" % (time.strftime("%H:%M:%S"), msg))
    sys.stdout.flush()


def launch(args):
    work = os.path.abspath(args.work)
    run = os.path.join(work, "run")
    os.makedirs(run, exist_ok=True)
    go = os.path.join(run, "start-apps")
    # (gw end, app end); none with CABLE=vsock: the relay is the cable
    cables = {} if VSOCK else {w: cable() for w in WIRES}
    # WIRE=1: the spare cables; the launcher keeps their far ends for good
    spares = {w: cable() for w in SPARES}
    # SUSPEND=1, DISK=1, WIRE=1: the launcher's own copies of the restartable VM's cable ends (MAC, socket)
    held = {}
    rvm = restart_vm()
    if rvm == "gw":
        held[rvm] = gw_ends(cables, spares, dup=True)
    elif rvm and rvm in vm_names():
        held[rvm] = [(mac_app(w), cables[w][1].dup()) for w in vm_wires(rvm) if w in cables]
    dropped = {}
    stop = []

    def on_signal(signum, _frame):
        log("signal %d: stopping" % signum)
        stop.append(signum)

    for s in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(s, on_signal)

    procs = {}
    claimed = set()  # MEM=1, SUSPEND=1, ONEVM=1, IMAGE=1: VirtualMachine processes recorded for earlier VMs
    xpc_lost = []
    track = MEM or SUSPEND or ONEVM or IMAGE

    def start(vm, restore=""):
        if restore:
            ends = held[vm]
        elif vm == "gw":
            ends = gw_ends(cables, spares)
        else:
            ends = [(mac_app(w), cables[w][1]) for w in vm_wires(vm) if w in cables]
        nic_fds = [(mac, None if s is None else s.fileno()) for mac, s in ends]
        fds = [fd for _, fd in nic_fds if fd is not None]
        argv = vfkit_argv(args.vfkit, work, vm, nic_fds, args.wan_sock, args.balloon_vfkit, args.suspend_vfkit, restore)
        before = (xpc_pids() | claimed) if track else set()
        with open(os.path.join(run, vm + ".cmd"), "w" if not restore else "a") as f:
            f.write(" ".join(argv) + "\n")
        out = open(os.path.join(run, vm + ".vfkit.log"), "ab")
        t0 = time.time()
        p = subprocess.Popen(argv, pass_fds=fds, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT)
        out.close()
        # IMAGE=1: boot-to-ready is measured from here (image.py wait --t0)
        with open(os.path.join(run, vm + ".t0"), "w") as f:
            f.write("%.3f\n" % t0)
        procs[vm] = p
        with open(os.path.join(run, vm + ".pid"), "w") as f:
            f.write("%d\n" % p.pid)
        # The child has its own copies now (the launcher keeps its copy of a held end).
        for _, s in ends:
            if s is not None and not restore:
                s.close()
        log("%s %s pid %d fds %s" % ("restarted" if restore == "boot" else "restored" if restore else "started", vm, p.pid, fds))
        if track:
            if xpc_lost:
                log("%s: not looking for its VirtualMachine process (an earlier VM's was not found)" % vm)
            elif not record_xpc(run, vm, before, p, claimed):
                # its process may still appear, while the next VM starts: then no later VM is sure
                xpc_lost.append(vm)

    start("gw")
    pending = [vm for vm in vm_names() if vm != "gw"]
    exited = set()
    while not stop:
        if pending and os.path.exists(go):
            for vm in pending:
                start(vm)
            pending = []
        for vm, p in procs.items():
            if vm not in exited and p.poll() is not None:
                exited.add(vm)
                log("%s exited with %d" % (vm, p.returncode))
        for vm in held:
            if vm not in exited:
                continue
            # suspended (or stopped): drop what the gw VM sends, then restart when asked
            dropped[vm] = dropped.get(vm, 0) + sum(drain(h) for _, h in held[vm] if h is not None)
            trig = restore_trigger(work, vm)
            if os.path.exists(trig):
                state = read(trig).decode().strip()
                os.unlink(trig)
                if not state:
                    # an empty path would boot it fresh: a new store and a closed cable end
                    log("%s: %s is empty, not restored" % (vm, trig))
                    continue
                log("%s: %s (%d frames from the gw VM dropped while it was down)" % (
                    vm, "boot again" if state == "boot" else "restore from " + state, dropped.pop(vm, 0)))
                for port in vsock_ports(vm):
                    unlink_quiet(sock_path(work, vm, port))  # a vfkit killed hard leaves them
                unlink_quiet(rest_sock(work, vm))
                exited.discard(vm)
                start(vm, restore=state)
        for w, (_, far) in spares.items():
            drain(far)
            trig = os.path.join(run, "probe-" + w)
            if os.path.exists(trig):
                what = read(trig).decode().strip()
                os.unlink(trig)
                res = probe(far, w, what)
                with open(trig + ".out", "w") as f:
                    f.write(res + "\n")
                log("probe %s %s: %s" % (w, what, res))
        if len(exited) == len(procs) and (not pending or "gw" in exited) and "gw" not in held:
            break
        time.sleep(0.5)

    live = [p for p in procs.values() if p.poll() is None]
    for p in live:
        p.terminate()
    deadline = time.time() + 20
    while time.time() < deadline and any(p.poll() is None for p in live):
        time.sleep(0.5)
    for p in live:
        if p.poll() is None:
            p.kill()
            p.wait()
    log("all VMs stopped")


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    s = sub.add_parser("seed")
    s.add_argument("--work", required=True)
    s.add_argument("--vm", required=True)
    s.add_argument("--pubkey", required=True)
    s.add_argument("--gw-image", default="")
    s.add_argument("--hosts", default="")
    s.add_argument("--listen-port", default="18080")
    s.add_argument("--share-canary", default="")
    s.add_argument("--share-canary-rel", default="")
    s.add_argument("--sync-canary", default="")
    s.add_argument("--sync-canary-rel", default="")
    # CABLE=vsock: run.sh exports CABLE_GUEST_BIN
    s.add_argument("--cable-bin", default=os.environ.get("CABLE_GUEST_BIN", ""))
    g = sub.add_parser("grow")
    g.add_argument("file")
    g.add_argument("gib")
    lp = sub.add_parser("launch")
    lp.add_argument("--work", required=True)
    lp.add_argument("--vfkit", required=True)
    lp.add_argument("--wan-sock", default="")
    lp.add_argument("--balloon-vfkit", default="")
    lp.add_argument("--suspend-vfkit", default="")
    gc = sub.add_parser("gvproxy-config")
    for a in ("--sock", "--token", "--log-file"):
        gc.add_argument(a, required=True)
    li = sub.add_parser("listen")
    li.add_argument("addr")
    li.add_argument("port")
    sub.add_parser("gvproxy-addrs")
    ic = sub.add_parser("image-config")
    ic.add_argument("--work", required=True)
    ic.add_argument("--vm", required=True)
    ic.add_argument("--pubkey", required=True)
    ic.add_argument("--gw-image", default="")
    sub.add_parser("vms")
    sub.add_parser("wires")
    cb = sub.add_parser("cables")
    cb.add_argument("--work", required=True)
    args = ap.parse_args()
    if args.cmd == "seed":
        seed(args)
    elif args.cmd == "image-config":
        image_config(args)
    elif args.cmd == "grow":
        grow(args)
    elif args.cmd == "launch":
        launch(args)
    elif args.cmd == "listen":
        listen(args)
    elif args.cmd == "gvproxy-config":
        print(json.dumps(gvproxy_config(args.sock, args.token, args.log_file), indent=1))
    elif args.cmd == "gvproxy-addrs":
        print(GV_GATEWAY, GV_GW_VM, GV_HOST)
    elif args.cmd == "vms":
        print(" ".join(vm_names()))
    elif args.cmd == "wires":
        print(" ".join("%s:%d" % (w, n) for w, n in WIRES.items()))
    elif args.cmd == "cables":
        # CABLE=vsock: one line per wire for run.sh's relays: wire port gw-socket far-socket far-vm
        for vm in vm_names()[1:]:
            for w in cable_wires(vm):
                print(w, cable_port(w), cable_sock(args.work, "gw", w), cable_sock(args.work, vm, w), vm)
    else:
        ap.print_help()
        sys.exit(2)


if __name__ == "__main__":
    main()
