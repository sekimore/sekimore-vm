#!/usr/bin/env python3
"""Host side of the console spike (Issue #160): what a VM under vfkit does when its console goes
into a pipe that is read, not read, or has lost its reader; and what a console written without
end costs the host. macOS system python3, standard library only.

  console.py prep --vfkit V --work W           one EFI boot; the guest hands out kernel and initrd
  console.py run --vfkit V --work W --out ROWS the cases

vfkit gets the write end of a pipe(2) as logFilePath=/dev/fd/N. Whether the VM lives is read from
a heartbeat the guest writes to its second disk, so the console has no part in the answer.
"""
import argparse, json, os, resource, select, signal, subprocess, sys, threading, time

HEAD, DATA = 512 << 10, 1 << 20
FULL = 1 << 20


def vz_pids():
    o = subprocess.run(["pgrep", "-f", "com.apple.Virtualization.VirtualMachine"], capture_output=True, text=True)
    return {int(x) for x in o.stdout.split()}


def cpu(pids):
    """CPU seconds the processes have used."""
    t = 0.0
    for p in pids:
        o = subprocess.run(["ps", "-o", "time=", "-p", str(p)], capture_output=True, text=True).stdout.strip()
        if o:
            s = 0.0
            for part in o.replace("-", ":").split(":"):
                s = s * 60 + float(part)
            t += s
    return t


class Reader(threading.Thread):
    """Reads as fast as it comes and throws away; pause() stops reading, close() ends it."""

    def __init__(self, fd):
        super().__init__(daemon=True)
        self.fd, self.n, self.reads, self.eof, self.tail = fd, 0, 0, None, b""
        self.go = threading.Event()
        self.go.set()
        self.stop = False
        self.start()

    def run(self):
        buf = bytearray(FULL)
        while not self.stop:
            self.go.wait()
            r, _, _ = select.select([self.fd], [], [], 0.2)
            if not r or not self.go.is_set():
                continue
            n = os.readv(self.fd, [buf])
            if n == 0:
                self.eof = time.time()
                break
            self.n += n
            self.reads += 1
            self.tail = bytes(buf[max(0, n - 300):n])
        os.close(self.fd)

    def close(self):
        self.stop = True
        self.go.set()
        self.join(5)


