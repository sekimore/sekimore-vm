#!/usr/bin/env python3
"""The record store in the gw VM (Issue #40): append-only, capped, kept after a project is destroyed.

Who writes:
- zone VMs, through the host: the host opens one connection per zone VM and sends
  {"hello": {"zone": <instance id>, "project": <name>}} first. The zone is fixed by that line, never by
  what the zone VM sends after it. The listener only accepts the host (a vsock listener in the
  gw VM checks the peer is CID 2; here a Unix socket that only the host's stand-in can see).
- the gw VM itself: the gateway's network records (audit.jsonl, squid's access.log, ulogd's
  firewall.log) of each wire, through Store.append in the same process (`recordd.py serve --tail`).

What the zone VM may send: lines {"stream", "epoch", "seq", "ts", "data"} for its own streams
(journal, agent, incus). Each is acked {"ack": {...}} once it is on disk.
There is no delete, truncate or rewrite: only rotation (caps) removes records, oldest first.

Layout:  <root>/zones/<zone>/meta.json
         <root>/zones/<zone>/<stream>/<00000001>.jsonl     segments, the last one open
Each stored line: {"rseq", "rts", "stream", "epoch", "seq", "ts", "data"} or a gap marker
{"rseq", "rts", "stream", "gap": {"epoch", "from", "to"}} written when the sender's seq jumps.

  python3 recordd.py serve --root DIR --sock PATH [--tail SPEC ...]
"""
import argparse
import json
import os
import re
import socket
import sys
import threading
import time

ZONE_STREAMS = ("journal", "agent", "incus")
NET_STREAM = re.compile(r"^net\.[a-z0-9-]+\.(audit|squid|firewall)$")
ZONE_ID = re.compile(r"^[a-z0-9][a-z0-9-]{0,62}$")
MAX_LINE = 64 * 1024          # a longer line from a zone VM is refused, the connection dropped
MAX_DATA = 16 * 1024          # a record's data is cut to this (JSON-encoded) size


class Caps:
    def __init__(self, segment=1 << 20, stream=8 << 20, total=512 << 20):
        self.segment = segment    # bytes before a segment is closed
        self.stream = stream      # bytes kept per (zone, stream)
        self.total = total        # bytes kept in the whole store


def _now():
    return time.time()


class _Stream:
    """One (zone, stream): its segments, size, the receiver's seq and the sender's last (epoch, seq)."""

    def __init__(self, path):
        self.path = path
        os.makedirs(path, exist_ok=True)
        self.segs = sorted(n for n in os.listdir(path) if n.endswith(".jsonl"))
        self.sizes = {n: os.path.getsize(os.path.join(path, n)) for n in self.segs}
        self.rseq = 0
        self.last = {}            # epoch -> last seq stored
        self.fh = None
        # recover from the last segments: rseq and each epoch's last seq
        for n in self.segs:
            with open(os.path.join(path, n), "rb") as f:
                for line in f:
                    try:
                        r = json.loads(line)
                    except ValueError:
                        continue      # a torn last line after a crash: skipped
                    self.rseq = max(self.rseq, r.get("rseq", 0))
                    if r.get("seq") is not None:
                        self.last[r["epoch"]] = max(self.last.get(r["epoch"], 0), r["seq"])
                    elif "gap" in r:
                        g = r["gap"]
                        self.last[g["epoch"]] = max(self.last.get(g["epoch"], 0), g["to"])

    def size(self):
        return sum(self.sizes.values())

    def _open(self, caps):
        if self.segs and self.sizes[self.segs[-1]] < caps.segment:
            name = self.segs[-1]
        else:
            nxt = int(self.segs[-1].split(".")[0]) + 1 if self.segs else 1
            name = "%08d.jsonl" % nxt
            self.segs.append(name)
            self.sizes[name] = 0
            if self.fh:
                self.fh.close()
                self.fh = None
        if self.fh is None or self.fh.name != os.path.join(self.path, name):
            if self.fh:
                self.fh.close()
            # O_APPEND: a write lands at the end whatever the offset
            self.fh = open(os.path.join(self.path, name), "ab")
        return name

    def write(self, rec, caps):
        self.rseq += 1
        rec["rseq"] = self.rseq
        line = (json.dumps(rec, separators=(",", ":"), ensure_ascii=False) + "\n").encode()
        name = self._open(caps)
        self.fh.write(line)
        self.fh.flush()
        os.fsync(self.fh.fileno())
        self.sizes[name] += len(line)

    def drop_oldest(self):
        """Remove the oldest closed segment; never the open one. Returns bytes freed."""
        if len(self.segs) < 2:
            return 0
        name = self.segs.pop(0)
        freed = self.sizes.pop(name)
        os.unlink(os.path.join(self.path, name))
        return freed


