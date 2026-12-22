#!/usr/bin/env python3
"""ONEVM=1 (Issue #29): the summary rows of the host-side measurements (onevm.sh).

Runs on the macOS system python3 (3.9), standard library only. Prints "step STATUS detail" lines.

  onevm.py bench --run sandbox=F --run trusted=F --base solo=F [--tolerance 1.25] [--fail 1.5]
      F: guest/onevm/bench.sh's output ("bench.<key> <seconds>" or "bench.<key> none <why>").
      One row per key: every run's seconds and its ratio to the base (a container alone in its
      own VM, on that VM's disk); then onevm.bench.same: PASS when every ratio is within
      --tolerance, FAIL when one is above --fail, else INFO. npm-install (over the network) is
      shown but not judged.
  onevm.py mem --zone FP --solo FP [--zone-used MIB] [--solo-used MIB] [--zone-rss MIB] [--solo-rss MIB]
      FP: what run.sh's footprint_of printed for that VM's VirtualMachine process. Compares one
      zone VM (two containers) with two VMs of one container each (twice the solo VM).
"""

import argparse
import re
import sys

KEYS = ["create", "git-status", "wt-add", "npm-install", "npm-ci", "build"]
WHAT = {
    "create": "write the bench repository's files, git add and commit",
    "git-status": "git status (warm, median of 15)",
    "wt-add": "git worktree add (median of 3)",
    "npm-install": "npm install over the network (one run, not judged)",
    "npm-ci": "npm ci --offline from the cache (median of 3)",
    "build": "tsc -p . (median of 3)",
}
NOT_JUDGED = {"npm-install"}
# footprint: "Footprint: 1463 MB", "Physical footprint: 1.4G", "top MEM 1463M"
FP_RE = re.compile(r"footprint:\s*([0-9.]+)\s*([KMGT]?)i?B?", re.I)
TOP_RE = re.compile(r"top MEM\s*([0-9.]+)\s*([KMGT]?)", re.I)
UNIT = {"": 1 / (1 << 20), "K": 1 / 1024, "M": 1, "G": 1024, "T": 1 << 20}


def parse_bench(path):
    """{key: seconds or 'none: why'}"""
    out = {}
    try:
        with open(path) as f:
            lines = f.read().splitlines()
    except OSError as e:
        return {"_error": str(e)}
    for line in lines:
        parts = line.split(None, 2)
        if len(parts) < 2 or not parts[0].startswith("bench."):
            continue
        key = parts[0][len("bench."):]
        if parts[1] == "none":
            out[key] = "none: " + (parts[2] if len(parts) > 2 else "")
            continue
        try:
            out[key] = float(parts[1])
        except ValueError:
            out[key] = "none: " + line
    return out


def fmt(v):
    return "%.2fs" % v if isinstance(v, float) else "not measured (%s)" % v[len("none: "):].strip()


