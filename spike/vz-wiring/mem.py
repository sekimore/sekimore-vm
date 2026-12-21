#!/usr/bin/env python3
"""MEM=1 (Issue #8), on the Mac: samples what each VM costs the host and turns the samples into
summary rows. macOS system python3 (3.9), standard library only.

  mem.py sample --work W --out TSV [--interval S]
      Every S seconds, for each VM whose VirtualMachine process the launcher recorded
      (run/<vm>.xpc): RSS (ps) and physical footprint (footprint, else vmmap --summary). The
      phase is the text in run/mem-phase; a VM's first sample after "SPIKE <vm>.boot" on its
      serial console is labelled "boot". One line per VM and tick:
      time, vm, phase, RSS MiB, footprint MB (as the tool prints it; empty when unknown).
      Stops on SIGTERM or when run/mem-stop exists.
  mem.py row --tsv TSV --vm VM --phase P       the detail for row mem.<vm>.<phase>
  mem.py peak --tsv TSV --vm VM --phase P      the largest footprint and RSS in that phase
  mem.py change --tsv TSV --from P --to Q      per VM: footprint and RSS at the end of Q minus
                                               at the end of P
"""

import argparse
import os
import re
import signal
import subprocess
import sys
import time

FP_RE = re.compile(r"footprint:\s*([0-9.]+)\s*([KMGT]?)i?B", re.I)
VMMAP_RE = re.compile(r"^Physical footprint:\s*([0-9.]+)\s*([KMGT]?)", re.I | re.M)
UNIT_MB = {"": 1.0 / (1 << 20), "K": 1.0 / 1024, "M": 1.0, "G": 1024.0, "T": 1024.0 * 1024}
# a phase counts as settled once every later sample is within this of its last one
SETTLE_FRAC = 0.05
SETTLE_MIN_MB = 32


