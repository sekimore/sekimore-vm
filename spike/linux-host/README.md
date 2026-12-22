# spike/linux-host: the gw VM and a zone VM on a Linux host (Issue #39)

Which VMM should sekimore-vm use on Linux, with the same CLI and config as macOS (vz) and Windows
(OpenVMM)? This spike compares five VMMs and prototypes the one it recommends,
**cloud-hypervisor**. The prototype runs the gw VM and one zone VM from the tuned image
(Issue #24) as a normal user: no root, no TAP, no host network stack between the VMs.

```
 gw VM   WAN    <- vhost-user -> relay.py (wan)   <- stream -> passt (user-mode NAT)
 gw VM   wire a <- vhost-user -> relay.py (cable) <- vhost-user -> zone VM (app-a)
 each VM: vsock as a unix socket (hybrid vsock), guest agent on 1024, ssh on 22
 disks:   kernel + boot.cpio; root / config / data on virtio-blk, found by serial
```

## Recommendation: cloud-hypervisor

| Need | Why cloud-hypervisor |
|---|---|
| No root | Runs as any user with read/write `/dev/kvm` (group `kvm`). Every socket is a file in our run dir |
| Cable to a user-space relay | `--net vhost_user=on`: the VMM hands the guest's rings to our process. No TAP |
| vsock, per user | Built-in hybrid vsock over a unix socket, the same `CONNECT <port>` / `<sock>_<port>` convention OpenVMM uses on Windows. No `/dev/vhost-vsock`, no host-wide CIDs |
| Suspend | `pause`, `snapshot`, `restore`. `clock_restore_mode=advance` (the default) moves the guest clock on resume; the Mac needs a guest clock reset |
| TRIM | virtio-blk discard punches holes in raw files (`sparse=on`) |
| Memory return | `--balloon free_page_reporting=on` |
| The tuned image | Direct kernel boot of Debian's arm64 `Image` and amd64 bzImage, with an initrd. UEFI (`CLOUDHV_EFI.fd`) if we ever need it |
| Shipping | One static binary per arch, Apache-2.0 / BSD-3-Clause, Rust. We pin a release and its sha256 |

What it costs us:

- **Every NIC goes through our own vhost-user backend.** cloud-hypervisor's `--net` takes only a
  TAP, TAP fds or vhost-user. So both the cable and the gw VM's WAN go through our relay. The
  product's relay should be Rust on rust-vmm's `vhost-user-backend` and `virtio-queue`;
  `relay.py` is the spike's stand-in.
- **passt's own vhost-user mode is not usable for the gw VM.** passt marks every frame
  "checksum valid" and leaves TCP checksums out (`tcp_vu.c`: `no_tcp_csum = !*c->pcap`;
  `vhost_user.h`: `VIRTIO_NET_HDR_F_DATA_VALID`). That is fine for the gw VM's own connections.
  But the flows it forwards from the gateway container reach the zone VM with bad checksums:
  `TcpInCsumErrors` rose in app-a, and curl through the gateway timed out (passt
  `0.0~git20250503`, Debian 13). Through `relay.py` to passt's stream socket, it works.
- KVM only, so no fallback without `/dev/kvm`. QEMU can stand in for development (below).

## The comparison

For a Linux host running as a normal user (group `kvm`, no root). Sources are below the table.

| | QEMU | cloud-hypervisor | Firecracker | libkrun | crosvm |
|---|---|---|---|---|---|
| Without KVM | TCG | no | no | no | no |
| NIC to a user-space process, no TAP | `-netdev stream` / `dgram` (unix), vhost-user [Q1] | vhost-user only (`tap`, `fd` are TAP) [C1] | no: TAP only [F1] | unixstream / unixgram (passt, gvproxy) [K1] | TAP or vhost-user [X1] |
| vsock as a per-user unix socket | only via vhost-user-vsock + vhost-device-vsock, which QEMU marks unmigratable [Q2][V1]. Kernel vhost-vsock: host-wide CIDs any local user can reach, `/dev/vhost-vsock` group `kvm` [S1] | built in (hybrid) [C2] | built in (hybrid) [F2] | built in (guest port to host socket) [K1] | `/dev/vhost-vsock` [X2], vhost-user |
| virtio-fs | vhost-user-fs + virtiofsd (not run here) | vhost-user-fs + virtiofsd [C3] | none in the API [F4] | built in [K1] | built in (not checked) |
| Save / restore | yes (migrate to a file), but **not with vhost-user-vsock** (measured: refused) | snapshot / restore, clock advanced on restore, vsock connections reset [C4][C2] | snapshot / restore [F3] | none in the API [K2] | "highly experimental" [X3] |
| Discard on raw files | `discard=unmap` | punch hole (`sparse=on`) [C5] | `discard` on writable drives (recent) [F4] | yes [K2] | `sparse=true` [X4] |
| Balloon, free page reporting | `free-page-reporting=on` [Q3] | `free_page_reporting=on` [C6] | yes [F5] | yes [K1] | balloon (reporting not checked) |
| Boot of kernel + initrd + raw | yes, or UEFI | yes (Image, bzImage, PVH), or EDK2 firmware [C7] | kernel + initrd (`initrd_path`) [F4] | libkrunfw's kernel, an external kernel, or firmware [K2] | kernel or BIOS (not checked) |
| Arches (Linux) | all | x86_64, aarch64 [C7] | x86_64, aarch64 | x86_64, aarch64, riscv64 (exp.) [K1] | x86_64, aarch64 |
| Form | process | process, API socket | process, API socket | library: we write the launcher | process |
| Licence | GPL-2.0 | Apache-2.0, BSD-3-Clause | Apache-2.0 | Apache-2.0; libkrunfw LGPL-2.1 + GPL-2.0 kernel [K3] | BSD-3-Clause |
| Maturity (general knowledge, not cited) | decades, every distro | Kata Containers, cloud hosts; frequent releases (v55.0 here) | AWS Lambda / Fargate; narrow on purpose | podman machine, krunkit, muvm | ChromeOS |

Ruled out:

- **Firecracker**: TAP is the only network backend, and creating a TAP needs root or `CAP_NET_ADMIN`.
- **libkrun**: no save/restore, and suspend is a decided feature. Also, it is a library, so we
  would own the launcher.
- **crosvm**: networking is TAP or vhost-user, vsock is `/dev/vhost-vsock`, and snapshots are
  experimental.
- **QEMU**: per-user vsock and suspend exclude each other. vhost-user-vsock is per user but cannot
  be saved. Kernel vhost-vsock can be saved, but any local process can connect to any VM's ports
  through it. It stays the development stand-in, since it runs without KVM.

The commercial desktop app has a libkrun backend; sharing it on Linux would save little. What carries over regardless of the
VMM is the host's side of hybrid vsock (`hvsock.py` here, the Windows kit's `sekivm-cable`), the
guest image and the config disk.

