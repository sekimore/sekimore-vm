#!/usr/bin/env python3
"""`sekimore-vm records <project>` (Issue #40): read a project's record logs from the gw VM.

One line per record, oldest first:  <MM-DD HH:MM:SS> <source> <message>
  sources: vm (the zone VM's journal), agent (guest agent), incus (container lifecycle),
           sandbox / trusted (the gateway's records for that container's wire)
  -- 3 records missing (vm)          the sender's numbering jumped: records were lost
  -- older records rotated out (vm)  the cap removed old records (not a loss)
Text from the zone is shown without control characters, so it cannot drive the terminal.

  python3 records.py --gw SOCK <project> [--only SOURCE] [--since 30m] [-n N] [--instance N | --instances] [-f]
"""
import argparse
import json
import re
import socket
import sys
import time

CTRL = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)?|\x1b.|[\x00-\x08\x0b-\x1f\x7f-\x9f]")


def clean(s):
    return CTRL.sub("", str(s)).replace("\n", " ").replace("\t", " ")


def request(gw, obj):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(gw)
    s.sendall((json.dumps(obj) + "\n").encode())
    out = []
    for line in s.makefile("rb"):
        m = json.loads(line)
        if m.get("end"):
            break
        out.append(m)
    s.close()
    return out


def source(stream):
    if stream.startswith("net."):
        return stream.split(".")[1]
    return {"journal": "vm"}.get(stream, stream)


def message(r):
    d = r.get("data") or {}
    s = r["stream"]
    if not isinstance(d, dict):
        return json.dumps(d)
    if "truncated" in d:
        return d["truncated"] + " [cut]"
    if s == "journal":
        who = d.get("SYSLOG_IDENTIFIER") or d.get("_COMM") or ""
        return ("%s: %s" % (who, d.get("MESSAGE", ""))) if who else str(d.get("MESSAGE", ""))
    if s == "incus":
        md = d.get("metadata") or {}
        return "%s %s" % (md.get("action", d.get("type", "")), (md.get("source") or "").rsplit("/", 1)[-1])
    if s == "agent":
        return d.get("msg") or json.dumps(d)
    if s.endswith(".audit"):
        rest = " ".join("%s=%s" % (k, v) for k, v in d.items() if k not in ("ts", "event", "via", "actor"))
        return ("%s %s" % (d.get("event", ""), rest)).strip()
    line = d.get("line", json.dumps(d))
    if s.endswith(".squid"):
        # squid's native format: time elapsed client result/code bytes method url ...
        f = line.split()
        return "%s %s %s" % (f[5], f[6], f[3]) if len(f) >= 7 else line
    if s.endswith(".firewall"):
        # ulogd's LOGEMU line: ... [FIREWALL-BLOCK] IN=.. SRC=.. DST=.. PROTO=.. DPT=..
        kv = dict(w.split("=", 1) for w in line.split() if "=" in w)
        if "DST" in kv:
            return "blocked %s %s:%s" % (kv.get("PROTO", "?"), kv["DST"], kv.get("DPT", "-"))
    return line


def fmt(r):
    src = source(r["stream"])
    if "gap" in r:
        n = r["gap"]["to"] - r["gap"]["from"] + 1
        return "-- %d record%s missing (%s)" % (n, "" if n == 1 else "s", src)
    if r.get("rotated"):
        return "-- older records rotated out (%s)" % src
    t = time.strftime("%m-%d %H:%M:%S", time.localtime(r.get("ts") or r["rts"]))
    return clean("%s %-7s %s" % (t, src, message(r)))


def since_arg(v):
    m = re.match(r"^(\d+)([smhd])$", v)
    if not m:
        raise argparse.ArgumentTypeError("like 30m, 2h, 7d")
    return time.time() - int(m.group(1)) * {"s": 1, "m": 60, "h": 3600, "d": 86400}[m.group(2)]


def main(argv=None, out=sys.stdout):
    ap = argparse.ArgumentParser(prog="sekimore-vm records")
    ap.add_argument("--gw", required=True)
    ap.add_argument("project")
    ap.add_argument("--only", choices=["vm", "agent", "incus", "sandbox", "trusted"])
    ap.add_argument("--since", type=since_arg)
    ap.add_argument("-n", type=int)
    ap.add_argument("--instance", type=int, help="1 = the first instance of this name; default the latest")
    ap.add_argument("--instances", action="store_true")
    ap.add_argument("-f", "--follow", action="store_true")
    a = ap.parse_args(argv)
    try:
        zones = request(a.gw, {"op": "zones", "project": a.project})[0]["zones"]
    except OSError:
        print("sekimore-vm: the gw VM is not running", file=sys.stderr)
        return 1
    if not zones:
        print("sekimore-vm: no records for %s" % a.project, file=sys.stderr)
        return 1
    if a.instances:
        for i, z in enumerate(zones, 1):
            end = time.strftime("%m-%d %H:%M", time.localtime(z["destroyed"])) + " destroyed" if z["destroyed"] else "now"
            print("%d %s - %s" % (i, time.strftime("%m-%d %H:%M", time.localtime(z["created"])), end), file=out)
        return 0
    zone = zones[(a.instance or len(zones)) - 1]["zone"]
    last = a.since
    first = True
    while True:
        recs = request(a.gw, {"op": "read", "zone": zone, "since": last})
        recs = [r for r in recs if a.only is None or source(r["stream"]) == a.only]
        if not first:
            recs = [r for r in recs if not r.get("rotated")]
        if first and a.n:
            recs = recs[-a.n:]
        for r in recs:
            print(fmt(r), file=out)
            last = max(last or 0, r["rts"] + 1e-6)
        out.flush()
        if not a.follow:
            return 0
        first = False
        time.sleep(1)


if __name__ == "__main__":
    sys.exit(main())