def run(argv, timeout=20):
    try:
        p = subprocess.run(argv, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
        return p.returncode, p.stdout.decode("utf-8", "replace")
    except (OSError, subprocess.TimeoutExpired) as e:
        return -1, str(e)


def rss_mib(pid):
    rc, out = run(["ps", "-o", "rss=", "-p", str(pid)])
    out = out.strip()
    return int(out) // 1024 if rc == 0 and out.isdigit() else None


class Footprint:
    """footprint's argument form is not known for sure (run.sh's footprint_of tries the same
    three): the first one that prints a footprint is kept."""

    def __init__(self):
        self.form = None

    def __call__(self, pid):
        forms = [self.form] if self.form is not None else [["--pid"], ["-p"], []]
        for f in forms:
            rc, out = run(["footprint"] + f + [str(pid)])
            m = FP_RE.search(out)
            if m:
                self.form = f
                return float(m.group(1)) * UNIT_MB[m.group(2).upper()]
        rc, out = run(["vmmap", "--summary", str(pid)], timeout=60)
        m = VMMAP_RE.search(out)
        if m:
            return float(m.group(1)) * UNIT_MB[m.group(2).upper()]
        return None


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False


def read(path, default=""):
    try:
        with open(path, "rb") as f:
            return f.read().decode("utf-8", "replace")
    except OSError:
        return default


def sample(args):
    run_dir = os.path.join(args.work, "run")
    stop = []
    signal.signal(signal.SIGTERM, lambda *_: stop.append(1))
    fp = Footprint()
    booted = set()
    with open(args.out, "a") as out:
        while not stop and not os.path.exists(os.path.join(run_dir, "mem-stop")):
            t0 = time.time()
            phase = read(os.path.join(run_dir, "mem-phase"), "setup").strip() or "setup"
            for name in sorted(os.listdir(run_dir)):
                if not name.endswith(".xpc"):
                    continue
                vm = name[:-4]
                try:
                    pid = int(read(os.path.join(run_dir, name)).split()[0])
                except (ValueError, IndexError):
                    continue
                if not alive(pid):
                    continue
                ph = phase
                if vm not in booted and ("SPIKE %s.boot" % vm) in read(os.path.join(args.work, "vm", vm, "serial.log")):
                    booted.add(vm)
                    ph = "boot"
                r = rss_mib(pid)
                f = fp(pid)
                out.write("%.1f\t%s\t%s\t%s\t%s\n" % (time.time(), vm, ph, "" if r is None else r,
                                                      "" if f is None else "%.0f" % f))
                out.flush()
            time.sleep(max(0.5, args.interval - (time.time() - t0)))


def load(tsv):
    rows = []
    for line in read(tsv).splitlines():
        p = line.split("\t")
        if len(p) != 5:
            continue
        try:
            t = float(p[0])
        except ValueError:
            continue
        rss = int(p[3]) if p[3].isdigit() else None
        f = float(p[4]) if re.match(r"^[0-9.]+$", p[4]) else None
        rows.append((t, p[1], p[2], rss, f))
    return rows


def phase_rows(rows, vm, phase):
    return [r for r in rows if r[1] == vm and r[2] == phase]


def mb(v):
    return "?" if v is None else "%.0f" % v


def row(args):
    s = phase_rows(load(args.tsv), args.vm, args.phase)
    if not s:
        print("no samples (no VirtualMachine process recorded for %s, or the phase was cut short)" % args.vm)
        return
    last = s[-1]
    d = "RSS %s MiB, footprint %s MB" % (mb(last[3]), mb(last[4]))
    if len(s) == 1:
        print(d)
        return
    fps = [x for x in s if x[4] is not None]
    if fps:
        final = fps[-1][4]
        tol = max(SETTLE_MIN_MB, SETTLE_FRAC * final)
        settled = fps[-1][0]
        for x in reversed(fps):
            if abs(x[4] - final) > tol:
                break
            settled = x[0]
        d += " at the end; footprint %s..%s MB over %ds (%d samples), within %d MB of the end after %ds" % (
            mb(min(x[4] for x in fps)), mb(max(x[4] for x in fps)), s[-1][0] - s[0][0], len(s), tol,
            settled - s[0][0])
    print(d)


def peak(args):
    s = phase_rows(load(args.tsv), args.vm, args.phase)
    fps = [x[4] for x in s if x[4] is not None]
    rss = [x[3] for x in s if x[3] is not None]
    if not s:
        print("no samples")
        return
    print("peak footprint %s MB, peak RSS %s MiB over %ds (%d samples)" % (
        mb(max(fps) if fps else None), mb(max(rss) if rss else None), s[-1][0] - s[0][0], len(s)))


def change(args):
    rows = load(args.tsv)
    out = []
    for vm in sorted(set(r[1] for r in rows)):
        a = phase_rows(rows, vm, args.frm)
        b = phase_rows(rows, vm, args.to)
        if not a or not b:
            continue
        fa, fb = a[-1][4], b[-1][4]
        ra, rb = a[-1][3], b[-1][3]
        df = "?" if fa is None or fb is None else "%+.0f" % (fb - fa)
        dr = "?" if ra is None or rb is None else "%+d" % (rb - ra)
        out.append("%s footprint %s MB (to %s), RSS %s MiB" % (vm, df, mb(fb), dr))
    print("; ".join(out) if out else "no samples in both phases")


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    s = sub.add_parser("sample")
    s.add_argument("--work", required=True)
    s.add_argument("--out", required=True)
    s.add_argument("--interval", type=float, default=5.0)
    for name in ("row", "peak"):
        r = sub.add_parser(name)
        r.add_argument("--tsv", required=True)
        r.add_argument("--vm", required=True)
        r.add_argument("--phase", required=True)
    c = sub.add_parser("change")
    c.add_argument("--tsv", required=True)
    c.add_argument("--from", dest="frm", required=True)
    c.add_argument("--to", required=True)
    args = ap.parse_args()
    if args.cmd == "sample":
        sample(args)
    elif args.cmd == "row":
        row(args)
    elif args.cmd == "peak":
        peak(args)
    elif args.cmd == "change":
        change(args)
    else:
        ap.print_help()
        sys.exit(2)


if __name__ == "__main__":
    main()
