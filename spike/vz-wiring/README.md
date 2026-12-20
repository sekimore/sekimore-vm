# spike/vz-wiring: gateway and DinD dev in vz VMs (Issues #3, #7)

One run on an Apple-silicon Mac answers: does the [container wiring](../wiring/) work unchanged
in VMs, can VS Code Remote-SSH reach a dev container inside one, do `git clone` and
`docker compose` work in dev, and what does each hop cost in throughput?

```
            vz NAT (WAN)
                |
   +------------+-------------+          cable = one socketpair(AF_UNIX, SOCK_DGRAM)
   | gw VM: docker            |          between two vfkit processes, no relay
   |   gw-a (lan0 10.100.1.1) |--cable a-- app-a VM 10.100.1.2: docker -> dev (DinD, sshd)
   |   gw-b (lan0 10.100.2.1) |--cable b-- app-b VM 10.100.2.2: docker -> dev (DinD, sshd)
   |   gw-c (lan0 10.100.3.1) |--cable c-- app-c VM 10.100.3.2: docker -> dev (DinD, sshd)
   +--------------------------+
   Mac --vsock--> app-a 127.0.0.1:2222 --> sshd in dev   (Remote-SSH)
```

## What it proves

| Question | Rows in summary.md |
|---|---|
| A socketpair cable carries frames between two VMs | `app-*.cable` |
| The gateway code runs unchanged in a VM, one container per wire, cable NIC moved in as `lan0` | `gw.wire.*`, `gw.seeded.*` |
| An app VM's only way out is its gateway: apt and Docker Hub work, the rest is blocked | `app-*.apt`, `app-*.wiring.*` |
| The Mac, the gw VM, every other app VM and every other gateway are unreachable from an app | `wiring.deny.host.*@<ip>`, `wiring.deny.other.*@<ip>` |
| ... and that is the gateway, not an empty port: the gw VM reaches a listener on the Mac, the apps do not | `control.mac-listener`, `wiring.deny.host.tcp18080@<mac>` |
| DinD inside the app VM works and nested containers also go through the gateway | `app-*.dev.*` |
| Remote-SSH path: Mac → vsock → dev's sshd | `remote-ssh.docker-info` |
| `git clone` over https from dev through each gateway | `app-*.dev.git.clone` |
| `docker compose up -d` of a two-service project in dev, the client reaches the web service by name, `down` cleans up | `app-a.dev.compose.*` |
| Throughput per hop (Mbit/s): vz NAT, + cable and gateway, + docker bridge, + nested bridge; the cable alone (iperf3); its MTU | `net.*`, `app-*.cable.mtu`, `gw.wire.*` |
| Time and memory (RSS, macOS physical footprint, guest used and buff/cache) | `*.time.*`, `mem.*` |

With `SHARE=1`, the same run also answers Issue #4 for macOS: [the work folder share](#share1-the-work-folder-over-nfs-issue-4).

## Run

```
./run.sh
```

- Needs macOS 13+ on Apple silicon, Homebrew (installs `vfkit` if missing), `python3`
  (`xcode-select --install` if it asks), about 20 GB free and 11 GB of RAM for the VMs
  (gw 2 GiB + 3 app VMs × 3 GiB; `APP_MEM=2048` brings it to 8 GiB).
- Takes about 25–35 minutes; the first run downloads the Debian image (~0.5 GB).
- Everything goes under `~/sekimore-vm-spike` (`SPIKE_WORK=` to change). Nothing else is installed.
- While the app VMs run, a listener on the Mac's vz NAT address (port 18080) serves as a positive
  control. If macOS asks whether python3 may accept connections, allow it.
- At the end it prints a one-line summary and keeps the VMs up until you press Enter.
  Ctrl-C stops the VMs at any time.

```
./run.sh clean   # stop the VMs, delete ~/sekimore-vm-spike
```

