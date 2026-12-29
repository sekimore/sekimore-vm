# spike/win-cable: two OpenVMM VMs wired by a cable over vsock (Issue #2)

OpenVMM has no network backend that hands virtio-net frames to another process without admin
rights (see Issue #2). This spike carries the frames over vsock instead. One run on Windows 11
answers three questions. Does the cable work with no admin rights? What does it cost? Is the
cable the VMs' only link?

```
 gw VM (no NIC)                        Windows host, standard user                   zone VM (no NIC)
 cable0 10.9.0.1                                                                      cable0 10.9.0.2
   |  TAP                                                                                  TAP  |
 sekivm-cable fwd --vsock 1024--> openvmm.exe --> run\gw.sock_1024 --+                         |
                                                                     | sekivm-cable relay      |
 sekivm-cable fwd <-------------- openvmm.exe <-- run\zone.sock_1024-+   (copies frames,  <-- fwd
                                                                          nothing else)
 sekivm-cable serve (vsock 1025) <-- run\<vm>.sock "CONNECT 1025" <-- measure / exec (control)
```

- **Cable**: each guest's forwarder connects a TAP device (`cable0`) to vsock port 1024 on the
  host. OpenVMM turns that into a connect to the host socket `<base>_1024`. The relay listens on
  both VMs' sockets and copies frames between them. Frames use qemu's stream framing (a 4-byte
  big-endian length, then the frame), the format a future OpenVMM `unixstream:` backend would
  use. There is no NAT, DHCP or host network stack, so frames go only to the other VM.
- **Control**: a guest's `serve` listens on vsock 1025. The host reaches it through OpenVMM's
  socket `<base>` with `CONNECT 1025`. There is no sshd and no NIC.
- One Go binary, `sekivm-cable`, built on the Windows machine from this folder, serves as both
  the host's tool and the guests' (Linux) tool. See [Choices](#choices).

## What it proves

| Question | Rows in summary.md |
|---|---|
| Nothing runs elevated: OpenVMM, the relay and the checks all run as the user | `admin.elevated`, `admin.none`, `*.start` |
| OpenVMM boots Debian with UEFI, virtio-blk and vsock, without admin, on this edition | `*.provision.start`, `*.measure.start`, `*.provision` |
| The control channel works over vsock | `*.ctl` |
| The cable comes up: both forwarders connected to the relay | `*.cable.fwd`, `relay.link` |
| TCP and UDP cross it both ways (Done-when) | `cable.ping.*`, `cable.tcp.*`, `cable.udp.*` |
| Every byte arrives intact (256 MiB each way, checked byte by byte) | `cable.integrity.*` |
| Throughput (iperf3, 1 and 4 streams), latency (p50/p99 of 500 pings) and CPU of both `openvmm.exe` processes and the relay | `cable.tcp.*`, `cable.udp.*`, `cable.rtt.zone-gw` |
| No NIC in either VM, and no route anywhere but the cable | `*.links`, `*.routes` |
| Neither VM reaches this host's LAN address, the LAN gateway or a public IP, though the host reaches them. Each probe runs with a default route into the cable, so its packets do enter the cable | `*.deny.*`, `control.host-reaches.*` |
| Over vsock, the only host port either VM can connect to is the cable's (ports 1-2048) | `*.vsock.scan`, `host.run-dir` |
| CPU of both `openvmm.exe` and the relay with both VMs idle for 60 s, and the frames that crossed the cable meanwhile | `idle.cpu` |
| The relay saw no malformed frame | `relay.bad-frames`, `relay.counters` |
| What the machine has: edition, build, CPU, WHP / VMP / Hyper-V feature states, the OpenVMM version | header, `host.*`, `openvmm.version` |

## Run

Once, as admin: turn on the Windows Hypervisor Platform (OpenVMM's WHP backend), then reboot. The
feature name is unverified; the run records `VirtualMachinePlatform`, `HypervisorPlatform` and
Hyper-V as `host.feature.*` rows.

```
Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
```

Get `openvmm.exe`: sign in to GitHub, open a green run of OpenVMM's CI on `main`
(`github.com/microsoft/openvmm/actions`), and download the artifact `x64-windows-openvmm`
(`aarch64-windows-openvmm` on arm64). Leave the zip in `Downloads`. Note the run's commit.

Then, in a normal (non-elevated) PowerShell window:

```
git clone https://github.com/sekimore/sekimore-vm.git
cd sekimore-vm\spike\win-cable
Set-ExecutionPolicy -Scope Process Bypass
.\run.ps1
```

- You need Windows 11 x64 or arm64 (Home or Pro), git, and an `openvmm.exe` for the machine's
  architecture. The run finds it on `PATH`, next to `run.ps1`, or in `Downloads` (unpacked, or
  the artifact's zip, which it unpacks into the work dir). `-OpenVmm` names another one. The
  summary records its `--version` and sha256.
- The run refuses to start in an elevated window.
- It downloads into `%LOCALAPPDATA%\sekivm-spike` (`-Work` to change):
  - Go 1.25.14 (`go.dev/dl`, ~75 MB), unless `go.exe` is on PATH or `-Go` points to one. The
    sha256 is compared with go.dev's own list; it is not pinned in this kit.
  - The mu_msvm UEFI firmware v26.0.62, the release OpenVMM's CI uses. The hash is not pinned
    either; its sha256 is recorded in the summary. `-Firmware <MSVM.fd>` uses your own.
  - Debian 13 genericcloud for the machine's architecture, sha512-checked against Debian's
    `SHA512SUMS`. It takes the `.tar.xz` if Windows' `tar.exe` can unpack it, else the
    3 GiB `.raw`.
- It needs about 15 GB free (the base image plus a 3 GiB disk per VM) and 4 GiB of RAM for the
  VMs (`-Mem 2G` each).
- It takes about 15-25 minutes the first time and about 5 minutes after that.
  - The first boot of each VM is the provisioning boot. It has OpenVMM's consomme NIC (user-mode
    NAT) and installs iperf3 from Debian. After it, the VM powers off.
  - The measured boot has no NIC.
  - The provisioned disks are reused; `-Reprovision` redoes them.
- Results go to `results\<timestamp>\` next to `run.ps1` (`-Results` to change; ignored by git):
  - `summary.md`
  - `run.log`
  - each VM's serial log (`<vm>-com1-<phase>.log`) and openvmm stdout/stderr
  - the relay's log and counters (`relay.err`, `relay.json`)
- `-KeepVMs` keeps the VMs up until you press Enter.

```
.\run.ps1 -Clean   # stop the VMs, delete the work dir (results\ stays)
```

Knobs:

| Parameter | Default | Meaning |
|---|---|---|
| `-Mtu` | 1500 | the cable's MTU |
| `-Mem` | 2G | memory per VM |
| `-Cpus` | 2 | vCPUs per VM |
| `-Dur` | 10 | seconds per iperf3 TCP run |
| `-Idle` | 60 | seconds of idle CPU sampling at the end (0: skip) |
| `-ProvisionTimeout` | 1500 | seconds for the provisioning boot |
| `-BootTimeout` | 300 | seconds for the measured boot |
| `-VsockBus` | `pcie:vsock` | OpenVMM's `--virtio-vsock-bus` |
| `-ExtraArgs` | none | appended to every openvmm command line, e.g. `-ExtraArgs '--foo','bar'` |
| `-Mode` | `cable` | `onevm`: the one-VM zone design (below) |
| `-ZoneMem`, `-ZoneCpus` | 6G, 4 | the zone VM in `-Mode onevm` (the gw VM takes `-Mem`, `-Cpus`) |
| `-SetupTimeout` | 3600 | seconds for the gw and zone setup in `-Mode onevm` |
| `-Skip` | none | `-Mode onevm` probes to skip, comma-separated |
| `-OpenVmmFork` | off | `-Mode onevm` with the sekimore/openvmm fork's build (below) |
| `-Go`, `-Firmware`, `-Work`, `-Results` | | paths |

## -Mode onevm: the one-VM zone design (Issue #38)

The design of spike/vz-wiring's `ONEVM=1` on Windows. One gw VM runs one sekimore-gw gateway
container per wire. One zone VM runs Incus with two unprivileged containers, `sandbox` and
`trusted`. Each container has its own cable (TAP `wire-a` / `wire-b`, its own relay on the host)
to its gateway container. The guest scripts are spike/vz-wiring's (`gw-setup.sh`,
`onevm/zone-setup.sh`), unchanged, carried in the seed ISO.

```
.\run.ps1 -Mode onevm
```

- It needs about 70 GB free and 8 GiB of RAM for the VMs (`-Mem 2G` for the gw VM,
  `-ZoneMem 6G`). The disks are sparse files: 16 GiB (gw) and 48 GiB (zone) as the VMs see them,
  a few GB on the host.
- It takes about 60-90 minutes. The gw VM pulls the gateway image, and the zone VM installs
  Incus and Docker and builds both containers. `-SetupTimeout` (3600 s) bounds that part. The
  setup runs once per disk, so every run provisions both VMs again (the base image is reused).
- The gw VM keeps OpenVMM's consomme NIC as its WAN (the gateway containers need the internet).
  The zone VM has no NIC; its only links are the two cables.
- `-Skip folders,memreturn,trim,pause,direct,snapshot,mem-private,balloon-snap,vhdx` skips probes. `-Skip setup` leaves out the
  gateway and Incus setup; the rows that need the containers then FAIL.

| Question | Rows in summary.md |
|---|---|
| Both cables up, one per container, and the zone VM has no other link | `*.cable.a`, `*.cable.b`, `*.links`, `relay.*` |
| Incus in the zone VM: btrfs pool, per-zone quotas, isolated idmaps, AF_VSOCK denied, DinD, the gateway's allow list per zone | `zone.*` (zone-check.sh, as on macOS) |
| The folder sync over vsock, run by the host tool, not elevated: initial copy, host->VM and VM->host latency, names Windows cannot hold refused | `folders.*` |
| Memory: each `openvmm.exe` (working set, private), the guests, each container | `mem.*` |
| TRIM: does freeing space in the zone VM shrink the disk file on the host | `trim.raw`, `trim.vhdx` |
| Pause/resume (OpenVMM's REPL): CPU while paused, time to answer again, guest clock | `pause.*` |
| Snapshot (`save-snapshot`, `--restore`) without vsock, and with it | `snapshot.*` |
| With `-OpenVmmFork`: the control channel reconnects to the same guest after a restore with vsock | `snapshot.vsock.reconnect` |
| With `-OpenVmmFork`: freed guest memory goes back to Windows (balloon, free page reporting) on the zone VM, on file-backed RAM, on a restored VM | `mem.return.*`, `snapshot.balloon.*` |
| Direct boot (`-k`/`-r`/`-c`) of Debian's own kernel against UEFI | `direct.*`, `image.tuned` |
| Idle CPU with both VMs and both containers up | `idle.cpu` |

What upstream OpenVMM's source says (main at 6432d34), which the run checks (the fork changes
the first two: see the next section):

- **Suspend**: OpenVMM has `save-snapshot <dir>` in its REPL and `--restore`. It needs the guest
  memory in a file (`--memory size=..,file=..`) and every device to support save. virtio-vsock
  does not (its `supports_save_restore` is false), so a VM with vsock, which is every sekimore
  VM, cannot be saved. `snapshot.novsock` saves and restores a VM without vsock, as the
  control; `snapshot.vsock` records the error. Pause and resume work with any device.
- **TRIM**: a raw `file:` disk does not take discard (its backend ignores unmap), so virtio-blk
  does not offer it and nothing reaches the NTFS file. `trim.raw` measures it. A `.vhdx` disk
  goes through Windows' virtual disk service; whether a standard user can attach one, and
  whether discard then frees space, is `trim.vhdx`. OpenVMM cannot create a VHDX; the host tool
  does (`sekivm-cable mkvhdx`, virtdisk.dll).
- **The tuned image**: spike/vz-wiring builds it for arm64 with the macOS builder. This kit boots
  Debian's genericcloud image and measures direct kernel boot against UEFI (`direct.*`); the
  amd64 tuned image is a follow-up.

In the zone VM a container's NIC is the forwarder's TAP. If the forwarder restarts, the TAP goes
with it, and the container has no NIC until the new TAP is handed over again (`incus config
device remove` + `add`, or a container restart). A relay restart does not do this: the forwarder
keeps its TAP and reconnects. `test/tap-incus-qemu.sh` shows both.

Smart App Control blocks the unsigned `sekivm-cable.exe` this kit builds. The run checks it
first (`host.smart-app-control`) and stops with one line when it is on. Turning it off cannot be
undone without reinstalling Windows; use a machine where it is already off or in evaluation.

Linux checks for this mode:

```
bash test/tap-incus-qemu.sh   # Incus takes the forwarder's TAP as a container's NIC (QEMU TCG, ~15 min)
```

## -OpenVmmFork: the sekimore/openvmm fork

`github.com/sekimore/openvmm` is upstream OpenVMM (main ef9ac00) plus our patches, MIT like
upstream:

- **virtio-vsock save/restore**: `save-snapshot` works with vsock. On restore the device sends
  `VIRTIO_VSOCK_EVENT_TRANSPORT_RESET`, so every vsock connection in the guest is reset and must
  be opened again. The host-side relay connections are closed on save.
- **virtio-balloon with free page reporting** (`--virtio-balloon`, on its own PCIe root port
  `rc0:balloon`): pages the guest reports free are discarded on the host.
- **Discard on raw disks**: a writable raw file is made sparse on open, and trimmed ranges are
  punched (`FSCTL_SET_ZERO_DATA`, 64 KiB granularity). `.vhdx` goes through Windows' own VHD
  driver and is unchanged.

Get the build:

1. Open `https://github.com/sekimore/openvmm/actions/workflows/sekimore-windows.yml`, then the
   latest green run on the branch `sekimore/win-build`.
2. Download the artifact `x64-windows-openvmm-sekimore` (`aarch64-windows-openvmm-sekimore`
   on an arm64 machine; openvmm.exe, openvmm.pdb, COMMIT.txt, LICENSE). Leave the zip in
   `Downloads`, next to the upstream one if you have it.

Run:

```
.\run.ps1 -Mode onevm -OpenVmmFork
```

Several downloads in `Downloads`? Name the build by its commit (the run's head commit, also in
`COMMIT.txt`):

```
.\run.ps1 -Mode onevm -OpenVmmFork -OpenVmmCommit 22d0ffd75
```

- `-OpenVmmFork` takes only the fork's zip in `Downloads` (`x64-windows-openvmm-sekimore*.zip`,
  or `aarch64-...` on arm64), never an `openvmm.exe` on PATH or a folder unpacked earlier. No
  fork zip: the run stops and says what to download.
- Without the switch the run skips the fork's zips and unpacked folders, but an `openvmm.exe`
  on PATH is taken as is, a fork build too (its rows then stay INFO).
- `-OpenVmm <path>` wins over both. With `-OpenVmmFork` too, the exe is checked as the fork's
  (`--virtio-balloon`, the rows below judge); a `COMMIT.txt` next to it is checked as below,
  and without one `openvmm.fork.commit` is INFO (a local build), unless `-OpenVmmCommit` is
  given.
- Several fork zips: the one whose `COMMIT.txt` matches `-OpenVmmCommit`, else the newest by
  date. A zip is unpacked again when it is newer than its unpacked folder.
- `openvmm.source` names the zip or folder used, and the other candidates with their commits.
- Checked before the long run, each a FAIL that stops it:
  - `openvmm.fork.balloon`: `openvmm.exe --help` lists `--virtio-balloon`.
  - `openvmm.fork.commit`: `COMMIT.txt` is there and is a commit id (7 to 40 hex digits),
    matches `-OpenVmmCommit` if given, and is not behind or diverged from the commit in
    `$ForkRequired` in run.ps1 (every patch the rows need; asked of GitHub's compare API).
- `openvmm.fork.commit` is PASS only when the commit contains the patches and the sha256 of
  `openvmm.exe` is the one pinned for that commit in `$ForkPins` (measured from a real run).
  Otherwise INFO: the commit is only what `COMMIT.txt` claims (no pin for that commit, or a
  different hash), or the compare API could not be reached. The aarch64 build (`0f89d90e`)
  has no measured hash yet: INFO.
- `openvmm.version` adds the fork commit from `COMMIT.txt`.
- These rows judge (PASS/FAIL) instead of INFO:

| Row | PASS when |
|---|---|
| `snapshot.vsock.save`, `snapshot.vsock.restore` | the VM with vsock saves, and restores where it was (uptime past the save) |
| `snapshot.vsock.reconnect` | a fresh vsock round trip over the control channel reads back a token written to the guest's `/run` before the save; the time is from openvmm's start |
| `mem.return.zone` | after 1 GiB of page cache, `drop_caches` and `compact_memory` in the zone VM, openvmm's working set drops by at least half of what the guest freed within 60 s, and the pages are released: a `Released` discard outcome, or private bytes (commit) down by at least half of the freed. Only trimmed from the working set (`Trimmed`, private unchanged): INFO. INFO too if the guest freed under 256 MiB |
| `mem.return.private` | the same in a zone-sized VM on private RAM (`--memory size=..,shared=off`), the only backing where `DiscardVirtualMemory` can release pages |
| `mem.return.filebacked`, `mem.return.restored` | the same in a 2 GiB VM with file-backed RAM (`--memory size=..,file=..`), then in that VM restored from its snapshot |
| `trim.raw` | after writing 1 GiB, deleting it and `fstrim /`, the allocated size of `disk.raw` drops by 768 MiB or more |

- Each `mem.return.*` row also says why: working set and private bytes (commit) before and
  after, so a working-set trim tells apart from a release; the balloon's counters
  (`reported`, `discarded`, `unsupported`, `errors`, `inflated`, `deflated`) from `x -r` on
  the REPL before and after; and the discard outcomes openvmm logged (`Released` =
  `DiscardVirtualMemory`, `Reset` = `MEM_RESET`, `Trimmed` = only the working set trimmed).
- INFO rows: `mem.return.*.balloon` (balloon device, driver bound, free page reporting
  feature bit, `CONFIG_PAGE_REPORTING`), `trim.raw.sparse` (the NTFS sparse flag of
  `disk.raw`), `snapshot.balloon.save` when a VM with the balloon cannot be saved.
  `trim.vhdx` stays INFO.
- The probes other than `mem.return.private` and `snapshot.balloon` boot without the balloon, so they compare with the
  upstream runs.

## Windows on ARM (arm64)

The same commands work on an arm64 Windows 11 machine. Not yet run on one: no VM has booted on
ARM with this kit. With `-OpenVmmCommit`, name an arm64 fork build: `0f89d90e` or a
descendant. Older fork commits have no aarch64 artifact (`0f89d90e` descends from
`22d0ffd75`, the commit run.ps1 requires).

- What the run picks on arm64 (the host is arm64 when `Win32_Processor` says so, also from an
  x64 PowerShell running emulated):
  - openvmm: the upstream CI artifact `aarch64-windows-openvmm`, or with `-OpenVmmFork` the fork's
    `aarch64-windows-openvmm-sekimore`. `openvmm.arch` stops the run when `openvmm.exe` is built
    for the other CPU (an x64 one on PATH, for example).
  - Go `windows-arm64`; `sekivm-cable` for windows/arm64 and linux/arm64.
  - mu_msvm `AARCH64` firmware, Debian 13 genericcloud `arm64`.
  - The same openvmm flags: `--com1` is the PL011 UART on aarch64 (the guest's `ttyAMA0`; the
    heartbeat and direct boot use it), and the PCIe root complex, virtio-vsock, consomme and
    `-k` direct boot exist on aarch64 too (upstream tests PCIe with UEFI on aarch64).
- Unverified on arm64, may FAIL (upstream tests save/restore on x64 only): `snapshot.*`, and with
  `-OpenVmmFork` `snapshot.vsock.*` and `snapshot.balloon.*`.
- The tuned image (spike/vz-wiring/image) is arm64 and could direct-boot here, but it is built
  in a vz builder VM on macOS; not used yet (`image.tuned`).
- Machines:
  - A physical arm64 PC, such as a Snapdragon X (Copilot+) PC; other arm64 PCs with Hyper-V
    support are unverified. Windows Hypervisor Platform must be on, as on x64.
  - Not inside Parallels Desktop on an Apple silicon Mac: Parallels has no nested virtualization
    for Windows guests there, so Hyper-V, WSL2 and WHP do not work
    (kb.parallels.com/en/129497). UTM is unverified; likely the same (no nested virtualization
    for Windows guests on macOS).
  - Smart App Control stops the kit when it is on, as on x64 (`host.smart-app-control`).

## Paste back into Issue #2

- `summary.md`, the whole file. It masks your profile path, the computer's name, and the LAN
  addresses it probes. It ends with the exact openvmm command lines.
- The OpenVMM commit you used.
- Whether WHP had to be enabled, and on which edition.
- When something FAILed: the last 100 lines of that VM's `*-com1-*.log`, and its `*-openvmm-*.err`.

Debug while the VMs are up (`-KeepVMs`):

```
& "$env:LOCALAPPDATA\sekivm-spike\bin\sekivm-cable.exe" exec -sock "$env:LOCALAPPDATA\sekivm-spike\run\zone.sock" -- journalctl -u sekivm-fwd -n 50
```

## Choices

- **Go, standard library only**: the host must listen on AF_UNIX stream sockets. That is how
  OpenVMM's vsock reaches the host on Windows. Go supports that on Windows. CPython's
  `socket.AF_UNIX` does not exist on Windows. One binary cross-compiles to all four targets
  (windows and linux, amd64 and arm64). It is built on the Windows machine from the source here,
  so nothing binary is checked in. AF_VSOCK uses a hand-built `sockaddr_vm` and raw syscalls
  (no `golang.org/x/sys`).
- **Ports and sockets**: 1024 is the cable and 1025 is the control channel (guest-side
  listener). The work dir's `run\` holds only the VMs' sockets, because a guest can connect to
  any `<base>_<port>` socket that has a listener (Issue #2, section 4).
- **The relay** checks every length (14 to 65535 bytes) and closes a side that sends anything
  else; a length of 0 is a keepalive, consumed and never forwarded. It does not resynchronise. A VM that reconnects replaces its old connection. Frames sent
  while the other side is down are dropped and counted, like an unplugged cable. Writes are
  batched (up to 256 KiB) when more frames are already waiting.
- **The forwarder** redials forever: at once after a stream that carried the cable, 100 ms
  doubling to 1 s after a failed dial, and also after a stream that ended within 1 s. On macOS
  (spike/vz-wiring's `CABLE=vsock`) vfkit accepts the guest's connect before it dials the relay,
  so with no relay the connect succeeds and the stream ends at once.
- **Keepalives**: the relay sends each side a keepalive every second, and the forwarder sends one
  when its stream has been quiet for a second. A stream that carried nothing for 3 s, not even a
  keepalive, is dropped and redialled. On macOS that is how a quiet guest notices a relay that went
  away: vfkit (tcpproxy over a vz vsock connection) closes the guest's stream only once a write
  from the guest fails. Run 52541984243 showed it: after a relay restart the gw VM's idle
  forwarder kept its dead stream for minutes. The forwarder's state line has `timeouts=` and
  `last_down_ms=` (the last outage, from the end of the stream to the next one). A guest
  provisioned before keepalives takes them for bad frames and loses its stream every second: run
  `run.ps1 -Reprovision` once.
- **Boot**: UEFI (mu_msvm), the Debian disk and the seed on PCIe virtio-blk, `--no-vmbus`,
  vsock on its own PCIe root port, COM1 to a file. On guest poweroff or reset, openvmm exits
  (`--guest-shutdown-action exit`, `--guest-reset-action exit`). The flags were read from the
  OpenVMM source; they have not been run.
- **Seed**: `sekivm-cable seed` writes the cloud-init NoCloud ISO (label CIDATA): user-data with
  `guest/provision.sh`, meta-data, and the guest binary. PowerShell does not write it: 5.1
  writes UTF-16 or adds a BOM, either of which breaks `#cloud-config`.
- **Provisioning boot**: installs the binary, two systemd units (`sekivm-serve`, `sekivm-fwd`)
  and iperf3 and ping, masks `systemd-networkd-wait-online` and disables cloud-init for later boots. It
  then writes `/var/lib/sekivm/provisioned`, which the host polls over vsock.
- **Measurements** run from the host (`sekivm-cable measure`) over each VM's control channel.
  The iperf3 server runs in the gw VM; `-R` gives the other direction. UDP at 100 Mbit/s must
  lose under 5% (PASS/FAIL); 500 Mbit/s is INFO. CPU is each process's CPU time over the run's
  wall time, as % of one logical CPU. For each VM, that is `openvmm.exe` plus its children,
  because OpenVMM runs the VM in a worker process.
- **openvmm.exe runs under `sekivm-cable launch`**, which holds its stdin open and never writes
  to it. OpenVMM's REPL reads stdin and quits the VM at EOF, as with an empty file or `NUL`.

## Checks on Linux (no Windows, no VMs)

```
bash test/go.sh test ./...          # unit tests: framing, relay, control channel, seed ISO, parsers
bash test/cable-in-docker.sh        # the cable and every measure row, containers in place of VMs
bash test/seed-in-docker.sh         # the seed ISO: mount, label, names, cloud-init schema
bash test/ps-check-in-docker.sh     # run.ps1: parses, 5.1 syntax only, ASCII, one spelling per variable, Find-OpenVmm (x64, arm64), host and exe arch, Smart App Control
bash test/folders-in-docker.sh      # folders (Issue #14 sync, host side) against the real sync.py agent
```

- `cable-in-docker.sh` runs the real `fwd`, `relay`, `serve` and `measure` in containers.
  - Unix sockets stand in for vsock.
  - `serve -hybrid` answers OpenVMM's CONNECT handshake.
  - `test/chop` sits in the zone's stream and splits it at random offsets.
  - It also restarts a forwarder and then the relay; the cable must come back each time. While
    the relay is down, chop closes the zone's streams as vfkit does: the forwarder must back off.
  - `chop -half-open` sits in the gw's stream and passes on the relay's close only when the gw
    writes, as vfkit does. The gw's wire is quiet during the relay restart, so its own keepalive
    must bring it back to the new relay within 4 s, with no idle timeout.
  - It does an MTU 9000 run, and AF_VSOCK dial/listen over the loopback transport (CID 1)
    when the kernel has it.
- These are not checked here, only on Windows:
  - OpenVMM itself: its flags, UEFI boot of Debian, and whether it needs admin
  - the hybrid-vsock handshake as OpenVMM implements it (`OK <port>`, the 2 s timeout)
  - Windows AF_UNIX in Go
  - throughput through virtio-vsock, which has a 64 KiB buffer per connection
  - `run.ps1` beyond parsing and argument quoting
