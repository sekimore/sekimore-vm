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
  Or pass `-FetchOpenVmm`: it downloads the zip from the fork's release (`zip_url` in pin.json) and refuses it unless both the zip and `openvmm.exe` match the pin (`zip_sha256`, `sha256`).
- About 25 GB free. The first run takes 15 to 25 minutes, later runs a few minutes.

What it does:

1. Builds `sekimore-vm.exe` with cargo; the cable relays run inside its daemon (`crates/cable`).
   Builds spike/win-cable's `sekivm-cable` with Go (downloaded if missing): for linux/amd64 it is the guests' forwarder, for windows/amd64 only the kit's helper (disks, exec, summary), not a relay.
2. Disks: the spike's seed method. Each disk is a sparse copy of Debian 13 genericcloud, with a cloud-init seed and one provisioning boot.
   - Wire a uses vsock 1024 and wire b uses 1026.
   - The control channel uses 1025.
   - The disks are reused; `-Reprovision` redoes them. So does a `-WireMtu` (the wires' MTU, 65520 by default, Issue #67) other than the one the disk was provisioned with.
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
| `cable.mtu.<n>.frame`, `.tcp.up`, `.tcp.down`, `.cpu500`, `cable.mtu.table` | `-MtuSweep` only (Issue #67): wire a at MTU 1500, 9000, 16384 and 65520 on both TAPs: a full frame with DF each way; iperf3 up, down and up at 500 Mbit/s, with the CPU of the openvmm processes and the daemon (the relays), total and per Gbit/s; wire a back at 1500 after |
| `zone.links`, `*.routes`, `zone.deny.*` | the zone VM has no NIC and reaches neither the host's LAN address, the LAN gateway nor a public address over either wire |
| `*.vsock.scan`, `host.run-dir` | a guest can connect to no host vsock port but the wires'. `run\`, `api\` and `log\` are open to the user only, and `run\` holds only the VMs' sockets |
| `relay.bad-frames` | no malformed frame on either wire |
| `down.clean` | after `down` there are no openvmm or daemon processes (the relays run in the daemon), no sockets, and the disks are kept; a second `up` works |
| `daemon.crash` | killing the daemon takes openvmm and its workers with it (and the relays, its threads); the next `up` boots from the disks |

## Slice 2: the gw VM image with sekimore-gw (Issue #62)

```
powershell -ExecutionPolicy Bypass -File test\accept\accept-gw.ps1
```

Same prerequisites as slice 1. Its own disks (`vm-gw\` in the work folder), so slice 1's stay.

- The gw VM: Debian 13 genericcloud, the guest provisioning of slice 1, then `image\gw\provision.sh` in the same boot. It builds the sekimore-gw `.deb` from `third_party\sekimore-gw\pin.json` with Debian's cargo, installs it and `gateway.yml` (`sekimore-vm gw-config`: one tenant per wire, found by MAC), and removes the toolchain. At boot each wire's TAP is created down; the gateway moves it into its tenant's namespace, and the wire's forwarder attaches to it there. No Docker.
- The zone VM: as in slice 1, plus curl (`image\zone\provision.sh`). It stands in for the containers: wire a (sandbox) and wire b (trusted) are both in its namespace, and a probe picks its wire by its source address. The Incus containers come later in Issue #62.
- A disk is provisioned again when its recipe changes: the image script, the wires, the MTU, and for the gw VM `gateway.yml` and the pin. The first gw provisioning takes about 10 minutes more than slice 1's (the build).
- The rows' helpers (`guest\zone.sh`, `guest\gw.sh`, `guest\probe.py`, spike/vz-wiring's `wire-attack.py`) are copied into the guests at each run.

| Row | PASS when |
|---|---|
| `gw.config` | `gw-config` writes one tenant per wire with every wire MAC of the seeds |
| `*.provision`, `*.image` | both disks provisioned; the image stage done (the gw VM's build time in the detail) |
| `gw.wires`, `relay.*.link`, `zone.cable.*` | each wire is `lan0` in its tenant's namespace and up, none in the gw VM's own namespace; the forwarders connected |
| `gw.no-docker` | no docker, dockerd, containerd or podman, and no toolchain left in the gw VM |
| `gw.systemd`, `gw.systemd.boot` | the service is active under systemd with its `SystemCallFilter` (seccomp mode 2) and `NoNewPrivileges`, both tenants up at boot, no restart, no EPERM in its log; again after the gw VM restarts |
| `gw.systemd.restart`, `gw.systemd.reload` | `systemctl restart` adopts both tenants, `systemctl reload` reloads them; sandbox still reaches the allowed host |
| `zones.a.dns.allow`, `zones.a.dns.deny` | the sandbox's gateway answers the allowed name and refuses (NXDOMAIN) another |
| `zones.a.https.allow`, `zones.a.sni.deny` | https to the allowed host passes through the gateway (certificate checked); the same address with another SNI, or none, is refused (certificate not checked, so only the gateway can refuse) |
| `zones.gw.by-wire` | a name allowed on wire b only: trusted gets it, sandbox gets neither the DNS answer nor the connection |
| `gw.api.not-on-wire` | from the sandbox only DNS answers on the gateway's address; the service listens on IP only in the tenants' namespaces; the API is the unix socket, not in a tenant's namespace |
| `wire.guarded.*` | from the zone side of wire a: IPv6 to the link-local address, an RA, forged ARP, spoofed IPv4 sources, another source MAC, a DHCP server: none has an effect, each moved a guard counter; none of the marked frames reached wire b; sandbox still works after |
| `gw.restart.<n>`, `gw.restart.time` | INFO: from the gw VM's poweroff until sandbox reaches the allowed host again, with the parts (openvmm exit, boot until the control channel, the rest); the median over `-RestartRounds` (3). Target about 5 s |
| `relay.bad-frames`, `down` | no malformed frame; after `down` nothing is left |

## On the self-hosted runner (`win-accept` workflow)

`.github/workflows/win-accept.yml` runs this script on a maintainer's Windows x64 machine. It is started by hand only:

```
gh workflow run win-accept.yml --repo sekimore/sekimore-vm --ref main
gh workflow run win-accept.yml --repo sekimore/sekimore-vm --ref main -f reprovision=true
gh workflow run win-accept.yml --repo sekimore/sekimore-vm --ref main -f gw_image=true
```

It runs `accept.ps1 -FetchOpenVmm` (`accept-gw.ps1` with `gw_image`) and prints `summary.md` in the job log; only `summary.md` is uploaded. The console (unmasked addresses and paths) stays on the machine, in `test\accept\results\console.log` of the workspace, until the next run's checkout cleans it.

Setting up the machine (once):

- A dedicated standard (not admin) local user, `sekimore-runner`. Nothing in the job needs admin rights; `accept.ps1` stops if it runs elevated.
- As that user: Rust with `rustup-init.exe` (per user), Go and Git. `accept.ps1` downloads Go into its work folder if it is missing.
- As that user: `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`, so the runner's generated step scripts run.
- The runner (org runner group `home`, labels `self-hosted, Windows, X64, vm-win-x64`) unpacked under that user's profile, e.g. `C:\Users\sekimore-runner\actions-runner`, and installed as a Windows service that logs on as `sekimore-runner` (not `NETWORK SERVICE`, not `LocalSystem`). Installing the service needs an admin once (it grants the user "Log on as a service"); the runs do not.
- Windows Hypervisor Platform on and Smart App Control off, as above.

What the job writes, all under the `sekimore-runner` profile:

| Where | What |
|---|---|
| `actions-runner\_work\` | the checkout, cargo's `target\`, and `test\accept\results\` (results and console log) |
| `actions-runner\_work\_temp\` | the picked `summary.md` (emptied after the job) |
| `%LOCALAPPDATA%\sekimore-vm-accept\` | the work folder: tools, Go, the OpenVMM zip, disks (about 25 GB) |
| `%USERPROFILE%\.cargo\`, `%USERPROFILE%\.rustup\`, `%LOCALAPPDATA%\go-build\` | the toolchains' caches |

To check on the machine before the first run: that the service session is not elevated (medium integrity), and that Windows Hypervisor Platform works from it.

## Linux check of the scripts

`accept.ps1`, `accept-gw.ps1` and `lib.ps1` (their shared helpers): parse, 5.1 syntax, ASCII, variable spellings:

```
bash test/accept/ps-check-in-docker.sh
```
