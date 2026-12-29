#!/usr/bin/env python3
"""Stands in for vfkit in dry-run.sh (Linux): checks the arguments and the cable fds, sends a
frame over each cable, and writes canned SPIKE lines (CRLF, like a tty) to the serial log.
With --restful-uri unix://PATH (MEM=1: the patched vfkit) it serves GET/POST /vm/balloon there
and writes the target to <work>/run/fake-fp-<pid>, which the footprint shim then reports.
SUSPEND=1 (vfkit-suspend.patch: --machine-id, --restore-from, POST /vm/save): the sync guest agent
listens behind a proxy on the vsock socket (as vfkit proxies to the guest); a save writes the
state file, stops the guest agent (SIGSTOP: the frozen guest), removes the socket and exits; a restore
continues the same guest agent and serves the socket again, without the boot lines.
CABLE=vsock: each virtio-vsock device on a cable port (1024, 1026) in vfkit's default listen mode
plays the guest's forwarder behind vfkit: it connects to the socket (the relay), sends a framed
"frame from <vm> wire-<x>" every 0.5 s, logs the first frame it receives on each connection,
touches run/fake-cable-<vm>-<x>.rx on every frame (not on the relay's keepalives, length 0), and
connects again when the stream ends."""
import os
import signal
import socket
import stat
import sys
import time

args = sys.argv[1:]
if args and args[0] == "--version":
    print("vfkit version: fake")
    sys.exit(0)
print("argv:", " ".join(args), flush=True)
devs = [args[i + 1] for i, a in enumerate(args) if a == "--device"]
serial = [d.split("logFilePath=", 1)[1] for d in devs if d.startswith("virtio-serial,")][0]
vm = os.path.basename(os.path.dirname(serial))
for a in ("--cpus", "--memory", "--bootloader"):
    assert a in args, a
machine_id = args[args.index("--machine-id") + 1] if "--machine-id" in args else None
restore = args[args.index("--restore-from") + 1] if "--restore-from" in args else None
# SUSPEND=1: the suspended VM goes without virtio-rng unless SUSPEND_RNG=1
assert any(d.startswith("virtio-rng") for d in devs) or (machine_id and os.environ.get("SUSPEND_RNG") != "1"), devs
boot = args[args.index("--bootloader") + 1]
if restore:
    assert machine_id and os.path.exists(machine_id), "a restore without the saved VM's --machine-id"
    assert os.path.getsize(restore) > 0, restore
    assert not boot.endswith(",create"), "a restore must keep the EFI variable store: " + boot
    if os.environ.get("FAKE_RESTORE_REFUSE") == "1":
        # DISK=1: what vz said on a Mac after the disk grew while the VM was saved
        print('NSLocalizedFailureReason = "The virtual machine failed to restore with error \u201cinvalid argument\u201d.";', flush=True)
        sys.exit(1)
elif machine_id:
    if not os.path.exists(machine_id):
        with open(machine_id, "wb") as f:
            f.write(os.urandom(16))
    print("sekimore-vm: save/restore support: %s" % os.environ.get("FAKE_SAVE_SUPPORT", "true"), flush=True)
disks = [d for d in devs if d.startswith("virtio-blk,")]
for d in disks + [d for d in devs if d.startswith("nvme,")]:
    assert os.path.exists(d.split("path=", 1)[1].split(",")[0]), d
if os.environ.get("DISK") == "1" and vm == "zone":
    # DISK=1: the data disks after the root disk and the seed, a virtio-blk one by its id, an NVMe one
    assert disks[2].endswith("/data-blk.raw,deviceId=sekimore-blk"), disks
    assert [d for d in devs if d.startswith("nvme,")] == ["nvme,path=" + os.path.join(os.path.dirname(serial), "data-nvme.raw")], devs