Knobs: `GW_MEM` / `APP_MEM` (MiB, 2048 / 3072), `GW_CPUS` / `APP_CPUS` (2), `DISK_GB` (20),
`BOOT_TIMEOUT` / `GW_TIMEOUT` / `APP_TIMEOUT` (s: 300 / 3000 / 4200), `GW_IMAGE`, `NET_URL` (the
file for the download rows), `SPIKE_GUI=1` (a window per VM, to watch a boot that prints nothing:
a `*.boot` FAIL row), `VFKIT=`, `PYTHON=`.

## Paste back into Issue #7

- `results/<timestamp>/summary.md` (the whole file)
- When something FAILed: the `serial-*.log` of that VM (last 100 lines) and `vfkit-*.log`
- Whether VS Code connected (below)

## Try VS Code Remote-SSH (while the VMs are up)

1. Add `Include ~/sekimore-vm-spike/ssh/config` at the top of `~/.ssh/config`
2. In VS Code settings: `"remote.SSH.localServerDownload": "always"`
   (the gateway does not allow the VS Code server download from the VM)
3. Remote-SSH: Connect to Host → `spike-dev-a`

Debug shells: `ssh -F ~/sekimore-vm-spike/ssh/config spike-gw` (or `spike-app-a`, `-b`, `-c`);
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
  `.pythonhosted.org`, `github.com` (`git clone` over https uses only github.com, not
  `codeload.github.com`). `cloud.debian.org` is the denied-but-reachable domain.
- **Three app VMs**: each runs the wiring test against both other app VMs and both other
  gateways (`deny.other.*@<ip>`), so isolation is shown between every pair of wires, not just one.