def bench(args):
    runs = [r.split("=", 1) for r in args.run]
    base_name, base_path = args.base.split("=", 1)
    base = parse_bench(base_path)
    data = [(name, parse_bench(path)) for name, path in runs]
    rows = []
    slow, bad, missing = [], [], []
    for key in KEYS:
        b = base.get(key)
        parts = []
        for name, d in data:
            v = d.get(key)
            if v is None:
                parts.append("%s no result" % name)
                if key not in NOT_JUDGED:
                    missing.append("%s %s" % (name, key))
                continue
            p = "%s %s" % (name, fmt(v))
            if isinstance(v, float) and isinstance(b, float) and b > 0:
                ratio = v / b
                p += " (x%.2f)" % ratio
                if key not in NOT_JUDGED:
                    if ratio > args.fail:
                        bad.append("%s %s x%.2f" % (name, key, ratio))
                    elif ratio > args.tolerance:
                        slow.append("%s %s x%.2f" % (name, key, ratio))
            elif key not in NOT_JUDGED:
                missing.append("%s %s" % (name, key))
            parts.append(p)
        bdesc = "%s %s" % (base_name, fmt(b)) if b is not None else "%s no result" % base_name
        rows.append(("onevm.bench.%s" % key, "INFO", "%s: %s; %s (one container in its own VM)" % (
            WHAT[key], ", ".join(parts), bdesc)))
    # every git status run and each container's memory after its bench, to tell noise from a cause
    detail = []
    for name, path in runs + [(base_name, base_path)]:
        extra = {}
        try:
            with open(path) as f:
                for line in f:
                    k, _, v = line.strip().partition(" ")
                    if k in ("bench.git-status.runs", "bench.cgroup"):
                        extra[k] = v.strip()
        except OSError:
            continue
        if extra:
            detail.append("%s: runs %s; %s" % (name, extra.get("bench.git-status.runs", "?"), extra.get("bench.cgroup", "?")))
    if detail:
        rows.append(("onevm.bench.git-status.detail", "INFO", " | ".join(detail)))
    if bad:
        rows.append(("onevm.bench.same", "FAIL", "slower than one container on its VM's disk by more than x%.2f: %s" % (
            args.fail, ", ".join(bad + slow))))
    elif slow or missing:
        d = []
        if slow:
            d.append("above x%.2f: %s" % (args.tolerance, ", ".join(slow)))
        if missing:
            d.append("not compared: %s" % ", ".join(missing))
        rows.append(("onevm.bench.same", "INFO", "; ".join(d)))
    else:
        rows.append(("onevm.bench.same", "PASS", "every disk-bound step within x%.2f of one container on its VM's disk" % args.tolerance))
    return rows


def footprint_mb(s):
    if not s:
        return None
    m = FP_RE.search(s) or TOP_RE.search(s)
    if not m:
        return None
    return float(m.group(1)) * UNIT[m.group(2).upper()]


def mem(args):
    z = footprint_mb(args.zone)
    o = footprint_mb(args.solo)
    rows = []
    if z is None or o is None:
        rows.append(("onevm.mem.compare", "INFO", "not measured: footprint zone '%s', solo '%s'" % (args.zone, args.solo)))
    else:
        rows.append(("onevm.mem.compare", "INFO",
                     "footprint: one zone VM with two containers %.0f MB vs two VMs of one container ~ 2 x %.0f = %.0f MB: "
                     "%.0f MB (%.0f%%) less" % (z, o, 2 * o, 2 * o - z, 100 * (2 * o - z) / (2 * o) if o else 0)))
    if args.zone_rss is not None and args.solo_rss is not None:
        rows.append(("onevm.mem.compare.rss", "INFO", "RSS: zone VM %d MiB vs 2 x %d = %d MiB" % (
            args.zone_rss, args.solo_rss, 2 * args.solo_rss)))
    if args.zone_used is not None and args.solo_used is not None:
        rows.append(("onevm.mem.compare.guest", "INFO", "used in the guest (free): zone VM %d MiB vs 2 x %d = %d MiB" % (
            args.zone_used, args.solo_used, 2 * args.solo_used)))
    return rows


def main(argv=None):
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    b = sub.add_parser("bench")
    b.add_argument("--run", action="append", required=True)
    b.add_argument("--base", required=True)
    b.add_argument("--tolerance", type=float, default=1.25)
    b.add_argument("--fail", type=float, default=1.5)
    m = sub.add_parser("mem")
    m.add_argument("--zone", default="")
    m.add_argument("--solo", default="")
    for a in ("--zone-used", "--solo-used", "--zone-rss", "--solo-rss"):
        m.add_argument(a, type=int)
    args = ap.parse_args(argv)
    if args.cmd == "bench":
        rows = bench(args)
    elif args.cmd == "mem":
        rows = mem(args)
    else:
        ap.print_help()
        return 2
    for step, st, detail in rows:
        print("%s %s %s" % (step, st, detail))
    return 0


if __name__ == "__main__":
    sys.exit(main())