Sources (read 2026-12-22):

- [Q1] QEMU `qemu-options.hx` (`-netdev stream`, `addr.type=unix`, `-netdev vhost-user`): https://gitlab.com/qemu-project/qemu/-/blob/master/qemu-options.hx
- [Q3] QEMU `hw/virtio/virtio-balloon.c` (`free-page-reporting` property)
- [Q2] QEMU `hw/virtio/vhost-user-vsock.c`, `vuv_vmstate` has `.unmigratable = 1`; `hw/virtio/vhost-vsock.c` has a vmstate
- [V1] rust-vmm vhost-device-vsock README, "Live migration": https://github.com/rust-vmm/vhost-device/tree/main/vhost-device-vsock
- [S1] systemd `rules.d/50-udev-default.rules.in`: `KERNEL=="vhost-vsock", GROUP="kvm", MODE="{{DEV_KVM_MODE}}"`
- [C1] cloud-hypervisor v55.0 `vmm/src/config.rs`, `NetConfig::SYNTAX`
- [C2] cloud-hypervisor `docs/vsock.md` ("Live connections are reset on snapshot restore")
- [C3] cloud-hypervisor `docs/fs.md`
- [C4] cloud-hypervisor `docs/snapshot_restore.md` (`clock_restore_mode`)
- [C5] cloud-hypervisor v55.0 `DiskConfig::SYNTAX` (`sparse=on|off`), `block/src/lib.rs` (discard, punch hole)
- [C6] cloud-hypervisor `docs/balloon.md`
- [C7] cloud-hypervisor `README.md` (firmware vs `--kernel`, architectures)
- [F1] Firecracker `docs/network-setup.md` ("supports only a TUN/TAP network backend")
- [F2] Firecracker `docs/vsock.md` (`uds_path`, `<uds_path>_<port>`)
- [F3] Firecracker `docs/snapshotting/snapshot-support.md`
- [F4] Firecracker `src/firecracker/swagger/firecracker.yaml` (`discard`)
- [F5] Firecracker `docs/ballooning.md` (free page reporting and hinting)
- [K1] libkrun `README.md` (platforms, devices, networking)
- [K2] libkrun `include/libkrun.h` (payloads, block device discards, no snapshot call)
- [K3] libkrunfw `README.md`, "License"
- [X1] crosvm book `devices/net.md`; [X2] `devices/vsock.md`; [X3] `SUMMARY.md` ("Snapshotting (highly experimental)"); [X4] `devices/block.md`
- passt source, Debian `0.0~git20250503.587980c`: `tcp_vu.c` (`tcp_vu_prepare(..., !*c->pcap, ...)`), `vhost_user.h` (`VU_HEADER`)