class Store:
    def __init__(self, root, caps=None):
        self.root = root
        self.caps = caps or Caps()
        self.mu = threading.Lock()
        self.streams = {}
        os.makedirs(os.path.join(root, "zones"), exist_ok=True)
        for z in os.listdir(os.path.join(root, "zones")):
            zd = os.path.join(root, "zones", z)
            for s in os.listdir(zd):
                if os.path.isdir(os.path.join(zd, s)):
                    self.streams[(z, s)] = _Stream(os.path.join(zd, s))

    # ---- zones -------------------------------------------------------------------------------
    def _meta_path(self, zone):
        return os.path.join(self.root, "zones", zone, "meta.json")

    def meta(self, zone):
        try:
            with open(self._meta_path(zone)) as f:
                return json.load(f)
        except (OSError, ValueError):
            return None

    def _write_meta(self, zone, m):
        p = self._meta_path(zone)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p + ".tmp", "w") as f:
            json.dump(m, f)
            f.flush()
            os.fsync(f.fileno())
        os.replace(p + ".tmp", p)

    def register(self, zone, project):
        if not ZONE_ID.match(zone) or not ZONE_ID.match(project):
            raise ValueError("bad zone or project name")
        with self.mu:
            m = self.meta(zone)
            if m is None:
                self._write_meta(zone, {"project": project, "created": _now(), "destroyed": None})
            elif m["project"] != project:
                raise ValueError("zone %s belongs to project %s" % (zone, m["project"]))

    def destroyed(self, zone):
        """The project was destroyed: keep its records, mark them first in line for the total cap."""
        with self.mu:
            m = self.meta(zone)
            if m and not m["destroyed"]:
                m["destroyed"] = _now()
                self._write_meta(zone, m)

    def zones(self, project=None):
        out = []
        for z in sorted(os.listdir(os.path.join(self.root, "zones"))):
            m = self.meta(z)
            if m and (project is None or m["project"] == project):
                out.append(dict(m, zone=z))
        return sorted(out, key=lambda m: m["created"])

    # ---- writes ------------------------------------------------------------------------------
    def append(self, zone, stream, epoch, seq, ts, data):
        """Store one record. Returns "stored", "duplicate" (seq at or below the epoch's last) or
        "gap+stored" (seq jumped: a gap marker is stored first)."""
        with self.mu:
            st = self.streams.get((zone, stream))
            if st is None:
                st = self.streams[(zone, stream)] = _Stream(os.path.join(self.root, "zones", zone, stream))
            rts = _now()
            result = "stored"
            if seq is not None:
                last = st.last.get(epoch, 0)
                if seq <= last:
                    return "duplicate"
                if seq > last + 1:
                    st.write({"rts": rts, "stream": stream, "gap": {"epoch": epoch, "from": last + 1, "to": seq - 1}}, self.caps)
                    result = "gap+stored"
                st.last[epoch] = seq
            st.write({"rts": rts, "stream": stream, "epoch": epoch, "seq": seq, "ts": ts, "data": data}, self.caps)
            self._enforce(zone, stream)
            return result

    def _enforce(self, zone, stream):
        st = self.streams[(zone, stream)]
        while st.size() > self.caps.stream and st.drop_oldest():
            pass
        total = sum(s.size() for s in self.streams.values())
        while total > self.caps.total:
            victim = self._oldest_closed()
            if victim is None:
                break
            total -= victim.drop_oldest()

    def _oldest_closed(self):
        """The stream whose oldest closed segment goes next: destroyed zones first, then by age."""
        best, key = None, None
        for (z, _), st in self.streams.items():
            if len(st.segs) < 2:
                continue
            m = self.meta(z) or {}
            k = (0 if m.get("destroyed") else 1, os.path.getmtime(os.path.join(st.path, st.segs[0])))
            if key is None or k < key:
                best, key = st, k
        return best

    # ---- reads -------------------------------------------------------------------------------
    def read(self, zone, streams=None, since=None):
        """All kept records of a zone, merged by receive time. A stream whose first kept record is
        not its first ever yields {"rotated": stream} first (old records rotated out, not lost)."""
        out = []
        with self.mu:
            items = [(s, st) for (z, s), st in self.streams.items() if z == zone and (not streams or s in streams)]
            for s, st in items:
                first = True
                for n in list(st.segs):
                    with open(os.path.join(st.path, n), "rb") as f:
                        for line in f:
                            try:
                                r = json.loads(line)
                            except ValueError:
                                continue
                            if first and r.get("rseq", 1) > 1 and (since is None or since < r["rts"]):
                                out.append({"rts": r["rts"] - 1e-6, "stream": s, "rotated": True})
                            first = False
                            if since is None or r["rts"] >= since:
                                out.append(r)
        out.sort(key=lambda r: (r["rts"], r.get("rseq", 0)))
        return out


