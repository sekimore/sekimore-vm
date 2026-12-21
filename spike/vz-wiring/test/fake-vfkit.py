#!/usr/bin/env python3
"""Stands in for vfkit in dry-run.sh (Linux): checks the arguments and the cable fds, sends a
frame over each cable, and writes canned SPIKE lines (CRLF, like a tty) to the serial log.
With --restful-uri unix://PATH (MEM=1: the patched vfkit) it serves GET/POST /vm/balloon there
and writes the target to <work>/run/fake-fp-<pid>, which the footprint shim then reports."""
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
assert any(d.startswith("virtio-rng") for d in devs)
disks = [d for d in devs if d.startswith("virtio-blk,")]
assert disks[0].endswith("/disk.raw") and disks[1].endswith("/seed.iso"), disks
for d in disks:
    assert os.path.exists(d.split("path=", 1)[1]), d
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
            print("cable fd %d mac %s ok" % (fd, opts["mac"]), flush=True)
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

stop = []
signal.signal(signal.SIGTERM, lambda *_: stop.append(1))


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


rest_sock = None
rest = [args[i + 1] for i, a in enumerate(args[:-1]) if a == "--restful-uri"]
if rest:
    assert rest[0].startswith("unix:///"), rest
    assert "virtio-balloon" in devs, "a REST socket without a balloon device"
    mem_bytes = int(args[args.index("--memory") + 1]) << 20
    work = os.path.dirname(os.path.dirname(os.path.dirname(serial)))
    rest_sock = rest_server(rest[0][len("unix://"):], os.path.join(work, "run"), mem_bytes)

agent = None
for d in devs:
    if d.startswith("virtio-vsock,port=7000,") and os.environ.get("FAKE_SYNC_BASE"):
        # SYNC=1: the real agent on the vsock socket, serving a local directory as the VM's /srv/work
        import subprocess
        base = os.environ["FAKE_SYNC_BASE"]
        agent = subprocess.Popen([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "guest", "sync", "sync.py"),
                                  "agent", "--unix", d.split("socketURL=", 1)[1].split(",")[0], "--base", base,
                                  "--trash", base + "-trash"])
names_agent = None
for d in devs:
    if os.environ.get("NAMES") == "1" and d.startswith("virtio-vsock,port=%s," % os.environ.get("NAMES_VSOCK", "7100")):
        # NAMES=1: a stand-in names-agent.py on the socket (test/fake-names-agent.py)
        import subprocess
        sock = d.split("socketURL=", 1)[1].split(",")[0]
        names_agent = subprocess.Popen([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), "fake-names-agent.py"),
                                        "--unix", sock, "--vm", vm, "--late-file", os.path.join(os.path.dirname(sock), "names-late-" + vm),
                                        "--log", os.path.join(os.path.dirname(sock), "names-requests-" + vm)])


def say(f, line):
    f.write(("SPIKE " + line + "\r\n").encode())
    f.flush()

with open(serial, "ab") as f:
    f.write(b"[    0.000000] Booting Linux (fake)\r\n")
    if os.environ.get("FAKE_NOBOOT"):  # boot or cloud-init failed: nothing on the console
        cables = []
        vm = "silent"
    for mac, s in cables:
        s.send(("frame from %s %s" % (vm, mac)).encode())
    if vm == "gw":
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
        if os.environ.get("NAMES") == "1":
            say(f, "RESULT %s.names.detect.web PASS seen 0.20s after docker run returned (fake)" % vm)
            say(f, "%s.names.ready status=ok" % vm)
        if vm == "zone":
            # ONEVM=1: the zone VM has both wires' NICs (sandbox's and trusted's)
            assert len(cables) == 2, cables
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
while not stop:
    time.sleep(0.2)
if agent:
    agent.kill()
if names_agent:
    names_agent.kill()
if wan:
    os.unlink(wan.getsockname())
if rest_sock:
    os.unlink(rest_sock)
print("stopped by SIGTERM", flush=True)
