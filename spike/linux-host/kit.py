#!/usr/bin/env python3
"""spike/linux-host (Issue #39): the gw VM and one zone VM on a Linux host, as a normal user.

    ./run.sh                 cloud-hypervisor (needs /dev/kvm); see README
    VMM=qemu ./run.sh        QEMU: KVM when /dev/kvm is usable, else TCG (slow, but no KVM needed)

What it wires (no root, no TAP, no host network stack between the VMs):

    gw VM  WAN  <- vhost-user -> relay.py (wan)   <- stream -> passt (user-mode NAT)
    gw VM  wire a <- vhost-user -> relay.py (cable) <- vhost-user -> zone VM (app-a)
    each VM: vsock as a unix socket (hybrid vsock: cloud-hypervisor's own; QEMU through
             vhost-device-vsock), the guest agent on port 1024, ssh on port 22
    disks: the tuned image (Issue #24): kernel + boot.cpio, root / config / data on virtio-blk

Rows go to stdout and results/<time>/summary.md. Standard library only.
"""
import argparse
import hashlib
import json
import os
import platform
import re
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
VZ = os.path.join(HERE, "..", "vz-wiring")
sys.path.insert(0, HERE)
import hvsock  # noqa: E402

# cloud-hypervisor's static release binaries, pinned (sha256 of the v55.0 release assets as downloaded
# 2026-12-22; the release publishes no checksum file)
CH_VERSION = "v55.0"
CH_PINS = {
    "aarch64": {"cloud-hypervisor-static-aarch64": "446de7552dacc83bc86d1137e7ffa7c2d204cdda4850eac4f2d2666d63c0f697",
                "ch-remote-static-aarch64": "b637ca7ecba7e1cbe020926a1137504ad59ff7936f005fe593a9d0353e8583fb"},
    "x86_64": {"cloud-hypervisor-static": "ce7133bf535ed5a4e2a63ea1f26025445a5b1241f73ddfb81ff2fbcb2e803a59",
               "ch-remote-static": "2a77651c6a628a5a0edf9ec07b79a2996104577662489ec670ae65511f17ba69"},
}
CH_URL = "https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/%s/%s"

VMS = ("gw", "app-a")
ZONE = "app-a"
MAC = {"gw.wan": "02:5e:c0:00:00:01", "gw.a": "02:5e:c0:00:01:01", "app-a.a": "02:5e:c0:00:01:02"}
GW_LAN = "10.100.1.1"
CMDLINE = "console=hvc0 root=/dev/vda rw quiet"
AGENT_PORT, SSH_PORT = 1024, 22
CID = {"gw": 3, "app-a": 4}


def mask(text):
    """summary.md goes into a public issue: passt copies the host's own address, router and DNS
    into the gw VM, so every IPv4 address but the cable's (10.100.x.x) and loopback is masked"""
    return re.sub(r"\b(?!10\.100\.|127\.)\d{1,3}(?:\.\d{1,3}){3}\b", "x.x.x.x", text)


def env(name, default):
    return os.environ.get(name, default)