# ---- the zone connection protocol -----------------------------------------------------------
def _valid_zone_record(r):
    if not isinstance(r, dict) or r.get("stream") not in ZONE_STREAMS:
        return "unknown stream"
    if not isinstance(r.get("epoch"), str) or not re.match(r"^[A-Za-z0-9-]{1,64}$", r["epoch"]):
        return "bad epoch"
    if not isinstance(r.get("seq"), int) or isinstance(r.get("seq"), bool) or r["seq"] < 1:
        return "bad seq"
    if not isinstance(r.get("ts"), (int, float)) or isinstance(r.get("ts"), bool):
        return "bad ts"
    return None


def _clip(data):
    enc = json.dumps(data, ensure_ascii=False)
    if len(enc.encode()) <= MAX_DATA:
        return data
    return {"truncated": enc.encode()[:MAX_DATA].decode("utf-8", "ignore"), "bytes": len(enc.encode())}


def _reply(conn, obj):
    conn.sendall((json.dumps(obj) + "\n").encode())


def serve_conn(store, conn):
    """One connection from the host: a zone's record stream (hello first), or a request."""
    f = conn.makefile("rb")
    try:
        first = f.readline(MAX_LINE + 1)
        try:
            head = json.loads(first)
        except ValueError:
            _reply(conn, {"error": "bad first line"})
            return
        if "hello" in head:
            h = head["hello"]
            try:
                store.register(h["zone"], h["project"])
            except (KeyError, TypeError, ValueError) as e:
                _reply(conn, {"error": str(e)})
                return
            zone = h["zone"]
            while True:
                line = f.readline(MAX_LINE + 1)
                if not line:
                    return
                if len(line) > MAX_LINE:
                    _reply(conn, {"error": "line too long"})
                    return
                try:
                    r = json.loads(line)
                except ValueError:
                    _reply(conn, {"error": "not json"})
                    continue
                why = _valid_zone_record(r)
                if why:
                    # an op ("delete", "hello", ...) or a forged stream lands here: refused, not stored
                    _reply(conn, {"error": why})
                    continue
                res = store.append(zone, r["stream"], r["epoch"], r["seq"], r["ts"], _clip(r.get("data")))
                _reply(conn, {"ack": {"stream": r["stream"], "epoch": r["epoch"], "seq": r["seq"]}, "result": res})
        op = head.get("op")
        if op in ("destroyed", "read") and not ZONE_ID.match(str(head.get("zone", ""))):
            _reply(conn, {"error": "bad zone"})
        elif op == "zones":
            _reply(conn, {"zones": store.zones(head.get("project"))})
        elif op == "destroyed":
            store.destroyed(head["zone"])
            _reply(conn, {"ok": True})
        elif op == "read":
            for r in store.read(head["zone"], head.get("streams"), head.get("since")):
                _reply(conn, r)
            _reply(conn, {"end": True})
        else:
            _reply(conn, {"error": "unknown op"})
    except (BrokenPipeError, ConnectionResetError):
        pass
    finally:
        f.close()
        conn.close()