class Vm:
    def __init__(self, a, name, boot, disks, log):
        self.name = name
        self.beat_file = os.path.join(a.work, "beat.raw")
        with open(self.beat_file, "r+b") as f:
            f.write(b"\0" * 4096)
        r, w = os.pipe()
        os.set_inheritable(w, True)
        argv = [a.vfkit, "--cpus", "2", "--memory", "2048", "--bootloader", boot]
        for d in disks:
            argv += ["--device", "virtio-blk,path=" + d]
        argv += ["--device", "virtio-rng", "--device", "virtio-serial,logFilePath=/dev/fd/%d" % w]
        before = vz_pids()
        self.t0 = time.time()
        self.p = subprocess.Popen(argv, pass_fds=[w], stdin=subprocess.DEVNULL, stdout=open(log, "ab"), stderr=subprocess.STDOUT)
        # for console.sh's trap, when this process is killed
        with open(os.path.join(a.work, "vfkit.pid"), "w") as f:
            f.write(str(self.p.pid))
        os.close(w)
        self.reader = Reader(r)
        time.sleep(2)
        self.vz = vz_pids() - before

    def beat(self):
        with open(self.beat_file, "rb") as f:
            try:
                return json.loads(f.read(4096).rstrip(b"\0") or b"{}")
            except ValueError:
                return {}

    def wait_beat(self, secs):
        end = time.time() + secs
        while time.time() < end and self.p.poll() is None:
            if self.beat().get("n", 0) >= 4:
                return True
            time.sleep(0.5)
        return False

    def beats(self, secs):
        """How many heartbeats came in `secs`, and the longest gap between two."""
        first = last = self.beat().get("n", 0)
        gap, t = 0.0, time.time()
        end = t + secs
        while time.time() < end:
            time.sleep(0.1)
            n = self.beat().get("n", last)
            if n != last:
                last, t = n, time.time()
            gap = max(gap, time.time() - t)
        return last - first, gap

    def term(self):
        """SIGTERM as the guard does it, SIGKILL after 20 s; how long it took."""
        t = time.time()
        self.p.send_signal(signal.SIGTERM)
        try:
            self.p.wait(20)
            how = "exit %s" % self.p.returncode
        except subprocess.TimeoutExpired:
            self.p.kill()
            self.p.wait()
            how = "SIGKILL after 20 s"
        return "%.1f s, %s" % (time.time() - t, how)

    def end(self):
        if self.p.poll() is None:
            self.p.kill()
            self.p.wait()
        self.reader.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["prep", "run"])
    ap.add_argument("--vfkit", required=True)
    ap.add_argument("--work", required=True)
    ap.add_argument("--out")
    a = ap.parse_args()
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda *_: sys.exit(143))  # through the finally: no VM stays
    w = lambda n: os.path.join(a.work, n)
    log = w("vfkit.log")
    disks = [w("disk.raw"), w("beat.raw")]
    if a.cmd == "prep":
        vm = Vm(a, "prep", "efi,variable-store=%s,create" % w("efi-vars"), disks + [w("seed.iso")], log)
        try:
            end = time.time() + 420
            h = {}
            while time.time() < end and vm.p.poll() is None and not h:
                time.sleep(1)
                with open(w("beat.raw"), "rb") as f:
                    f.seek(HEAD)
                    raw = f.read(4096).rstrip(b"\0")
                try:
                    h = json.loads(raw) if raw else {}
                except ValueError:
                    pass
            if not h:
                print("no kernel from the guest; vfkit %s; console: %r" % (vm.p.poll(), vm.reader.tail), file=sys.stderr)
                return 1
            vm.p.wait(90)  # the guest powers off
            with open(w("beat.raw"), "rb") as f:
                f.seek(DATA)
                open(w("kernel"), "wb").write(f.read(h["kernel"]))
                open(w("initrd"), "wb").write(f.read(h["initrd"]))
            json.dump(h, open(w("boot.json"), "w"))
            print("guest kernel %s, %d bytes, magic %s" % (h["release"], h["kernel"], h["magic"]))
        finally:
            vm.end()
        return 0

    rows = open(a.out, "a", buffering=1)

    def row(step, res, text):
        rows.write("| %s | %s | %s |\n" % (step, res, text))
        print(step, res, text, flush=True)

    h = json.load(open(w("boot.json")))
    for case in ("user", "kmsg", "user-full-term"):
        flood = case.split("-")[0]
        boot = "linux,kernel=%s,initrd=%s,cmdline=console=hvc0 root=PARTUUID=%s rw panic=-1 spike.flood=%s" % (
            w("kernel"), w("initrd"), h["partuuid"], flood)
        vm = Vm(a, case, boot, disks, log)
        try:
            if not vm.wait_beat(180):
                row(case + ".boot", "FAIL", "no heartbeat; vfkit %s; %r" % (vm.p.poll(), vm.reader.tail))
                continue
            row(case + ".boot", "PASS", "heartbeat after %.0f s; first console: %s; VM processes %d" % (
                time.time() - vm.t0, vm.beat().get("consoles"), len(vm.vz)))
            time.sleep(8)  # the flood starts 5 s after the heartbeat
            if case != "user-full-term":
                own = lambda: sum(resource.getrusage(resource.RUSAGE_SELF)[:2])
                n0, r0, c0, v0, o0, t = vm.reader.n, vm.reader.reads, cpu([vm.p.pid]), cpu(vm.vz), own(), time.time()
                b, gap = vm.beats(20)
                dt = time.time() - t
                n, r = vm.reader.n - n0, vm.reader.reads - r0
                row(case + ".read", "PASS" if b >= 30 else "FAIL",
                    "%d heartbeats in 20 s, longest gap %.1f s; %.1f MB/s, %d bytes a read; CPU: reader %.0f%% (with the measuring), vfkit %.0f%%, VM process %.0f%%" % (
                        b, gap, n / dt / 1e6, n // max(r, 1), 100 * (own() - o0) / dt,
                        100 * (cpu([vm.p.pid]) - c0) / dt, 100 * (cpu(vm.vz) - v0) / dt))
            vm.reader.go.clear()
            b, gap = vm.beats(20)
            row(case + ".unread", "INFO", "%d heartbeats in 20 s with nobody reading, longest gap %.1f s; vfkit %s" % (b, gap, "runs" if vm.p.poll() is None else "ended"))
            if case == "user-full-term":
                row(case + ".term", "INFO", "SIGTERM with the pipe full: " + vm.term())
                continue
            n0 = vm.reader.n
            vm.reader.go.set()
            b, gap = vm.beats(10)
            row(case + ".again", "PASS" if b >= 14 and vm.reader.n > n0 else "FAIL",
                "read again: %d heartbeats in 10 s, %d bytes" % (b, vm.reader.n - n0))
            vm.reader.close()
            v0, t = cpu(vm.vz), time.time()
            b, gap = vm.beats(20)
            row(case + ".gone", "INFO", "%d heartbeats in 20 s after the reader closed, longest gap %.1f s; vfkit %s; VM process CPU %.0f%%" % (
                b, gap, "runs" if vm.p.poll() is None else "ended with %s" % vm.p.returncode, 100 * (cpu(vm.vz) - v0) / (time.time() - t)))
            if vm.p.poll() is None:
                row(case + ".term", "INFO", "SIGTERM with the reader gone: " + vm.term())
        finally:
            vm.end()
        time.sleep(3)
    return 0


if __name__ == "__main__":
    sys.exit(main())