## Run (Linux with KVM)

```
git clone https://github.com/sekimore/sekimore-vm.git
cd sekimore-vm && git checkout sekimore/linux-host
sudo apt install passt openssh-client curl python3     # once (Debian 13 / Ubuntu 24.04 or later)
sudo usermod -aG kvm "$USER"                           # once, if `ls -l /dev/kvm` is not yours; log in again
spike/linux-host/run.sh
```

- It runs as you and refuses root.
- It downloads cloud-hypervisor v55.0 (static, x86_64 or aarch64) into the work dir and checks
  the sha256 pinned in `kit.py`.
- It assembles the tuned image once, about 290 MB to download (`IMAGE_CACHE`, default
  `~/sekimore-vm-spike/linux-host/tuned`). The builder VM runs under cloud-hypervisor.
  - arm64 uses `../vz-wiring/image/lock.json`.
  - x86_64 uses `lock-amd64.json`.
- Not timed on KVM yet; under TCG the steps after the image take about 10 minutes. It needs 4 GiB of
  RAM for the VMs and about 10 GB of disk.
- Results go to `results/<time>/`: `summary.md`, both serial logs, the VMM logs, and the relays'
  counters. `summary.md` masks every IPv4 address except the cable's (passt copies the host's own
  address, router and DNS into the gw VM); the logs are not masked.
- Ubuntu 23.10 and later restrict unprivileged user namespaces. Ubuntu's passt package ships the
  AppArmor profile it needs. A passt built elsewhere may fail to start (`prereq.passt`,
  `setup.passt`).

Knobs (environment):

| Variable | Default | Meaning |
|---|---|---|
| `VMM` | `ch` | `qemu`: QEMU instead (KVM if usable, else TCG). It also needs `VDV=<vhost-device-vsock>` |
| `WORK` | `~/sekimore-vm-spike/linux-host` | disks, sockets, the downloaded binaries |
| `IMAGE_DIR` | | a built image (`Image boot.cpio gw.raw app.raw`) instead of assembling one |
| `CH`, `CH_REMOTE`, `QEMU`, `PASST` | | binaries to use instead |
| `GW_MEM`, `ZONE_MEM`, `CPUS` | 2048, 2048, 2 | per VM |
| `DATA_GB` | 8 | the data disk (sparse) |
| `STEPS` | `cable trim memory pause snapshot halt` | which steps after the boot |
| `TRIM_MB`, `MEM_FILL_MB`, `MEM_WAIT`, `SUSPEND_SECS` | 512, 768, 30, 20 | sizes and waits |
| `READY_TIMEOUT`, `DONE_TIMEOUT`, `HALT_TIMEOUT` | 300 (900 on TCG), 400, 120 | seconds |
| `KEEP` | 0 | 1: keep the VMs up until Enter |
| `RELAY_DEBUG` | 0 | 1: the relays log each vhost-user request with the rings' indices |

