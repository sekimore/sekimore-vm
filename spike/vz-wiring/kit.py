#!/usr/bin/env python3
"""Helpers for run.sh: the topology, cloud-init seeds, disk growth and the vfkit launcher.

Runs on the macOS system python3 (3.9), standard library only.

  kit.py seed --work W --vm gw    --pubkey F --gw-image IMG
  kit.py seed --work W --vm app-a --pubkey F --hosts "IP IP ..."
  kit.py grow FILE GIB
  kit.py listen ADDR PORT
  kit.py launch --work W --vfkit PATH
  kit.py vms      gw app-a app-b ...
  kit.py wires    a:1 b:2 ... (wire:N, LAN 10.100.N.0/24)

SPIKE_WIRES="a" (env) keeps only those wires. SHARE=1 (env, Issue #4): app-a also gets the work
folder share: vsock 2049 (nfsd) and 20048 (mountd), a virtio-fs dir (vm/app-a/vfs) for the timing
comparison (not with SHARE_VIRTIOFS=0), guest/share/ and SHARE_* in its env.

The launcher is the one parent of every vfkit. A cable is one socketpair(AF_UNIX, SOCK_DGRAM):
one end goes to the gw VM's vfkit as virtio-net fd=, the other to the app VM's vfkit. It starts
the gw VM at once and the app VMs when run.sh creates run/start-apps; until then it holds the
app ends of the cables. SIGTERM / SIGINT / SIGHUP stop every VM.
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
_only = os.environ.get("SPIKE_WIRES", "").split()
WIRES = {w: n for w, n in ALL_WIRES.items() if not _only or w in _only}
SHARE = os.environ.get("SHARE") == "1"
SHARE_VM = "app-a"
SHARE_PORTS = [2049, 20048]
# Mid-size, for the stat walk and git status timings (~4,700 entries at depth 1).
SHARE_REPO_URL = os.environ.get("SHARE_REPO_URL", "https://github.com/git/git.git")
# Locally administered, fixed, so each guest finds its NICs by MAC.
MAC_WAN = "02:5e:c0:00:00:01"


def mac_gw(wire):
    return "02:5e:c0:00:%02x:01" % WIRES[wire]


def mac_app(wire):
    return "02:5e:c0:00:%02x:02" % WIRES[wire]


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
    return ["gw"] + ["app-%s" % w for w in WIRES]


def sock_path(work, vm, port):
    return os.path.join(work, "run", "%s-%d.sock" % (vm, port))


def vsock_ports(vm):
    if vm == "gw":
        return []
    ports = [22, 2222] if vm == "app-a" else [22]
    if SHARE and vm == SHARE_VM:
        ports += SHARE_PORTS
    return ports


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


def user_data(vm, pubkey, files, script):
    cfg = {
        "hostname": "spike-" + vm,
        "ssh_pwauth": False,
        "ssh_authorized_keys": [pubkey],
        "write_files": files,
        # Everything cloud-init runs also goes to the serial console (/dev/hvc0 under vz).
        "output": {"all": "| tee -a /var/log/cloud-init-output.log /dev/hvc0"},
        "runcmd": [["bash", script]],
    }
    # JSON is YAML: no hand-written indentation.
    return "#cloud-config\n" + json.dumps(cfg, indent=1) + "\n"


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
        env = [("SPIKE_VM", "gw"), ("GW_IMAGE", args.gw_image), ("WAN_MAC", MAC_WAN),
               ("WIRES", " ".join(WIRES)), ("ALLOW_DOMAINS", " ".join(ALLOW_DOMAINS))]
        for w, n in WIRES.items():
            env += [("WIRE_%s_N" % w, n), ("WIRE_%s_MAC" % w, mac_gw(w))]
        files = [common, netdl,
                 file_entry("/opt/spike/gw-setup.sh", read(os.path.join(GUEST, "gw-setup.sh")), "0755"),
                 file_entry("/opt/spike/gw-iperf.sh", read(os.path.join(GUEST, "gw-iperf.sh")), "0755"),
                 file_entry("/etc/spike/env", shell_env(env).encode(), "0644")]
        ud = user_data(vm, pubkey, files, "/opt/spike/gw-setup.sh")
        net = {"version": 2, "ethernets": {
            # Only the WAN NIC: the cable NICs stay unconfigured until gw-setup.sh moves them.
            "wan": {"match": {"macaddress": MAC_WAN}, "dhcp4": True}}}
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
        files = [common, netdl,
                 file_entry("/opt/spike/app-setup.sh", read(os.path.join(GUEST, "app-setup.sh")), "0755"),
                 file_entry("/opt/spike/wiring-test.sh", read(WIRING_TEST), "0755"),
                 file_entry("/opt/spike/dev/Dockerfile", read(os.path.join(GUEST, "dev", "Dockerfile")), "0644"),
                 file_entry("/opt/spike/dev/entry.sh", read(os.path.join(GUEST, "dev", "entry.sh")), "0755"),
                 file_entry("/opt/spike/dev/compose.yaml", read(os.path.join(GUEST, "dev", "compose.yaml")), "0644"),
                 file_entry("/opt/spike/dev/authorized_keys", (pubkey + "\n").encode(), "0644"),
                 file_entry("/etc/spike/env", shell_env(env).encode(), "0644")]
        if share:
            for name, mode in (("share-setup.sh", "0755"), ("share-server.sh", "0755"), ("hostile.sh", "0755"),
                               ("workfs.c", "0644"), ("bench.py", "0755")):
                files.append(file_entry("/opt/spike/share/" + name, read(os.path.join(GUEST, "share", name)), mode))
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


def vfkit_argv(vfkit, work, vm, nic_fds):
    """nic_fds: [(mac, fd or None)] in NIC order; None means the vz NAT."""
    d = os.path.join(work, "vm", vm)
    is_gw = vm == "gw"
    cpus = os.environ.get("GW_CPUS" if is_gw else "APP_CPUS", "2")
    mem = os.environ.get("GW_MEM" if is_gw else "APP_MEM", "2048" if is_gw else "3072")
    argv = [vfkit, "--cpus", cpus, "--memory", mem,
            "--bootloader", "efi,variable-store=%s,create" % os.path.join(d, "efi-vars"),
            "--device", "virtio-blk,path=%s" % os.path.join(d, "disk.raw"),
            "--device", "virtio-blk,path=%s" % os.path.join(d, "seed.iso")]
    for mac, fd in nic_fds:
        if fd is None:
            argv += ["--device", "virtio-net,nat,mac=%s" % mac]
        else:
            argv += ["--device", "virtio-net,fd=%d,mac=%s" % (fd, mac)]
    argv += ["--device", "virtio-serial,logFilePath=%s" % os.path.join(d, "serial.log"),
             "--device", "virtio-rng"]
    for port in vsock_ports(vm):
        # connect: the host connects to the unix socket, vfkit connects to the guest's port.
        argv += ["--device", "virtio-vsock,port=%d,socketURL=%s,connect" % (port, sock_path(work, vm, port))]
    if SHARE and vm == SHARE_VM and os.environ.get("SHARE_VIRTIOFS", "1") == "1":
        # only for the timing comparison: a Mac directory the VM mounts with virtio-fs
        # (vfkit's syntax from memory; SHARE_VIRTIOFS=0 leaves it out if app-a will not start)
        argv += ["--device", "virtio-fs,sharedDir=%s,mountTag=spike-vfs" % os.path.join(d, "vfs")]
    if os.environ.get("SPIKE_GUI") == "1":
        argv += ["--device", "virtio-gpu,width=1024,height=768",
                 "--device", "virtio-input,keyboard", "--gui"]
    return argv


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


def log(msg):
    sys.stdout.write("%s kit.py: %s\n" % (time.strftime("%H:%M:%S"), msg))
    sys.stdout.flush()


def launch(args):
    work = os.path.abspath(args.work)
    run = os.path.join(work, "run")
    os.makedirs(run, exist_ok=True)
    go = os.path.join(run, "start-apps")
    cables = {w: cable() for w in WIRES}  # (gw end, app end)
    stop = []

    def on_signal(signum, _frame):
        log("signal %d: stopping" % signum)
        stop.append(signum)

    for s in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(s, on_signal)

    procs = {}

    def start(vm):
        if vm == "gw":
            ends = [(MAC_WAN, None)] + [(mac_gw(w), cables[w][0]) for w in WIRES]
        else:
            w = vm.split("-", 1)[1]
            ends = [(mac_app(w), cables[w][1])]
        nic_fds = [(mac, None if s is None else s.fileno()) for mac, s in ends]
        fds = [fd for _, fd in nic_fds if fd is not None]
        argv = vfkit_argv(args.vfkit, work, vm, nic_fds)
        with open(os.path.join(run, vm + ".cmd"), "w") as f:
            f.write(" ".join(argv) + "\n")
        out = open(os.path.join(run, vm + ".vfkit.log"), "ab")
        p = subprocess.Popen(argv, pass_fds=fds, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT)
        out.close()
        procs[vm] = p
        with open(os.path.join(run, vm + ".pid"), "w") as f:
            f.write("%d\n" % p.pid)
        # The child has its own copies now.
        for _, s in ends:
            if s is not None:
                s.close()
        log("started %s pid %d fds %s" % (vm, p.pid, fds))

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
        if len(exited) == len(procs) and (not pending or "gw" in exited):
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
    g = sub.add_parser("grow")
    g.add_argument("file")
    g.add_argument("gib")
    lp = sub.add_parser("launch")
    lp.add_argument("--work", required=True)
    lp.add_argument("--vfkit", required=True)
    li = sub.add_parser("listen")
    li.add_argument("addr")
    li.add_argument("port")
    sub.add_parser("vms")
    sub.add_parser("wires")
    args = ap.parse_args()
    if args.cmd == "seed":
        seed(args)
    elif args.cmd == "grow":
        grow(args)
    elif args.cmd == "launch":
        launch(args)
    elif args.cmd == "listen":
        listen(args)
    elif args.cmd == "vms":
        print(" ".join(vm_names()))
    elif args.cmd == "wires":
        print(" ".join("%s:%d" % (w, n) for w, n in WIRES.items()))
    else:
        ap.print_help()
        sys.exit(2)


if __name__ == "__main__":
    main()