# IMAGE=1 (Issue #24): the kernel directly, as vfkit's linux bootloader takes it
image = boot.startswith("linux,")
if image:
    bopts = dict(o.split("=", 1) for o in boot.split(",")[1:])
    assert set(bopts) == {"kernel", "initrd", "cmdline"}, bopts
    with open(bopts["kernel"], "rb") as f:
        assert f.read(0x40)[0x38:0x3C] == b"ARMd", "not an arm64 Image"
    with open(bopts["initrd"], "rb") as f:
        assert f.read(6) == b"070701", "not a newc initrd"
    if "sekimore.build=1" in bopts["cmdline"].split():
        # the builder VM: its two output disks, the build's lines, then it powers itself off
        assert [d.split("deviceId=", 1)[1] for d in disks] == ["sekimore-out-gw", "sekimore-out-app"], disks
        fail = os.environ.get("FAKE_BUILD_FAIL")
        with open(serial, "ab") as f:
            f.write(b"SEKIMORE build.start uptime=0.50\r\n")
            for d in disks:
                with open(d.split("path=", 1)[1].split(",")[0], "r+b") as out:
                    out.write(b"fake ext4 from the builder")
                    if os.environ.get("FAKE_BUILD_EMPTY") is None:
                        out.seek(1080)
                        out.write(b"\x53\xef")   # the ext4 magic image.py checks
            f.write(b"SEKIMORE ROW build.rootfs PASS 152 packages installed in 9s (fake)\r\n")
            if fail:
                f.write(b"SEKIMORE ROW build.mmdebstrap FAIL see the lines above (fake)\r\n")
            f.write(b"SEKIMORE build exit=%d uptime=30.0\r\n" % (1 if fail else 0))
        print("builder powered off", flush=True)
        sys.exit(0)
    assert bopts["cmdline"] == "console=hvc0 root=/dev/vda rw quiet", bopts
    assert [d.split("deviceId=", 1)[1] for d in disks] == ["sekimore-root", "sekimore-config", "sekimore-data"], disks
    import tarfile
    with tarfile.open(disks[1].split("path=", 1)[1].split(",")[0]) as tf:
        venv = tf.extractfile("vm.env").read().decode()
        assert tf.extractfile("authorized_keys").read().startswith(b"ssh-ed25519 ")
    assert ("SEKIMORE_ROLE='%s'" % ("gw" if vm == "gw" else "app")) in venv, venv
else:
    assert disks[0].endswith("/disk.raw") and disks[1].endswith("/seed.iso"), disks
cables = []
wan = None
for d in devs:
    if d.startswith("virtio-net,"):
        opts = dict(o.split("=", 1) if "=" in o else (o, "") for o in d.split(",")[1:])
        assert "mac" in opts, d
        if "fd" in opts:
            fd = int(opts["fd"])
            assert stat.S_ISSOCK(os.fstat(fd).st_mode), "fd %d is not a socket" % fd
            s = socket.socket(fileno=fd)
            assert s.type == socket.SOCK_DGRAM, s.type
            cables.append((opts["mac"], s))
            print("cable fd %d mac %s ok (inode %d)" % (fd, opts["mac"], os.fstat(fd).st_ino), flush=True)
        elif "unixSocketPath" in opts:
            # like vfkit 0.6.4: its own unixgram socket next to gvproxy's, then "VFKT"
            path = opts["unixSocketPath"]
            assert stat.S_ISSOCK(os.stat(path).st_mode), path
            wan = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
            wan.bind(os.path.join(os.path.dirname(path), "vfkit-%x-%x.sock" % (os.getpid(), 1)))
            wan.connect(path)
            wan.send(b"VFKT")
            wan.send(("frame from %s %s" % (vm, opts["mac"])).encode())
            print("wan socket %s mac %s ok" % (path, opts["mac"]), flush=True)
        else:
            assert "nat" in opts, d
CABLE_PORTS = {1024: "a", 1026: "b"}
vsock_cables = []
if os.environ.get("CABLE") == "vsock":
    for d in devs:
        opts = dict(o.split("=", 1) if "=" in o else (o, "") for o in d.split(",")[1:])
        if d.startswith("virtio-vsock,") and int(opts["port"]) in CABLE_PORTS:
            # vfkit's listen (the default): the guest connects, vfkit dials socketURL (the relay)
            assert "connect" not in opts, "a cable port in connect mode: " + d
            assert opts["socketURL"].endswith("/cable-%s-%s.sock" % (vm, CABLE_PORTS[int(opts["port"])])), d
            vsock_cables.append((CABLE_PORTS[int(opts["port"])], opts["socketURL"]))
    nets = [d for d in devs if d.startswith("virtio-net,")]
    # the gw VM: its WAN only; the zone VM: no NIC
    assert len(nets) == (1 if vm == "gw" else 0) and all("fd=" not in d for d in nets), nets
    assert [w for w, _ in vsock_cables] == ["a", "b"], vsock_cables
