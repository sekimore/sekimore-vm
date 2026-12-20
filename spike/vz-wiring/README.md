# spike/vz-wiring: gateway and DinD dev in vz VMs (Issue #3)

One run on an Apple-silicon Mac answers: does the [container wiring](../wiring/) work unchanged
in VMs, and can VS Code Remote-SSH reach a dev container inside one?

```
            vz NAT (WAN)
                |
   +------------+-------------+          cable = one socketpair(AF_UNIX, SOCK_DGRAM)
   | gw VM: docker            |          between two vfkit processes, no relay
   |   gw-a (lan0 10.100.1.1) |--cable a-- app-a VM 10.100.1.2: docker -> dev (DinD, sshd)
   |   gw-b (lan0 10.100.2.1) |--cable b-- app-b VM 10.100.2.2: docker -> dev (DinD, sshd)
   +--------------------------+
   Mac --vsock--> app-a 127.0.0.1:2222 --> sshd in dev   (Remote-SSH)
```

## What it proves

| Question | Rows in summary.md |
|---|---|
| A socketpair cable carries frames between two VMs | `app-*.cable` |
| The gateway code runs unchanged in a VM, one container per wire, cable NIC moved in as `lan0` | `gw.wire.*`, `gw.seeded.*` |
| An app VM's only way out is its gateway: apt and Docker Hub work, the rest is blocked | `app-*.apt`, `app-*.wiring.*` |
| The Mac, the gw VM and the other wire are unreachable from an app | `wiring.deny.host.*@<ip>`, `wiring.deny.other.*` |
| ... and that is the gateway, not an empty port: the gw VM reaches a listener on the Mac, the apps do not | `control.mac-listener`, `wiring.deny.host.tcp18080@<mac>` |
| DinD inside the app VM works and nested containers also go through the gateway | `app-*.dev.*` |
| Remote-SSH path: Mac → vsock → dev's sshd | `remote-ssh.docker-info` |
| Time and memory | `*.time.*`, `mem.*` |

## Run

```
./run.sh
```

- Needs macOS 13+ on Apple silicon, Homebrew (installs `vfkit` if missing), `python3`
  (`xcode-select --install` if it asks), about 15 GB free and 8 GB of RAM for the VMs.
- Takes about 20–30 minutes; the first run downloads the Debian image (~0.5 GB).
- Everything goes under `~/sekimore-vm-spike` (`SPIKE_WORK=` to change). Nothing else is installed.
- While the app VMs run, a listener on the Mac's vz NAT address (port 18080) serves as a positive
  control. If macOS asks whether python3 may accept connections, allow it.
- At the end it prints a one-line summary and keeps the VMs up until you press Enter.
  Ctrl-C stops the VMs at any time.

```
./run.sh clean   # stop the VMs, delete ~/sekimore-vm-spike
```

Knobs: `GW_MEM` / `APP_MEM` (MiB, 2048 / 3072), `GW_CPUS` / `APP_CPUS` (2), `DISK_GB` (20),
`BOOT_TIMEOUT` / `GW_TIMEOUT` / `APP_TIMEOUT` (s: 300 / 2400 / 3600), `GW_IMAGE`, `SPIKE_GUI=1`
(a window per VM, to watch a boot that prints nothing: a `*.boot` FAIL row), `VFKIT=`, `PYTHON=`.

## Paste back into Issue #3

- `results/<timestamp>/summary.md` (the whole file)
- When something FAILed: the `serial-*.log` of that VM (last 100 lines) and `vfkit-*.log`
- Whether VS Code connected (below)

## Try VS Code Remote-SSH (while the VMs are up)

1. Add `Include ~/sekimore-vm-spike/ssh/config` at the top of `~/.ssh/config`
2. In VS Code settings: `"remote.SSH.localServerDownload": "always"`
   (the gateway does not allow the VS Code server download from the VM)
3. Remote-SSH: Connect to Host → `spike-dev-a`

Debug shells: `ssh -F ~/sekimore-vm-spike/ssh/config spike-gw` (or `spike-app-a`, `spike-app-b`);
then `sudo cat /var/log/spike.log /var/log/cloud-init-output.log`.

## Choices

- **Stock Debian 13 genericcloud arm64 + vfkit**, not our own kernel: reaches a Mac run sooner.
  An earlier minimal guest kernel had `CONFIG_VIRTIO_NET` off and no sshd. The cloud kernel
  (6.12 `cloud-arm64`) has virtio-net/blk/console/vsock and every netfilter module the gateway uses
  (checked against its config here).
- **Cables are socketpairs** handed to vfkit as `virtio-net,fd=`: one parent (`kit.py launch`)
  creates them and starts every vfkit. No relay process, no root, no vmnet.
- **Seeds**: cloud-init NoCloud ISO (`hdiutil makehybrid`, label `cidata`). The user-data is
  generated as JSON (valid YAML) with the guest scripts embedded as base64.
- **Gateway allow list** per wire: Debian mirrors, Docker Hub (`registry-1.docker.io`,
  `auth.docker.io`, `production.cloudflare.docker.com`, `production.cloudfront.docker.com`, its R2 bucket), `pypi.org`,
  `.pythonhosted.org`. `cloud.debian.org` is the denied-but-reachable domain.

## Files

| File | Role |
|---|---|
| `run.sh` | the whole run on the Mac (bash 3.2) |
| `kit.py` | topology (MACs, wires, allow list), seeds, disk growth, the vfkit launcher |
| `guest/gw-setup.sh` | gw VM: modules, docker, one gateway per wire, cable NIC → `lan0` |
| `guest/app-setup.sh` | app VM: vsock forwarders, apt via the gateway, wiring test, dev |
| `guest/dev/` | the dev image: Debian + docker.io + openssh-server |
| `test/` | Linux checks that need no Mac (below) |

## Checked on Linux (no vz here)

```
bash test/dry-run.sh                                   # run.sh end to end with a fake vfkit
uv run -q --with pyyaml python test/check_seed.py      # seeds parse, embedded files intact
bash test/gw-setup-in-docker.sh                        # gw-setup.sh in a container stand-in
```

`gw-setup-in-docker.sh` runs the real `gw-setup.sh` (except `modprobe`, which a container
cannot do) and gets 16 PASS per host target plus `deb.debian.org` over https and http through
the gateway. The module names were checked against the 6.12.117 `cloud-arm64` package; the
image ships 6.12.122.

Only the Mac run can tell:

- EFI boot of the image under vz; growpart to `DISK_GB`
- `/dev/hvc0` as the serial console; `hdiutil`'s ISO found by cloud-init
- frames over a socketpair between two vfkit processes; the vsock `connect` direction
- `modprobe` of the gateway's modules on the cloud kernel
- Docker Hub pulls through the gateway (not reachable through it here) and `docker build`
  with Debian's docker.io without buildx (legacy builder)
- timings and memory

When a row FAILs, `run.sh` saves both gateways' logs as `gateway-gw-*.log` next to the summary.