# ---- the gateway's network records ------------------------------------------------------------
class Tail:
    """Follows one gateway file (audit.jsonl, access.log, firewall.log) of one wire into the store.
    Survives rotation (a new inode is read from its start). The position is saved after each poll,
    so a restart of recordd skips nothing; a crash in the middle of a poll repeats that poll's lines.
    Lines written to the old file after the last poll and before its rotation are not read."""

    def __init__(self, store, zone, stream, path):
        if not NET_STREAM.match(stream):
            raise ValueError("bad net stream " + stream)
        self.store, self.zone, self.stream, self.path = store, zone, stream, path
        self.pos_file = os.path.join(store.root, "zones", zone, stream + ".pos")
        self.ino, self.off = None, 0
        try:
            with open(self.pos_file) as f:
                self.ino, self.off = json.load(f)
        except (OSError, ValueError):
            pass

    def poll(self):
        try:
            st = os.stat(self.path)
        except OSError:
            return 0
        if st.st_ino != self.ino or st.st_size < self.off:
            self.ino, self.off = st.st_ino, 0       # rotated or truncated: from the start
        n = 0
        with open(self.path, "rb") as f:
            f.seek(self.off)
            while True:
                line = f.readline()
                if not line.endswith(b"\n"):
                    break                            # a half-written line: next poll
                self.off += len(line)
                text = line.decode("utf-8", "replace").rstrip("\n")
                if self.stream.endswith(".audit"):
                    try:
                        data = json.loads(text)
                    except ValueError:
                        data = {"line": text}
                else:
                    data = {"line": text}
                self.store.append(self.zone, self.stream, "gw", None, _now(), _clip(data))
                n += 1
        os.makedirs(os.path.dirname(self.pos_file), exist_ok=True)
        with open(self.pos_file + ".tmp", "w") as f:
            json.dump([self.ino, self.off], f)
        os.replace(self.pos_file + ".tmp", self.pos_file)
        return n


def main(argv=None):
    ap = argparse.ArgumentParser(prog="recordd.py")
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("serve")
    s.add_argument("--root", required=True)
    s.add_argument("--sock", required=True)
    s.add_argument("--segment", type=int, default=1 << 20)
    s.add_argument("--stream-cap", type=int, default=8 << 20)
    s.add_argument("--total-cap", type=int, default=512 << 20)
    s.add_argument("--tail", action="append", default=[],
                   help="ZONE:PROJECT:STREAM:PATH, e.g. z1:shop:net.sandbox.audit:/gw/a/relay/audit.jsonl")
    a = ap.parse_args(argv)
    store = Store(a.root, Caps(a.segment, a.stream_cap, a.total_cap))
    tails = []
    for spec in a.tail:
        zone, project, stream, path = spec.split(":", 3)
        store.register(zone, project)
        tails.append(Tail(store, zone, stream, path))
    if tails:
        def loop():
            while True:
                for t in tails:
                    t.poll()
                time.sleep(0.5)
        threading.Thread(target=loop, daemon=True).start()
    if os.path.exists(a.sock):
        os.unlink(a.sock)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(a.sock)
    os.chmod(a.sock, 0o600)
    srv.listen(16)
    print("recordd: listening on %s" % a.sock, file=sys.stderr, flush=True)
    while True:
        c, _ = srv.accept()
        threading.Thread(target=serve_conn, args=(store, c), daemon=True).start()


if __name__ == "__main__":
    sys.exit(main())