else:
    # IMAGE=1's guest agent is on vsock 1024 too (connect mode); no relay socket without CABLE=vsock
    assert not any("/cable-" in d for d in devs if d.startswith("virtio-vsock,")), devs
open_fds = []
for f in os.listdir("/proc/self/fd"):
    try:
        # inherited only: not the WAN socket opened above
        if int(f) > 2 and not os.readlink("/proc/self/fd/" + f).startswith("/proc/") \
                and not (wan and int(f) == wan.fileno()):
            open_fds.append(int(f))
    except OSError:
        pass  # the fd listdir used, already closed
open_fds.sort()
print("open fds:", open_fds, flush=True)

def rpc_server(path):
    """the NFS ports' vsock sockets: answer every RPC call with an empty accepted reply"""
    import struct
    import threading

    def serve(c):
        try:
            while True:
                hdr = c.recv(4, socket.MSG_WAITALL)
                if len(hdr) < 4:
                    break
                n = struct.unpack(">I", hdr)[0] & 0x7FFFFFFF
                body = c.recv(n, socket.MSG_WAITALL)
                rep = body[:4] + struct.pack(">IIIII", 1, 0, 0, 0, 0)
                c.sendall(struct.pack(">I", 0x80000000 | len(rep)) + rep)
        except OSError:
            pass
        c.close()

    def loop(ls):
        while True:
            c, _ = ls.accept()
            threading.Thread(target=serve, args=(c,), daemon=True).start()

    if os.path.exists(path):
        os.unlink(path)
    ls = socket.socket(socket.AF_UNIX)
    ls.bind(path)
    ls.listen(8)
    threading.Thread(target=loop, args=(ls,), daemon=True).start()


for d in devs:
    if d.startswith("virtio-vsock,port=2049,") or d.startswith("virtio-vsock,port=20048,"):
        rpc_server(d.split("socketURL=", 1)[1].split(",")[0])


def guest_agent(path, ready):
    """IMAGE=1: the guest agent on vsock 1024, one request per connection"""
    import threading

    def loop(ls):
        while True:
            c, _ = ls.accept()
            req = c.makefile().readline().strip()
            c.sendall(("ready %s\n" % ready if req == "ready" else "pong\n" if req == "ping" else "error\n").encode())
            c.close()
    if os.path.exists(path):
        os.unlink(path)
    ls = socket.socket(socket.AF_UNIX)
    ls.bind(path)
    ls.listen(8)
    threading.Thread(target=loop, args=(ls,), daemon=True).start()


if image:
    for d in devs:
        if d.startswith("virtio-vsock,port=1024,"):
            guest_agent(d.split("socketURL=", 1)[1].split(",")[0], "2.31" if vm == "gw" else "1.20")

