#!/usr/bin/env python3
"""The guest agent's record shipper (Issue #40), in the zone VM, outside the containers.

Reads the zone VM's record sources, numbers each record and sends it to the host over vsock (here
a Unix socket), which carries it to the gw VM. A record leaves the shipper's queue only when the
store has acked it.

Sources, one stream each (a command whose stdout is one JSON object per line):
  journal  journalctl -o json -f [--after-cursor=<last acked>]   journald keeps what is not acked
  incus    incus monitor --type=lifecycle --format=json             no replay: lost while down
  agent    the guest agent's own events
Each record: {"stream", "epoch", "seq", "ts", "data"}. The epoch is made once per zone VM disk and
kept with the last acked seq of each stream, so a restart, a reboot or a resume continues the
numbering and the store reports only real holes.

When the gw VM is unreachable the queue fills: the journal stops being read (journald holds the
rest), the other streams drop their oldest records, which the store later reports as a gap.

  python3 shipper.py --sock PATH --state DIR --input journal='journalctl -o json -f' [--input ...]
"""
import argparse
import collections
import json
import os
import shlex
import socket
import subprocess
import sys
import threading
import time
import uuid

JOURNAL_FIELDS = ("MESSAGE", "PRIORITY", "SYSLOG_IDENTIFIER", "_SYSTEMD_UNIT", "_COMM", "_PID", "_BOOT_ID")


def journal_record(o):
    data = {k: o[k] for k in JOURNAL_FIELDS if k in o}
    try:
        ts = int(o["__REALTIME_TIMESTAMP"]) / 1e6
    except (KeyError, ValueError):
        ts = time.time()
    return ts, data, o.get("__CURSOR")


class Shipper:
    def __init__(self, state_dir, max_pending=10000):
        self.state_dir = state_dir
        os.makedirs(state_dir, exist_ok=True)
        self.state_path = os.path.join(state_dir, "state.json")
        try:
            with open(self.state_path) as f:
                self.state = json.load(f)
        except (OSError, ValueError):
            self.state = {"epoch": uuid.uuid4().hex[:16], "acked": {}, "cursor": None}
            self._save()
        self.max_pending = max_pending
        self.cv = threading.Condition()
        self.pending = collections.OrderedDict()     # (stream, seq) -> record, in send order
        self.next_seq = {}
        self.cursors = {}                            # journal seq -> cursor
        self.sent = set()
        self.dropped = 0
        self.procs = []
        self.counts = {}                             # stream -> records in pending

    def _save(self):
        with open(self.state_path + ".tmp", "w") as f:
            json.dump(self.state, f)
            f.flush()
            os.fsync(f.fileno())
        os.replace(self.state_path + ".tmp", self.state_path)

    def _count(self, stream):
        return self.counts.get(stream, 0)

    def put(self, stream, ts, data, cursor=None, block=False):
        with self.cv:
            if self._count(stream) >= self.max_pending:
                if block:
                    while self._count(stream) >= self.max_pending:
                        self.cv.wait()
                else:
                    oldest = next(k for k in self.pending if k[0] == stream)
                    del self.pending[oldest]
                    self.counts[stream] -= 1
                    self.sent.discard(oldest)
                    self.dropped += 1
            seq = self.next_seq.get(stream, self.state["acked"].get(stream, 0) + 1)
            self.next_seq[stream] = seq + 1
            self.counts[stream] = self.counts.get(stream, 0) + 1
            self.pending[(stream, seq)] = {"stream": stream, "epoch": self.state["epoch"], "seq": seq, "ts": ts, "data": data}
            if cursor:
                self.cursors[seq] = cursor
            self.cv.notify_all()

    def ack(self, stream, seq):
        with self.cv:
            for k in [k for k in self.pending if k[0] == stream and k[1] <= seq]:
                del self.pending[k]
                self.counts[stream] -= 1
                self.sent.discard(k)
            self.state["acked"][stream] = max(self.state["acked"].get(stream, 0), seq)
            if stream == "journal":
                c = None
                for s in [s for s in self.cursors if s <= seq]:
                    c = self.cursors.pop(s)
                if c:
                    self.state["cursor"] = c
            self._save()
            self.cv.notify_all()

    def idle(self):
        with self.cv:
            return not self.pending

    # ---- sources -----------------------------------------------------------------------------
    def read_source(self, stream, cmd):
        argv = shlex.split(cmd)
        if stream == "journal" and self.state.get("cursor"):
            argv.append("--after-cursor=" + self.state["cursor"])
        p = subprocess.Popen(argv, stdout=subprocess.PIPE)
        self.procs.append(p)
        for line in p.stdout:
            try:
                o = json.loads(line)
            except ValueError:
                o = {"line": line.decode("utf-8", "replace").rstrip("\n")}
            if stream == "journal":
                ts, data, cur = journal_record(o)
                self.put(stream, ts, data, cur, block=True)
            else:
                self.put(stream, time.time(), o)

    def close(self):
        for p in self.procs:
            p.kill()
            p.wait()

    # ---- the link to the host ----------------------------------------------------------------
    def run_link(self, sock_path, stop=None):
        delay = 0.2
        while not (stop and stop.is_set()):
            try:
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                s.connect(sock_path)
            except OSError:
                time.sleep(delay)
                delay = min(delay * 2, 5)
                continue
            delay = 0.2
            with self.cv:
                self.sent.clear()                       # resend everything not acked
            done = threading.Event()
            threading.Thread(target=self._acks, args=(s, done), daemon=True).start()
            try:
                while not done.is_set() and not (stop and stop.is_set()):
                    with self.cv:
                        batch = [(k, r) for k, r in self.pending.items() if k not in self.sent]
                        if not batch:
                            self.cv.wait(0.5)
                            continue
                        for k, _ in batch:
                            self.sent.add(k)
                    s.sendall(b"".join((json.dumps(r) + "\n").encode() for _, r in batch))
            except OSError:
                pass
            s.close()
            done.wait(1)

    def _acks(self, s, done):
        f = s.makefile("rb")
        try:
            for line in f:
                try:
                    m = json.loads(line)
                except ValueError:
                    continue
                if "ack" in m:
                    self.ack(m["ack"]["stream"], m["ack"]["seq"])
        except OSError:
            pass
        done.set()


def main(argv=None):
    ap = argparse.ArgumentParser(prog="shipper.py")
    ap.add_argument("--sock", required=True)
    ap.add_argument("--state", required=True)
    ap.add_argument("--input", action="append", default=[], help="STREAM=COMMAND")
    ap.add_argument("--max-pending", type=int, default=10000)
    a = ap.parse_args(argv)
    sh = Shipper(a.state, a.max_pending)
    for spec in a.input:
        stream, cmd = spec.split("=", 1)
        threading.Thread(target=sh.read_source, args=(stream, cmd), daemon=True).start()
    sh.run_link(a.sock)


if __name__ == "__main__":
    sys.exit(main())