class Kit:
    def __init__(self, a):
        self.a = a
        self.vmm = a.vmm
        # ARCH= only to try the other architecture's image under TCG (the tests); the host's otherwise
        self.arch = env("ARCH", platform.machine())
        self.work = os.path.abspath(a.work)
        self.run_dir = os.path.join(self.work, "run")
        self.res = os.path.abspath(a.results or os.path.join(HERE, "results", time.strftime("%Y%m%d-%H%M%S")))
        self.rows = []
        self.procs = {}       # name -> Popen
        self.t0 = {}
        self.kvm = os.access("/dev/kvm", os.R_OK | os.W_OK)

    # ---- rows ---------------------------------------------------------------------------------

    def row(self, name, status, detail):
        self.rows.append((name, status, detail))
        print("%-5s %-28s %s" % (status, name, detail), flush=True)

    def summary(self):
        os.makedirs(self.res, exist_ok=True)
        n = {s: sum(1 for r in self.rows if r[1] == s) for s in ("PASS", "FAIL", "INFO", "SKIP")}
        with open(os.path.join(self.res, "summary.md"), "w") as f:
            f.write("# spike/linux-host (Issue #39)\n\n")
            f.write("VMM %s, %s, kernel %s, %s, KVM %s\n\n" % (self.vmm, self.arch, platform.release(),
                    time.strftime("%Y-%m-%d %H:%M:%S"), "yes" if self.kvm else "no (TCG)"))
            f.write("%d PASS, %d FAIL, %d INFO, %d SKIP\n\n| Row | Result | Detail |\n|---|---|---|\n"
                    % (n["PASS"], n["FAIL"], n["INFO"], n["SKIP"]))
            for name, st, d in self.rows:
                f.write("| %s | %s | %s |\n" % (name, st, mask(d).replace("|", "\\|").replace(os.path.expanduser("~"), "~")))
            f.write("\n## Command lines\n\n```\n")
            for vm in VMS:
                p = os.path.join(self.run_dir, vm + ".cmd")
                if os.path.exists(p):
                    with open(p) as c:
                        f.write(c.read().replace(os.path.expanduser("~"), "~"))
            f.write("```\n")
        print("\n%d PASS, %d FAIL, %d INFO, %d SKIP -> %s" % (n["PASS"], n["FAIL"], n["INFO"], n["SKIP"],
                                                            os.path.join(self.res, "summary.md")))
        return 1 if n["FAIL"] else 0

    # ---- helpers ------------------------------------------------------------------------------

    def p(self, *parts):
        return os.path.join(self.work, *parts)

    def start(self, name, argv, log=None):
        log = log or os.path.join(self.run_dir, name + ".log")
        with open(log, "ab") as out:
            pr = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT,
                                  start_new_session=True)
        self.procs[name] = pr
        return pr

    def stop(self, name, timeout=10):
        pr = self.procs.pop(name, None)
        if pr is None or pr.poll() is not None:
            return
        pr.terminate()
        try:
            pr.wait(timeout)
        except subprocess.TimeoutExpired:
            pr.kill()
            pr.wait()

    def stop_all(self):
        for name in list(self.procs):
            self.stop(name)

    def ssh(self, vm, cmd, timeout=120):
        argv = ["ssh", "-i", self.p("ssh", "id_ed25519"), "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=no",
                "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=20",
                "-o", "ProxyCommand=%s %s connect %s %d" % (shlex.quote(sys.executable),
                                                            shlex.quote(os.path.join(HERE, "hvsock.py")),
                                                            shlex.quote(self.vsock(vm)), SSH_PORT),
                "root@" + vm, cmd]
        try:
            r = subprocess.run(argv, capture_output=True, text=True, timeout=timeout)
            return r.returncode, (r.stdout + r.stderr).strip()
        except subprocess.TimeoutExpired:
            return 124, "timed out after %ds" % timeout

    def agent(self, vm, timeout=10.0):
        """the guest agent's answer to 'ready' over the VM's hybrid vsock, or why there is none"""
        try:
            return hvsock.request(self.vsock(vm), AGENT_PORT, "ready", timeout)
        except OSError as e:
            return "no answer: %s" % e

    def vsock(self, vm):
        return os.path.join(self.run_dir, vm + ".vsock")

    def wait_for(self, fn, timeout, step=1.0):
        end = time.time() + timeout
        while time.time() < end:
            v = fn()
            if v:
                return v
            time.sleep(step)
        return None

    def serial(self, vm):
        try:
            with open(self.p("vm", vm, "serial.log"), "rb") as f:
                return f.read().decode(errors="replace").replace("\r", "")
        except OSError:
            return ""

    def du(self, path):
        return os.stat(path).st_blocks * 512

    @staticmethod
    def rss(pid):
        """resident memory of a process (KiB): anonymous + shared memory (the guest's memfd)"""
        try:
            with open("/proc/%d/status" % pid) as f:
                s = f.read()
        except OSError:
            return None
        get = lambda k: int(re.search(r"^%s:\s+(\d+)" % k, s, re.M).group(1)) if re.search(r"^%s:" % k, s, re.M) else 0
        return get("VmRSS")

    # ---- prerequisites ------------------------------------------------------------------------

    def prereq(self):
        if os.geteuid() == 0:
            self.row("prereq.user", "FAIL", "running as root: the point is that nothing needs root")
            return False
        kvm = "kvm" in {self._grname(x) for x in os.getgroups()}
        self.row("prereq.user", "PASS", "uid %d, %sin group kvm" % (os.getuid(), "" if kvm else "not "))
        if self.kvm:
            st = os.stat("/dev/kvm")
            self.row("prereq.kvm", "PASS", "/dev/kvm read/write (mode %o, group %s)" % (st.st_mode & 0o777, self._grname(st.st_gid)))
        elif self.vmm == "ch":
            self.row("prereq.kvm", "FAIL", "no read/write /dev/kvm (cloud-hypervisor needs it): sudo usermod -aG kvm $USER, then log in again")
            return False
        else:
            self.row("prereq.kvm", "INFO", "no /dev/kvm: QEMU runs under TCG (emulation; timings are not meaningful)")
        for tool in ("ssh", "passt"):
            if not shutil.which(env(tool.upper(), tool)):
                self.row("prereq." + tool, "FAIL", "%s not found (Debian/Ubuntu: apt install %s)"
                         % (tool, "openssh-client" if tool == "ssh" else "passt"))
                return False
        r = subprocess.run([env("PASST", "passt"), "--version"], capture_output=True, text=True)
        v = next((w for w in (r.stdout + r.stderr).split() if re.match(r"\d", w)), "")
        if not v and shutil.which("dpkg-query"):   # Debian 13's passt prints no version
            v = subprocess.run(["dpkg-query", "-W", "-f", "${Version}", "passt"], capture_output=True, text=True).stdout
        self.row("prereq.passt", "INFO", "passt " + (v or "(version unknown)"))
        if self.vmm == "ch":
            return self.prereq_ch()
        return self.prereq_qemu()

    @staticmethod
    def _grname(gid):
        try:
            import grp
            return grp.getgrgid(gid).gr_name
        except (KeyError, ImportError):
            return str(gid)

    def prereq_ch(self):
        b = os.path.join(self.work, "bin")
        os.makedirs(b, exist_ok=True)
        pins = CH_PINS.get(self.arch)
        if not pins:
            self.row("prereq.ch", "FAIL", "no cloud-hypervisor build for %s" % self.arch)
            return False
        paths = {}
        for name, sha in pins.items():
            given = env("CH" if "remote" not in name else "CH_REMOTE", "")
            path = given or os.path.join(b, name)
            if not given and not os.path.exists(path):
                tmp = path + ".part"
                r = subprocess.run(["curl", "-fsSL", "--max-time", "300", "-o", tmp, CH_URL % (CH_VERSION, name)])
                if r.returncode:
                    self.row("prereq.ch", "FAIL", "download of %s %s failed" % (name, CH_VERSION))
                    return False
                os.chmod(tmp, 0o755)
                os.replace(tmp, path)
            got = hashlib.sha256(open(path, "rb").read()).hexdigest()
            if sha and not given and got != sha:
                self.row("prereq.ch", "FAIL", "%s sha256 %s, pinned %s" % (name, got, sha))
                return False
            paths["remote" if "remote" in name else "ch"] = path
            self.row("prereq.%s" % ("ch-remote" if "remote" in name else "ch"), "PASS" if sha or given else "INFO",
                     "%s sha256 %s%s" % (os.path.basename(path), got[:16], "" if sha else " (not pinned: record it)"))
        self.ch, self.ch_remote_bin = paths["ch"], paths["remote"]
        v = subprocess.run([self.ch, "--version"], capture_output=True, text=True).stdout.strip()
        self.row("prereq.ch.version", "INFO", v)
        return True

    def prereq_qemu(self):
        q = env("QEMU", "qemu-system-" + ("aarch64" if self.arch == "aarch64" else "x86_64"))
        if not shutil.which(q):
            self.row("prereq.qemu", "FAIL", "%s not found" % q)
            return False
        self.qemu = q
        v = subprocess.run([q, "--version"], capture_output=True, text=True).stdout.splitlines()[0]
        self.row("prereq.qemu", "INFO", v)
        vdv = env("VDV", shutil.which("vhost-device-vsock") or "")
        if not vdv or not os.path.exists(vdv):
            self.row("prereq.vhost-device-vsock", "FAIL", "QEMU's hybrid vsock needs vhost-device-vsock (VDV=path; cargo install vhost-device-vsock)")
            return False
        self.vdv = vdv
        self.row("prereq.vhost-device-vsock", "INFO", subprocess.run([vdv, "--version"], capture_output=True, text=True).stdout.strip())
        return True

    # ---- the image and the disks --------------------------------------------------------------

    def image(self):
        d = env("IMAGE_DIR", "")
        if not d:
            cache = env("IMAGE_CACHE", self.p("tuned"))
            builder = ("cloud-hypervisor:" + self.ch) if self.vmm == "ch" else ("qemu:" + self.qemu)
            r = subprocess.run([sys.executable, os.path.join(VZ, "image.py"), "setup", "--lock", self.lock(),
                                "--cache", cache, "--builder", builder], capture_output=True, text=True,
                               timeout=int(env("IMAGE_BUILD_TIMEOUT", "3600")) + 600)
            for line in r.stdout.splitlines():
                f = line.split(None, 3)
                if f and f[0] == "ROW" and len(f) == 4:
                    self.row("setup." + f[1], f[2], f[3])
                if f and f[0] == "PATH":
                    d = os.path.dirname(f[2])
            if r.returncode:
                self.row("setup.image", "FAIL", (r.stderr.strip().splitlines() or ["image.py setup failed"])[-1])
                return False
        need = ("Image", "boot.cpio", "gw.raw", "app.raw")
        miss = [n for n in need if not os.path.exists(os.path.join(d, n))]
        if miss:
            self.row("setup.image", "FAIL", "%s has no %s" % (d, " ".join(miss)))
            return False
        self.img = d
        self.row("setup.image", "PASS", "the tuned image from %s" % d)
        return True

    def lock(self):
        return os.path.join(VZ, "image", "lock-amd64.json" if self.arch == "x86_64" else "lock.json")

    def disks(self):
        shutil.rmtree(self.p("vm"), ignore_errors=True)
        shutil.rmtree(self.run_dir, ignore_errors=True)
        os.makedirs(self.run_dir, mode=0o700)
        os.makedirs(self.p("ssh"), exist_ok=True)
        key = self.p("ssh", "id_ed25519")
        if not os.path.exists(key):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "sekimore-vm-spike", "-f", key], check=True)
        gw_ref = json.load(open(self.lock()))["gateway"]["ref"]
        for vm in VMS:
            d = self.p("vm", vm)
            os.makedirs(d)
            src = os.path.join(self.img, "gw.raw" if vm == "gw" else "app.raw")
            subprocess.run(["cp", "--reflink=auto", "--sparse=always", src, os.path.join(d, "root.raw")], check=True)
            with open(os.path.join(d, "data.raw"), "wb") as f:
                f.truncate(int(env("DATA_GB", "8")) << 30)
            r = subprocess.run([sys.executable, os.path.join(VZ, "kit.py"), "image-config", "--work", self.work, "--vm", vm,
                                "--pubkey", key + ".pub", "--gw-image", gw_ref], env=dict(os.environ, SPIKE_WIRES="a"),
                               capture_output=True, text=True)
            if r.returncode:
                self.row("setup.disks", "FAIL", "config disk for %s: %s" % (vm, r.stderr.strip()[-200:]))
                return False
        self.row("setup.disks", "PASS", "per VM: root (a %s copy of the image), config tar, data %s GiB sparse"
                 % ("reflink" if self._reflink_ok() else "sparse", env("DATA_GB", "8")))
        return True

    def _reflink_ok(self):
        a, b = self.p("vm", "gw", ".r1"), self.p("vm", "gw", ".r2")
        open(a, "w").write("x")
        ok = subprocess.run(["cp", "--reflink=always", a, b], capture_output=True).returncode == 0
        for x in (a, b):
            if os.path.exists(x):
                os.unlink(x)
        return ok

    # ---- the VMs ------------------------------------------------------------------------------

    def nics(self, vm):
        """(socket, mac) per NIC, in the order the guest sees them"""
        if vm == "gw":
            return [(os.path.join(self.run_dir, "gw-wan.vu"), MAC["gw.wan"]), (os.path.join(self.run_dir, "gw-a.vu"), MAC["gw.a"])]
        return [(os.path.join(self.run_dir, vm + "-a.vu"), MAC[vm + ".a"])]

    def mem_mb(self, vm):
        return int(env("GW_MEM" if vm == "gw" else "ZONE_MEM", "2048"))

    def argv_ch(self, vm, restore=None):
        d = self.p("vm", vm)
        api = os.path.join(self.run_dir, vm + ".api")
        if restore:
            return [self.ch, "--api-socket", "path=" + api, "--restore", "source_url=file://%s,resume=true" % restore]
        a = [self.ch, "--api-socket", "path=" + api,
             "--cpus", "boot=%s" % env("CPUS", "2"), "--memory", "size=%dM,shared=on" % self.mem_mb(vm),
             "--kernel", os.path.join(self.img, "Image"), "--initramfs", os.path.join(self.img, "boot.cpio"),
             "--cmdline", CMDLINE,
             "--disk", "path=%s,serial=sekimore-root,image_type=raw,sparse=on" % os.path.join(d, "root.raw"),
             "path=%s,serial=sekimore-config,image_type=raw,readonly=on" % os.path.join(d, "config.tar"),
             "path=%s,serial=sekimore-data,image_type=raw,sparse=on" % os.path.join(d, "data.raw"),
             "--net"] + ["vhost_user=on,socket=%s,mac=%s" % (s, m) for s, m in self.nics(vm)] + \
            ["--vsock", "cid=%d,socket=%s" % (CID[vm], self.vsock(vm)),
             "--balloon", "size=0,free_page_reporting=on",
             "--console", "file=" + os.path.join(d, "serial.log"), "--serial", "off",
             "--rng", "src=/dev/urandom"]
        return a

    def argv_qemu(self, vm):
        d = self.p("vm", vm)
        m = self.mem_mb(vm)
        arm = self.arch == "aarch64"
        a = [self.qemu, "-M", "virt" if arm else "q35",
             "-accel", "kvm" if self.kvm else "tcg,thread=multi", "-cpu", "host" if self.kvm else "max",
             "-smp", env("CPUS", "2"), "-m", "%dM" % m,
             "-object", "memory-backend-memfd,id=mem,size=%dM,share=on" % m, "-numa", "node,memdev=mem",
             "-display", "none", "-monitor", "none", "-serial", "null", "-nodefaults",
             "-kernel", os.path.join(self.img, "Image"), "-initrd", os.path.join(self.img, "boot.cpio"),
             "-append", CMDLINE,
             "-device", "virtio-serial-pci", "-chardev", "file,id=c0,path=" + os.path.join(d, "serial.log"),
             "-device", "virtconsole,chardev=c0"]
        for i, (name, ro) in enumerate((("root", False), ("config", True), ("data", False))):
            f = os.path.join(d, name + (".tar" if name == "config" else ".raw"))
            a += ["-drive", "if=none,id=d%d,file=%s,format=raw%s" % (i, f, ",readonly=on" if ro else ",discard=unmap"),
                  "-device", "virtio-blk-pci,drive=d%d,serial=sekimore-%s" % (i, name)]
        for i, (s, mac) in enumerate(self.nics(vm)):
            a += ["-chardev", "socket,id=n%d,path=%s" % (i, s), "-netdev", "vhost-user,id=n%d,chardev=n%d" % (i, i),
                  "-device", "virtio-net-pci,netdev=n%d,mac=%s,romfile=" % (i, mac)]
        vu = os.path.join(self.run_dir, vm + "-vsock.vu")
        a += ["-chardev", "socket,id=vs,path=" + vu, "-device", "vhost-user-vsock-pci,chardev=vs",
              "-device", "virtio-balloon-pci,free-page-reporting=on", "-device", "virtio-rng-pci",
              "-qmp", "unix:%s,server=on,wait=off" % os.path.join(self.run_dir, vm + ".qmp")]
        return a

    def boot(self, vm, restore=None):
        argv = self.argv_ch(vm, restore) if self.vmm == "ch" else self.argv_qemu(vm)
        with open(os.path.join(self.run_dir, vm + ".cmd"), "a") as f:
            f.write(" ".join(shlex.quote(x) for x in argv) + "\n")
        if self.vmm == "qemu":
            vu = os.path.join(self.run_dir, vm + "-vsock.vu")
            self.start(vm + "-vsock", [self.vdv, "--vm", "guest-cid=%d,socket=%s,uds-path=%s" % (CID[vm], vu, self.vsock(vm))])
            if not self.wait_for(lambda: os.path.exists(vu), 10, 0.1):
                self.row("boot.%s.vsock" % vm, "FAIL", "vhost-device-vsock did not make %s" % vu)
                return None
        if restore is None:
            open(self.p("vm", vm, "serial.log"), "w").close()
        for p in (self.vsock(vm), os.path.join(self.run_dir, vm + ".api")):
            if self.vmm == "ch" and os.path.exists(p):
                os.unlink(p)   # cloud-hypervisor binds these itself
        self.t0[vm] = time.time()
        return self.start(vm, argv)

    def services(self):
        """passt, and the relays: the gw VM's WAN and the cable"""
        passt_sock = os.path.join(self.run_dir, "passt.sock")
        self.start("passt", [env("PASST", "passt"), "-f", "--socket", passt_sock])
        if not self.wait_for(lambda: os.path.exists(passt_sock), 10, 0.1):
            self.row("setup.passt", "FAIL", "passt did not make its socket (see run/passt.log)")
            return False
        relay = os.path.join(HERE, "relay.py")
        self.start("relay-wan", [sys.executable, relay, "--a", "vhost-user:" + os.path.join(self.run_dir, "gw-wan.vu"),
                                 "--b", "stream-to:" + passt_sock, "--stats", os.path.join(self.run_dir, "relay-wan.json")])
        self.start("relay-cable", [sys.executable, relay, "--a", "vhost-user:" + os.path.join(self.run_dir, "gw-a.vu"),
                                   "--b", "vhost-user:" + os.path.join(self.run_dir, "app-a-a.vu"),
                                   "--stats", os.path.join(self.run_dir, "relay-cable.json")])
        ok = self.wait_for(lambda: all(os.path.exists(os.path.join(self.run_dir, s)) for s in ("gw-wan.vu", "gw-a.vu", "app-a-a.vu")), 10, 0.1)
        self.row("setup.services", "PASS" if ok else "FAIL", "passt (stream), relay.py for the WAN and for the cable, as uid %d" % os.getuid())
        return bool(ok)

    def relay_stats(self, which):
        try:
            with open(os.path.join(self.run_dir, "relay-%s.json" % which)) as f:
                return json.load(f)
        except (OSError, ValueError):
            return {}

    # ---- the steps ----------------------------------------------------------------------------

    def step_boot(self):
        for vm in VMS:
            if self.boot(vm) is None:
                return False
        to = float(env("READY_TIMEOUT", "300" if self.kvm else "900"))
        for vm in VMS:
            pr = self.procs[vm]
            pat = re.compile(r"SPIKE %s\.ready=([0-9.]+)" % re.escape(vm))
            fail = re.compile(r"SPIKE (%s\.failed|config\.failed|role\.failed)|SEKIMORE init\.failed" % re.escape(vm))

            def ready():
                s = self.serial(vm)
                if pr.poll() is not None or fail.search(s):
                    return "gone"
                m = pat.search(s)
                return m.group(1) if m else None
            r = self.wait_for(ready, to, 0.2)
            if r and r != "gone":
                self.row("boot.%s.ready" % vm, "PASS", "%.1fs after the VMM started (guest uptime %ss)" % (time.time() - self.t0[vm], r))
            else:
                self.row("boot.%s.ready" % vm, "FAIL", "%s; see vm/%s/serial.log and run/%s.log"
                         % ("the VMM exited or the guest failed" if r else "not ready within %.0fs" % to, vm, vm))
                return False
            a = self.agent(vm)
            self.row("boot.%s.guest-agent" % vm, "PASS" if a.startswith("ready") else "FAIL",
                     "vsock %d through %s: 'ready' -> '%s'" % (AGENT_PORT, os.path.basename(self.vsock(vm)), a))
        done = self.wait_for(lambda: re.search(r"SPIKE %s\.done" % ZONE, self.serial(ZONE)), float(env("DONE_TIMEOUT", "400")), 1)
        if not done:
            self.row("boot.%s.done" % ZONE, "FAIL", "no 'SPIKE %s.done' (its checks through the gateway)" % ZONE)
        for vm in VMS:
            for line in self.serial(vm).splitlines():
                m = re.search(r"SPIKE RESULT (\S+) (PASS|FAIL|INFO) ?(.*)", line)
                if m:
                    self.row("guest." + m.group(1), m.group(2), m.group(3))
        for vm in VMS:
            rc, out = self.ssh(vm, "uname -r")
            self.row("ssh.%s" % vm, "PASS" if rc == 0 else "FAIL", "ssh over vsock %d (hvsock.py as ProxyCommand): %s" % (SSH_PORT, out[-200:]))
        return True

    def ping(self, n=20):
        rc, out = self.ssh(ZONE, "ping -c %d -i 0.2 -W 2 %s" % (n, GW_LAN), timeout=120)
        loss = re.search(r"(\d+)% packet loss", out)
        rtt = re.search(r"= ([0-9.]+)/([0-9.]+)/([0-9.]+)", out)
        return rc, (int(loss.group(1)) if loss else 100), (rtt.group(2) if rtt else "?")

    def step_cable(self):
        rc, loss, avg = self.ping()
        self.row("cable.ping", "PASS" if loss == 0 else "FAIL", "%s -> %s through relay.py: %d%% loss, rtt avg %s ms" % (ZONE, GW_LAN, loss, avg))
        rc, out = self.ssh(ZONE, "ip -o link show | awk -F': ' '{print $2}' | tr '\\n' ' '; echo; ip route")
        self.row("cable.only", "INFO", "%s links and routes: %s" % (ZONE, " / ".join(out.splitlines())))
        st = self.relay_stats("cable")
        bad = sum(st.get(e, {}).get(k, 0) for e in ("a", "b") for k in ("bad_frames", "bad_descriptors", "bad_requests"))
        self.row("cable.relay", "PASS" if st and not bad else "FAIL",
                 "frames gw->zone %s, zone->gw %s, dropped %s, bad %d" % (
                     st.get("a", {}).get("frames_in"), st.get("b", {}).get("frames_in"),
                     sum(v for e in ("a", "b") for k, v in st.get(e, {}).items() if k.startswith("dropped")), bad))
        self.row("cable.throughput", "INFO", "not measured: the relay is the spike's Python stand-in, not the product's")

    def step_trim(self):
        data = self.p("vm", ZONE, "data.raw")
        before = self.du(data)
        mb = int(env("TRIM_MB", "512"))
        rc, out = self.ssh(ZONE, "dd if=/dev/zero of=/var/lib/sekimore/data/fill bs=1M count=%d conv=fsync 2>&1 | tail -n 1" % mb, timeout=900)
        grown = self.du(data)
        rc2, out2 = self.ssh(ZONE, "rm -f /var/lib/sekimore/data/fill && sync && fstrim -v /var/lib/sekimore/data", timeout=600)
        time.sleep(2)
        after = self.du(data)
        g, back = grown - before, grown - after
        ok = rc == 0 and rc2 == 0 and g > 0 and back >= 0.8 * g
        self.row("trim.data", "PASS" if ok else "FAIL",
                 "data.raw on the host: %d MiB, after writing %d MiB %d MiB, after rm + fstrim %d MiB (%s)"
                 % (before >> 20, mb, grown >> 20, after >> 20, out2.strip()[-120:] or out.strip()[-120:]))

    @staticmethod
    def shmem():
        """the host's shared memory (KiB): the guests' memory is a memfd (shared=on), so this is
        where pages the VMM really gives back show (RSS alone also drops on a mere unmap)"""
        with open("/proc/meminfo") as f:
            return int(re.search(r"^Shmem:\s+(\d+)", f.read(), re.M).group(1))

    def step_memory(self):
        pid = self.procs[ZONE].pid
        base, sbase = self.rss(pid), self.shmem()
        mb = int(env("MEM_FILL_MB", "768"))
        rc, out = self.ssh(ZONE, "dd if=/dev/zero of=/dev/shm/fill bs=1M count=%d 2>&1 | tail -n 1" % mb, timeout=600)
        full, sfull = self.rss(pid), self.shmem()
        self.ssh(ZONE, "rm -f /dev/shm/fill; echo 3 > /proc/sys/vm/drop_caches")
        wait = int(env("MEM_WAIT", "30"))
        time.sleep(wait)
        after, safter = self.rss(pid), self.shmem()
        g, sg = (full or 0) - (base or 0), sfull - sbase
        ok = rc == 0 and g > 0 and (full - after) >= 0.5 * g and sg > 0 and (sfull - safter) >= 0.5 * sg
        self.row("mem.free-page-reporting", "PASS" if ok else "FAIL",
                 "%s VMM RSS / host Shmem: %d / %d MiB idle, %d / %d MiB after the guest filled %d MiB of tmpfs, "
                 "%d / %d MiB %ds after it freed them"
                 % (ZONE, (base or 0) >> 10, sbase >> 10, (full or 0) >> 10, sfull >> 10, mb,
                    (after or 0) >> 10, safter >> 10, wait))

    def qmp(self, vm, cmd, args=None, timeout=30):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(timeout)
        s.connect(os.path.join(self.run_dir, vm + ".qmp"))
        f = s.makefile("rwb")
        json.loads(f.readline())
        for c, a in (("qmp_capabilities", None), (cmd, args)):
            f.write(json.dumps({"execute": c, **({"arguments": a} if a else {})}).encode() + b"\n")
            f.flush()
            while True:
                r = json.loads(f.readline())
                if "return" in r or "error" in r:
                    break
        s.close()
        return r

    def ch_remote(self, vm, *args, timeout=600):
        r = subprocess.run([self.ch_remote_bin, "--api-socket", os.path.join(self.run_dir, vm + ".api")] + list(args),
                           capture_output=True, text=True, timeout=timeout)
        return r.returncode, (r.stdout + r.stderr).strip()

    def step_pause(self):
        if self.vmm == "ch":
            rc, out = self.ch_remote(ZONE, "pause")
            time.sleep(3)
            rc2, out2 = self.ch_remote(ZONE, "resume")
            ok = rc == 0 and rc2 == 0
            how = "ch-remote pause, resume: %s %s" % (out[-80:], out2[-80:])
        else:
            r1 = self.qmp(ZONE, "stop")
            time.sleep(3)
            r2 = self.qmp(ZONE, "cont")
            ok = "return" in r1 and "return" in r2
            how = "QMP stop, cont"
        rc, loss, avg = self.ping(10)
        self.row("pause.cable", "PASS" if ok and loss == 0 else "FAIL",
                 "%s (the VMM stops and restarts the rings, GET_VRING_BASE); then ping: %d%% loss" % (how, loss))

    def step_snapshot(self):
        if self.vmm == "qemu":
            path = self.p("vm", ZONE, "state.mig")
            r = self.qmp(ZONE, "migrate", {"uri": "file:" + path})
            err = r.get("error", {}).get("desc", "")
            self.row("snapshot.qemu", "INFO" if err else "PASS",
                     "QMP migrate to a file: %s" % (("refused: " + err) if err else "accepted"))
            return
        snap = self.p("vm", ZONE, "snapshot")
        shutil.rmtree(snap, ignore_errors=True)
        os.makedirs(snap)
        rc, out = self.ch_remote(ZONE, "pause")
        t = time.time()
        rc2, out2 = self.ch_remote(ZONE, "snapshot", "file://" + snap)
        took = time.time() - t
        size = sum(os.path.getsize(os.path.join(snap, f)) for f in os.listdir(snap))
        disk = sum(self.du(os.path.join(snap, f)) for f in os.listdir(snap))
        ok = rc == 0 and rc2 == 0 and os.path.exists(os.path.join(snap, "state.json"))
        self.row("snapshot.save", "PASS" if ok else "FAIL", "pause + snapshot in %.1fs: %s (%d MiB, %d MiB on disk) %s"
                 % (took, " ".join(sorted(os.listdir(snap))), size >> 20, disk >> 20, (out + out2)[-120:]))
        if not ok:
            return
        before = self.relay_stats("cable").get("b", {}).get("connects", 0)
        self.stop(ZONE)
        gap = int(env("SUSPEND_SECS", "20"))
        time.sleep(gap)
        t = time.time()
        self.boot(ZONE, restore=snap)
        a = self.wait_for(lambda: (lambda r: r if r.startswith("ready") else None)(self.agent(ZONE, 5)), 120, 1)
        self.row("snapshot.restore", "PASS" if a else "FAIL", "restored after %ds halted; guest agent %s in %.1fs" % (gap, a or "silent", time.time() - t))
        if not a:
            return
        rc, out = self.ssh(ZONE, "date +%s.%N")
        try:
            skew = float(out.strip()) - time.time()
            self.row("snapshot.clock", "PASS" if abs(skew) < 5 else "FAIL", "guest clock - host clock = %.1fs after %ds halted (clock_restore_mode=advance, the default)" % (skew, gap))
        except ValueError:
            self.row("snapshot.clock", "FAIL", "no date from the guest: %s" % out[-120:])
        rc, loss, avg = self.ping(10)
        after = self.relay_stats("cable").get("b", {}).get("connects", 0)
        self.row("snapshot.cable", "PASS" if loss == 0 else "FAIL", "ping %s after restore: %d%% loss; the relay saw %d new connection(s) from the zone end"
                 % (GW_LAN, loss, after - before))

    def step_halt(self):
        for vm in VMS:
            pr = self.procs.get(vm)
            if not pr or pr.poll() is not None:
                continue
            self.ssh(vm, "systemctl poweroff", timeout=30)
            try:
                pr.wait(int(env("HALT_TIMEOUT", "120")))
                self.row("halt.%s" % vm, "PASS", "poweroff in the guest; the VMM exited (%s)" % pr.returncode)
            except subprocess.TimeoutExpired:
                self.row("halt.%s" % vm, "FAIL", "the VMM still runs %ss after poweroff" % env("HALT_TIMEOUT", "120"))

    # ---- the run ------------------------------------------------------------------------------

    def collect(self):
        os.makedirs(self.res, exist_ok=True)
        for vm in VMS:
            for src, dst in ((self.p("vm", vm, "serial.log"), "serial-%s.log" % vm), (os.path.join(self.run_dir, vm + ".log"), "vmm-%s.log" % vm)):
                if os.path.exists(src):
                    shutil.copy(src, os.path.join(self.res, dst))
        for n in ("relay-wan.json", "relay-cable.json", "relay-wan.log", "relay-cable.log", "passt.log"):
            if os.path.exists(os.path.join(self.run_dir, n)):
                shutil.copy(os.path.join(self.run_dir, n), os.path.join(self.res, n))

    def run(self):
        signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
        os.makedirs(self.work, exist_ok=True)
        try:
            if self.prereq() and self.image() and self.disks() and self.services() and self.step_boot():
                steps = env("STEPS", "cable trim memory pause snapshot halt").replace(",", " ").split()
                for s in steps:
                    try:
                        getattr(self, "step_" + s)()
                    except Exception as e:   # one step's failure is a row, the others still run
                        self.row(s, "FAIL", "%s: %s" % (type(e).__name__, e))
                if env("KEEP", "0") == "1":
                    input("VMs up (ssh: see README). Enter to stop. ")
        finally:
            self.stop_all()
            self.collect()
        return self.summary()


def main():
    ap = argparse.ArgumentParser(description="spike/linux-host (Issue #39)")
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("run", "argv"):
        p = sub.add_parser(name)
        p.add_argument("--vmm", default=env("VMM", "ch"), choices=("ch", "qemu"))
        p.add_argument("--work", default=env("WORK", os.path.expanduser("~/sekimore-vm-spike/linux-host")))
        p.add_argument("--results", default=env("RESULTS", ""))
        if name == "argv":
            p.add_argument("--image", required=True)
            p.add_argument("--ch", default="cloud-hypervisor")
            p.add_argument("--qemu", default="qemu-system-aarch64")
            p.add_argument("vm", choices=VMS)
    a = ap.parse_args()
    k = Kit(a)
    if a.cmd == "argv":   # the command line alone (the tests parse it with the real binaries)
        k.img, k.ch, k.qemu = a.image, a.ch, a.qemu
        print(json.dumps(k.argv_ch(a.vm) if a.vmm == "ch" else k.argv_qemu(a.vm)))
        return 0
    return k.run()


if __name__ == "__main__":
    sys.exit(main())