While the VMs are up (`KEEP=1`):

```
ssh -i ~/sekimore-vm-spike/linux-host/ssh/id_ed25519 -o StrictHostKeyChecking=no \
  -o ProxyCommand='python3 spike/linux-host/hvsock.py connect ~/sekimore-vm-spike/linux-host/run/app-a.vsock 22' root@app-a
```

## What it measures

| Question | Rows |
|---|---|
| Nothing runs as root; `/dev/kvm` through the group; the binaries and their versions | `prereq.*` |
| The tuned image and the per-VM disks; passt and both relays as the user | `setup.*` |
| Both VMs boot the tuned image: ready, guest agent over hybrid vsock, ssh over vsock | `boot.*`, `ssh.*` |
| Inside the guests: config and data disks, the gw VM's WAN (DHCP, DNS, https), the gateway, and the zone VM's LAN, allowed and denied sites through it | `guest.*` |
| The cable: ping through `relay.py`, no frame dropped or malformed, the zone VM's only route | `cable.*` |
| TRIM: write 512 MiB to the data disk, delete it, `fstrim`; the raw file shrinks back | `trim.data` |
| Free page reporting: the VMM's RSS after the guest fills and frees 768 MiB | `mem.free-page-reporting` |
| Pause and resume: the VMM stops and restarts the rings; the cable still works | `pause.cable` |
| Suspend: snapshot (size, time), halt for 20 s, restore; guest agent, guest clock, cable | `snapshot.*` (cloud-hypervisor); `snapshot.qemu` (QEMU: refused) |
| Halt: poweroff in the guest ends the VMM | `halt.*` |

## Results

### Here: QEMU under TCG, arm64, in a container as uid 1000 (no KVM)

`test/in-docker.sh`, with QEMU 10.0.13, vhost-device-vsock 0.4.0, passt `0.0~git20250503`, and
the tuned image from `../vz-wiring/image/lock.json`.

First run (commit 62730f0): **29 PASS, 0 FAIL**.

- Both VMs ready about 30 s after start (emulated). The guest agent answered over hybrid vsock,
  and ssh worked over vsock 22.
- Inside the guests, every row passed: the gw VM's WAN through `relay.py` and passt, the gateway,
  and app-a's LAN, `pypi.org` allowed and `cloud.debian.org` denied.
- The cable: 0% loss, rtt 1.3 ms (TCG). No frame was dropped or malformed.
- TRIM: `data.raw` went from 67 MiB, to 579 MiB after writing 512 MiB, and back to 67 MiB after
  `rm` + `fstrim`.
- Free page reporting: QEMU's RSS went 1120 -> 1619 -> 861 MiB (idle, filled 768 MiB, 30 s after
  freeing).
- Pause (QMP `stop` / `cont`): the cable worked after it.
- QEMU's snapshot was refused: `State blocked by non-migratable device '…/vhost-user-vsock'`.

Later runs: **25 PASS, 4 FAIL** before the fix below.

- The container network's DNS was down for these runs (`getent hosts deb.debian.org` failed in a
  plain `debian:trixie` container too). So three WAN rows failed: `gw.wan.dns`, `gw.wan.https`
  and `app-a.allow`.
- Free page reporting, measured as RSS / the host's `Shmem`: 1129 / 1186 -> 1615 / 1669 ->
  848 / 897 MiB. The pages really go back to the host, not just out of QEMU's mapping.