def rest_server(path, run_dir, mem_bytes):
    """the patched vfkit's /vm/balloon (vfkit-balloon.patch): {"targetBytes": N}"""
    import json
    import socketserver
    import threading
    from http.server import BaseHTTPRequestHandler

    state = {"target": mem_bytes}

    class H(BaseHTTPRequestHandler):
        def address_string(self):
            return "unix"

        def log_message(self, *a):
            pass

        def reply(self, code, obj):
            body = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path != "/vm/balloon":
                return self.reply(404, {"error": "not found"})
            self.reply(200, {"targetBytes": state["target"]})

        def do_POST(self):
            if self.path != "/vm/balloon":
                return self.reply(404, {"error": "not found"})
            try:
                t = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))["targetBytes"]
                assert isinstance(t, int) and 0 < t <= mem_bytes, t
            except Exception as e:  # noqa: BLE001 (any bad body is a 400, as gin's binding)
                return self.reply(400, {"error": str(e)})
            state["target"] = t
            with open(os.path.join(run_dir, "fake-fp-%d" % os.getpid()), "w") as f:
                f.write("%d\n" % (t >> 20))
            print("balloon target %d" % t, flush=True)
            self.reply(200, {"targetBytes": t})

    class S(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
        daemon_threads = True

    if os.path.exists(path):
        os.unlink(path)
    srv = S(path, H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return path


def save_server(path, on_save):
    """the patched vfkit's POST /vm/save (vfkit-suspend.patch): {"path": P}"""
    import json
    import socketserver
    import threading
    from http.server import BaseHTTPRequestHandler

    class H(BaseHTTPRequestHandler):
        def address_string(self):
            return "unix"

        def log_message(self, *a):
            pass

        def do_POST(self):
            if self.path != "/vm/save":
                code, obj = 404, {"error": "not found"}
            else:
                try:
                    p = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))["path"]
                    assert os.path.isabs(p), p
                    on_save(p)
                    code, obj = 200, {"pauseMs": 7, "saveMs": 1234}
                except Exception as e:  # noqa: BLE001
                    code, obj = 400, {"error": str(e)}
            body = json.dumps(obj).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    class S(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
        daemon_threads = True

    if os.path.exists(path):
        os.unlink(path)
    srv = S(path, H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return path


class Proxy:
    """vfkit's vsock "connect" socket: each connection to path is joined to the guest's listener
    (here a unix socket at target)"""

    def __init__(self, path, target):
        import threading
        self.path, self.target, self.conns = path, target, []
        if os.path.exists(path):
            os.unlink(path)
        self.ls = socket.socket(socket.AF_UNIX)
        self.ls.bind(path)
        self.ls.listen(8)
        threading.Thread(target=self.loop, daemon=True).start()

    def loop(self):
        import threading
        while True:
            try:
                c, _ = self.ls.accept()
            except OSError:
                return
            try:
                g = socket.socket(socket.AF_UNIX)
                g.connect(self.target)
            except OSError:
                c.close()
                continue
            self.conns += [c, g]
            for a, b in ((c, g), (g, c)):
                threading.Thread(target=self.pump, args=(a, b), daemon=True).start()

    @staticmethod
    def pump(a, b):
        try:
            while True:
                d = a.recv(65536)
                if not d:
                    break
                b.sendall(d)
        except OSError:
            pass
        try:
            b.shutdown(socket.SHUT_WR)
        except OSError:
            pass

    def close(self):
        """vfkit exits: its socket and every connection through it go away"""
        self.ls.close()
        os.unlink(self.path)
        for c in self.conns:
            try:
                c.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            c.close()


stop = []
signal.signal(signal.SIGTERM, lambda *_: stop.append(1))
work = os.path.dirname(os.path.dirname(os.path.dirname(serial)))
rest_sock = None
saved = []
rest = [args[i + 1] for i, a in enumerate(args[:-1]) if a == "--restful-uri"]
if rest:
    assert rest[0].startswith("unix:///"), rest
    if machine_id:
        def on_save(p):
            with open(p, "wb") as f:
                f.write(b"\0" * (3 << 20))
            saved.append(p)
        rest_sock = save_server(rest[0][len("unix://"):], on_save)
    else:
        assert "virtio-balloon" in devs, "a REST socket without a balloon device"
        mem_bytes = int(args[args.index("--memory") + 1]) << 20
        rest_sock = rest_server(rest[0][len("unix://"):], os.path.join(work, "run"), mem_bytes)

agent = None
agent_pid_file = os.path.join(work, "run", "fake-agent-%s.pid" % vm)
proxy = None
for d in devs:
    if d.startswith("virtio-vsock,port=7000,") and os.environ.get("FAKE_SYNC_BASE"):
        # SYNC=1: the real agent on the vsock socket, serving a local directory as the VM's /srv/work
        import subprocess
        base = os.environ["FAKE_SYNC_BASE"]
        sock = d.split("socketURL=", 1)[1].split(",")[0]
        if machine_id:
            # SUSPEND=1: the guest agent is the guest's (it outlives this vfkit); the socket is ours
            if restore:
                agent_pid = int(open(agent_pid_file).read())
                os.kill(agent_pid, signal.SIGCONT)
            else:
                agent = subprocess.Popen([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "guest", "sync", "sync.py"),
                                          "agent", "--unix", sock + ".guest", "--base", base, "--trash", base + "-trash"],
                                         start_new_session=True)
                agent_pid = agent.pid
                with open(agent_pid_file, "w") as f:
                    f.write("%d\n" % agent_pid)
                for _ in range(100):
                    if os.path.exists(sock + ".guest"):
                        break
                    time.sleep(0.05)
                agent = None  # not ours to kill at the end: the launcher's clean does
            proxy = Proxy(sock, sock + ".guest")
        else:
            agent = subprocess.Popen([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "guest", "sync", "sync.py"),
                                      "agent", "--unix", sock, "--base", base, "--trash", base + "-trash"])