- **Clone in every app VM, compose in app-a only**: the clone
  ([octocat/Hello-World](https://github.com/octocat/Hello-World), tiny and stable) shows github.com
  passes each gateway. The compose project (`guest/dev/compose.yaml`: `nginx:alpine` serving the
  clone, an `alpine` client that fetches its README by service name and prints the sha256) adds a
  Docker Hub pull, and all VMs pull through the Mac's one address, where anonymous pulls are
  rate-limited. One VM answers whether compose works in dev. Debian trixie's `docker-compose`
  package (2.26) installs the `docker compose` plugin; images only, so no buildx is needed.
- **dev's inner dockerd** gets `--default-address-pool base=172.29.0.0/16,size=24`: otherwise its
  first compose network could be 172.17.0.0/16, the outer docker0 that dev itself sits on.
- **Throughput** is measured by `run.sh` at the end, one hop at a time while the app VMs are idle:
  the same ~38 MB file (`NET_URL`, `Contents-all.gz` on deb.debian.org, an allowed domain) from
  the gw VM (vz NAT only), app-a (+ cable + gw-a), dev and a container nested in dev, then the gw
  VM again (CDN cache warm). Then iperf3 over the cable alone, 10 s each way, between app-a and a
  server on lan0 in gw-a's netns. The gateway's INPUT policy is DROP, so `guest/gw-iperf.sh`
  inserts a **temporary ACCEPT for tcp 5201 from 10.100.1.2 on lan0 only** (comment
  `spike-iperf`, with the gateway container's own `iptables`) and deletes it right after; the
  `net.iperf.cleanup` row says whether it is gone. Every step is bounded by a guest-side
  `timeout`; a failed one gives an INFO "not measured" row.

## SHARE=1: the work folder over NFS (Issue #4)

```
SHARE=1 ./run.sh                  # everything above, then step 9
SHARE=1 SPIKE_WIRES=a ./run.sh    # gw + app-a only: shorter, 5 GiB of RAM for the VMs
```

```
Mac, as you (no sudo)                                    app-a VM
mount_nfs 127.0.0.1:<p>  ~/sekimore-vm-spike/mnt/g4
  -> share.py fwd 127.0.0.1:<p> -> vfkit's socket --vsock 2049--> socat -> nfsd 127.0.0.1:2049
                       :<q>                  (mountd, v3) --vsock 20048--> socat -> mountd
nfsd exports /srv/export/guarded = workfs view of /srv/work   (regular files and directories only)
             /srv/export/plain   = /srv/work itself           (the baseline)
```

The VM gets no route to the Mac: the host connects to the VM's vsock, never the other way.
(The virtio-fs directory below is the exception, for the timing comparison only: app-a can
write to `vm/app-a/vfs` on the Mac for the whole run.)

| Question | Rows in summary.md |
|---|---|
| Does `mount_nfs` work as a normal user? v4 (one port) and v3 (port + mountport); with a reserved source port (the default) or `noresvport` | `share.mount.g4`, `share.mount.g3` (and `.resvport` / `.noresvport` with mount_nfs's words when a try fails) |
| Read-write from the Mac: create, append, mtime, rename, unlink, mkdir/rmdir, a file the VM wrote, edit in place, chmod +x, 32 MiB | `share.g*.rw.*` |
| Owners and modes as the Mac sees them, and as the VM sees the Mac's files | `share.g*.owner.*`, `share.g*.vm-view`, `share.g*.vm.*` |
| Links the VM made (absolute and `../../..` to a canary file on the Mac, a link to a link, one made after the mount, a seen file swapped for a link): visible as symlinks? followed? | `share.<mount>.link.*`, `share.<mount>.follow.*` (guarded: PASS/FAIL; plain: INFO, the baseline) |
| setuid / setgid bits, a device node, a FIFO, a socket; opening the device (nodev); creating a symlink from the Mac | `share.<mount>.special.*`, `share.plain.nodev.open`, `share.<mount>.host-symlink` |
| A client-side guard: does this macOS take `nosymfollow`, and does it stop the following? | `share.mount.plain-nosymfollow`, `share.plain-nosymfollow.follow.*`, `share.client.man` |
| Who else can connect: the source ports and AUTH_SYS uids the kernel uses; whether `lsof` shows its socket; whether a user process can bind a port below 1024; the forwarder's enforce mode (only this uid) | `share.fwd.*` |
| AppleDouble (`._*`) and `.DS_Store` files left in the VM | `share.appledouble` |
| Timings: 2,000 small files and a stat walk of a git/git clone (cold, warm) on the VM's disk, through workfs in the VM, on virtio-fs, and from the Mac over each mount; `git status` in the VM | `share.bench.*` |
| Unmount as a user; the VM stopped under a mount: does `ls` hang, does `umount` / `umount -f` / `diskutil unmount force` work | `share.umount.*`, `share.vmstop.*` |

Choices:

- **Kernel nfsd (v3 + v4) in the VM**, not a user-space server: we found none in trixie with a
  switch to hide symlinks (none known in nfs-ganesha; unfs3 is gone; its rclone predates `serve nfs`). The
  cloud kernel ships `nfsd.ko`; FUSE and virtio-fs are built in. nfsd listens on 127.0.0.1 only.
  Exports: `insecure` (connections come from socat's ephemeral port), `all_squash` to uid 1000
  (the Mac's uid means nothing in the VM), an `fsid=0` root so the v4 paths are `/guarded` and
  `/plain`, grace and lease time 10 s (a fresh server refuses v4 opens during grace).
- **workfs** (`guest/share/workfs.c`, libfuse 3, built in the VM) is the guarded view: only regular
  files and directories exist (lookup, getattr, readdir); 07000 bits cleared; symlink, link,
  readlink and mknod of anything but a regular file refused; create opens an existing name only
  if it is a regular file (not a hidden FIFO or device node); every path opened with `openat2(RESOLVE_BENEATH |
  RESOLVE_NO_SYMLINKS)`, so the daemon never follows a link either. It runs as uid 1000.
  nfsd exports it with `fsid=` and `noforget` (nfsd hands out handles for inodes the FUSE kernel
  has forgotten); it raises its fd limit (nfsd's file cache keeps files open: EMFILE at 1024).
- **This guard holds only while the VM's root plays along.** The premise is a hostile VM, and its
  root can stop workfs and serve `/srv/work` itself: that is the plain export, measured here as
  the baseline. A guarantee has to come from the Mac: the client options measured here
  (`nosymfollow` if this macOS has it, `nosuid,nodev`, `nobrowse`), or a forwarder that reads the
  NFS replies and drops links (not built).
- **share.py fwd**: one per port, on 127.0.0.1:<random>, started by run.sh as you. It logs each
  connection's source port and the AUTH_SYS uids of the calls; with `run/fwd-enforce` present it
  cuts off any call that is not your uid, and any record whose first fragment is not a whole call
  header (tested once near the end, then off again).
  Who is connecting cannot be asked: `LOCAL_PEERCRED` works on unix sockets only (mount_nfs
  takes an address and port), and `proc_pidinfo` shows only this user's processes, while the
  kernel's NFS socket probably belongs to no process at all (`share.fwd.lsof` will tell). The
  rows show what the forwarder can tell instead.
- **Mount options** (from memory, to be confirmed): `soft,intr,timeo=20,retrans=3` so a call fails
  instead of hanging when the VM is gone, `nosuid,nodev`, `nobrowse` (no Finder or Spotlight);
  `locallocks` on v3 (no lockd through the forwarder). `SHARE_MOUNT_OPTS=` replaces them.
- **Nothing can freeze the run**: every command that touches a mount runs under `tmo` (share.sh),
  which never reads a pipe and gives up on a process stuck in an NFS call (listed in `share.stuck`).
  Mounts live in `~/sekimore-vm-spike/mnt/`; finish, Ctrl-C and `clean` unmount them first
  (`umount`, `umount -f`, `diskutil unmount force`) and `clean` deletes nothing while one is left.
- **The checks never write through a link**: on the plain export the VM may plant one under any
  name the check uses, so writes are `O_NOFOLLOW` (and `O_EXCL` for new files, one set of names
  per mount); only the `follow.*` rows read through links, on purpose (their targets are the canary).
- **No git on the Mac over the share**: `.git/config` (`core.fsmonitor`, hooks) would run commands
  on the Mac. The Mac's timing is `bench.py`, the same stat walk as in the VM.
- **virtio-fs** (a Mac directory in app-a, `vm/app-a/vfs`) is there for the timing comparison only.
  vfkit's `virtio-fs,sharedDir=,mountTag=` is from memory: if app-a does not boot, rerun with
  `SHARE_VIRTIOFS=0`.
- workfs runs as a systemd unit of its own (`spike-workfs`, in the foreground), like the socat
  relays, so nothing that cleans up after cloud-init stops it. With `SHARE=1`, `APP_TIMEOUT`
  defaults to 10800 s (the share setup's own worst case added).
- Knobs: `SHARE_FILES` (2000), `SHARE_REPO_URL` (git/git), `SHARE_HANG_TIMEOUT` (120 s for `ls`
  after the VM stops), `SHARE_FINDER=1` (pause before the VM stops, to try Finder's
  `nfs://127.0.0.1:<port>/guarded`; v4 only, a URL has no mountport).

Paste back into Issue #4: `summary.md`; when a share row FAILs, also `run/fwd-*.log` and
`run/mount-*.out` from `~/sekimore-vm-spike`.

## Files

| File | Role |
|---|---|
| `run.sh` | the whole run on the Mac (bash 3.2) |
| `kit.py` | topology (MACs, wires, allow list), seeds, disk growth, the vfkit launcher |
| `guest/gw-setup.sh` | gw VM: modules, docker, one gateway per wire, cable NIC → `lan0` |
| `guest/gw-iperf.sh` | gw VM: iperf3 server in a gateway's netns and its temporary ACCEPT rule |
| `guest/net-download.sh` | gw / app VM: one timed download from the VM, dev or a nested container |
| `guest/app-setup.sh` | app VM: vsock forwarders, apt via the gateway, wiring test, dev, clone, compose |
| `guest/dev/` | the dev image: Debian + docker.io + docker-compose + git + openssh-server; the compose project |
| `share.sh` | SHARE=1, on the Mac: forwarders, mounts, checks, timings, unmount (sourced by run.sh) |
| `share.py` | SHARE=1, on the Mac: the forwarder, an RPC probe, the checks on a mount |
| `guest/share/` | SHARE=1, in app-a: `share-setup.sh` (apt, server, fixtures, clone, in-VM timings), `share-server.sh` (nfsd + workfs + socat), `workfs.c`, `hostile.sh`, `bench.py` (also run on the Mac) |
| `test/` | Linux checks that need no Mac (below) |

## Checked on Linux (no vz here)

```
bash test/dry-run.sh                                   # run.sh end to end with a fake vfkit
uv run -q --with pyyaml python test/check_seed.py      # seeds parse, embedded files intact
bash test/gw-setup-in-docker.sh                        # gw-setup.sh in a container stand-in
bash test/dev-in-docker.sh                             # dev: app-setup.sh's clone + compose block
bash test/share-in-docker.sh                           # SHARE=1: the VM side and the forwarder, Linux client
```

`dry-run.sh` also runs `SHARE=1 SPIKE_WIRES=a` with a stand-in `mount_nfs` (a refused
`resvport`, a refused `nosymfollow`, a busy `umount`, an `ls` that hangs after the VM stops).
`share-in-docker.sh` runs the real `share-setup.sh` in one privileged container (nfsd + workfs,
unix sockets instead of vsock, a local 5,000-file repository instead of git/git) and, in another,
the forwarder as uid 501 and Linux's NFS client over v4 and v3: 58 checks, among them every link
hidden on the guarded export and followed to the canary on the plain one, `O_CREAT` refused
over a hidden FIFO, device node and link, no stale handle after `drop_caches`, uid 0 cut off in enforce mode, and a soft mount failing in seconds and unmounting
once the server is gone, over v4.0 and v3.

`gw-setup-in-docker.sh` runs the real `gw-setup.sh` (except `modprobe`, which a container
cannot do) with three wires and gets 20 PASS per host target (12, plus 4 for the two other
apps and 4 for the two other gateways), `deb.debian.org` over https and
http through the gateway, a download through gw-a, and iperf3 both ways over the cable with
`gw-iperf.sh` (a listening server is unreachable without the rule; 5201 is closed after `stop`). `dev-in-docker.sh` builds dev,
loads the host's alpine and nginx:alpine into it, runs the clone + compose block of
`app-setup.sh` (cloning straight from GitHub) and checks the compose network is in 172.29.0.0/16. The module names were checked against the 6.12.117 `cloud-arm64` package; the
image ships 6.12.122.

Only the Mac run can tell:

- EFI boot of the image under vz; growpart to `DISK_GB`
- `/dev/hvc0` as the serial console; `hdiutil`'s ISO found by cloud-init
- frames over a socketpair between two vfkit processes; the vsock `connect` direction
- `modprobe` of the gateway's modules on the cloud kernel
- Docker Hub pulls through the gateway (not reachable through it here) and `docker build`
  with Debian's docker.io without buildx (legacy builder); whether 3 VMs' pulls hit Docker Hub's
  anonymous rate limit
- `git clone` from github.com through the gateway (here github.com resolves to a private relay
  address, which the gateway refuses)
- that the gateway leaves the `spike-iperf` ACCEPT rule alone while it is there, and iperf3's
  summary lines as parsed by `run.sh` (the dry-run's are from memory; the stand-in's matched)
- `footprint` / `vmmap` output for the VirtualMachine processes without sudo
- timings, throughput and memory

Only the Mac run can tell, for SHARE=1: whether `mount_nfs` works as a user at all and with which
version and options; what macOS does with symlinks, setuid bits and device nodes on such a mount,
and whether it has `nosymfollow`; NFS over vfkit's vsock; whether a user process can bind a port
below 1024; what `lsof` shows; AppleDouble files; the timings; what a stopped VM does to the mount;
the git/git clone through the gateway; virtio-fs in the cloud kernel and vfkit's syntax for it; workfs
as a systemd unit (the container stand-in has no systemd). The `mount_nfs` options and
the macOS man page words above are from memory.

When a row FAILs, `run.sh` saves both gateways' logs as `gateway-gw-*.log` next to the summary.
