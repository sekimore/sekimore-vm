# spike/records: record logs shipped to the gw VM (Issue #40)

Record logs: what the zone VM's OS, the guest agent, Incus and the gateway saw. They go to the gw VM,
out of the sandbox container's reach, stay after `destroy`, and are capped.
Working logs (the AI agent's, the app's) stay in the container and are not covered here.

## Path

```
 zone VM (root trusted; containers not)                 host (the app)              gw VM
 +------------------------------------+
 | journald --> shipper (guest agent) |--vsock-->  one socket per zone VM  --vsock-->  recordd --> store disk
 | incus monitor --^      |           |            relay.py: says which zone          ^
 |   sandbox  trusted     | seq, acks |            (hello), then copies bytes         | tails, read-only
 |   (AF_VSOCK denied by seccomp)     |                                     gateway per wire:
 +------------------------------------+                                     audit.jsonl, squid access.log,
                                                                            ulogd firewall.log
 sekimore-vm records <project>  --> host --> recordd (read)
```

- **Who sent it comes from the channel, not the record.** The host knows which zone VM a vsock
  connection belongs to (vz: one host socket per VM and port; QEMU: the peer CID; OpenVMM: the
  VM's hybrid vsock socket). It sends `{"hello": {"zone", "project"}}` first. Anything the zone
  sends after that is data: a second hello, an op, a `zone` field, a `net.*` stream are refused
  or ignored.
- **recordd listens on vsock only, for the host only** (peer CID 2). Nothing listens on any wire.
- **The gateway's records never pass through a zone.** recordd reads each wire's files in the gw VM.

### Transport: vsock (prototyped) or the wire

| | vsock through the host (chosen here) | the zone's wire to the gateway |
|---|---|---|
| Who can reach it | the zone VM root; containers are denied AF_VSOCK | anything on that wire, the sandbox included |
| Who sent it | the host knows the VM | the gw knows the wire, not who on it: the sandbox can send records as "the zone VM" unless the root holds a secret the sandbox cannot read |
| Zone VM root's address | not needed | the wire belongs to the container; the root needs its own NIC or a share of the container's |
| Works while the gw VM restarts | the shipper keeps the records and resends | the same |
| Extra code | the host relay (copy bytes, ~80 lines) | a listener on every wire, which is attack surface |

## Format

The shipper sends one JSON object per line:

```
{"stream": "journal", "epoch": "3f9c0d1e2a4b5c6d", "seq": 812, "ts": 1766400000.123, "data": {...}}
```

- `stream`: `journal` (journald; `MESSAGE`, `PRIORITY`, `SYSLOG_IDENTIFIER`, `_SYSTEMD_UNIT`, `_COMM`,
  `_PID`, `_BOOT_ID`), `incus` (`incus monitor --type=lifecycle --format=json`, as is), `agent`.
- `epoch`: made once per zone VM disk, kept with the last acked `seq` of each stream. A restart of
  the guest agent, a reboot and a resume continue the numbering: no false gaps.
- `seq` per stream, from 1. The store acks each line once it is on disk (fsync); the shipper drops
  it from its queue only then, and resends the rest after a reconnect.
- The journal resumes after the last acked cursor (`--after-cursor`): journald is its spool. When
  the queue is full the journal stops being read; Incus events (no replay) drop the oldest.

The store adds `rseq` (its own number) and `rts` (receive time). A jump in `seq` is stored as
`{"gap": {"epoch", "from", "to"}}`; a repeat is dropped. The gateway's lines are kept as they are
(`audit.jsonl` as JSON, squid and ulogd as `{"line": ...}`) under `net.<wire>.<audit|squid|firewall>`.

## Store

```
<state disk>/records/zones/<zone instance id>/meta.json        project, created, destroyed
                                            /<stream>/00000001.jsonl ...   segments, the last one open
```

- Append-only: the only writer is recordd; the protocol has no delete, truncate or rewrite.
  Only the caps remove records, oldest segment first.
- Caps (defaults): segment 1 MiB, 8 MiB per (zone, stream), 512 MiB in all. One stream's flood
  only rotates its own oldest records: the sandbox flooding its wire's records cannot push out
  Incus records or another zone's.
- The total cap takes destroyed projects' segments first, then the oldest anywhere.
- A project re-created under the same name gets a new zone instance id: its records do not merge
  with the old ones.
- Rotation is shown as `-- older records rotated out`, a loss as `-- N records missing`.

## Reading

```
$ sekimore-vm records shop -n 6
12-22 10:31:02 incus   instance-started sandbox
12-22 10:31:03 vm      sshd: Accepted publickey for dev
-- 3 records missing (vm)
12-22 10:40:11 vm      kernel: Out of memory: Killed process 4121 (node)
12-22 10:40:15 sandbox CONNECT pypi.org:443 TCP_TUNNEL/200
12-22 10:40:16 sandbox blocked TCP 1.1.1.1:443
```

- Options: `--only vm|agent|incus|sandbox|trusted`, `--since 30m`, `-n N`, `-f`,
  `--instances` (one line per instance of that name), `--instance N`.
- Control characters and escape sequences are removed (the sandbox can put them in its traffic).
- `logs <project>` in the UX mock stays what it is (the container's build and start).

## Run

```
python3 test/records_test.py          # 29 unit checks, no Docker
bash test/records-in-docker.sh        # containers, a real sekimore-gw gateway; PASS/FAIL rows
```

`records-in-docker.sh` rows (all PASS here, Linux arm64, Docker 29, gateway 0.3.2-beta.15):

| Row | What |
|---|---|
| `records.z1.*`, `records.z2.journal`, `records.separate` | two zone VM roots ship journal and Incus records; each lands under its own zone |
| `sandbox.vsock.denied`, `sandbox.no.record.socket` | the sandbox container: `socket(AF_VSOCK)` gets EPERM, no record socket inside |
| `records.gw.squid` (+ INFO firewall, audit) | the real gateway's files reach the store as `net.sandbox.*` |
| `forge.*` | a zone VM root sends a second hello, a delete, a `net.*` record, a record claiming zone 2: all refused or kept under zone 1 |
| `restart.*` | recordd and the shipper restart mid-stream: 200 of 200 records, no gap, no repeat |
| `destroyed.kept` | after destroy the records stay and `--instances` lists it as destroyed |

Unit checks cover: gap ranges, duplicates, new epochs, a torn last line, store restart; stream cap
and rotation (not a gap); a flood on one stream; the total cap taking destroyed projects first; the
zone connection's refusals and size limits (data over 16 KiB is cut, a line over 64 KiB drops the
connection); the shipper with the gw VM down, a restart, a full queue; the gateway file tails across
rotation and restart; the reader's lines.

## What the stand-ins do not show

- **vsock itself.** Unix sockets stand in; the identity argument holds only if each VMM gives the
  host a per-VM channel. Next: a `RECORDS=1` mode in spike/vz-wiring on the Mac (zone VM -> vfkit
  vsock socket -> host relay -> gw VM vsock listener that checks the peer CID).
- **Real journald and Incus output.** The journal lines and `incus monitor` events are written from
  memory of their JSON shapes. The Mac run should feed the real `journalctl -o json -f` and
  `incus monitor --type=lifecycle --format=json`.
- **Seccomp in Incus.** Docker's profile stands in for the Incus container's (Docker's default
  profile also refuses AF_VSOCK).
- **chattr +a / a separate filesystem** for the store were not tried; recordd is the only writer.

## Found

- The gateway's DNS queries are only in its SQLite database (`/data/security_gateway.db`,
  `dns_queries`), not in a file. The firewall and squid lines are in both. Neither the files nor the
  tables are capped by the gateway today. To ship DNS records, either recordd reads the table by
  rowid, or the gateway writes a `dns.jsonl` (a change in sekimore-gw).
- squid writes `access.log` only when `proxy.enabled` is true.
- A zone VM root can still write false records about itself (it is trusted; a kernel escape from a
  container to it is the accepted residual risk). It cannot change what was stored before, or
  write as another zone or as the gateway.
