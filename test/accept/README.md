# test/accept: acceptance on a real machine

## Slice 1: up / status / down on Windows x64 (Issue #58)

One command, in a normal (non-elevated) PowerShell window at the repository root:

```
powershell -ExecutionPolicy Bypass -File test\accept\accept.ps1
```

Prerequisites:

- Windows 11 x64, Windows Hypervisor Platform on, Smart App Control off (as for spike/win-cable).
- Rust for this user: `rustup-init.exe`. The `x86_64-pc-windows-gnu` host needs no Visual Studio. Or pass a built `-SekimoreVm <exe>`.
- The fork's OpenVMM artifact `x64-windows-openvmm-sekimore` of the pinned commit
  (`third_party/openvmm/pin.json`), left as a zip in `Downloads`. See spike/win-cable's README, section `-OpenVmmFork`. Or pass `-OpenVmm <exe>`.
- About 25 GB free. The first run takes 15 to 25 minutes, later runs a few minutes.

What it does:

1. Builds `sekimore-vm.exe` with cargo; the cable relays run inside its daemon (`crates/cable`).
   Builds spike/win-cable's `sekivm-cable` with Go (downloaded if missing): for linux/amd64 it is the guests' forwarder, for windows/amd64 only the kit's helper (disks, exec, summary), not a relay.
2. Disks: the spike's seed method. Each disk is a sparse copy of Debian 13 genericcloud, with a cloud-init seed and one provisioning boot.
   - Wire a uses vsock 1024 and wire b uses 1026.
   - The control channel uses 1025.
   - The disks are reused; `-Reprovision` redoes them.
   - Disks provisioned before the cable keepalives (PR #64) carry a forwarder that takes the relay's keepalives for bad frames: run once with `-Reprovision`.
3. `sekimore-vm up`, `status` and `down`, with the checks below.

Results go to `test\accept\results\<timestamp>\`: `summary.md`, `run.log`, serial consoles and the daemon's log.

| Row | PASS when |
|---|---|
| `admin.elevated`, `admin.none` | nothing runs elevated |
| `openvmm.pin`, `openvmm.pin.mismatch` | openvmm.exe matches the pin; `up` refuses a modified copy and starts nothing |
| `gw.start`, `zone.start`, `*.ctl` | both VMs run and answer on the control channel |
| `*.cable.a`, `*.cable.b`, `relay.a.link`, `relay.b.link` | both wires connected at both ends |
| `cable.ping.*`, `cable.tcp.*` | ping and TCP (iperf3) cross each wire both ways |
| `zone.links`, `*.routes`, `zone.deny.*` | the zone VM has no NIC and reaches neither the host's LAN address, the LAN gateway nor a public address over either wire |
| `*.vsock.scan`, `host.run-dir` | a guest can connect to no host vsock port but the wires'. `run\`, `api\` and `log\` are open to the user only, and `run\` holds only the VMs' sockets |
| `relay.bad-frames` | no malformed frame on either wire |
| `down.clean` | after `down` there are no openvmm or daemon processes (the relays run in the daemon), no sockets, and the disks are kept; a second `up` works |
| `daemon.crash` | killing the daemon takes openvmm and its workers with it (and the relays, its threads); the next `up` boots from the disks |

Linux check of the script (parse, 5.1 syntax, ASCII, variable spellings):

```
bash test/accept/ps-check-in-docker.sh
```