names_agent = None
for d in devs:
    if os.environ.get("NAMES") == "1" and d.startswith("virtio-vsock,port=%s," % os.environ.get("NAMES_VSOCK", "7100")):
        # NAMES=1: a stand-in names-agent.py on the socket (test/fake-names-agent.py)
        import subprocess
        sock = d.split("socketURL=", 1)[1].split(",")[0]
        names_agent = subprocess.Popen([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake-names-agent.py"),
                                        "--unix", sock, "--vm", vm, "--late-file", os.path.join(os.path.dirname(sock), "names-late-" + vm),
                                        "--log", os.path.join(os.path.dirname(sock), "names-requests-" + vm)])


def fake_fwd(wire, path):
    """the guest's forwarder behind vfkit's vsock listener, against the relay's socket"""
    import struct
    import threading
    rx = os.path.join(work, "run", "fake-cable-%s-%s.rx" % (vm, wire))
    frame = ("frame from %s wire-%s" % (vm, wire)).encode()
    frame = struct.pack(">I", len(frame)) + frame

    def reader(c, n):
        first = True
        try:
            while True:
                h = c.recv(4, socket.MSG_WAITALL)
                if len(h) < 4:
                    break
                size = struct.unpack(">I", h)[0]
                if size == 0:
                    continue  # the relay's keepalive: no frame
                body = c.recv(size, socket.MSG_WAITALL)
                with open(rx, "w") as f:
                    f.write("%.2f\n" % time.time())
                if first:
                    print("cable %s connection %d received: %s" % (wire, n, body.decode(errors="replace")), flush=True)
                    first = False
        except OSError:
            pass

    def loop():
        n = 0
        while True:
            try:
                c = socket.socket(socket.AF_UNIX)
                c.connect(path)
            except OSError:
                time.sleep(0.2)
                continue
            n += 1
            print("cable %s connected to the relay (#%d)" % (wire, n), flush=True)
            t = threading.Thread(target=reader, args=(c, n), daemon=True)
            t.start()
            try:
                while t.is_alive():
                    c.sendall(frame)
                    time.sleep(0.5)
            except OSError:
                pass
            c.close()
            print("cable %s stream ended" % wire, flush=True)

    threading.Thread(target=loop, daemon=True).start()


for _w, _path in vsock_cables:
    fake_fwd(_w, _path)


def say(f, line):
    f.write(("SPIKE " + line + "\r\n").encode())
    f.flush()