- `pause.cable` failed when the pause came after the memory step (the guest logged `virtio_net
  virtio4: input.0:id 87 is not a head!`). **Fixed, and it was `relay.py`.** On `cont`, QEMU
  sends `SET_VRING_ENABLE 1` before the new base and addresses. The relay took that as "running"
  and put a frame that had been waiting during the pause onto the receive ring. QEMU then set the
  base back to the value read at the stop, so that buffer was given to the guest twice. Seen with
  `RELAY_DEBUG=1`, which logs each vhost-user request with the rings' indices. A ring now starts
  only with `SET_VRING_KICK` and stops with `GET_VRING_BASE`, as the vhost-user spec says.
  - It needed a frame to arrive during the pause, which is why the memory step's 30 s wait
    (traffic from the gw VM) mattered.
  - `test_enable_after_stop_does_not_start` fails on the old relay and passes now.
  - After the fix, `STEPS=cable,pause,memory,pause,pause,halt` passes every pause, with no "not
    a head".
  - The product relay needs the same rule (rust-vmm's `vhost-user-backend` follows it).

amd64: the amd64 image (`lock-amd64.json`) was built by `image.py setup --builder
qemu:qemu-system-x86_64` (the builder VM under TCG, 280 s) and booted by the kit with
`ARCH=x86_64` (q35, Debian's bzImage), `STEPS=cable,trim,halt`: 24 PASS. The only FAILs were the
same three WAN rows (DNS down). Boot, guest agent, ssh over vsock, the cable and TRIM passed.
The WAN rows have not passed on amd64 yet.

Also checked here:

- cloud-hypervisor v55.0's own parser accepts the kit's command lines for both VMs, the restore
  line and the builder VM's line. It parses everything before it opens `/dev/kvm`
  (`test/ch-argv.sh`). This caught two errors before any KVM run: `--initramfs`, not `--initrd`,
  and `image_type=raw`, which is now required.
- `relay.py`'s unit tests (`test/relay_test.py`) run against a fake vhost-user frontend. They
  cover both directions intact, the 10-byte header, frames waiting for receive buffers, an
  unplugged or malformed frame, a reconnecting VMM, and a restored VMM (the same memory, the
  saved ring bases). They also cover a listening stream end, an end that dials passt and dials
  again, and the socket's mode.

### Only a Linux machine with KVM can tell

Everything that is cloud-hypervisor itself:

- its vhost-user handshake with `relay.py`
- hybrid vsock as cloud-hypervisor implements it
- discard and free page reporting with `shared=on` memory
- the builder VM under cloud-hypervisor
- above all, snapshot and restore with vhost-user NICs:
  - Does the restored VMM reconnect to the relay and resume the rings?
  - Is the guest clock right (`clock_restore_mode=advance`)?
  - How big is the snapshot and how long does it take?

The real timings and memory also need KVM.

## Files

| File | What |
|---|---|
| `run.sh` | the entry point (`kit.py run`) |
| `kit.py` | prerequisites, the image (via `../vz-wiring/image.py`), disks, passt and the relays, both VMMs' command lines, the steps, `summary.md` |
| `relay.py` | the cable and the WAN: a vhost-user-net backend on each end (or QEMU's stream framing), standard library only |
| `hvsock.py` | the host's side of hybrid vsock: `connect` (ssh ProxyCommand), `request` (the guest agent) |
| `test/relay_test.py` | relay.py against a fake vhost-user frontend |
| `test/kit_test.py` | kit.py's cloud-hypervisor steps (prereq, pause, snapshot, restore) with stub binaries, and the masking of `summary.md` |
| `test/ch-argv.sh` | the kit's cloud-hypervisor command lines through cloud-hypervisor's own parser (`CH=<binary>`) |
| `test/in-docker.sh` | the whole kit under QEMU / TCG in a container, as uid 1000 |

Also changed in `../vz-wiring` for this spike:

- `image.py setup --builder cloud-hypervisor:<path>|qemu:<path>` runs the builder VM on Linux.
- amd64 support:
  - `image/pins-amd64.json` and `image/lock-amd64.json`
  - `image/lock.sh [pins] [out]`
  - the bzImage check
  - `virtio_pci` and `virtio_console` are loaded from the initrd when the kernel has them as modules
- The arm64 image's bytes are unchanged, but its cache key changes (`build.sh` is a component),
  so a Mac reassembles it once.

## Checks

```
python3 test/relay_test.py
python3 test/kit_test.py
CH=<cloud-hypervisor binary> bash test/ch-argv.sh      # e.g. the v55.0 static binary; no KVM needed
IMAGE_DIR=<built image> VDV=<vhost-device-vsock> bash test/in-docker.sh   # ~15 min; builds both if unset
# TEST_ENV='-e ARCH=x86_64 -e STEPS=cable,trim,halt' with an amd64 IMAGE_DIR: the amd64 image under TCG
```