with open(serial, "ab") as f:
    if restore:
        print("sekimore-vm: restored in 812 ms, resumed in 3 ms", flush=True)
        f.write(b"[ 4242.000000] restored (fake)\r\n")
        for mac, s in cables:
            s.send(("frame from %s %s after the restore" % (vm, mac)).encode())
        cables = []
    else:
        f.write(b"[    0.000000] Booting Linux (fake)\r\n")
    if os.environ.get("FAKE_NOBOOT"):  # boot or cloud-init failed: nothing on the console
        cables = []
        vm = "silent"
    for mac, s in cables:
        s.send(("frame from %s %s" % (vm, mac)).encode())
    if restore:
        pass
    elif image:
        f.write(b"SEKIMORE init.root uptime=0.42\r\n")
        say(f, "%s.boot uptime=0.90" % vm)
        say(f, "RESULT %s.config PASS config from /dev/vdb, data disk /dev/vdc (fake)" % vm)
        if vm == "gw":
            say(f, "RESULT gw.image PASS already in docker's store (no pull) (fake)")
            say(f, "gw.ready=2.31")
        else:
            say(f, "%s.ready=1.20" % vm)
            say(f, "RESULT %s.allow PASS https://pypi.org/ through the gateway (fake)" % vm)
            say(f, "%s.done uptime=3.00 status=ok" % vm)
    elif vm == "gw":
        say(f, "gw.boot uptime=3.1")
        say(f, "RESULT gw.modules PASS all loaded")
        if wan:  # gvproxy's addresses
            say(f, "gw.wan_ip=192.168.127.2")
            say(f, "gw.wan_router=192.168.127.1")
        else:
            say(f, "gw.wan_ip=192.168.64.5")
            say(f, "gw.wan_router=127.0.0.1")
        say(f, "RESULT gw.seeded.a PASS gw-a: Allow list seeded after 4s")
        say(f, "RESULT gw.mem.gw-a INFO 30MiB / 1.9GiB")
        say(f, "RESULT gw.modules PASS all loaded")  # a duplicate: must appear once
        say(f, "gw.ready=61.2")
    else:
        say(f, "%s.boot uptime=2.0" % vm)
        say(f, "RESULT %s.cable PASS enp0s1 reaches the gateway" % vm)
        say(f, "RESULT %s.wiring.deny.host.tcp22@127.0.0.1 PASS blocked: t nc | x" % vm)
        if os.environ.get("SHARE") == "1" and vm == "app-a":
            assert any(d.startswith("virtio-fs,sharedDir=") and d.endswith(",mountTag=spike-vfs") for d in devs), devs
            say(f, "RESULT app-a.share.server PASS nfsd v3+v4 (fake)")
            say(f, "RESULT app-a.share.bench.vm-disk INFO walk_cold=0.10 walk_warm=0.02 entries=4700 create=0.05 delete=0.02 (fake)")
            say(f, "app-a.share.ready status=ok")
        if os.environ.get("SYNC") == "1" and vm == "app-a":
            say(f, "RESULT app-a.sync.agent PASS sync.py agent on a unix socket (fake)")
            say(f, "app-a.sync.ready status=ok")
        if os.environ.get("GITSYNC") == "1" and vm in ("app-a", "app-b"):
            say(f, "RESULT %s.gitsync.apt PASS git python3 (fake)" % vm)
            say(f, "%s.gitsync.ready status=ok" % vm)
        if os.environ.get("NAMES") == "1":
            say(f, "RESULT %s.names.detect.web PASS seen 0.20s after docker run returned (fake)" % vm)
            say(f, "%s.names.ready status=ok" % vm)
        if vm == "zone":
            # ONEVM=1: the zone VM has both wires' NICs (sandbox's and trusted's), or their vsock ports
            assert len(cables) == 2 or len(vsock_cables) == 2, cables
            say(f, "RESULT zones.idmap PASS isolated maps: sandbox (0 1065536 65536), trusted (0 1131072 65536), no overlap")
            say(f, "RESULT zones.gw.by-wire PASS https://www.debian.org/ allowed for trusted only (fake)")
        if vm == "solo":
            assert len(cables) == 1, cables
            say(f, "RESULT solo.git.fsck PASS git fsck --full: repos 6 errors 0 (fake)")
        if vm == "app-b":
            say(f, "RESULT %s.dev.nested.allow FAIL dev -> alpine failed" % vm)
        if not os.environ.get("FAKE_HANG"):  # FAKE_HANG: the apps never finish
            say(f, "%s.done uptime=300.0 status=%s" % (vm, "failed" if vm == "app-b" else "ok"))
    for mac, s in cables:
        s.settimeout(5)
        try:
            print("received on %s: %s" % (mac, s.recv(2048).decode()), flush=True)
        except socket.timeout:
            print("nothing received on %s" % mac, flush=True)
while not stop and not saved:
    time.sleep(0.2)
if saved:
    # the save: the guest is frozen with its state in the file, this vfkit goes away
    time.sleep(0.2)  # the reply first
    if os.path.exists(agent_pid_file):
        os.kill(int(open(agent_pid_file).read()), signal.SIGSTOP)
    if proxy:
        proxy.close()
    os.unlink(rest_sock)
    print("saved to %s; stopped" % saved[0], flush=True)
    sys.exit(0)
if proxy:
    proxy.close()
    try:
        os.killpg(int(open(agent_pid_file).read()), signal.SIGKILL)
    except (OSError, ValueError):
        pass
if agent:
    agent.kill()
if names_agent:
    names_agent.kill()
if wan:
    os.unlink(wan.getsockname())
if rest_sock:
    os.unlink(rest_sock)
print("stopped by SIGTERM", flush=True)
