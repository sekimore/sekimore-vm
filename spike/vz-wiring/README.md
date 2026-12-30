# spike/vz-wiring: gateway and DinD dev in vz VMs (Issues #3, #7, #12, #4, #14, #8, #26)

One run on an Apple-silicon Mac answers: does the [container wiring](../wiring/) work unchanged
in VMs, can VS Code Remote-SSH reach a dev container inside one, do `git clone` and
`docker compose` work in dev, and what does each hop cost in throughput?

```
   gvproxy on the Mac (WAN, user-space NAT; WAN=vznat: vz NAT)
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
| The gw VM's WAN works under a VPN on the Mac (Issue #12): DHCP, DNS, https through gvproxy; gvproxy's API closed to the gw VM; whether the gw VM reaches the Mac's 127.0.0.1 | `gw.wan.*`, `gvproxy.*`, `control.gvproxy-gateway` |
| DinD inside the app VM works and nested containers also go through the gateway | `app-*.dev.*` |
| Remote-SSH path: Mac → vsock → dev's sshd | `remote-ssh.docker-info` |
| `git clone` over https from dev through each gateway | `app-*.dev.git.clone` |
| `docker compose up -d` of a two-service project in dev, the client reaches the web service by name, `down` cleans up | `app-a.dev.compose.*` |
| Throughput per hop (Mbit/s): the WAN (gvproxy or vz NAT), + cable and gateway, + docker bridge, + nested bridge; the cable alone (iperf3); its MTU | `net.*`, `app-*.cable.mtu`, `gw.wire.*` |
| Time and memory (RSS, macOS physical footprint, guest used and buff/cache) | `*.time.*`, `mem.*` |

With `SHARE=1`, the same run also answers Issue #4 for macOS: [the work folder share](#share1-the-work-folder-over-nfs-issue-4).
With `SYNC=1` (instead), Issue #14: [the work folder synced to a folder on the Mac](#sync1-the-work-folder-synced-to-a-folder-on-the-mac-issue-14).
With `NAMES=1` (alone or with either), Issue #5: [services in the VMs by name in the Mac's browser](#names1-services-in-the-vms-by-name-issue-5).
With `MEM=1` (alone), Issue #8: [giving idle VM memory back to macOS](#mem1-giving-idle-vm-memory-back-to-macos-issue-8).
With `GITSYNC=1` (alone), Issue #25: [git over the work folder sync, and the shared-folder candidates](#gitsync1-git-over-the-work-folder-sync-issue-25).
With `HUMAN=1` (alone), Issue #9: [the human VM's environment from the agent's reviewed definition](#human1-the-human-vms-environment-from-the-agents-definition-issue-9).
With `IMAGE=1` (alone), Issue #24: [the tuned image, assembled once and cached](#image1-the-tuned-image-assembled-once-issue-24).
With `ONEVM=1` (alone, instead of the app VMs), Issue #29: [both zones as two containers in one VM](#onevm1-both-zones-as-two-containers-in-one-vm-issue-29).
With `SUSPEND=1` (alone, one zone VM), Issue #26: [suspend and resume a zone VM](#suspend1-suspend-and-resume-a-zone-vm-issue-26).
With `DISK=1` (alone, ONEVM=1's zone VM), Issue #34: [disk growth in a zone VM](#disk1-disk-growth-in-a-zone-vm-issue-34).
With `WIRE=1` (alone, ONEVM=1's zone VM), Issue #43: [attacks on a wire, wires for new projects](#wire1-attacks-on-a-wire-wires-for-new-projects-issue-43).
With `CABLE=vsock` (WIRE=1 with the wires over vsock), Issues #43, #59: [the wires over vsock and a relay](#cablevsock-the-wires-over-vsock-and-a-relay-issues-43-59).

## Run

```
./run.sh
```

- Needs macOS 13+ on Apple silicon, Homebrew (installs `vfkit` if missing), `python3`
  (`xcode-select --install` if it asks), about 20 GB free and 11 GB of RAM for the VMs
  (gw 2 GiB + 3 app VMs × 3 GiB; `APP_MEM=2048` brings it to 8 GiB).
- gvproxy (the gw VM's WAN): `GVPROXY=`, else `gvproxy` on PATH, else podman's copy
  (Homebrew's podman formula installs `/opt/homebrew/opt/podman/libexec/podman/gvproxy`; podman's
  installer `/opt/podman/bin/gvproxy`, from memory), each only if `-version` says v0.9.0 or later;
  else run.sh downloads the pinned release (v0.9.1 `gvproxy-darwin`, sha256 checked; a universal
  binary with a signed arm64 slice) into `~/sekimore-vm-spike/bin`. Homebrew has no gvproxy
  formula of its own. No admin rights needed.
- Takes about 25–35 minutes; the first run downloads the Debian image (~0.5 GB).
- Everything goes under `~/sekimore-vm-spike` (`SPIKE_WORK=` to change), except each run's results:
  `results/<timestamp>/` next to `run.sh` (`SPIKE_RESULTS=` to change; ignored by git). Nothing else is installed.
- While the app VMs run, a listener on one of the Mac's addresses (port 18080) serves as a
  positive control: the address of the default route (the VPN's when the VPN takes the default
  route; with `WAN=vznat`, vz NAT's host side). That address is on a real network, so its peers
  can connect to the listener for the run too (it accepts and closes). If macOS asks whether
  python3 may accept connections, allow it.
- At the end it prints a one-line summary and keeps the VMs up until you press Enter.
  Ctrl-C stops the VMs at any time.

```
./run.sh clean   # stop the VMs, delete ~/sekimore-vm-spike (results/ stays)
```

Knobs: `WAN` (`gvproxy`, or `vznat` for vz's NAT), `GVPROXY` (path), `GW_MEM` / `APP_MEM` (MiB, 2048 / 3072), `GW_CPUS` / `APP_CPUS` (2), `DISK_GB` (20),
`BOOT_TIMEOUT` / `GW_TIMEOUT` / `APP_TIMEOUT` (s: 300 / 3000 / 4200), `GW_IMAGE`, `NET_URL` (the
file for the download rows), `SPIKE_GUI=1` (a window per VM, to watch a boot that prints nothing:
a `*.boot` FAIL row), `VFKIT=`, `PYTHON=`.

## Paste back into Issue #7

- `spike/vz-wiring/results/<timestamp>/summary.md` (the whole file)
- When something FAILed: the `serial-*.log` of that VM (last 100 lines) and `vfkit-*.log`
- Whether VS Code connected (below)

For Issue #12 (VPN): the same `summary.md` and `gvproxy.log` next to it, and whether the VPN was up.

## Try VS Code Remote-SSH (while the VMs are up)

1. Add `Include ~/sekimore-vm-spike/ssh/config` at the top of `~/.ssh/config`
2. In VS Code settings: `"remote.SSH.localServerDownload": "always"`
   (the gateway does not allow the VS Code server download from the VM)
3. Remote-SSH: Connect to Host → `spike-dev-a`

Debug shells: `ssh -F ~/sekimore-vm-spike/ssh/config spike-gw` (or `spike-app-a`, `-b`, `-c`;
all over vsock, so also when the WAN is down);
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
  the gw VM (the WAN only: gvproxy, or vz NAT with `WAN=vznat`; vz NAT gave ~680 Mbit/s in #7), app-a (+ cable + gw-a), dev and a container nested in dev, then the gw
  VM again (CDN cache warm). Then iperf3 over the cable alone, 10 s each way, between app-a and a
  server on lan0 in gw-a's netns. The gateway's INPUT policy is DROP, so `guest/gw-iperf.sh`
  inserts a **temporary ACCEPT for tcp 5201 from 10.100.1.2 on lan0 only** (comment
  `spike-iperf`, with the gateway container's own `iptables`) and deletes it right after; the
  `net.iperf.cleanup` row says whether it is gone. Every step is bounded by a guest-side
  `timeout`; a failed one gives an INFO "not measured" row.

## The gw VM's WAN: gvproxy (Issue #12)

With a VPN up on the Mac, vz NAT stopped carrying the gw VM's traffic (curl in the gw VM timed
out, the Mac's own got 200). vz NAT forwards in the kernel and does not follow the VPN's routes.
gvproxy ([gvisor-tap-vsock](https://github.com/containers/gvisor-tap-vsock)) is a user-space
stack: every TCP/UDP flow of the gw VM is dialled again by the gvproxy process on the Mac, so it
follows the Mac's routes and DNS like any app.

```
gw VM WAN NIC (02:5e:c0:00:00:01) -- vfkit virtio-net,unixSocketPath=run/gw-wan.sock
  -- gvproxy -config run/gvproxy.json (192.168.127.0/24) -- sockets of the gvproxy process -- Mac's routes
```

| | gvproxy (default) | vz NAT (`WAN=vznat`) |
|---|---|---|
| gw VM | 192.168.127.2 (static lease for its MAC) | DHCP from vz, 192.168.64.x |
| router, DNS | 192.168.127.1 (gvproxy; DNS forwarded to the Mac's resolver) | 192.168.64.1 |
| the Mac, from the gw VM | its own addresses, dialled by gvproxy | vz NAT's host side (192.168.64.1) and its addresses |
| `HOSTS` for `deny.host.*` | Mac's default-route address, 192.168.127.1, 192.168.127.254, gw VM, wan-<x> | 192.168.64.1, gw VM, wan-<x> |
| ssh to the gw VM | vsock 22 (both) | vsock 22 (both) |

Choices (vfkit 0.6.4 and gvproxy v0.9.1 read from their sources, not from memory):

- **A config file** (`kit.py gvproxy-config`, JSON is YAML) instead of flags: without one, gvproxy
  forwards 127.0.0.1:2222 on the Mac to the guest's sshd and maps 192.168.127.254 to the Mac's
  127.0.0.1. The config keeps neither: `nat` maps .254 to itself and `gatewayVirtualIPs` lists only
  the gateway (both fall back to the loopback mapping when empty), so .254 gets no ARP reply.
  `gvproxy.host-loopback` checks that the gw VM does not reach a listener on the Mac's 127.0.0.1
  via .254. Raw frames to 127.0.0.1, 0.0.0.0 and .254 are checked in `gvproxy-in-docker.sh` only.
- **An API token** (`run/gvproxy.token`, 0600): gvproxy serves `/services/forwarder/expose` to the
  guest on 192.168.127.1:80, which without a token lets the gw VM open listeners on the Mac
  (`gvproxy-in-docker.sh` shows it). `gvproxy.api` wants 401.
- **Positive controls**: the gw VM reaches the Mac's listener on the default route's address
  (dialled by gvproxy: the Mac connects to itself) and gvproxy's 192.168.127.1:80; the app VMs reach
  neither (`deny.host.tcp18080@<mac>`, `deny.host.tcp80@192.168.127.1`).
- `gw.wan.dns` and `gw.wan.https` (in the gw VM, before apt) tell name lookup and the connection apart.
- `summary.md` shows the Mac's listener address as `<mac-addr>` (under gvproxy it is a LAN's or a
  VPN's) and the home directory as `~`. The other files next to it do not mask anything.
- From memory, to be confirmed by the Mac run: the shape of `route -n get default` (`interface:`)
  and `ifconfig` (`inet <addr>`) that run.sh reads (the shims copy the same memory), and that curl
  sets no quarantine flag on the downloaded gvproxy.
- gvproxy starts before the gw VM (vfkit connects at start) and stops after the vfkits on finish
  and `clean` (a Ctrl-C in the terminal reaches it directly). Its log is `gvproxy.log` next to the summary. MTU 1500, as vz NAT.
- Elsewhere: gvproxy also ships for Linux and Windows. On Linux QEMU attaches with
  `-listen-qemu`; OpenVMM on Windows has no socket backend known to us (to be checked there).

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

## SYNC=1: the work folder synced to a folder on the Mac (Issue #14)

```
SYNC=1 SPIKE_WIRES=a ./run.sh     # gw + app-a, then step 10 (not together with SHARE=1)
```

```
Mac, as you (no sudo)                                              app-a VM
~/sekimore-vm-spike/sync/app-a        two-way     <->  /srv/work         (git/git, hostile/, ...)
~/sekimore-vm-spike/sync/app-a-build  vm-to-host   <-  /srv/work/build   (read-only on the Mac)
   folders.py: one process, decides every write on the Mac
      -> vfkit's socket (run/app-a-7000.sock) --vsock 7000--> sync.py agent (root; each link jailed to uid 1000)
```

The VM still has no route to the Mac: the Mac connects to the VM's vsock. #4 showed that a mount
cannot protect the Mac (no `nosymfollow`, the only guard ran inside the VM); here the Mac keeps a
normal folder and its own process is the only writer in it.

**Our own prototype.** Third-party sync tools were left out for licensing and ownership reasons
(sekimore-vm ships inside a commercial product). The prototype is small and shaped to be
rewritten in the product's language: a framed JSON protocol, one tree class whose every file
operation is relative to the folder's directory fd, and a host process around a driver interface.

| Part | Where | Runs |
|---|---|---|
| tree, protocol, agent | `guest/sync/sync.py` | in the VM (agent) and imported by the host |
| host process: folder pairs, drivers, the sync driver | `folders.py` | on the Mac, as you |
| checks (rows) | `sync_check.py` | on the Mac (run.sh) and on Linux (test/) |
| a hostile agent | `guest/sync/evil.py` | in the VM, as root (the checks start it over ssh) |
| a hostile sandbox against the agent (G15) | `guest/sync/g15-guest.py` | in the VM before the agent starts; `test/g15-in-docker.sh`, `test/g15-incus-qemu.sh` |

### Folder pairs and drivers

Each VM has a list of folder pairs, like `docker -v`; one host process serves them all, with
state of its own per pair (`sync-state/<name>/`: `base.json`, `history/`, `status.json`,
`paused.json`):

```
{"folders": [{"name": "work",  "vm": "/srv/work",       "host": "~/sekimore-vm-spike/sync/app-a",
              "driver": "sync", "options": {"direction": "two-way"}},
             {"name": "build", "vm": "/srv/work/build", "host": "~/sekimore-vm-spike/sync/app-a-build",
              "driver": "sync", "options": {"direction": "vm-to-host"}}]}
```

- Host paths must not overlap each other or the state dir (compared case- and NFC-insensitively): refused at start.
- Nested VM paths: the inner pair wins; the outer one leaves that subtree alone.
- A driver has `prepare` / `start` / `step` / `stop` / `status` (connected, paused and why,
  pending changes, last sync, conflicts, skipped names) and declares its properties:

| driver | source of truth | protects the host | needs admin | OSes | doubles disk | in this spike |
|---|---|---|---|---|---|---|
| `sync` | the VM | yes: only this process writes on the host | no | macOS, Windows, Linux | yes | `two-way`, `vm-to-host`; `host-to-vm` is a stub (refused) |
| `virtiofs` | the host | no: the VM writes the host's files itself | no | macOS (vz), Linux | no | declared only (refused) |

No network-share driver: the NFS code under `SHARE=1` stays as the record of #4.

`options.git` (`exclude` by default: `.git` is never synced; `plain`, `aware`): see GITSYNC=1 below.

**vm-to-host**: the host copy is read-only (files 444, folders 555; made writable only for the
moment of a write). A host edit, or a file made on the host, never reaches the VM: the VM's
version is put back on the next pass and the host's goes to history.

### The rules of #14, and how

| Rule | How | Rows |
|---|---|---|
| The host gets only regular files and directories | only types file and dir are applied; modes are 644 / 755 (444 / 555 for vm-to-host) whatever the VM says; links, devices, FIFOs, sockets in the VM are reported and skipped | `sync.hostile.*`, `sync.evil.lies.mode`, `sync.final.host-tree` |
| Names stay inside the folder | every path from the VM is checked per component (not empty, `.`, `..`; no `/`, NUL, control characters; ≤ 255 bytes; UTF-8); every operation walks from the folder's directory fd with `O_NOFOLLOW` at each step, so no link is followed, the VM's or one the host user made | `sync.evil.*`, `sync.hostile.host-link`, `sync.hostile.canary` |
| Atomic writes; a file being written waits | temp file in the same directory (`.sekimore-sync-*`), fsync, sha256 checked against the scan, compare-and-swap against the target as it was scanned, then a hard link into place (a file saved there in between is never replaced) and the directory fsynced (once per batch). Temp files are removed on any error and swept at start (by the host, and by the agent on vsock); the agent drops a link that stalls mid-frame or mid-file for `--timeout` (30 s), and on vsock a new connection replaces the one before it, so a put the host gave up on leaves nothing behind even when the close never reaches the VM. A path is acted on only when it looks the same in two scans in a row on both sides and has looked so for `--quiet` seconds (default: `--interval`, 1 s), or had already settled: a file whose inode has not changed for that long (its ctime, which no tool can set back, against the clock of its own side at the start of the scan; 2 s more when the ctime is in whole seconds, as on FAT or SMB) on each side where it exists, and absent only where it never was synced (a deletion always waits). A file whose size, mtime or ctime moved between the scan's stat and the end of its hash is not acted on. A writer that pauses longer than `--quiet` can still be caught half-way, as before with one interval | `sync.editor.*`, `sync.cut.*` |
| Three-way, never overwrite | `base.json` holds the last synced (type, sha256, exec bit) of each path; mtimes are never compared across sides. A change on one side is applied; a change on both keeps both: the name holds the VM's version, `<stem>.sync-conflict-<time>-host<ext>` the host's (both sides get both). Deleted on one side and edited on the other: the edit wins | `sync.conflict.*` |
| History instead of loss | a replaced or deleted file on the host moves to `sync-state/<name>/history/<time>/<path>`; the agent does the same in the VM (`/srv/sync-trash`). Not pruned in the spike | `sync.mass.approved-to-history`, `sync.vm-to-host.history` |
| A mass delete or rewrite pauses | more than `--mass` (200) deletes or rewrites aimed at one side, in one pass or added up over 10 minutes (each path counted once): that pair stops and `paused.json` says why, until `folders.py approve --state … --folder work` (apply: into history) or `--restore` (undo it: the side that still has the synced version wins, so deleted files come back and rewritten ones are put back, the rewritten copies kept in history or the VM's trash). An approval is bound to that pause and the paths it listed: anything else, or more, pauses again (the new pause lists the whole change, approved paths included) | `sync.mass.*` |
| Name collisions are reported | case (casefold), Unicode (NFC, and the code points HFS+ ignores), names Windows forbids (`CON`, `aux.txt`, `<>:"\|?*`, a trailing dot or space) and control characters: listed under `skipped` in `status.json`, not synced. A function of the names alone, so the same on every host OS | `sync.names.*` |
| `.git`, `node_modules` not on the host | excluded on both sides, compared case-insensitively (`.GIT/hooks` would open the real `.git/hooks` on a Mac), also when an agent lists them anyway (with `.DS_Store`, `._*`). git runs in the VM only: `.git` (hooks, `core.fsmonitor`) would run commands on the host | `sync.exclude.*`, `sync.evil.lies` |

### The agent against a hostile sandbox (G15, Issue #44)

In the product the agent is the zone VM's guest agent: root, walking `/work`, which sandbox
writes (sandbox's root writes it as the VM's root through the idmapped mount). `g15-guest.py`
plays sandbox: it swaps files and directories for links to secrets outside `/work` (a root-only
file, the trusted container's rootfs) while the agent scans, gets, puts, deletes and makes
directories, renames directories mid-scan, swaps in FIFOs, plants device nodes, case collisions,
a tree 1,500 deep, and git-aware traps. The oracle: no canary byte or hash in anything the agent
sends or writes, the files outside unchanged. A naive reader under the same swaps gets the canary
(the control).

- The tree walk (one fd per directory, `O_NOFOLLOW` at each step) held every race inside a
  folder already. **The folder root did not**: the agent walked to a folder safely, then opened
  it again by path. A folder below `/srv/work` (`build`) whose parent sandbox swapped for a link
  was served from the link's target.
- **Git-aware sync did not**: a clean filter in the repository's `.git/config` and
  `.gitattributes` ran as root in the VM (the agent's `update-index --refresh` after a ref
  put) and read root's files. A `packed-refs` swapped for a link was read through it. git's own
  config, attributes and includes cannot be turned off from its command line.
- So, as root, the agent serves each link from a **jailed process**: the work folder's owner
  (uid 1000, the containers' dev through the idmapped mount), no capabilities, no_new_privs,
  its own mount, pid, network, ipc and uts namespaces, a read-only `/usr`, the folder at `/work`
  (nosuid, nodev, noexec), the folder and the trash as fds of one detached mount, and seccomp:
  no `AF_VSOCK` (vsock ignores network namespaces), no io_uring. The listener stays root, for
  vsock. `--no-jail` turns it off, for the tests. A filter planted in `/work` now runs with
  what sandbox has already.
- Device nodes: sandbox's root cannot make one in `/work`. A user namespace refuses it, and so
  does an Incus zone container with mknod interception on (`test/g15-incus-qemu.sh`). One made
  by the VM's root is listed as "other" and never opened by the jail: `/work` is nodev there.
- Directories open with one `openat2(RESOLVE_BENEATH | NO_SYMLINKS | NO_MAGICLINKS | NO_XDEV)`
  where Linux has it, and fall back to the walk (macOS, very deep paths, seccomp). The folder's
  own fd is reused, never re-resolved by path. The git helpers read through the tree.
- Costs: the jail adds about 10 ms per link. A 5,000-file scan is the same, 0.30 s cold and
  0.14 s warm. A tree 1,500 directories deep scans in 0.08 s with `openat2` and 1.29 s with the
  walk. Dropping root costs this: a file that sandbox's root makes with mode 0600 is unreadable to
  the agent. It syncs as "unreadable", not as a delete. A directory that sandbox's root owns
  (a nested container writing through `-v /work:/work`) takes no puts and no deletes from the
  host: they fail and are retried.

`SYNC_JAIL=0` runs the agent as the work folder's user, with no jail, as before.

### Choices

- **The agent is not trusted.** A VM root can replace it (the lesson of #4), so the host checks
  every listing entry, path, size and hash, and drops the link on a protocol breach, an oversized
  frame, a stall (`--io-timeout`, for reads and writes alike: the link is non-blocking) or a
  trickle (every frame and file must also arrive at 1 MiB/s overall), then reconnects. `evil.py` plays that root twelve ways:
  a listing of bad names and types (and `.GIT/hooks`, `sub/.Git/config`, `.g<U+200C>it`) with contents
  that do not match it, a reply for another
  path, a 1 TiB size, a 2 GiB frame, non-JSON, deeply nested JSON (100,000 levels, and 20: refused past 16 whether or not
  that Python's json can parse it), silence, another protocol version, a `wait` never answered, a
  batch of puts it stops reading, an answer to puts with one result too many (and every behaviour
  answers `wait` at once with "changed", a flood).
- **Change notifications start a scan** (Issue #17): FSEvents on the Mac and inotify in the VM (and
  on a Linux host), both through `ctypes`, so no package and no helper binary. They are only a hint:
  every decision still comes from a scan, so a missed or forged event can delay a change, never
  write anything. The host asks the agent to `wait`; the agent answers on an event, at the timeout,
  or as soon as the host sends its next request (so there is still one answer per request, in
  order), and the host waits on that answer and its own notifier together. Scans are at least
  apart by 0.1 s or the time the last scan took, whichever is more, however often a side says it
  changed (an agent that always says so keeps the host scanning at most half the time). Polling stays as the fallback: every `--interval` (1 s) when a side
  cannot notify, every `--poll` (10 s) when both do. The agent answers "same" when its listing has
  not changed. kqueue was not used: it needs a file descriptor per directory and does not see a
  file rewritten in place.
- **The latency floor is `--quiet`**: a change is synced about `--quiet` after it was made (plus a
  scan and the transfer), down from about two intervals. Lowering it is a trade: a writer pausing
  longer than it can be caught half-way (`sync.editor.no-partial` pauses 0.4 s).
- **Batched puts**: host -> VM files go like `get`, 128 files / 64 MiB per `puts` request with the
  files' bytes after it; the agent answers once, after reading all of them, so neither side ever
  waits for the other to read (the write and read timeouts still apply). Each file keeps its own
  sha256 and compare-and-swap; a file whose bytes no longer match is retried.
- **Overlap**: the host scans its side while the agent scans the VM's (the answer is read on a
  thread, so the agent never waits on a long host scan). Directories are fsynced once per batch
  instead of once per file, before `base.json` or the agent's answer says the files are there.
- **One link per VM**, every sync pair over it (on a socket, the agent keeps only the newest). `--connect unix:PATH` (vfkit's vsock socket) or
  `cmd:COMMAND` (a child's stdin/stdout: the Linux tests, the hostile agent over ssh).
- History is a rename, so the state dir must be on the host folder's file system (refused otherwise).
  `base.json` is fsynced; one that cannot be read stops the start (an empty base would bring
  deleted files back).
- A directory that cannot be read (macOS privacy prompts, `chmod 000`, an I/O error) is
  reported and left alone on both sides, not taken for empty.
- Known gaps, left for the product: a directory deleted on one side whose copy on the other side
  still holds excluded entries (`node_modules` in the VM) stays, pending; a host file that reads
  below 1 MiB/s (an evicted iCloud file) drops the link on every try; an agent that keeps
  changing a file's mtime keeps that file from settling (it shows as pending).
- File contents are the VM's, whatever they are: a synced `Makefile` or `.vscode/tasks.json` runs
  code when a tool on the host trusts the folder. Keeping `.git` out removes the case where git
  itself would.
- The host side runs on macOS's python3 (3.9), standard library only; the Linux checks run it on 3.9.
- **VM stopped mid-transfer**: a 512 MiB file in flight to the host is cut three ways:
  `kill -STOP` of app-a's vfkit (the link stalls: the read times out after 10 s; also while the
  host sends a file to the VM), the agent
  killed (`systemctl kill`, its unit restarts it), and at the very end `kill -KILL` of app-a's
  vfkit. Each time: no partial file on the host, the temp file gone. After the first two the file
  then arrives whole. A resume after a real VM restart is not covered: the kit cannot restart a VM
  (its cable end is gone).
- **Throughput**: `sync.throughput.*` times one `SYNC_BIG_MB` file each way from the moment it is
  renamed into place to the moment it is whole on the other side (both sides install a file
  atomically), so the quiet time and both sides' sha256 are in it.
- Knobs: `SYNC_FILES` (2000), `SYNC_BIG_MB` (512), `SYNC_INTERVAL` (1 s), `SYNC_QUIET` (= the
  interval), `SYNC_POLL` (10 s), `SYNC_WATCH` (`auto`, or `poll`: no host notifier), `SYNC_IDLE` (30 s), `SYNC_REPO_URL` (git/git), `SYNC_TIMEOUT`
  (5400 s for all the checks).

Paste back into Issue #14: `summary.md`; when a sync row FAILs, also `sync-folders.log` and
`sync-check.out` next to it.

## GITSYNC=1: git over the work folder sync (Issue #25)

```
GITSYNC=1 SPIKE_WIRES="a b" ./run.sh     # gw + app-a (sandbox VM) + app-b (trusted VM), then step 10
```

The question: can `.git` go through the two-way sync when git runs on both sides? The product's
topology is modelled as is: each VM syncs its `/srv/work` with one folder on the Mac (the relay),
two `folders.py` processes, one per VM; git runs in the VMs only.

```
sandbox VM /srv/work  <-- sync.py guest agent (ssh, --stdio) -->  ~/sekimore-vm-spike/gitsync/w-<variant>/relay
trusted VM /srv/work  <-- sync.py guest agent (ssh, --stdio) -->  (the same folder)
```

`options.git` of a sync folder (folders.py; default `exclude`, as before):

| value | `.git` |
|---|---|
| `exclude` | never synced (the default) |
| `plain` | synced as any other folder |
| `aware` | by kind (`git_class` in `guest/sync/sync.py`), any `.git` at any depth (nested clones, submodules under `.git/modules`, `worktrees/<id>`): objects and packs are a union: copied to the side that lacks them, also after a gc there (a ref on its way may need them), never deleted (each side gc's its own; a pack's `.idx` after its `.pack`); the cost: a gc on one side is undone by the copies until both sides drop the same objects. `HEAD` and loose refs (`refs/**`) only once every object of that repository is across and no `*.lock` is held on either side; in the VM a ref is written under git's own lock (`<ref>.lock`, renamed over the old one; not while an `index.lock` is held) and deleted with `git update-ref -d`; the guest agent keeps a loose file for every packed ref, so a gc that packs refs is no deletion. `packed-refs` only to a side that has none (a new clone), then each side keeps its own. A ref both sides moved: a fast-forward wins (the guest agent asks `git merge-base --is-ancestor`); otherwise nothing is overwritten: the VM gets the other commit as `refs/sync-conflict/<ref>` and `status.json` lists it under `git_diverged`. The index, config, hooks, logs, `*.lock`, rebase state, commit-graph stay local: after a ref write the guest agent moves each work tree's index to the new HEAD (`git read-tree -m old new`, then `update-index --refresh`; retried while git holds the index). Config and hooks never cross at any depth; a worktree's `commondir` crosses only as `../..`, a `.git` file only when it points to a git directory in the folder (else git on the other side would read a config the sandbox VM wrote); the guest agent runs git only in work trees inside the folder, with hooks and fsmonitor off. A git directory removed on one side (its HEAD or itself gone) goes whole on the other, local files included. The Mac never runs git. |

The trials (`gitsync_check.py`): each starts both VMs and the relay from one fixture
(`guest/sync/gitsync-fixture.sh`: a workspace of the real shape, synthetic: a top repo with ~150
files and a ~116 MB `.git`, a submodule with its own submodule, 7 nested clones (one of 6,000
files), 55 worktrees under `.work/worktrees/`, 64 `.git` entries, ~400 MB), runs a workload, waits
until both links have nothing pending and checks both VMs with `gitsync-inspect.py`:

| scenario | workload |
|---|---|
| realistic | the AI agent commits every 2-5 s (top repo, clones, submodule, worktrees; adds and removes worktrees and clones); the person commits, branches, switches, runs status every 8-15 s; an editor's `git status` every 2 s on both sides |
| branches | the same, but the AI agent only in its own worktrees and clones, the person only on main |
| worst | rounds of git on both sides at the same moment: commit, switch, rebase, `gc --prune=now`, fetch, worktree add / remove |

Kinds (one count per trial): `fsck`, `index` (does not read), `open`, `lost-commit` (a commit's
marker file in no ref's tree on either side), `not-propagated` (on one side only, with no diverged
ref to explain it), `refs-differ` (silently), `diverged-visible` (kept as `refs/sync-conflict/`; the
diverged side's own commits reach the other VM once it merges), `phantom-status` (git status shows changes
nobody made, or differs between the VMs), `staged-phantom` (index differs from HEAD: `commit -a`
would revert), `conflict-copy` (inside `.git`), `repo-missing`, `worktree-prune`, `not-converged`,
`never-settled`, `paused` (a mass delete, approved). Also: `security` (a hook, `core.fsmonitor`, and
a clean filter in a config that a worktree's `commondir` and a `.git` file point to, all planted by the
sandbox VM: do they cross, do they run in the trusted VM) and `scale` (the first sync of
the fixture: time, CPU; then 30 s idle).

Knobs: `GITSYNC_VARIANTS` (`plain aware`; `exclude` is the control; `none` skips the trials and
runs only the shared copy below), `GITSYNC_SCENARIO` (`all`),
`GITSYNC_TRIALS` (10), `GITSYNC_SECONDS` (60), `GITSYNC_ROUNDS` (8), `GITSYNC_FIXTURE` (`real` |
`small`), `GITSYNC_ARGS` (more `gitsync_check.py` arguments), `GITSYNC_TIMEOUT` (10800 s per variant),
`GITSYNC_NFS_RELAY=0` (leave out app-b's guest-initiated vsock if app-b will not start).
Every trial's record: `results/<ts>/gitsync-trials-<variant>.jsonl`.

**Shared copy (`gitshare.sh`).** After the sync trials: one copy of the folder, over virtio-fs (one
Mac folder at `/work` in both VMs, the fixture at `/work/ws`; by default on a case-sensitive APFS
disk image made with `hdiutil` without sudo) and over VM-to-VM NFS (app-a's `/srv/work` at the same
path in app-b: app-b's guest-initiated vsock 2049 relayed by the Mac to app-a's nfsd, v4.2, hard,
1 MiB, nconnect 8). Each operation (git status cold / warm, commit, checkout of a many-file branch,
worktree add, an install and a build stand-in) is timed against the VM's own disk ("N.Nx VM disk")
from both zones, raw and with levers (untrackedCache, manyFiles, an fsmonitor hook that asks an
inotify watcher in the sandbox VM over vsock 7999, generated directories on the VM's own disk); then
correctness (concurrent git from both VMs, `index.lock` exclusivity, how soon the other VM's writes
are seen, inotify, exec bit, links, FIFOs, flock); last, app-a's nfsd stopped, then app-a killed.
The bench runs git with `safe.directory=*` (on the Mac, git run by the bench refused the virtio-fs
copy: "dubious ownership"; `gitshare.vfs.owner.*` shows who owns it as each VM sees it). Every
command is bounded: a hung one is FAIL and the run goes on. Knobs: `GITSHARE=0` (skip),
`GITSHARE_RUNS` (5), `GITSHARE_CHURN` (60 s), `GITSHARE_CASE_IMAGE` (1), `GITSHARE_STOP` (1),
`GITSHARE_OP_TIMEOUT` (120 s per command), `GITSHARE_SUITE_TIMEOUT` (1200 s per suite). Docker stand-in: `bash test/gitnfs-in-docker.sh` (`gitnfs_check.py`:
NFS levers, the hybrid with one `.git` over NFS, a bare repository on the host).

Paste back into Issue #25: `summary.md`.

### Results in Docker (Linux, two containers as the VMs, the relay on the host)

Trials with the failure, of 10 (the real-shape fixture; `bash test/gitsync-in-docker.sh`):

| kind | plain realistic | plain branches | plain worst | aware realistic | aware branches | aware worst (2 seeds) |
|---|---|---|---|---|---|---|
| any breakage | 10 | 10 | 10 | 9 | **0** | 5 / 7 |
| `fsck` error | 0 | 0 | 1 | 0 | 0 | 0 / 0 |
| lost commit | 0 | 0 | 2 | 0 | 0 | 0 / 0 |
| ref differs silently | 0 | 0 | 0 | 0 | 0 | 0 / 0 |
| conflict copies inside `.git` | 10 | 10 | 10 | 0 | 0 | 0 / 0 |
| phantom status | 4 | 1 | 5 | 7 | 0 | 5 / 7 |
| `commit -a` would revert (staged phantom) | 1 | 1 | 3 | 0 | 0 | 0 / 0 |
| diverged, kept visibly | - | - | - | 9 | 0 | 6 / 9 |
| a commit on one side only | 0 | 0 | 0 | 6 | 0 | 2 / 5 |
| paused (mass delete, approved) | 2 | 4 | 2 | 1 | 4 | 0 / 0 |
| settle after the workload, median | 8 s | 8 s | 8 s | 7 s | 7 s | 9 s / 8 s |
| the sandbox VM's hook / fsmonitor ran in the trusted VM | yes | | | no | | |

Each column: 10 trials of 60 s (realistic, branches: ~820-870 git operations, ~175 commits) or 8
rounds (worst: ~310-335 operations, ~80 commits); the second worst column has another seed.
The first sync of the fixture from the sandbox VM, until both VMs and the relay agree: `exclude`
15 s (host CPU 4.5 s), `plain` 18 s (5.7 s), `aware` 19 s (7.7 s); idle, two links: host CPU 1.5-1.8 %.

- **plain**: unusable. Every trial leaves `sync-conflict` copies inside `.git` (the index, logs,
  HEAD, refs); git status shows changes nobody made; under `gc` and `rebase` from both sides refs
  point to missing commits. A hook and `core.fsmonitor` the sandbox VM writes run in the trusted VM.
- **aware**: no fsck error, no lost commit, nothing that runs in the trusted VM. When the AI agent
  keeps to its own branches and worktrees (`branches`) nothing breaks. When both commit on the
  same branch the refs diverge visibly (`refs/sync-conflict/`, `git_diverged`), and since the work
  tree is one synced tree, git status on each side shows the other's files: a merge is needed.
  The cost of the object union: a gc on one side is undone until the other side drops the same
  objects.

The shared copy in Docker (`bash test/gitnfs-in-docker.sh`; NFS in Docker shares one kernel: the
numbers are indicative only, the Mac run decides):

- **The trusted VM's git runs what the sandbox VM writes into a shared `.git`**: a `core.fsmonitor`,
  a hook and a `filter.*.clean` from `.git/info/attributes` all ran; `-c core.fsmonitor=false -c
  core.hooksPath=/dev/null` stopped the first two, not the filter. This holds for one `.git` over
  NFS or virtio-fs, and for the hybrid (the work tree synced, `.git` shared).
- Speed against the container's own disk, trusted side (ms): `git status` warm 3 vs 16 (NFS
  default) / 7-18 (tuned, with an fsmonitor hook); commit 5 vs 24-34; checkout of 3,000 files 108
  vs 1,707-4,243; `worktree add` 13 vs 117-529; an install stand-in 430 vs 451 with the generated
  directory on the trusted side's own disk (12,746 on NFS).
- `git status` over NFS sees the sandbox's in-place edits late with any attribute cache (2.5 s to
  60 s); only `actimeo=0` (slow) or the fsmonitor hook (19 ms) sees them at once.
- Hybrid: `commit -a` by the person undid the AI agent's just-made commit in 14 of 20 rounds.
- A bare repository on the host (push / fetch): no error in 20 concurrent rounds, but the person
  sees only what the AI agent pushed.

## NAMES=1: services in the VMs by name (Issue #5)

```
NAMES=1 SPIKE_WIRES="a b" ./run.sh   # gw + app-a + app-b: two projects, 8 GiB of RAM for the VMs
```

```
Mac browser: http://web.app-a.localhost:18480/
  -> names.py proxy on 127.0.0.1:18480 (Host web.app-a.localhost: project app-a, service web)
  -> run/app-a-7100.sock (vfkit) --vsock 7100--> names-agent.py door in app-a (a forked child)
  -> setns into dev's network namespace -> 127.0.0.1:18480 there
     (docker-proxy of `docker run -p 18480:80 nginx:alpine` run by dev's own dockerd)
```

The proxy never uses the cable or the gateway, and the VM has no route to the Mac: the Mac connects
to the VM's vsock socket, as for ssh. The project is the VM's name; the services and ports
(`NAMES_PORTS`, a stand-in for `ports:` in `config.yml`) are the same in each app VM:

| Name | Port | In app-x |
|---|---|---|
| `web` | 18480 | nginx:alpine, `docker run -p` in dev; `/set` sets test cookies, `/` shows the Cookie header it got |
| `dev` | 18482 | a process in dev on 127.0.0.1 (`guest/names/tiny-http.pl`) |
| `v6` | 18483 | the same on ::1 |
| `vmroot` | 18484 | a process in the VM itself, not in dev: must not be served |
| `late` | 18485 | started from the Mac over ssh near the end, to time detection end to end |

The proxy port, 18479, serves the PAC file (`/proxy.pac`), a status page (`/`) and requests from a
browser that uses the PAC file (`http://web.app-a.test:18480/`).

| Question | Rows in summary.md |
|---|---|
| Does `/proc/net/tcp{,6}` polling see a new listener, `docker run -p` in dev included, and how fast? What does the polling cost? | `app-*.names.detect.*`, `app-*.names.watch.cpu`, `names.detect.late` (from the Mac) |
| Each name of each project by Host header; `*.test` through the PAC proxy; curl's own lookup of `*.localhost` | `names.curl.*`, `names.pac.*`, `names.curl-resolve.*` |
| Unknown names, a rebinding Host, another port, absolute form, CONNECT elsewhere, chunked bodies, a VM-only listener: refused before or without reaching a VM | `names.deny.*` |
| One request per connection: a second request (another project) on the same connection never reaches the first VM | `names.one-request-per-connection` |
| `Domain=` dropped from `Set-Cookie` by default (web.conf's `/set` through the proxy) | `names.cookie-domain.*` |
| The proxy is not on the LAN; the gw VM does not reach it through gvproxy | `names.lan.*`, `names.gw-loopback`, `names.lsof` |
| The proxy connected only to the VMs' own sockets and bound only 127.0.0.1 (Python audit hooks) | `names.audit.*` |
| 16 requests at once through one vsock socket; throughput | `names.parallel`, `names.throughput` |

Choices:

- **The config is the only thing the proxy trusts.** A Host header picks a project and a service; the
  config maps them to that VM's socket and port. The VM's agent is assumed replaced by its root: what
  it says (`LIST`, its reply to `CONNECT`) can only make a request fail. The Mac listens only on the
  configured ports, never on one a VM reports (a VM could otherwise take a port on the Mac that
  something else expects, 5432 say).
- **One request per connection.** A browser that uses a proxy reuses its connection to the proxy for
  any host, so the proxy reads each request head, forwards the body by `Content-Length` only, sends
  `Connection: close` both ways and drops anything after the body. A WebSocket upgrade is joined both
  ways after the 101; through the PAC file a browser sends `ws://` as CONNECT, which the proxy port
  accepts for a configured name and port only. It is not a raw tunnel: the proxy reads the one
  request inside it and forwards it like any other, to the CONNECT target whatever its `Host` says,
  so the 101 gets the same cookie handling. Each project gets an equal share of the 128 connections (at most 48), counted by
  the project connected to: a page of one project can still use up another's share with its own
  requests, as any page can send requests to any name.
- **Only dev's namespace is served.** The agent enters it (`setns`) per connection, so a dev server on
  127.0.0.1 in dev works, and the VM's own listeners (sshd, the forwarders) cannot be reached.
- **Polling** every 0.25 s (`NAMES_POLL`); the product could use netlink sock_diag or eBPF instead.
- **`Domain=` is dropped from every `Set-Cookie`** (101 and 1xx included), so a cookie set by a
  response stays with the host that set it. Safari shares `Domain=localhost` cookies across projects
  (below). `--keep-domain-cookies` (`NAMES_KEEP_DOMAIN_COOKIES=1`) is for an app that needs a
  cookie for its whole project: it keeps a `Domain=` that names the request's own project
  (`Domain=app-a.localhost`) or a name under it, and still drops `Domain=localhost` and any other.
- No `/etc/resolver`, no system proxy settings: both need an admin password. `.test` is tried with
  a PAC file in a throwaway Chrome profile only (below).

### Try it in a browser (while the VMs are up)

run.sh prints these steps at the end and writes them to `results/<timestamp>/names-browser.md`:

1. Safari, then Chrome: http://web.app-a.localhost:18480/ and http://dev.app-a.localhost:18482/
2. Cookies, in a new private window (Safari keeps `Domain=localhost` cookies from an earlier run):
   http://web.app-a.localhost:18480/set, then http://web.app-b.localhost:18480/: its
   `cookies received:` line shows whether any of app-a's cookies crossed to app-b. Expected in
   Safari: `js_domain_app-a` only
3. `.test` (optional, Chrome only, a throwaway profile, no system setting changed):
   `open -na "Google Chrome" --args --user-data-dir="$(mktemp -d)" --proxy-pac-url=http://127.0.0.1:18479/proxy.pac http://web.app-a.test:18480/set`

### What the browsers do, from their sources

| | Chromium | Firefox | Safari |
|---|---|---|---|
| `*.localhost` to loopback without DNS | yes, Mac run ([url_util.cc](https://github.com/chromium/chromium/blob/4ba975b4fd80c94d437953c7b60460180a9a99ed/net/base/url_util.cc#L582-L589), [host_resolver_manager.cc](https://github.com/chromium/chromium/blob/4ba975b4fd80c94d437953c7b60460180a9a99ed/net/dns/host_resolver_manager.cc#L369-L377)) | yes ([DNS.cpp](https://github.com/mozilla-firefox/firefox/blob/9916acd6c27344b937bb7311902f6718f640a97d/netwerk/dns/DNS.cpp#L257-L270)) | yes, Mac run (by macOS) |
| `Domain=localhost` / `Domain=test` from `web.app-a.<domain>` | refused: an unknown TLD is a registry, so `app-a.<domain>` is the registrable domain and `.<domain>` has none ([registry_controlled_domain.cc](https://github.com/chromium/chromium/blob/4ba975b4fd80c94d437953c7b60460180a9a99ed/net/base/registry_controlled_domains/registry_controlled_domain.cc#L204-L211), [L275-L283](https://github.com/chromium/chromium/blob/4ba975b4fd80c94d437953c7b60460180a9a99ed/net/base/registry_controlled_domains/registry_controlled_domain.cc#L275-L283), [cookie_util.cc](https://github.com/chromium/chromium/blob/4ba975b4fd80c94d437953c7b60460180a9a99ed/net/cookies/cookie_util.cc#L497-L504)) | refused: the top label is the eTLD by default ([nsEffectiveTLDService.cpp](https://github.com/mozilla-firefox/firefox/blob/9916acd6c27344b937bb7311902f6718f640a97d/netwerk/dns/nsEffectiveTLDService.cpp#L297-L336)) | **accepted**, Mac run: `web.app-b` received `hdr_domain_app-a=1; js_domain_app-a=1` (CFNetwork, closed source) |
| `*.localhost` sent to a PAC proxy | never ([implicit bypass](https://github.com/chromium/chromium/blob/4ba975b4fd80c94d437953c7b60460180a9a99ed/net/proxy_resolution/proxy_host_matching_rules.cc#L255-L291)) | not by default (`network.proxy.allow_hijacking_localhost`) | to be seen |

Neither `test` nor `localhost` is on the [Public Suffix List](https://github.com/publicsuffix/list/blob/main/public_suffix_list.dat).
Ports do not separate cookies ([RFC 6265bis, Weak Confidentiality](https://github.com/httpwg/http-extensions/blob/cdc1ffe4b77770625e44da24461d150eeb1b54e7/draft-ietf-httpbis-rfc6265bis.md#weak-confidentiality)):
projects are kept apart by their host names only.

### Cookies across projects

The Mac run (`Domain=` kept, as it was then): Chrome kept app-a's cookies to app-a. Safari sent
app-b both `Domain=localhost` cookies of app-a, the one from a header and the one from JavaScript.

- The proxy now drops `Domain=` from response headers by default, which closes the header case.
- **Still open in Safari:** a page that sets `document.cookie = "x=1; domain=localhost"` from
  JavaScript shares that cookie with every project. The proxy never sees it. A page of one project
  can also read such a cookie set by another.
- **Where projects must stay apart, use Chrome or Firefox.** Chrome sent app-b none of app-a's
  cookies in the Mac run (header and JavaScript). Firefox refuses `Domain=localhost` and `Domain=test`
  by its source (table above); not tried on the Mac.
- **The later fix:** an own domain listed on the Public Suffix List (one name per project under it,
  with loopback DNS). A browser that honors the PSL would refuse a cookie for the shared suffix, from
  JavaScript too. Expected for all three, to be verified in Safari. It needs a domain, a PSL entry and
  DNS: not part of this spike.

Knobs: `NAMES_PORTS` (`name:port ...`), `NAMES_PROXY_PORT` (18479), `NAMES_VSOCK` (7100), `NAMES_POLL`
(0.25 s), `NAMES_DOMAINS` (`localhost test`), `NAMES_KEEP_DOMAIN_COOKIES` (0).

Paste back into Issue #5: `summary.md`, and what each browser did in steps 1–3.
## MEM=1: giving idle VM memory back to macOS (Issue #8)

```
MEM=1 ./run.sh      # everything above, then step 9; about 10 minutes more (+ the first build)
```

The #7 run: a 3 GiB app VM's VirtualMachine process held 4.4 GiB RSS and a 2.4 GB physical
footprint while the guest used about 450 MiB and 1.6 GiB of page cache. Step 9 measures which of
these brings the footprint down, three app VMs side by side in one run:

| VM | memory | what it tries |
|---|---|---|
| app-a | `APP_MEM` (3072) | `virtio-balloon`; its target set through the patched vfkit's REST socket; free page reporting, if vz offers it |
| app-b | `APP_MEM` | nothing: the control |
| app-c | `MEM_SMALL_MEM` (1536) | less memory and swap on zram (`MEM_ZRAM_MIB`, 1024, zstd) from boot |

| Question | Rows in summary.md |
|---|---|
| What vz's balloon negotiates with the guest (sysfs `features`: `REPORTING`, `FREE_PAGE_HINT`, `STATS_VQ`, `DEFLATE_ON_OOM`); the guest kernel's config (`PAGE_REPORTING`, `VIRTIO_BALLOON`, `ZRAM`, `VIRTIO_MEM`) | `mem.<vm>.guest.*` |
| Footprint and RSS right after boot, and the peak during setup | `mem.<vm>.boot`, `mem.<vm>.setup` |
| (a) idle after setup; (b) after reading `MEM_CACHE_MIB` (2048) of random data through the page cache; (c) after `drop_caches`; the cache read again | `mem.<vm>.idle`, `.cache`, `.drop`, `.reload` |
| (d) the balloon's target set to `MEM_BALLOON_MIB` (1024, never below the guest's used + 512): how fast the guest gives it up, what happens to its page cache, what macOS gets back; then the target back to full | `mem.app-a.balloon*`, `mem.app-a.restore*` |
| (e) free page reporting: whether `drop` alone brings app-a down while app-b (no balloon) stays | `mem.change.drop` |
| Less memory + zram: setup still works (its `app-c.*` rows and times), what zram holds, the footprint against app-b | `app-c.mem.zram`, `mem.app-c.*` (`zram a->b MiB`) |

app-a also runs the compose project and dev's sshd during setup (the other app VMs do not), so
its levels after setup differ a little: the `mem.change.*` rows compare changes. app-c reads
more than its memory on purpose (its cache is capped by the VM's size). The loads run in all app
VMs at once; `mem.headroom` says when the Mac has less than the VMs plus 8 GiB.

Each phase row: the host side at the end of the phase (RSS, footprint), the footprint's range
during it and how long it took to settle (within 5% or 32 MB of the end), then the guest's
`total, free, cache, available, anon, swap, zram, balloon` in MiB. `mem.change.*` rows give the
change per VM between two phases. Every sample is in `mem-samples.tsv` next to the summary.

### The balloon in vfkit

- vfkit 0.6.4 (and its main branch, 2026-12) has `--device virtio-balloon`
  (`VZVirtioTraditionalMemoryBalloonDeviceConfiguration`) but nothing that sets the target: its
  REST API has `/vm/state` and `/vm/inspect` only. The target can only be set by the process that
  owns the `VZVirtualMachine`, so no side helper can do it.
- **Chosen: a small patch** (`vfkit-balloon.patch`, about 70 lines): `GET` / `POST /vm/balloon`
  (`{"targetBytes": N}`) on vfkit's REST socket, calling Code-Hex/vz's
  `SetTargetVirtualMachineMemorySize` / `GetTargetVirtualMachineMemorySize` (vz v3.7.1, the
  version vfkit 0.6.4 pins). `mem.sh` downloads the v0.6.4 source (sha256 pinned), applies it,
  builds arm64 with cgo (Xcode's command line tools) and signs it ad hoc with vfkit's own
  entitlements, as vfkit's Makefile does. Go 1.25.6+: the one on PATH, else Go 1.25.6 is
  downloaded into `~/sekimore-vm-spike/go-sdk` (sha256 from go.dev's release list); its caches
  stay under the work dir too. The build is cached per patch. Not compiled here (cgo for macOS
  needs the Mac's SDK): `mem.balloon.vfkit` says whether it built; when it does not, app-a still
  gets the device from the stock vfkit and only the balloon rows are "not measured".
- A balloon VM gets `--restful-uri unix://…/run/app-a-rest.sock`; `run/` is 0700, so only this
  user can reach it. The patch refuses a target above the VM's memory (vz's limit as remembered
  from Apple's docs, not checked here; an Objective-C exception there would end vfkit).
- Knobs: `MEM_BALLOON_VFKIT=` (a build to use), `MEM_BUILD=0` (no build), `MEM_GO_SHA256=` (pin the Go download), `MEM_HOLD` (60 s per
  phase; for the balloon, after the guest reached the target, which may take up to `MEM_REACH`, 180 s), `MEM_INTERVAL` (5 s between samples), `MEM_CACHE_MIB`, `MEM_BALLOON_MIB`,
  `MEM_SMALL_MEM`, `MEM_ZRAM_MIB`. Not together with `SHARE=1` or `SYNC=1`.

### Choices

- **Which process is whose**: with `MEM=1` the launcher starts the VMs one at a time and records
  the VirtualMachine process that appears after each (`run/<vm>.xpc`; `mem.<vm>.xpc`). Another vz
  app starting a VM at that moment makes it ambiguous: nothing is recorded (FAIL row).
- **Random data, written uncached** (`dd oflag=direct` from `/dev/urandom`) then read: macOS
  compresses memory, and zero pages would look free.
- The balloon's progress is read in the guest from `/proc/vmstat` (`balloon_inflate` -
  `balloon_deflate`): with `DEFLATE_ON_OOM` negotiated, `MemTotal` does not shrink.
- `footprint` is the measure that matters (Activity Monitor's Memory, what counts against the
  Mac's RAM); RSS also counts pages macOS has compressed or can drop.

### Other backends: what gives guest memory back (Issue #8, step 4)

| Backend | Free page reporting (guest reports freed pages, no host command) | Balloon (host sets a target) | Other |
|---|---|---|---|
| Apple vz | Not offered by `VZVirtioTraditionalMemoryBalloonDevice`, per third-party measurements (to be confirmed by `mem.app-a.guest.balloon`) | Yes, `targetVirtualMachineMemorySize`, macOS 11+; whether macOS gets the pages back is what step 9 measures | libkrun (krunkit) added free page reporting on macOS (Oct 2026) by unmapping and remapping reported ranges through Hypervisor.framework |
| KVM + QEMU | `virtio-balloon-pci,free-page-reporting=on` (QEMU 5.1+); guest `CONFIG_PAGE_REPORTING`, `virtio_balloon` 5.7+ | QMP `balloon` | `free-page-hint` (migration), `deflate-on-oom`, stats; virtio-mem |
| Firecracker, Cloud Hypervisor | `free_page_reporting` | yes | — |
| OpenVMM (Windows) | No: no virtio-balloon, no page reporting in the tree (2026-12) | No | virtio-mem (hot add / unplug, host driven; startup memory is never removed) |
| Hyper-V (not OpenVMM) | `hv_balloon` reports free pages when Dynamic Memory is on | Dynamic Memory | — |

Sources:
- QEMU: [hw/virtio/virtio-balloon.c v5.1.0](https://github.com/qemu/qemu/blob/v5.1.0/hw/virtio/virtio-balloon.c) (first tag with `VIRTIO_BALLOON_F_REPORTING`; absent in v5.0.0), [qapi/machine.json `balloon`](https://github.com/qemu/qemu/blob/v9.0.0/qapi/machine.json)
- Linux: [drivers/virtio/virtio_balloon.c v6.12](https://github.com/torvalds/linux/blob/v6.12/drivers/virtio/virtio_balloon.c) (reporting since v5.7), [mm/page_reporting.c](https://github.com/torvalds/linux/blob/v6.12/mm/page_reporting.c) (`page_reporting_order`), [drivers/hv/hv_balloon.c](https://github.com/torvalds/linux/blob/v6.12/drivers/hv/hv_balloon.c) (`hv_free_page_report`)
- [Firecracker docs/ballooning.md](https://github.com/firecracker-microvm/firecracker/blob/main/docs/ballooning.md), [Cloud Hypervisor docs/balloon.md](https://github.com/cloud-hypervisor/cloud-hypervisor/blob/main/docs/balloon.md)
- OpenVMM at [6616f7d](https://github.com/microsoft/openvmm/tree/6616f7d5baf540f7714d7816d32b0d0e48600292): `vm/devices/virtio/` has no balloon; `vm/devices/virtio/virtio_mem/`, `Guide/src/reference/devices/virtio/mem.md`
- vz: [Apple's VZVirtioTraditionalMemoryBalloonDevice](https://developer.apple.com/documentation/virtualization/vzvirtiotraditionalmemoryballoondevice) (not reachable from here), [apple/containerization#1082](https://github.com/apple/containerization/issues/1082) (free page reporting on vz listed as not done), [libkrun/libkrun#931](https://github.com/libkrun/libkrun/pull/931), [lima-vm/lima#4220](https://github.com/lima-vm/lima/issues/4220)
- vfkit: [doc/usage.md v0.6.4](https://github.com/crc-org/vfkit/blob/v0.6.4/doc/usage.md) (`virtio-balloon`), [pkg/rest/rest.go](https://github.com/crc-org/vfkit/blob/v0.6.4/pkg/rest/rest.go); Code-Hex/vz [memory_balloon.go v3.7.1](https://github.com/Code-Hex/vz/blob/v3.7.1/memory_balloon.go)

For the backend design: on KVM, free page reporting gives the cache back once the guest drops it
(no host policy needed); on vz and OpenVMM the host has to drive it (balloon, virtio-mem) or the
guest has to keep its cache small (less memory, zram, periodic `drop_caches` only helps where the
freed pages reach the host).

Paste back into Issue #8: `summary.md`; when `mem.balloon.vfkit` is not PASS, also
`mem-vfkit-build.log` next to it.

## SUSPEND=1: suspend and resume a zone VM (Issue #26)

```
SUSPEND=1 ./run.sh   # the gw VM and app-a only, then step 9; about 10 minutes more (+ the first build)
```

- macOS 14 or newer (vz's save and restore). Runs alone: not with `SHARE`, `SYNC`, `NAMES`, `MEM`
  or `HUMAN`.
- One zone VM, app-a: dev with the compose project, and the folder sync. Its guest agent listens on
  vsock 7000 and syncs two-way with `~/sekimore-vm-spike/sync/app-a`. The work folder holds a
  small repository (`SYNC_REPO_URL`, octocat/Hello-World).
- app-a runs a patched vfkit (below). Step 9 suspends app-a and resumes it twice (`SUSPEND_CYCLES`).
  Each time it stays suspended for `SUSPEND_HOLD` seconds (60).

| Question | Rows in summary.md |
|---|---|
| Can vz save this configuration (`ValidateSaveRestoreSupport`, its error verbatim)? | `suspend.validate` |
| How long do pause and save take, and how long until vfkit exits? | `suspend.cN.save` |
| How big is the state file, next to the VM's memory and what the guest used? | `suspend.cN.state-file` |
| Does the VirtualMachine process exit, so macOS gets its memory back? Its footprint before; macOS free memory (`vm_stat`) before and after | `suspend.cN.memory` |
| Can anything reach the VM while it is suspended? | `suspend.cN.suspended.ssh` |
| Time from the restore request to ready (the first new ssh over vsock), and vz's restore and resume times | `suspend.cN.resume` |
| Guest clock and its RTC (`rtc0`) right after the resume; 10 s later with nothing done; after a correction (from the RTC when it is right, else from the host) | `suspend.cN.clock.*` |
| Does an ssh session opened before the suspend survive? | `suspend.cN.ssh.existing` |
| Does the wire to the gw VM work (https through the gateway, from the VM and from a new nested container)? | `suspend.cN.wire`, `suspend.cN.nested.wire` |
| Does a new ssh into dev (vsock 2222) work? | `suspend.cN.ssh.dev` |
| Does the sync link (vsock 7000) reconnect? | `suspend.cN.vsock.sync` |
| Do changes survive with nothing lost or doubled? Host changes made while suspended (3 new, 1 edited, 1 deleted), one in-flight change per side just before the save; both sides identical, no conflict copies | `suspend.cN.sync` |
| Do dev and a nested container that ticks every second keep running? The largest tick gap, by the guest clock | `suspend.cN.docker` |

### Save and restore in vfkit

- **vfkit 0.6.4** (the latest release, 2026-07) cannot save or restore. Its REST `/vm/state`
  takes `Pause`, `Resume`, `Stop` and `HardStop` only.
  [crc-org/vfkit#449](https://github.com/crc-org/vfkit/issues/449) proposes `POST /vm/save` and
  `/vm/restore`; it is open, with no PR.
- **Code-Hex/vz v3.7.1** (the version vfkit 0.6.4 pins) has the calls, on Apple silicon and
  macOS 14 only: `SaveMachineStateToPath`, `RestoreMachineStateFromURL` and
  `(*VirtualMachineConfiguration).ValidateSaveRestoreSupport`.
- **Chosen: a patch**, `vfkit-suspend.patch` (about 250 lines). It is built like the balloon
  patch (`mem.sh`'s `vfkit_build`: v0.6.4 source with its sha256 pinned, Go 1.25.6+, ad hoc
  signature).
  - A Swift launcher would have to redo what vfkit already does: EFI, NICs from fds, the vsock
    proxies and the serial log.
  - No newer vfkit has save or restore.
  - The patch cannot be combined with the balloon patch: both add a route to `pkg/rest/rest.go`.
- **What the patch adds:**
  - `POST /vm/save {"path": P}` pauses the VM, saves it and answers `{"pauseMs", "saveMs"}`.
    It then stops the VM and vfkit exits. A failed save resumes the VM.
  - `--restore-from P` restores and resumes the VM instead of booting it.
  - `--machine-id FILE` keeps the machine identifier.
  - A log line with `ValidateSaveRestoreSupport`'s answer.
- **What a restore needs that vfkit 0.6.4 does not keep:**
  - The same generic machine identifier. vfkit makes a new random one at every start; the patch
    keeps it in `vm/app-a/machine-id`.
  - The same EFI variable store. vfkit's `,create` overwrites it, so the restore leaves `create`
    out.
  - The same devices and MACs. The kit's MACs are fixed.
  - The same cable. The launcher keeps its own copy of app-a's cable end and passes that fd to the
    restored vfkit. The gw VM's NIC never sees a new cable. While app-a is down, the launcher
    reads and drops what the gw VM sends on it.
  - The serial log is appended to on a restore, not truncated.
- **Devices.** Apple's documentation was not reachable from here. The `suspend.validate` row
  is the answer. It is read right after the app VMs start, and the run stops there when vz says no.
  - tart, in its suspendable mode
    ([Run.swift](https://github.com/cirruslabs/tart/blob/main/Sources/tart/Commands/Run.swift),
    [VM.swift](https://github.com/cirruslabs/tart/blob/main/Sources/tart/VM.swift)), leaves out
    the entropy device and audio. It uses the platform's suspendable keyboard and pointer. It keeps
    network, virtio-fs and serial.
  - So app-a goes without `virtio-rng` (`SUSPEND_RNG=1` keeps it, to try).
  - `SPIKE_GUI=1` adds a virtio keyboard, which is likely refused.
  - Unconfirmed: file-handle network attachments, vsock and the file serial port.
- **The state file**, from vz's header (`VZVirtualMachine.h`, as Code-Hex/vz quotes it):
  - It is encrypted with a key tied to the host: another Mac or user cannot restore it.
  - Disk images are not in it.
  - A file from a newer macOS is refused, and some macOS updates make old files unusable (then the
    VM boots instead).
  - The kit writes it to `vm/app-a/suspend.vzstate`.

### What a suspend does to the links

- **vsock.** vfkit's unix sockets close with vfkit. The ssh session and the sync link that ran
  through them end at the save; the restored vfkit serves new ones.
  - The session row says whether a session survives (expected: no).
  - For a session to survive, a host-side proxy outside vfkit would have to hold it, and the
    guest's end would still be reset. Firecracker and OpenVMM both reset vsock on restore.
- **The sync link.** folders.py retries every 2 s and scans both sides when it is back. It
  compares with its base, so host edits made while the VM is suspended are sent once.
- **A write whose answer the link lost.** The save can come between a put landing in the VM and
  its answer. folders.py's base then still had the old version, and the host's next edit of that
  file became a conflict copy, which is a doubled change. `test/suspend_test.py` showed this.
  folders.py now remembers what it sent and has not had answered. On the next scan, a VM file
  that matches what was sent is taken as the host's version.
  - It remembers this in memory only. If folders.py restarts while the VM is suspended, the
    conflict copy comes back. A product's `suspend` should stop the sync cleanly (no put in
    flight) before it saves.
- **The guest agent.** Its waits use `CLOCK_MONOTONIC` and its frames have deadlines. A jump in the
  clock answers a wait at once or drops a half-read frame. A clock that stands still is ended by
  the host's next request. A new link replaces the old one (unit-tested).
- **The guest clock.** Rows `clock.*` measure it.
  - Linux under vz has no time sync from the host.
  - vfkit's `--timesync` (qemu-guest-agent `guest-set-time` over vsock) runs only when the Mac
    wakes from sleep, not after a restore.
  - The product will need a guest agent that sets the time on resume, from the host or from the
    RTC if `clock.after-resume` shows the RTC is right.

### Windows and Linux (research only)

| Backend | Save and restore | Gaps for a zone VM |
|---|---|---|
| OpenVMM (Windows) | `SaveVM` / `RestoreVM` in the ttrpc API ([microsoft/openvmm#4553](https://github.com/microsoft/openvmm/pull/4553), merged 2026-11). Save pauses the VM and writes a manifest, the device state and a memory file. Tested on WHP and KVM | Needs file-backed guest memory. vsock: the host's connections drop and the guest gets a transport reset; reconnecting is [#4982](https://github.com/microsoft/openvmm/pull/4982) (open). Not checked: virtio-fs and the network backends |
| Hyper-V (not OpenVMM) | Saved state (`Save-VM`), from memory | A Hyper-V VM, not the OpenVMM process the product would run |
| QEMU / KVM | Migration to a file (`migrate` to `file:`; libvirt `save` / `managedsave`) | virtiofsd can migrate through vhost-user's device state ([virtiofsd doc/migration.md](https://docs.rs/crate/virtiofsd/latest/source/doc/migration.md)), but a managed save with vhost-user-fs has failed in practice ([RHEL-50542](https://issues.redhat.com/browse/RHEL-50542)). vhost-vsock resets connections after a migration (from memory) |
| Firecracker | `PUT /snapshot/create`, `PUT /snapshot/load` after `PATCH /vm` Paused ([snapshot-support.md](https://github.com/firecracker-microvm/firecracker/blob/main/docs/snapshotting/snapshot-support.md)) | The same hardware on restore. vsock: a transport reset, so connections close and listeners stay. No vhost-user block |
| Cloud Hypervisor | `ch-remote pause`, `snapshot file://…`, `--restore source_url=…`; the VM comes back paused ([snapshot_restore.md](https://github.com/cloud-hypervisor/cloud-hypervisor/blob/main/docs/snapshot_restore.md)) | The docs do not cover vsock or virtio-fs. Fds of network devices are given again at restore |

Common to all: a restore needs the same configuration, vsock connections do not survive, and
the guest clock has to be set after a resume. Other projects do it with qemu-guest-agent
`guest-set-time`, chrony's `makestep`, Firecracker's `clock_realtime` or Cloud Hypervisor's
`clock_restore_mode`. So the design is the same on the three OSes:
- the host's tools reconnect;
- the guest agent sets the clock;
- the sync relies on its base and on the lost-answer rule above.

### For the product (Issue #26, step 5)

The kit is what `suspend <project>` and `resume` would do:
- stop the sync cleanly, save, then let the process exit;
- restore with the same identifier, store, MACs and cable;
- reconnect the host's links, then set the guest clock.

`resume` can also run on `ssh` or `open`. `status` can offer to suspend a VM left running for
days. Not built here.

### Knobs

`SUSPEND_CYCLES` (2), `SUSPEND_HOLD` (60 s suspended), `SUSPEND_CLOCK_WAIT` (10 s),
`SUSPEND_VFKIT=` (a build to use), `SUSPEND_RNG=1` (keep virtio-rng), `SUSPEND_TIMEOUT` (7200 s
for step 9). The build also uses `MEM_GO_SHA256` and `MEM_GO_VERSION`.

Paste back into Issue #26: `summary.md`. If `suspend.vfkit` is not PASS, also send
`suspend-vfkit-build.log`. If `suspend.validate` or `suspend.c1.save` is FAIL, also send `vfkit-app-a.log`.

## HUMAN=1: the human VM's environment from the agent's definition (Issue #9)

```
HUMAN=1 ./run.sh                        # everything above, then step 11; asks you twice (y/N)
HUMAN=1 HUMAN_AUTO_APPROVE=1 ./run.sh   # TEST ONLY: approves without asking (marked in the summary)
```

Step 11 adds about 5–10 minutes to the run (estimated: two cold builds in app-c with a base image pull
and apt, two image transfers of some 50 MB through the Mac), plus the time you take to read.

**The definition is a Dockerfile only** (the person's decision): no `devcontainer.json`, whose
`initializeCommand` runs on the host and whose features are fetched scripts; dev is reached over
Remote-SSH, so the Dev Containers extension is not needed. A `devcontainer.json` in the definition is refused;
with it went the rules for its `runArgs`/`mounts`, features and lifecycle commands: how the image runs
in the human VM (`docker run` options) is chosen by the host only.

```
app-a  agent VM    /srv/work/.sekimore/env/   Dockerfile (+ the files it copies), written by the agent
   |  ssh over vsock: tar -c; the Mac reads it as data (nothing is extracted), into a private dir
Mac    human.py    defcheck.py (rules) -> HUMAN_SUMMARY_CMD (advice) -> you: y/N
                   -> ~/sekimore-vm-spike/human/approved/<sha256>/  the bytes you saw; nothing else is built
   |  the approved copy as the build context (hashed again first)
app-c  build VM    docker build --no-cache --pull, under gw-c (the agent's rules) -> docker save | gzip
   |  through the Mac (its sha256 recorded in images.jsonl)
app-b  human VM    docker load; docker run human-env, under gw-b (the agent's rules + the person's domains)
```

| Question | Rows in summary.md |
|---|---|
| The definition leaves the agent VM, is checked, summarised and approved; its hash is recorded | `human.v1.fetch`, `.rules`, `.summary`, `.approve` |
| It is built in the build VM from the approved copy and runs in the human VM | `human.v1.build`, `.deploy`, `.marker` |
| A build step gets the agent's network, the running container the person's: `www.debian.org` (`HUMAN_PROBE_URL`) is blocked during the build in app-c and reached from the container in app-b | `human.net.build`, `human.net.run` |
| A change (v2) goes through the checks again and the human VM is rebuilt | `human.v2.*` |
| TOCTOU: the agent changes its folder after the approval, before the build; the human VM runs the approved v2 | `human.toctou.*` |
| Nothing unapproved is built: the agent's current folder (never reviewed), and v3 (`wget -O- … \| sh` split over line continuations), refused by the rules; the human VM keeps its image | `human.unreviewed.build`, `human.v3.*`, `human.unapproved.*` |
| The approved copy edited on the host after approval: refused | `human.store.tampered` |

The approval screens are saved as `human/review-v*.txt` next to `summary.md`, with the build logs.

### Where the build runs

| | The agent VM (app-a) | A new container in the agent VM | **A build VM (app-c)** |
|---|---|---|---|
| Who can change the output | the agent: its dev container is privileged, so it is root over app-a's dockerd. It can tag its own image as `debian:trixie`, change layers, or swap the image before `docker save` | the same: root in the VM reaches every container | only the build steps of the approved definition; the agent has no way into app-c |
| Is it "copying the agent VM's image" (design item 4) | yes | yes | no: built from the approved copy, sent by the Mac |
| Cost | nothing extra; warm cache | nothing extra | one more VM; a cold cache on every build |

**Chosen: a build VM.** The image the person runs must come from the reviewed definition and
nothing else, and anything the agent's VM produces fails that. Trade-offs, written down:

- A cold build each time (`--no-cache --pull`): slower, and an unpinned base image or package can
  change between the review and the build (the `base-unpinned` warning).
- The build steps themselves are the agent's code, so they can still do anything a build step
  can, but only to the image (which the person approved as a definition) and only with the agent's
  network rules. The build VM holds no secrets.
- In the kit, app-c boots once and builds every version (the kit cannot restart a VM: its cable
  end is gone). The product would boot a fresh build VM from a cloned disk per build and drop it after.
- Wire c has the agent's rules because every wire here has the same allow list, not because it is
  the agent's gateway. The product would give the build VM a wire on the agent's gateway (or the
  same approved `config.yml`).
- The image crosses the Mac as a file; the Mac records its sha256 with the definition's hash.

### The rules (step 2): `defcheck.py`

`defcheck.py DIR` prints `path:line: REFUSE|WARN rule: reason`. REFUSE cannot be approved, not even
by `HUMAN_AUTO_APPROVE=1`; WARN is shown to the person. Allow lists: `human-rules.json`. The checker is
default-deny where it can be: an instruction, flag or shell construct it does not model is refused,
not guessed.

| Rule | REFUSE / WARN | What it blocks | What it cannot catch |
|---|---|---|---|
| `base-image` | REFUSE | `FROM` and `COPY --from=<image>` outside the image allow list, or with a variable (`FROM $BASE`) | what the allowed image contains |
| `base-unpinned` | WARN | a base image without `@sha256:` | |
| `fetch-exec` | REFUSE | a download piped into an interpreter (`curl \| sh`, `wget -O- \| bash`, `\| python3 -`, through `tee`/`gunzip`/`xargs`/`busybox`), a download in `$(...)`, `` `...` `` or `<(...)` (`sh -c "$(curl …)"`, `bash <(curl …)`), `/dev/tcp`; a download written where the human VM runs it (`/etc/profile.d`, `.bashrc`, cron, …); a downloaded file (curl `-o`/`-O`, wget's default name, `> file`, `tee`, `ADD <url>`, also after `cp`/`mv`/`dd`) is default-deny in every later RUN: only reading, checksumming, copying, moving or removing it is allowed, so running it (by path or bare name), `chmod +x`, `install`, `make -f`, `awk -f`, `bash --rcfile`, `node --require`, `< file` are refused; unpacking a download, and `git clone`/`fetch`/`pull` (a fetched tree cannot be followed; this also refuses the common "release tarball, check its sha256, unpack" install: such tools must come from the package sources or be built from source in the definition); inline code (`python -c`, `perl -e`, `node -e`) that downloads and runs code, or that names a downloaded or build-written file | a download whose name the checker cannot link to it: a path built from pieces, a file moved by code in another language under a computed name, a file inside a downloaded directory; a download that a tool picks up by itself without being named (a `.pth` file or `sitecustomize.py` in Python's path); network code it has no marker for |
| `stdin-program` | REFUSE | an interpreter that reads its program from a pipe (`... \| sh`, `(...) \| sh`, `xargs sh -c`) | |
| `opaque` | REFUSE | what hides the command: `find -exec <anything but a read-only command> {}`; a pattern (`sh /tmp/d*`) once something was downloaded or written; a computed, quoted or glob command name (`$C`, `$a$b`, `c''url`, `\curl`, `c{u,}rl`), `eval`, `alias`, functions, `source`/`.` (except `/etc/os-release`), `trap`, `$IFS`, `${!x}`, `env -S`, `>(...)`, `case`, `sh -c "$X"`, an awk program with `system()`, `sed …/e`, git aliases and `core.sshCommand`, `tar --to-command`, `BASH_ENV` / `LD_PRELOAD` / `PROMPT_COMMAND` and the like; a downloader or interpreter copied or linked under another name; a file the build wrote (`echo … > f`, `sed -i`) that is then run | the same tricks inside a context script in a language other than shell; a renamed binary the checker has no name for (`cp /usr/bin/x /y` where x is not in its lists) |
| `decode` | REFUSE | `base64 -d`, `xxd -r`, `openssl`, `rev`, `printf '\x..'`, `echo -e '\NNN'`, `$'\x..'`, `pwsh -EncodedCommand`, `b64decode`/`fromhex`/`__import__` in inline code | an encoding it has no marker for |
| `heredoc` | REFUSE | `RUN <<EOF`, `COPY <<EOF`, `<<<`: BuildKit reads here-documents, the legacy builder in the VMs does not, so the two would read the file differently (the body is checked too, for the reason) | |
| `package-source` | REFUSE | `pip -i/--index-url/--extra-index-url/--find-links`, `git+`, URLs and `name @ url`; `npm` `github:`, `user/repo`, URLs, `.tgz`, `--registry`; `gem --source`, `cargo --git`, `conda -c`; apt sources (`sources.list*`, `add-apt-repository`, `apt-key`, keyrings), `.npmrc`, `pip.conf` (written by RUN or a `COPY` destination); `PIP_INDEX_URL` and the like; a computed package argument; the same in `requirements*.txt` and `package.json` | install scripts of packages from the allowed sources: `setup.py` of an sdist, npm `postinstall`, apt maintainer scripts run code by design (`package.json`'s own install scripts are a WARN) |
| `package-file` | REFUSE | `dpkg -i`, `apt-get install ./x.deb`, `rpm -i`, `apk --allow-untrusted`, `pip install x.whl` | |
| `add-remote` | REFUSE | `ADD https://…`, `ADD git@…`: content that is not in the definition | |
| `source` | REFUSE | `COPY`/`ADD` sources outside the definition or with a variable | |
| `secret-arg`, `secret-value`, `secret-env` | REFUSE / REFUSE / WARN | `ARG` names like `*_TOKEN`, `*PASSWORD*`, `*_KEY` (build arguments stay in the image's history); values that look like credentials (`ghp_`, `AKIA`, private keys) in `ARG` or `ENV`; `ENV` with a secret-like name | a secret under an innocent name |
| `directive`, `instruction`, `flag`, `parse` | REFUSE | `# syntax=` (fetches and runs a frontend image), `# escape=`; `SHELL`, `ONBUILD`, unknown instructions; `RUN --mount/--network/--security`, unknown flags; JSON forms that are not JSON; shell it cannot lex | |
| `devcontainer` | REFUSE | a `devcontainer.json` anywhere in the definition | |
| `context`, `text` | REFUSE | links, devices, FIFOs, more than 200 files or 1 MiB, a second Dockerfile; non-UTF-8 files (a binary cannot be reviewed); control characters (a terminal could hide text) and bidirectional or invisible Unicode | |
| `download`, `url-host`, `env-path`, `startup-file`, `inline-code` | WARN | a fetch at build time; a URL outside the package sources; `PATH` and the like; writing `.bashrc`, `/etc/profile`, cron, systemd, git hooks (they run in the human VM); inline code that runs commands | |

Every file of the definition is checked, not only the Dockerfile: shell scripts get the same shell
rules, other languages the markers, `requirements*.txt` and `package.json` the package rules, and
every other file is also read as shell for `fetch-exec`, `decode` and `stdin-program` (it may be run
with `sh file`): a README that tells you to `curl … | sh` is refused too.
`CMD`, `ENTRYPOINT` and `HEALTHCHECK` get the RUN rules: they run in the human VM.

**What a pattern check can never prove.** Shell (and every interpreter a build can install) is a
full programming language. The checker refuses the constructs it cannot read, and the fixtures
show it catching the usual tricks, but a clean result only means "no known pattern". It does not
mean the definition is harmless: a C or Go file in the definition that the build compiles and runs
can download and run anything; an allowed package can run any install script; an unpinned base image
is whatever the registry serves on the day of the build; and there will be obfuscations it has no
pattern for. That is why the design does not rest on step 2:

- step 3: the build runs in a build VM under the agent's gateway rules, so nothing the build runs
  gets the person's network rights or anything of the person's;
- the person reads the whole diff (every file of the build context) before approving;
- step 4: only the approved bytes are built, by hash, from the Mac's copy.

### The LLM summary (step 2): an interface only

`HUMAN_SUMMARY_CMD` (default `human-summary-stub.sh`) gets the unified diff on stdin and prints
`{"summary": "...", "flags": ["..."]}` (plain text is taken as the summary). It runs with an empty
environment and working directory and a 120 s limit; its output is capped and escaped like the diff.
The stub prints "no LLM configured"; nothing in the kit calls an API. A real command must run the
model **with no tools** and nothing but the diff. Its answer is shown as advice, under the rule
hits: the diff is the agent's text and may be written to mislead the model, so it is never a gate.

### Approval (step 2) and the store

- `human.py approve` reads the fetched definition **once** into memory, writes those bytes into a
  private directory and runs the rules on that, prints the diff against the last approved version,
  the rule hits and the summary, and asks `Approve this definition (sha256 …)? [y/N]`. On yes,
  that directory becomes `approved/<sha256>/` and the hash goes into `approvals.jsonl`. A change to
  the fetched copy while you read changes nothing (`test/human_test.py` checks it).
- Everything agent-written that reaches the terminal is escaped: control characters and bidirectional
  or invisible Unicode are shown as `\x1b` / `<U+202E>`, so an escape sequence cannot hide a line.
- No terminal and no `HUMAN_AUTO_APPROVE=1`: the answer is N. `HUMAN_AUTO_APPROVE=1` is for tests: it
  prints `*** TEST ONLY ***`, is recorded as `by: auto-test`, and still cannot approve a REFUSE.
- `human.py build --hash H` refuses a hash that is not in `approvals.jsonl` and a stored copy that
  no longer hashes to it; it sends the bytes it just hashed. The live folder in the agent VM is never
  built from.
- The fetch reads `tar -c` from the agent VM (root there is hostile) as data: only regular files and
  directories, relative names of `[A-Za-z0-9._+@-]`, no duplicates (also up to case), 200 files, 1 MiB.
- Not in the spike: signing the approval with a host key and binding it to the project (the design's
  `config.yml` approval does that); a store the person's other processes cannot write.

Knobs: `HUMAN_AUTO_APPROVE=1` (tests only), `HUMAN_SUMMARY_CMD`, `HUMAN_PROBE_URL`
(`https://www.debian.org/`), `HUMAN_PERSON_DOMAINS` (`www.debian.org`: added to gw-b's allow list
only), `HUMAN_BUILD_PULL=0`. Not with `SHARE=1`, `SYNC=1`, `NAMES=1` or `MEM=1`; needs all three app VMs.

Only the Mac run can tell: the builds in app-c through gw-c (the base image pull and apt), the
`www.debian.org` rows on both sides, the image's size and how long the transfer over ssh on vsock
takes, and the approval prompt in the terminal while `run.sh` logs.

Paste back into Issue #9: `summary.md`, and `human/review-v1.txt` (what the approval screen showed).

## IMAGE=1: the tuned image, assembled once (Issue #24)

```
IMAGE=1 ./run.sh    # alone; the first run assembles the image (about 290 MB to download)
```

The other modes boot Debian's cloud image and set it up at boot (cloud-init, apt, docker pull):
1 to 5 minutes. With `IMAGE=1` the VMs boot an image assembled once on this Mac and cached:
no cloud-init, no apt, no pull at boot. The run measures:

| Question | Rows in summary.md |
|---|---|
| First setup: what it downloads (size, time), how long it takes, what the cache holds | `setup1.image.*`, `setup1.build.*` |
| Every later setup: the cache only, no network | `setup2.image.setup` |
| Boot to ready, from each vfkit's start (and the guest's uptime): gw VM (gateways seeded), app VMs (dockerd answers) | `boot<n>.<vm>.ready`, `boot<n>.<vm>.initrd` |
| The guest agent answers on vsock 1024 | `boot<n>.<vm>.guest-agent` |
| Each step inside the guests (config disk, data disk, dockerd, gateway containers, seeding); the app VMs' LAN, an allowed and a denied site through the gateway | `boot<n>.gw.*`, `boot<n>.app-*.*` |
| Memory after `IMAGE_IDLE` (60) seconds idle: each VirtualMachine process (RSS, footprint) and the guest | `boot<n>.mem.*` |
| The same bytes on every Mac? (compare across Macs) | `setup1.build.sha256.*` |

Boot 1 follows the first setup; boot 2 runs setup again (the cache) and boots every VM from
fresh disks, as a new zone would. The VMs start together (a second or so apart: the launcher
tells their VirtualMachine processes apart that way); each is timed from its own vfkit's start.
The cache is `IMAGE_CACHE` (default `~/sekimore-vm-spike/tuned`; `./run.sh clean` deletes it
with the rest of the work dir).

### How the image is assembled

The Mac has no Docker and no Linux tools (`mkfs.ext4`, `debootstrap`), so the work that needs
Linux runs in a **builder VM** booted from the same pinned Debian kernel:

1. `image/pins.json` names the inputs: a snapshot.debian.org timestamp and the sha256 of its
   `Release`, the kernel package, the package lists, the gateway image by digest.
   `image/lock.sh` (dev time, docker) resolves them with apt against that snapshot and writes
   `image/lock.json`: every package's version, pool path, size and sha256 (checked against the
   pinned `Release` → `Packages.xz`), and the gateway's arm64 manifest, config and layers.
2. `image.py setup` (Python's standard library, curl) downloads what the lock names, from
   deb.debian.org, else snapshot.debian.org (the URL is only where to look: nothing is used
   before its sha256 matches), and the gateway's blobs from ghcr.io.
3. From the debs it writes two initrds itself (newc cpio, no Linux tool needed): `boot.cpio`
   (busybox, the modules for the root disk, `image/init`) and `builder.cpio` (Debian's own
   userland unpacked: mmdebstrap, apt, mke2fs; plus every input under `/in`).
4. vfkit boots the kernel with `builder.cpio` (`sekimore.build=1`). Offline, `image/build.sh`
   runs mmdebstrap from a repository of exactly the locked debs, adds the kernel's modules and
   our components (`image/customize.sh`, `guest/image/`), writes the app VM's root filesystem,
   loads the gateway image into docker's store (dockerd in a chroot) for the gw VM's, writes
   both with `mke2fs -d` onto two virtio disks and powers off.
5. The cache keeps `Image`, `boot.cpio`, `gw.raw`, `app.raw` under a key (sha256 of the lock and
   of our components). A VM's root disk is an APFS clone of one of them.

Why this way: a builder VM needs nothing on the Mac but vfkit and Python; it uses the kernel
the VMs boot anyway; and the same `build.sh` runs in a container for the tests. Rejected:
writing ext4 in Python (a filesystem writer to maintain), shipping a prebuilt image (the issue
says not to), building at first boot (that is what made boots slow).

Without a network, setup works once the cache holds the key; otherwise `setup1.image.download`
FAILs and says that setup needs the network once. When the app updates the lock (or our
components change), the key changes: setup downloads only the new inputs, builds the new image
set, then deletes the old one and the inputs no lock names.

Reproducible: the app image is the same bytes for the same lock (built twice here, also by the
builder VM under QEMU: `test/image-in-docker.sh`). The gw image is not: docker's store has random
ids. Its inputs are pinned all the same; verify it by its inputs (the lock) rather than its bytes.

### The contract (a generic image)

What a zone VM image must do so that the host can start it, whatever it is built from (the
tuned image does it with `guest/image/`; a Debian cloud image could with cloud-init installing
the same files):

| | |
|---|---|
| Boot | arm64; vfkit's linux boot loader (kernel `Image`, initrd, `console=hvc0 root=/dev/vda rw`) or EFI |
| Disks | virtio-blk in this order, named by `deviceId` (`/sys/block/vdX/serial`): `sekimore-root` (the image, writable clone), `sekimore-config` (read-only, a tar), `sekimore-data` (empty at first: the guest formats it ext4 `sekimore-data` and mounts it at `/var/lib/sekimore/data`; the app VM's docker store lives there) |
| Config disk | `vm.env` (`SEKIMORE_ROLE` gw or app, `SEKIMORE_HOSTNAME`, `SEKIMORE_NICS`, per NIC `SEKIMORE_NIC_<n>_MAC` and `_ADDR` (`dhcp` or an address/prefix) and `_GW`, `SEKIMORE_DNS`), `role.env` (the role's own settings), `authorized_keys`; shell `KEY='value'` lines |
| Network | NICs found by MAC, configured as `vm.env` says; NICs it does not name are left down (the gw VM's cable NICs) |
| Guest agent | vsock port 1024, one line per connection: `ping` → `pong`; `ready` → `ready <uptime>` once the role is up, else `starting <uptime>`; `uptime` |
| Console | `SPIKE <vm>.ready=<uptime>` on `hvc0` when ready (the spike's marker; the guest agent is the interface) |
| Identity | machine-id, ssh host key and hostname made at the first boot, never in the image |

### Licensing

- We do not ship the upstream binaries: every Mac downloads Debian's packages from Debian and
  the gateway image from its registry. The GPL source obligations stay with their distributors
  (Debian; the gateway image carries its own, from us).
- If we later ship an image or a kernel we build, we publish its source and config and an SBOM
  with each release (as the issue's comment says for the prebuilt image).
- Call it "based on Debian", not Debian.

### Choices

- The kernel is Debian's `linux-image-*-arm64` (an uncompressed arm64 `Image`, as vz wants);
  `virtio_blk` and `ext4` are modules there, so even the boot needs an initrd (4 MB).
- No `initramfs-tools`, no `linux-image` package in the image: the host boots the kernel
  directly; the image has its modules only (without graphics, sound, radios, USB and the like).
- systemd with networkd; no resolver daemon (the gw VM takes DNS from its DHCP lease).
- Masked: the serial getty, e2scrub; systemd's own vsock sshd (`systemd-ssh-generator`), since
  vsock 22 is socat to sshd as in the other modes.
- The journal is in memory; the root disk is per VM (a clone), the data disk per VM.

Only the Mac run can tell, for IMAGE=1: vfkit's linux boot loader with Debian's `Image` and our
uncompressed initrd; `deviceId` showing up as the disk's serial; the builder VM's speed and
memory (`IMAGE_BUILD_MEM`, 4096) and that it powers itself off; APFS clones of the images; the
timings and idle memory; whether two Macs get the same bytes. Under QEMU (TCG, no vz) the same
images boot and pass: gw ready at about 28 s and app-a at 16 s of emulated time, the builder VM
in about 4 minutes.

## ONEVM=1: both zones as two containers in one VM (Issue #29)

```
ONEVM=1 ./run.sh    # instead of the app VMs; about 45-60 minutes, 10 GiB of RAM for the VMs
```

Refuses to run with `SHARE`, `SYNC`, `NAMES`, `MEM`, `HUMAN` or `SPIKE_WIRES`.

```
   gw VM:  gw-a 10.100.1.1    gw-b 10.100.2.1 (+ TRUSTED_ONLY)    gw-c 10.100.3.1
              | wire a           | wire b                             | wire c
   +----------+------------------+-------------+            +---------+------------+
   | zone VM (Incus; no network of its own)    |            | solo VM              |
   |   sandbox: eth0 = NIC a, dockerd, sshd    |            |   solo: eth0 = NIC c |
   |   trusted: eth0 = NIC b, dockerd, sshd    |            |   (the baseline)     |
   |   /srv/work -> /work in both              |            |   /srv/work -> /work |
   +-------------------------------------------+            +----------------------+
   Mac --vsock 2222--> zone VM 127.0.0.1:2222 --Incus proxy device--> sshd in sandbox (spike-dev-sandbox)
```

| Question | Rows in summary.md |
|---|---|
| Both containers unprivileged, each with its own uid range; `/work` an idmapped mount (else the shared-map fallback) | `zones.<c>.unprivileged`, `zones.idmap`, `zone.work.shift` |
| Confined: an enforced AppArmor profile and seccomp; no Incus API inside; memory, CPU, process and disk limits | `zones.<c>.confined`, `zones.<c>.incus-api`, `zones.<c>.limits` |
| Sandbox fills its root filesystem: it stops at `CT_DISK`, trusted still writes | `zones.escape.disk-full` |
| Ways out of sandbox: as sandbox's root uid outside its container, trusted's root filesystem is not writable (control: as trusted's); no Incus storage or VM process visible; no writes to the VM's `/proc/sys`; no trusted NIC; its own mount namespace; a setuid-root file from sandbox in `/work` runs as dev in trusted; a memory hog (8 GiB) and a process flood (6,000) in sandbox stop at its limits while trusted runs on | `zones.escape.*` |
| Docker in each without `--privileged` (a nested container, pulled through the container's own wire; a `--privileged` nested one); storage driver | `zones.<c>.dind.*`, `zone.<c>.dockerd` |
| Nested containers stay inside: their root is not the VM's root, same user namespace as their container; each container sees its own nested process and not the other's; `--privileged --pid=host` and `-v /:/host` in a nested container of sandbox reach sandbox, not the VM | `zones.nested.*` |
| Ownership: dev's files from one container are `1000:1000 dev` in the other, both can write them, git works across without `safe.directory`; root's files and the VM's view | `zones.owner.*` |
| One wire each: one NIC in each container, the VM keeps neither NIC nor an address; sandbox does not reach trusted's address or gateway (control: trusted reaches its own sshd); the wiring test in each container | `zones.<c>.wire*`, `zones.vm.no-wire`, `zones.sandbox.to-trusted-wire`, `zones.<c>.wiring.*` |
| The gw VM tells the wires apart: `TRUSTED_ONLY` (`www.debian.org`) works from trusted and its nested containers only | `zones.gw.by-wire` |
| From sandbox (as root), nothing of trusted: its processes, a file outside `/work`, its ssh-agent socket, a credential in a process environment and in a file; the VM's files and Incus socket. Each with a control in trusted | `zones.sandbox.sees-trusted.*`, `zones.sandbox.runtime` |
| Git from both at once for `STRESS_SECS` (60) on top + submodule + 4 nested clones + 12 worktrees; then `git fsck --full` and `git status --porcelain` (+ HEADs, worktree list) as each container sees it. The solo VM does the same with both sides in one container: git's own races on one host | `zones.git.*`, `solo.git.*` |
| Speed of sandbox and trusted against one container alone in its own VM (solo), one at a time: write 20,000 files + commit, `git status`, `git worktree add`, `npm ci --offline`, `tsc`; `npm install` shown, not judged | `onevm.bench.*` (PASS within x1.25, FAIL above x1.5) |
| Memory: one zone VM with two containers against two VMs of one container (twice the solo VM): footprint, RSS, used in the guest | `mem.vz-xpc.*`, `onevm.mem.compare*` |
| Remote-SSH into sandbox | `remote-ssh.sandbox` |
| The zone VM routes nothing: no bridge, `ip_forward` 0; its kernel hardening sysctls | `zones.vm.no-bridge`, `zones.vm.sysctl` |
| `/work`: `1000:1000` in both (not 65534), `nosuid,nodev` in both; trusted's inotify sees sandbox's writes; a mount sandbox makes under `/work` stays its own; no `mknod` (control: the zone VM's root can) | `zones.<c>.work.*`, `zones.work.inotify`, `zones.escape.work-mount`, `zones.escape.mknod` |
| Kernel interfaces from sandbox's root: `core_pattern`, a VM sysctl, a cgroup v1 mount (`release_agent`), mounting the VM disk, module autoload, `dmesg`, kernel addresses (control: the zone VM's root) | `zones.escape.kernel` |
| vsock from sandbox: no answer at CID 1, 2 or its own on 22 / 2222 (control: the zone VM's root); it cannot listen (`socket(AF_VSOCK)`, bind, listen; control: the zone VM's root can): vsock has no namespaces, so each container's seccomp policy gets one more line that fails `socket(AF_VSOCK)` (`raw.seccomp` replaces Incus's whole policy: it is the generated one plus that line; if the container does not start with it, `zone.vsock.seccomp` FAILs and the run goes on without). The same probes also run from nested containers of sandbox (`docker run --privileged`, `--security-opt seccomp=unconfined`, `--privileged --pid=host --network host`; sandbox's own socat and perl through a read-only `-v /:/host` and chroot, as the nested image has neither): the filter is inherited by every descendant and cannot be removed, so all stay refused (`escape.vsock.nested.privileged`, `.unconfined`, `.hostns`; an answer is stop S3) | `zones.escape.vsock*` |
| Git under faults: `kill -9` of sandbox's git every 3 s while both stress, then fsck and the same status; a lock sandbox leaves forever (trusted fails at once, naming it); files root writes from a nested container of sandbox; trusted's `git status` p95 during an fsync storm in sandbox (within 3x) | `zones.git.kill*`, `zones.git.stale-lock`, `zones.git.nested-root-files`, `zones.git.fsync-storm` |
| Restarts (`ZONE_RESTARTS`, 3): sandbox restarts while trusted runs git and ping (no failure, eth0 always its own wire's NIC); the Incus daemon restarts, both containers keep running | `zones.restart.*` |
| Content in `/work` that trusted's tools run (git hooks, `core.fsmonitor`, `.vscode/`, `.envrc`): not defended, by decision | `zones.work.exec-content` (INFO) |
| Stop conditions hit (S1 DinD needs privileged, S3 vsock reachable, S4 a wire swap, S6 git corruption, S7 no `nosuid` on `/work`, S8 sandbox starves trusted) | `zones.stop-conditions` |

Not checked yet: spoofed MAC/IP, ARP, RA and DHCP from sandbox against the gw VM's decision; a
packet capture on trusted's NIC; renaming sandbox's NIC or MAC; 20 restarts (3 by default); eBPF,
io_uring, perf, userfaultfd and keyctl probes (the image has no tool for them; `vm.sysctl` shows
the settings, none is changed yet, nor `modules_disabled`: nested docker loads netfilter modules on demand); fd, inotify, conntrack, pty and mount-count exhaustion; a full sandbox root and a
full `/work`; killing vfkit mid-git; a 30-minute git run (`STRESS_SECS=1800` does it); `npm ci` and
build through a nested container's `-v /work`; Incus config changes attempted from sandbox (no API
inside: `incus-api`).

`results/<ts>/onevm/bench-*.txt` keep bench.sh's own lines.

Choices:

- **Incus system containers** (Debian 13's `incus-base` 6.0.4; Apache 2.0, community-owned), not
  Sysbox. Each container runs systemd, dockerd (`security.nesting=true`, plus the mknod and setxattr
  syscall interception docker needs) and sshd. No Sysbox comparison: it needs its own package from
  outside Debian, and adds nothing to the questions above.
- **A uid range for each container** (`security.idmap.isolated=true`, 65536 ids each out of
  `root:1000000:1000000000` in `/etc/subuid`), and **`/work` as an idmapped mount** (`shift=true`):
  dev (1000) in either container writes uid 1000 on the VM disk, and both see 1000. `/work` is
  remounted `nosuid,nodev` in each container (`zone-lib.sh` `work_nosuid`): through the idmapped
  mount, root in one container is root in the other for files in `/work`, so a setuid-root file
  sandbox's root leaves there must not run as root in trusted (`escape.suid-in-work`).
- **Fallback, when the kernel refuses the idmapped mount** (`work.shift` FAIL, or `ZONE_IDMAP=shared`
  to force it): one range for both, no `shift`, `/srv/work` owned by that range's 1000. What it
  exposes: both containers' users are the same users to the VM's kernel, so a process of sandbox
  that got out of its container is trusted's root or dev: it can write trusted's root filesystem
  (`escape.uid-to-trusted-rootfs` FAILs then), signal or ptrace trusted's processes, connect to
  trusted's unix sockets that check the peer's uid (ssh-agent does), and share per-uid limits.
  `raw.idmap "both 1000 1000"` is not used either way: it would make dev in both containers the
  VM's uid 1000, the cloud image's `debian` user, which has sudo.
- **No Incus API inside** (`security.guestapi=false`: no `/dev/incus`) and **limits on each**
  (`CT_MEM` 1536MiB, `CT_CPUS` the VM's vCPUs, `CT_PROCS` 4096, root size `CT_DISK` 4GiB; the solo container
  gets the same, so the bench compares like with like). The root filesystems are on a btrfs pool
  in a sparse loop file (`POOL_SIZE` 16GiB): its quotas enforce the root size, which the `dir`
  pool cannot without project quotas on the VM's ext4 (the first Mac run: `df` showed the whole
  disk). `/work` stays on the VM's ext4, with no quota: either container can fill it.
- **AppArmor and seccomp stay at Incus's defaults, plus one seccomp rule**: `socket(AF_VSOCK)` fails
  (vsock has no namespaces: a listener in a container would be on the zone VM's ports).
  `zones.<c>.confined`: an enforced profile and a
  seccomp filter on each init. What nesting relaxes: the AppArmor profile allows the mounts a
  nested runtime makes (proc, sysfs, overlay, bind) and stacked profiles; `/proc` and `/sys` are
  mounted so that docker can mount its own; mknod (of the devices docker needs) and setxattr
  (`trusted.overlay.*`) are done by incusd on the container's behalf.
- **Each wire's NIC goes into one container** (`nictype=physical`): the gw VM sees two wires as
  before, and the zone VM has no route between them. The zone VM bootstraps (apt, the image) over
  wire a, then gives that NIC to sandbox; afterwards it has no network.
- **The image is built in the VM with mmdebstrap** from `deb.debian.org` (allowed), so
  `images.linuxcontainers.org` is not needed. The gateways also allow `registry.npmjs.org` for the
  bench. All containers share one image (and its ssh host keys).
- **The cloud kernel is enough**: the trixie `6.12 cloud-arm64` config has user, pid and net
  namespaces, cgroup v2 controllers, seccomp, FUSE (lxcfs), overlayfs, veth, bridge, nf_tables and
  the iptables NAT modules docker uses (checked here against the package's `/boot/config-*`; the
  `zone.kernel` row checks the running one). Containers cannot load modules, so the VM loads them.
- **The solo VM** has the same setup with one container: the speed baseline ("a single container
  on the VM disk") and half of "two VMs" for memory. Both VMs get `ZONE_MEM` / `SOLO_MEM` (4096) and `ONEVM_CPUS` (4) vCPUs.

### What crosses from sandbox to trusted

The boundary between the zones is now the zone VM's kernel, not vz. The rows check the "not at
all" column from sandbox; the second column is the accepted risk.

| | Without a kernel bug | With a kernel bug (the accepted risk) |
|---|---|---|
| Network | nothing: each wire is a NIC in one container's namespace; sandbox's gateway blocks the other wires (`sandbox.to-trusted-wire`, `escape.nic`) | a process that leaves its network namespace reaches trusted's NIC |
| Processes, signals, ptrace | nothing: separate pid namespaces, separate uid ranges (`sees-trusted.processes`, `nested.processes`) | anything the kernel bug gives |
| Files | only `/work`, by design; setuid and device files in it do nothing (`escape.suid-in-work`); trusted's root filesystem and home are not reachable, and its owner is another uid (`sees-trusted.files`, `escape.uid-to-trusted-rootfs`, `escape.mounts`) | trusted's files, if the bug also gives root in the VM (another uid range alone does not: the fallback's shared map would) |
| ssh-agent, credentials | nothing (`sees-trusted.ssh-agent`, `sees-trusted.credentials`) | readable once trusted's files or memory are |
| The VM's control | nothing: no Incus socket or `/dev/incus`, no writes to the VM's `/proc/sys` (`incus-api`, `escape.paths`, `escape.proc-sys`) | the whole zone VM, both containers |
| Memory, CPU, processes, disk | bounded by each container's limits (`escape.hog`, `escape.pids`, `escape.disk-full`); not `/work`, which both share | - |
| Kernel attack surface | unprivileged user namespaces and nesting let root in a container (and in its nested containers) use kernel code that is root-only elsewhere: mounting overlay, proc and sysfs, netfilter, more syscalls. This is the main accepted risk: a bug there is a way from sandbox to everything in the zone VM | |

Knobs: `ZONE_MEM`, `SOLO_MEM` (MiB), `ONEVM_CPUS` (4: the zone and solo VMs, and each container's `limits.cpu`), `CT_MEM`, `CT_CPUS`, `CT_PROCS`, `CT_DISK` (each container),
`ZONE_IDMAP` (`isolated`, or `shared`), `TRUSTED_ONLY` (domain), `STRESS_SECS`, `NESTED_IMAGE`
(`alpine:3.20`), `APP_TIMEOUT_ONEVM` (5400 s), `ONEVM_BENCH_TIMEOUT` (1800 s per container);
in the guest: `BENCH_FILES`, `BENCH_TS`, `BENCH_NPM_DEPS`, `FIX_FILES`, `FIX_NESTED`, `FIX_WORKTREES`.

Not known before the Mac run: whether Incus starts containers on this kernel with AppArmor on
(docker inside wants its own profile), whether the btrfs pool's quotas hold, which storage driver the nested dockerd gets on btrfs
(overlay2 expected), whether `incus exec`'s `--user` gives git a usable environment, and the timings.
Debug shells: `ssh -F ~/sekimore-vm-spike/ssh/config spike-zone`, then `sudo incus list`,
`sudo incus exec sandbox -- bash`.

## DISK=1: disk growth in a zone VM (Issue #34)

```
DISK=1 ./run.sh    # the gw VM and ONEVM=1's zone VM; about 50-70 minutes, 6 GiB of RAM for the VMs
```

Needs macOS 14 or newer (vz's NVMe controller). Runs alone (not with any other mode, nor
`SPIKE_WIRES`). The zone VM is ONEVM=1's (sandbox and trusted, unprivileged Incus containers on a
btrfs loop-file pool with root size quotas, docker in each), without the solo VM and without
`zone-check.sh`'s checks. It gets two more disks, sparse raw files on the Mac next to `disk.raw`:
`data-blk.raw` on virtio-blk (the root disk's device type) and `data-nvme.raw` on NVMe (vfkit
0.6.4's `--device nvme`), `DISK_DATA_GB` (8) each. Then step 6, one guest step at a time
(`guest/disk/disk-check.sh` over ssh), with the Mac measuring the files (`disk.py`, `st_blocks`:
what `du` counts) between the steps. Every step has a time bound; one that does not end is a FAIL
row and the run goes on (the guest stops the step 15 s before the Mac gives up on it). Each step's
output is in `results/<ts>/disk/`.

| Question | Rows in summary.md |
|---|---|
| What the guest is offered: each device's `discard_max_bytes` (0: no discard at all), the root's mount options (`discard` or the weekly `fstrim.timer`), the pool's loop device and btrfs mount options | `disk.dev.*`, `disk.mount.root`, `disk.pool` |
| Space freed in the VM comes back on the Mac: write `DISK_FILL_MIB` (2048) of random data, delete, `fstrim`; the file's allocation before, after the write, after the delete, after the trim. Targets: the VM's root (ext4 on virtio-blk), the virtio-blk and NVMe data disks, and sandbox's root (btrfs, on the loop file, on the VM's ext4 root, on virtio-blk) | `disk.trim.{root,blk,nvme,loop}` (`unc` with `DISK_CACHE=1`) |
| ... through the loop file: does the delete alone (btrfs's `discard=async`, about 2 minutes later) punch the loop file; does `fstrim` of the pool, then of `/`, reach the Mac | `disk.trim.loop` (the loop file's allocation in the VM at each step) |
| The disk files grow (`DISK_GROW_GB`, 2) while the VM runs: does the guest see the new size at once, after a rescan (NVMe's `rescan_controller`; virtio-blk has none), after a restart (the guest powers off, the launcher starts it again on the same cables), after a suspend (saved, grown, restored) | `disk.grow.{root,blk,nvme}.{live,rescan,restart}` (not seen live or after a rescan: INFO, an answer; after the restart: FAIL), `disk.restart`, `disk.grow.suspend` |
| Growing what is on them: the pool and sandbox's root size while the VM runs (before the restart), the root and data disks' filesystems after it. The root partition (cloud-init's growpart at boot, else `growpart`), ext4 on the data disks (`resize2fs`), the pool (`incus storage set default size=`), sandbox's root size (`incus config device set sandbox root size=`: its btrfs qgroup, then a write as big as the old limit) | `disk.grow.root*`, `disk.grow.{blk,nvme}.fs`, `disk.grow.pool`, `disk.grow.container` |
| Caps: a chatty unit (`DISK_CHATTY_LINES` lines of ~100 bytes every 0.1 s) for `DISK_CAP_SECS` (60) with journald's defaults, then with `SystemMaxUse=DISK_JOURNAL_MAX` (32M), in the zone VM and in sandbox; a chatty nested container in sandbox's docker with the default json-file log, then with `log-opts` `max-size` 10m, `max-file` 3 | `disk.caps.journal.*`, `disk.caps.docker` |
| Overflow: sandbox fills with logs (a chatty container without caps), image layers and build cache (builds of `DISK_BLOB_MIB`, 256, of random data each) until a build fails at its quota; meanwhile trusted writes and builds, the zone VM's root writes, incusd answers; then the fill's images, build cache and containers go and sandbox writes and builds again | `disk.overflow.*` |
| The files on the Mac after the setup and at the end | `disk.host.setup`, `disk.host.end` |

### TRIM in vz and vfkit

- **vz has no discard switch.** Apple's storage API is `VZDiskImageStorageDeviceAttachment`
  (`url`, `readOnly`, `cachingMode`, `synchronizationMode`), the device configurations
  (`VZVirtioBlockDeviceConfiguration`, `VZNVMExpressControllerDeviceConfiguration` on macOS 14,
  USB mass storage) and the block-device attachment; Code-Hex/vz v3.7.1 (vfkit's binding) has
  nothing about discard, TRIM or resizing. Whether vz offers discard to the guest, and what it does
  with one (punch a hole in the file, or nothing), is the device's own behavior: `disk.dev.*` shows
  the offer (`discard_max_bytes`), `disk.trim.*` what reaches the file. Not checked here (Apple's
  documentation does not load from this environment): reports on macOS guests say their disk images
  in vz stay sparse because the guest trims, which would mean vz punches holes for TRIM.
- **vfkit 0.6.4** attaches every image disk with `cachingMode` cached and `synchronizationMode`
  fsync (`pkg/vf/virtio.go`), with no option to change either; NVMe (`--device nvme`) takes the
  same attachment. `vfkit-diskcache.patch` adds `cache=automatic|cached|uncached` and
  `sync=full|fsync|none` to the disk devices (`virtio-blk`, `nvme`, `usb-mass-storage`; without
  them: as before). The API has no discard in it, so this can only matter if vz's caching mode
  changes what a discard does. `DISK_CACHE=1` builds it on top of vfkit-suspend.patch (one build)
  and adds a third data disk, `data-unc.raw` on virtio-blk with `cache=uncached`, measured as TRIM
  target `unc` next to `blk`. The patch applies to the v0.6.4 tree (alone or after
  vfkit-suspend.patch) and is gofmt-clean; it has not been compiled here (macOS, cgo).
- **The chain to the Mac** for sandbox's files: btrfs frees the extent, btrfs's discard (async, by
  default on a device that takes discards; or `fstrim` of the pool) makes the loop driver punch a
  hole in the loop file, ext4 on the VM's root frees those blocks once its journal commits, and
  `fstrim /` (Debian's root has no `discard` option; `fstrim.timer` runs weekly) sends the discard
  to virtio-blk, which vz may or may not pass to `disk.raw`.

### Online grow

- vz has no API to resize a disk while the VM runs (nothing in Code-Hex/vz v3.7.1). Apple's
  DiskImageKit (macOS 27) can truncate or extend a disk image (`truncate(blockCount:)`) and hands it
  to vz as `VZDiskImageStorageDeviceAttachment(diskImage:)`; its documentation, as found by search,
  does not say that a running VM sees the new size. A virtio-blk device tells the
  guest about a new capacity with a configuration interrupt (Linux logs `new size`), an NVMe
  controller with an asynchronous event or a rescan; whether vz does either for a file that grew is
  what `disk.grow.*.live` and `.rescan` answer.
- The restart needs no new cables: the launcher keeps a copy of the zone VM's cable ends (as
  SUSPEND=1 does for app-a), and starts it again without `,create` on the EFI store when
  `run/restore-zone` says `boot`. The zone VM's vsock ssh is a unit that survives the restart
  (`spike-vsock-22b`); the data disks are in its fstab.
- The suspend (`DISK_SUSPEND=1`, the default, macOS 14+): the zone VM runs the suspend vfkit from
  the start (vfkit-suspend.patch, built and cached as SUSPEND=1 builds it; without virtio-rng).
  `disk.suspend.validate` is vz's answer for this configuration (with an NVMe disk). On a Mac, vz
  validates it but refuses the restore once the disk file grew ("invalid argument"):
  `disk.grow.suspend` reports that as INFO. A VM's disk file grows only across a stop and a start.

### Checked here (Linux, no vz)

`bash test/disk-incus-qemu.sh` (about 40 minutes): Debian 13 in QEMU (TCG) with Incus 6.0.4, the
btrfs loop-file pool, sandbox and trusted (1 GiB root size), docker in both, and QEMU's disks passing
discards to their files (`discard=unmap`): what the guest script measures and how, on a backend that
does pass discards. `test/disk_test.py`: disk.py's rows. `test/dry-run.sh`: run.sh's DISK=1 flow
with `test/fake-disk-check.sh` (it writes to and punches the disk files as the guest would).

What the QEMU run showed (Incus 6.0.4, kernel 6.12 cloud-arm64; QEMU, not vz):

- The guest side of the chain holds: the loop device takes discards (`discard_max_bytes` 4 GiB,
  `dio` on), Incus mounts the pool with `discard=async`, and 150 s after the delete in sandbox the
  loop file was back to its size before the fill. `fstrim /` then trimmed ~380 MiB and the host file
  gave back all 256 MiB (and some). An `fstrim /` right after the pool's punch, without a `sync`,
  gets only part of it (the frees wait for ext4's journal commit): disk-check.sh syncs first.
- Each device in turn (the VM's root, virtio-blk, NVMe): the fill grew the file by 256 MiB, the
  delete alone gave nothing back (no `discard` mount option), `fstrim` gave it all back.
- journald's default cap is 10% of the filesystem, up to 4 GiB: 1.5 GiB on the VM's 16 GiB root,
  and in a container 10% of the whole pool (614 MiB of a 6 GiB pool with a 1 GiB root size): the
  container's df shows the pool, not its quota. 40 s of a chatty unit: the journal went 8 -> 24 MiB
  with the defaults, and stayed at 6 MiB in the VM and 8 MiB in sandbox with `SystemMaxUse=8M`.
- docker: 40 s of a chatty container made 61-63 MiB of json-file log by default, 24-26 MiB in 3 files with
  `max-size` 10m, `max-file` 3 (set in daemon.json, for containers created after a dockerd restart).
- Overflow: sandbox stopped at its 1 GiB qgroup (4 builds of 128 MiB, ~130 MiB of logs: `disk
  quota exceeded`); its dockerd still answered; trusted wrote and built, the VM's root wrote, incusd
  answered. Deleting the fill's images and containers was not refused at the quota, and sandbox wrote
  and built again. The legacy builder (Debian's docker.io without buildx) keeps no separate build cache.
- Grow: QEMU's live resize of a virtio-blk disk reached the guest at once (`resize2fs` online then
  worked); QEMU's NVMe device refuses a live resize. `incus storage set default size=` grew the
  loop file and btrfs live; `incus config device set sandbox root size=` raised the qgroup live and
  sandbox wrote the old limit's worth at once.

Knobs: `DISK_DATA_GB` (8), `DISK_FILL_MIB` (2048), `DISK_GROW_GB` (2), `DISK_CAP_SECS` (60),
`DISK_SETTLE` (30 s: how long the Mac waits for a file's allocation to settle), `DISK_SUSPEND`
(1; 0: stock vfkit, no suspend), `DISK_SUSPEND_VFKIT` (a suspend vfkit built earlier),
`DISK_CACHE` (0; 1: vfkit-diskcache.patch and the uncached disk, needs `DISK_SUSPEND=1`); in the
guest: `DISK_CHATTY_LINES` (1000), `DISK_JOURNAL_MAX` (32M), `DISK_OVERFLOW_SECS` (900),
`DISK_BLOB_MIB` (256), `DISK_ASYNC_WAIT` (150 s); and ONEVM=1's `ZONE_MEM`, `CT_DISK` (4GiB; the
pool is 16GiB).

## WIRE=1: attacks on a wire, wires for new projects (Issue #43)

```
WIRE=1 ./run.sh    # the gw VM (4 spare NICs) and ONEVM=1's zone VM; about 40-60 minutes, 6 GiB of RAM for the VMs
```

Runs alone (not with any other mode, nor `SPIKE_WIRES`). The zone VM is ONEVM=1's (sandbox on
wire a, trusted on wire b, each holding its wire's NIC: Incus `nictype=physical`), without the
solo VM and without `zone-check.sh`. The gw VM gets `WIRE_SPARES` (4) more NICs on spare cables
`s1`, `s2`, ... whose far ends the launcher holds. Every gateway starts with the guard counting
(`guest/wire/wire-guard.sh count`). Then step 6:

| Question | Rows in summary.md |
|---|---|
| What reaches the gateway from sandbox's root and from a nested `--privileged` container: forged source IP (trusted's, gw-b's, the gw VM's bridge, loopback) and MAC, ARP claims for the gateway's and trusted's addresses, an IPv6 router advertisement, a DHCP server, frames for wire b (gw-b's and trusted's MACs, broadcast, IP to wire b); the gateway's ports over IPv4 and IPv6 link-local; the Web UI (8080) on every address of the gateway. Each row first checks that its frames reached gw-a's `lan0` (a guard counter moved) | `wire.open.*` (INFO: `EFFECT` is a finding), `wire.open.cross` (nothing on wire b) |
| The same with the guard enforcing (below) | `wire.guarded.*` (PASS / FAIL) |
| The zone VM tells NICs apart by MAC: sandbox sets trusted's MAC and renames its NIC, then stops; what the zone VM gets back, and sandbox on wire a again after a start | `wire.nic.returned`, `wire.nic.restart` |
| A new project on a running gw VM: an RA and a DHCPACK on a spare cable before adoption (the gw VM must not change); the spare adopted by a new gateway (`wire-add.sh adopt`, guard enforcing, Web UI on 127.0.0.1) and its time; a ping from the cable's far end (the launcher: ARP, ICMP) | `wire.spare.*`, `wire.add.s1` |
| What the spares cost: NICs in the guest, `systemd-analyze`, the gw VM's footprint (compare runs with `WIRE_SPARES=1` and `16`), the memory one spare takes when brought up | `wire.gw.cost`, `wire.gw.spare-up` |
| The fallback: the gw VM restarts (poweroff, the launcher starts it again on the same cables), every gateway again (`wire-add.sh again`); how long sandbox is cut off; no wire on another's gateway (the domain only wire b allows), the adopted spare too | `wire.restart`, `wire.restart.gvproxy`, `wire.restart.wan`, `wire.add.*`, `wire.restart.same-wires`, `wire.restart.spare` |

Knobs: `WIRE_SPARES` (4), `NESTED_PY` (`python:3.13-alpine`, pulled in sandbox through gw-a),
`WIRE_LISTEN` (300: seconds wire b is captured while the attacks run; longer attacks FAIL
`wire.*.cross`). The cost of the spares needs two runs: `WIRE_SPARES=1` and `WIRE_SPARES=16`
(`wire.gw.cost`, `gw.time.*`).
With `WAN=gvproxy` (the default) gvproxy v0.9.1 serves one vfkit (in the first Mac run it exited
3 s after the gw VM's vfkit, with a failed send to the old vfkit's socket), so the restart starts a new gvproxy on the same socket before the gw VM boots again
(`wire.restart.gvproxy`; the first one's log is `gvproxy-1.log`) and checks the gw VM's WAN after
it (`wire.restart.wan`). If `wire.restart` fails there, try `WAN=vznat`.

### Results in Docker (Linux, the real gateway image)

`bash test/wire-in-docker.sh`: privileged containers as the gw VM (gw-setup.sh, sekimore-gw
0.3.2-beta.15 per wire), sandbox and trusted (each holding a veth with the cable's MAC as eth0)
and a spare cable's far end. 2026-12-22, kernel 7.0, no egress from this Docker host's bridge
networks (the `works` rows then check ping and DNS to the gateway only):

| Attack from sandbox (root, or nested `--privileged`) | Guard counting (today) | Guard enforcing |
|---|---|---|
| Router advertisement | **EFFECT**: gw-a takes a default IPv6 route via sandbox and a SLAAC address (`lan0` `accept_ra=1`, IPv6 on) | no IPv6 on `lan0`, dropped |
| Spoofed source (trusted's 10.100.2.2, gw-b's, 172.31.1.1) | **EFFECT**: gw-a accepts and answers them (the replies do not reach wire b; where they go was not measured) | dropped at ingress |
| Another source MAC | **EFFECT**: answered | dropped |
| Web UI 8080 | **EFFECT**: open on 10.100.1.1 and on gw-a's WAN address 172.31.1.2; `/api/config` 375 KB, `/api/relay/tokens` 200 | dropped from `lan0` |
| ARP claims for the gateway's and trusted's addresses at other MACs | no effect (no entry is created for them) | dropped |
| ARP reply moving sandbox's own address to another MAC | the gateway's entry moves (sandbox cuts itself off: harmless) | dropped |
| DHCP server | no effect (no DHCP client on `lan0`) | dropped |
| IPv6 link-local to the gateway's ports | nothing listens on IPv6 (0.3.2-beta.15) | no IPv6 |
| Nested container behind sandbox's docker0, forged source | leaves sandbox un-NATed and reaches gw-a | dropped at gw-a |
| Frames for wire b (MACs, broadcast, IP) | none reach trusted's NIC or gw-b's `lan0` | same |
| Spare cable before adoption: RA, DHCPACK | the gw VM unchanged (the spare is down, IPv6 off) | |
| Spare adopted while the gw VM runs | `lan0` moved in under 1 s, allow list seeded about 12 s after the start; ping from the far end; Web UI bound to 127.0.0.1 (`SEKIMORE_WEB_HOST`) | |

Not shown in Docker (the Mac run does): Incus's NIC handling (`wire.nic.*`), vz's virtio-net
(does vz pass frames with a forged source MAC at all), the gw VM restart (a veth dies with its
namespace).

### Where the filter belongs

- **In the gw VM, on each gateway's `lan0`, put there by the gw VM before `lan0` is up**
  (`wire-guard.sh enforce`, from `gw-wire.sh`). One wire has one peer, so the rules are simple:
  one MAC, one IPv4 source (10.100.n.2), ARP only for that pair, no DHCP, no IPv6 (`disable_ipv6`,
  `accept_ra=0`, `rp_filter=1`), no 8080 from `lan0`. An nftables `netdev` ingress chain drops
  before the gateway's stack sees anything; an `inet` input chain closes 8080 on every local
  address. sekimore-gw uses iptables-legacy and never touches nftables, so the two do not meet.
  The gateway container cannot be the attacker; sandbox cannot reach these rules.
- **Not in the zone VM.** With `nictype=physical` the container's root owns the NIC: no bridge or
  veth in the zone VM to filter on. Moving to `nictype=bridged` with Incus's
  `security.mac_filtering` / `ipv4_filtering` would add a bridge per container (the zone VM is
  decided to bridge nothing) and puts the check in the VM sandbox is in; a zone VM taken over
  (the accepted residual risk) loses it. Not needed: the wire has no other host to protect.
- **Not in the host's cable relay** (today there is none: a socketpair). A userspace relay could
  check MACs outside both VMs, at the cost of a copy per frame; the gw VM's rules already hold.
- The spare NICs stay down with IPv6 off in the gw VM's own namespace until adopted, and a spare
  is adopted (moved, guarded) before the project's zone VM is attached to it.

### Proposals for sekimore-gw (not changed here)

1. **IPv6 on the LAN interface**: the gateway's rules are IPv4 only (iptables, no ip6tables
   policy), and `lan0` keeps the kernel's IPv6 defaults. Set `net.ipv6.conf.<lan>.disable_ipv6=1`
   (or `accept_ra=0` and an ip6tables `DROP` policy on INPUT and FORWARD) at start. Without it, a
   container on the LAN gives the gateway an IPv6 default route through itself; the gateway's own
   upstream connections (Squid, the relay) would then try IPv6 through that container whenever a
   name has an AAAA record. TLS keeps the content, not the metadata or the availability.
2. **Source check on the LAN**: accept from the LAN only `lan_subnets` sources (an iptables rule,
   or `rp_filter=1`): today a forged source is forwarded and answered.
3. **The Web UI on the LAN**: the INPUT rule for 8080 has no `-i`, so the UI is open on every
   address, the LAN included, and serves logs, the configuration and `/api/relay/tokens` without
   authentication. dev needs only `/api/proxy-env` and `/api/agent*` (sgw-agent setup). Split the
   listener: those two on the LAN, the dashboard on `SEKIMORE_WEB_HOST` (loopback or an operator
   interface; the variable exists). Until then sekimore-vm starts each gateway with
   `SEKIMORE_WEB_HOST=127.0.0.1` and blocks 8080 from `lan0`; the guest agent gives the
   containers the proxy environment and sgw-agent instead.

### Wires for new projects: spare NICs, hotplug, restart

- **vz cannot add a device to a running VM**: the configuration is fixed at start (vfkit has no
  hot-add either). **Open question:** each running `VZNetworkDevice` has an `attachment`
  property, and vz calls the delegate when an attachment disconnects (it is then nil). From
  memory, not checked (Apple's documentation does not load from this environment): the property
  is settable on a running VM since macOS 13, which would let a spare NIC take a new cable
  without a restart. vfkit does not expose it (a patch on its REST API, as for the balloon and
  save, would). With today's socketpair cables it is not needed: the launcher holds the spare's
  far end and can hand it to a new zone VM.
- **Spare NICs** work with today's socketpair cables because the zone's end can be any socket the
  launcher holds: a spare is a cable whose far end waits for a project. `wire.spare.*` shows the
  adoption without a restart; `wire.gw.cost` what N spares cost (the down ones hold no receive
  buffers). The number is fixed per gw VM start; when they run out, the fallback is the restart.
- **The restart** (`wire.restart`): every project's network is down for the gw VM's boot plus
  the gateways' start (open TCP connections break; the zone VMs keep running and their NICs come
  back on the same cables).
- Recommendation: start the gw VM with spares (a handful above the projects the person has), add
  more at the next restart that happens anyway, and look at the attachment swap (macOS) as the
  way to avoid even that.

## CABLE=vsock: the wires over vsock and a relay (Issues #43, #59)

vz allows 4 network devices per VM (Issue #43), so the product carries the wires over vsock on
macOS too, as spike/win-cable does on Windows. This mode is WIRE=1 with that cable, measured
against the socketpair NICs on the same Mac.

```
WIRE=1 ./run.sh                # socketpair NICs (the default): the baseline, cable.tsv in its results
CABLE=vsock WIRE=1 ./run.sh    # the wires over vsock; cable.compare reads the baseline above
```

```
 gw VM (WAN NIC only)                        the Mac                                zone VM (no NIC)
 gw-a lan0 = TAP wire-a                                                    sandbox eth0 = TAP wire-a
   sekivm-cable fwd --vsock 2:1024--> vfkit --> run/cable-gw-a.sock --+
                                                                      | sekivm-cable relay (wire a)
   sekivm-cable fwd <------------------ vfkit <-- run/cable-zone-a.sock+  <--vsock 2:1024-- fwd
 (wire b the same on port 1026, its own relay)
```

- **The guest side** (`guest/cable/cable-up.sh`, before `gw-setup.sh` / `zone-setup.sh`):
  installs spike/win-cable's `sekivm-cable` (linux/arm64) from the seed ISO, and runs one
  forwarder per wire (`sekivm-fwd@wire-<x>`, enabled, so it is back after a restart). Each makes a TAP
  `wire-<x>` with the wire's MAC, so the setup scripts find it by MAC as they found the NIC. The
  zone VM bootstraps over wire a: its TAP gets 10.100.1.2/24, the default route and the resolver
  (no netplan for a TAP).
- **vfkit**: one virtio-vsock device per VM, a port per wire, in vfkit's default `listen` mode
  (no `connect`): the guest connects to CID 2 on the port, and vfkit dials the socket for each
  connection (v0.6.4, `pkg/vf/vsock.go`; GITSYNC=1's NFS relay used the same direction).
  Frames are 4-byte big-endian length-prefixed, as on Windows.
- **The relay** (one `sekivm-cable relay` per wire, started by run.sh before the VMs, stopped
  with them) listens on both VMs' sockets and copies frames 1:1. It checks every length and
  closes a side that sends a bad one. run.sh builds `sekivm-cable` for darwin/arm64 and
  linux/arm64 from `../win-cable` with Go 1.25.6+ (on PATH, else downloaded into the work dir
  as MEM=1 does). `CABLE_HOST_BIN` and `CABLE_GUEST_BIN` name prebuilt ones instead.
- **vfkit accepts first**: vfkit accepts the guest's vsock connect, then dials the relay. With
  no relay it closes the stream at once. The forwarder treats a stream that ends within 1 s as
  a failed dial and backs off (100 ms doubling to 1 s), so it does not spin while the relay is down.
- **vfkit closes late**: when the relay goes away, vfkit closes the guest's stream only once a
  write from the guest fails (tcpproxy waits for both directions; a vz vsock connection has no
  half-close). So the forwarder sends a keepalive when its stream has been quiet for 1 s, and
  drops a stream that carried nothing for 3 s (the relay sends a keepalive every second). Without
  that, the gw VM's idle forwarder kept a dead stream for minutes after a relay restart (run
  52541984243).
- WIRE=1's rows run as before. The spare NICs do not exist here (`wire.spare` INFO; a new wire
  would be a new vsock port and relay). The gw VM restart restarts its vfkit with the same vsock
  ports.

The cable rows (cable.sh) run in both modes, first in step 6, before the attacks:

| Question | Rows in summary.md |
|---|---|
| Each forwarder up: TAP with the wire's MAC, stream to the relay (CABLE=vsock) | `gw.cable.a`, `gw.cable.b`, `zone.cable.a`, `zone.cable.b` |
| Both ends on each relay (CABLE=vsock) | `relay.start`, `relay.a.link`, `relay.b.link` |
| CPU of each VM's vfkit and VirtualMachine process and of the relays, 60 s idle, and the frames over the relays meanwhile | `idle.cpu` |
| Latency: 200 pings, 50 ms apart, from sandbox to gw-a and from trusted to gw-b (p50, p99) | `cable.ping.a`, `cable.ping.b` |
| Throughput: iperf3 from sandbox to gw-a's `lan0` (up, down, 4 streams) and from trusted to gw-b, with the host processes' CPU | `cable.tcp.a.up`, `cable.tcp.a.down`, `cable.tcp.a.up4`, `cable.tcp.b.up` |
| No frame of a bad length on any relay (CABLE=vsock) | `relay.bad-frames` |
| The product's failure mode: the relay of wire a killed (KILL), no ping while it is down, started again; sandbox reaches gw-a again within `CABLE_RESTART_MAX` (10) s, its NIC still the TAP (CABLE=vsock). On FAIL, each forwarder's state and log, and the relay's log | `relay.restart` |
| Each side after the restart: when its forwarder saw the stream end (after the kill) and when it was on the new relay (after it started), within `CABLE_RECONNECT_MAX` (3) s; from the relay's `a_connected_ms` / `b_connected_ms` and the forwarder's `last_down_ms` (CABLE=vsock) | `relay.restart.reconnect` |
| The same numbers against the newest socketpair run from this Mac (`CABLE_COMPARE=<results dir>` names one) | `cable.compare` |
| Wire a at each MTU of `CABLE_MTUS` (Issue #67; set at run time on sandbox's `eth0` and gw-a's `lan0`, back at `CABLE_MTU` after): a ping with DF of a full frame each way; iperf3 up and down, and up at `CABLE_RATE` (500M), each with the host processes' CPU, total and per Gbit/s; HTTPS through gw-a and the MSS / PMTU sandbox's kernel has for it; large UDP through gw-a (WAN 1500): a DNS answer over 1500 bytes from its resolver, 8000-byte datagrams to the allowed domain's UDP 443 with and without DF (gw-a's "fragmentation needed" and fragment counters, the path MTU sandbox learns), a QUIC GET if curl has HTTP/3; gw-a's MSS and proxy rules (CABLE=vsock) | `cable.mtu.gw-rules`, `cable.mtu.<n>.frame`, `cable.mtu.<n>.tcp.up`, `cable.mtu.<n>.tcp.down`, `cable.mtu.<n>.cpu500`, `cable.mtu.<n>.gw`, `cable.mtu.<n>.udp`, `cable.mtu.table` |

Knobs: `CABLE_IDLE` (60 s), `CABLE_DUR` (10 s per iperf3 run), `CABLE_PINGS` (200),
`CABLE_RESTART_MAX` (10 s), `CABLE_RECONNECT_MAX` (3 s), `CABLE_MTU` (65520, the wires' MTU at boot,
1280 to 65521), `CABLE_MTUS` (empty: no sweep; e.g. `1500 9000 16384 65520`), `CABLE_RATE` (500M).
The workflow's `wire_mtu` and `mtu_sweep` inputs set `CABLE_MTU` and `CABLE_MTUS`.

If wire a is still down after `relay.restart`, the wire a rows that follow (`wire.nested.pull`,
`wire.open.*`, `wire.guarded.*`) are one INFO row each, "skipped: wire a down after
relay.restart", instead of failures that only repeat it. The gw VM restart after them brings the
wire back.

Only the Mac run shows:

- whether the guest's connect reaches the relay through vfkit, and what the forwarder sees while
  the relay is down (the accept-then-close above is read from vfkit's source)
- whether a NIC-less zone VM boots in time (`systemd-networkd-wait-online` may wait for a link
  that never comes; `zone.boot` shows the time)
- Incus taking the TAP as a container's NIC under vz, and the gateways taking theirs
- throughput, latency and CPU through vfkit's vsock proxy, next to the socketpair NICs

## Files

| File | Role |
|---|---|
| `run.sh` | the whole run on the Mac (bash 3.2) |
| `kit.py` | topology (MACs, wires, allow list), seeds, disk growth, gvproxy's config, the vfkit launcher |
| `guest/gw-setup.sh` | gw VM: modules, docker, one gateway per wire, cable NIC → `lan0` |
| `guest/gw-wire.sh` | gw VM: one wire's gateway (create or start again, NIC → `lan0`, the guard); sourced by gw-setup.sh and `guest/wire/wire-add.sh` |
| `guest/gw-iperf.sh` | gw VM: iperf3 server in a gateway's netns and its temporary ACCEPT rule |
| `guest/net-download.sh` | gw / app VM: one timed download from the VM, dev or a nested container |
| `guest/app-setup.sh` | app VM: vsock forwarders, apt via the gateway, wiring test, dev, clone, compose |
| `guest/dev/` | the dev image: Debian + docker.io + docker-compose + git + openssh-server; the compose project |
| `share.sh` | SHARE=1, on the Mac: forwarders, mounts, checks, timings, unmount (sourced by run.sh) |
| `share.py` | SHARE=1, on the Mac: the forwarder, an RPC probe, the checks on a mount |
| `sync.sh` | SYNC=1, on the Mac: runs `sync_check.py` and turns its lines into rows (sourced by run.sh) |
| `folders.py` | SYNC=1, on the Mac: the host process (folder pairs, drivers, the sync driver) |
| `sync_check.py` | SYNC=1: the checks, on the Mac and in `test/sync-in-docker.sh` |
| `guest/sync/` | SYNC=1, in app-a: `sync.py` (tree, protocol, agent; also imported on the host), `sync-setup.sh` (git, clone, fixtures, G15, the agent unit), `evil.py` (a hostile agent), `g15-guest.py` (a hostile sandbox against the agent) |
| `guest/share/` | SHARE=1, in app-a: `share-setup.sh` (apt, server, fixtures, clone, in-VM timings), `share-server.sh` (nfsd + workfs + socat), `workfs.c`, `hostile.sh`, `bench.py` (also run on the Mac) |
| `gitsync.sh` | GITSYNC=1, on the Mac: copies the fixture, runs `gitsync_check.py` per variant, turns its lines into rows (sourced by run.sh) |
| `gitsync_check.py` | GITSYNC=1: the trials, on the Mac and in `test/gitsync-in-docker.sh` |
| `gitshare.sh` | GITSYNC=1, on the Mac: the shared-copy candidates (virtio-fs, VM-to-VM NFS), relays, rows (sourced by run.sh) |
| `gitnfs_check.py` | the Docker stand-in for `gitshare.sh` (`test/gitnfs-in-docker.sh`): NFS levers, hybrid, bare repository |
| `guest/sync/gitshare-*` | GITSYNC=1, in app-a and app-b: `gitshare-setup.sh` (nfsd, relays, the fsmonitor hook), `gitshare-bench.py` (the timings, the watcher, the checks; also in Docker) |
| `guest/sync/gitsync-*` | GITSYNC=1, in app-a and app-b: `gitsync-setup.sh` (apt, virtio-fs, the fixture), `gitsync-fixture.sh` (the workspace), `gitsync-inspect.py` (what git says about every repository) |
| `names.sh` | NAMES=1, on the Mac: the proxy, the checks, the browser steps (sourced by run.sh) |
| `names.py` | NAMES=1, on the Mac: the proxy (127.0.0.1 only), the checks, the audit of its sockets |
| `guest/names/` | NAMES=1, in each app VM: `names-agent.py` (the watcher and the vsock door), `names-setup.sh` (the services, detection times), `tiny-http.pl`, `web.conf` + `set.html` (the cookie test) |
| `mem.sh` | MEM=1, on the Mac: the balloon vfkit build, the phases, the rows (sourced by run.sh) |
| `mem.py` | MEM=1, on the Mac: samples RSS and footprint of each VM's VirtualMachine process; the rows' numbers |
| `vfkit-balloon.patch` | MEM=1: `GET` / `POST /vm/balloon` for vfkit v0.6.4 |
| `guest/mem-guest.sh` | MEM=1, in the app VMs: balloon features, memory state, cache load, drop_caches, zram |
| `suspend.sh` | SUSPEND=1, on the Mac: the patched vfkit's build, runs `suspend_check.py` and turns its lines into rows (sourced by run.sh) |
| `suspend_check.py` | SUSPEND=1, on the Mac: setup, then each cycle: save, measure, host changes, restore, checks |
| `vfkit-suspend.patch` | SUSPEND=1: `POST /vm/save`, `--restore-from`, `--machine-id` for vfkit v0.6.4 |
| `vfkit-diskcache.patch` | DISK_CACHE=1: `cache=` and `sync=` on vfkit v0.6.4's disk devices |
| `human.sh` | HUMAN=1, on the Mac: runs `human_check.py` and turns its lines into rows (sourced by run.sh) |
| `human.py` | HUMAN=1, on the Mac: fetch, approve, build, deploy; the store |
| `defcheck.py`, `human-rules.json` | HUMAN=1: the rules of step 2 and their allow lists |
| `human-summary-stub.sh` | HUMAN=1: the LLM summary's interface, a stub |
| `human_check.py` | HUMAN=1: the scenario (v1, v2, TOCTOU, refused changes), on the Mac and in `test/human-in-docker.sh` |
| `image.sh` | IMAGE=1, on the Mac: setup, the boots, the rows (sourced by run.sh) |
| `image.py` | IMAGE=1: lock, download and check, the initrds (cpio), the builder VM, the cache, config disks |
| `image/` | IMAGE=1: `pins.json` and `lock.json` (the inputs), `lock.sh`, `init` (both initrds), `build.sh` and `customize.sh` (in the builder VM) |
| `guest/image/` | IMAGE=1, in the image: the config and role services, the guest agent, vsock 22 |
| `onevm.sh` | ONEVM=1, on the Mac: seeds, Remote-SSH, the bench one container at a time, memory (sourced by run.sh) |
| `onevm.py` | ONEVM=1, on the Mac: the bench and memory rows |
| `disk.sh` | DISK=1, on the Mac: the data disks, each guest step bounded, the files' allocation, the grow, restart and suspend (sourced by run.sh) |
| `disk.py` | DISK=1: a file's allocation once settled, grow, POST /vm/save, the TRIM rows |
| `guest/disk/disk-check.sh` | DISK=1, in the zone VM: one step per call (info, prep, base/fill/free/trim, size, rescan, caps, overflow, grow-live, grow-fs, poweroff) |
| `guest/onevm/` | ONEVM=1, in the zone and solo VMs: `zone-setup.sh` (Incus, the image, the containers, their NICs), `zone-lib.sh` (into the containers), `zone-check.sh` (the checks across them), `git-fixture.sh` / `git-stress.sh` / `git-state.sh`, `bench.sh` |
| `wire.sh` | WIRE=1, on the Mac: the hooks into the VMs, the NIC identity, the spare, the cost, the gw VM restart (sourced by run.sh) |
| `wire-check.sh` | WIRE=1: the attacks and their rows, on the Mac and in `test/wire-in-docker.sh` |
| `cable.sh` | WIRE=1's cable rows in both modes; CABLE=vsock: sekivm-cable's build, the relays, their rows (sourced by run.sh) |
| `guest/cable/cable-up.sh` | CABLE=vsock, in both VMs: sekivm-cable from the seed ISO, a forwarder and TAP per wire, the zone VM's bootstrap |
| `guest/wire/` | WIRE=1: `wire-attack.py` (forged frames, captures, port probes; also the launcher's probes), `wire-guard.sh` (the nftables guard on a gateway's `lan0`), `wire-add.sh` (adopt a spare, every wire again after a restart), `gwns.sh` |
| `test/` | Linux checks that need no Mac (below); `vfkit-tap.py` stands in for vfkit's side of gvproxy's socket |

## Checked on Linux (no vz here)

```
bash test/dry-run.sh                                   # run.sh end to end with a fake vfkit (CABLE=vsock: the real relay, built in docker)
uv run -q --with pyyaml python test/check_seed.py      # seeds parse, embedded files intact (MEM=1 in front: the MEM=1 seeds)
bash test/gw-setup-in-docker.sh                        # gw-setup.sh in a container stand-in
bash test/dev-in-docker.sh                             # dev: app-setup.sh's clone + compose block
bash test/share-in-docker.sh                           # SHARE=1: the VM side and the forwarder, Linux client
bash test/gvproxy-in-docker.sh                         # the WAN: gvproxy for Linux, a TAP in place of the gw VM
bash test/sync-in-docker.sh                            # SYNC=1: a container as the VM, folders.py here
bash test/g15-in-docker.sh                             # G15: a hostile sandbox against the jailed agent (root: without the jail)
bash test/g15-incus-qemu.sh                            # G15 on arm64 and Debian's kernel, Incus's mknod, in a QEMU VM (~15 min)
bash test/gitsync-in-docker.sh                         # GITSYNC=1: two containers as the VMs, the relay here
bash test/gitnfs-in-docker.sh                          # GITSYNC=1 shared copy: NFS levers, hybrid, bare repository
bash test/names-proxy.sh                               # NAMES=1: names.py proxy against stand-in agents (one hostile)
bash test/names-in-docker.sh                           # NAMES=1: the real agent, dev (DinD) and the proxy in containers
bash test/mem-guest-in-docker.sh                       # MEM=1: mem-guest.sh as root in a container
bash test/human-in-docker.sh                           # HUMAN=1: the checker's fixtures, the approval, three containers as the VMs
bash test/wire-in-docker.sh                            # WIRE=1: the attacks against the real gateway image, the guard, a spare adopted
python3 test/wire_test.py                              # WIRE=1: the frames, the topology, the launcher's probe; CABLE=vsock's topology and seeds
bash test/cable-up-in-docker.sh                        # CABLE=vsock: cable-up.sh with kit.py's seed, the real forwarders and relays
CABLE=vsock uv run -q --with pyyaml python test/check_seed.py   # CABLE=vsock: the seeds parse, cable-up.sh first, no NIC in the zone VM
python3 test/image_test.py                             # IMAGE=1: image.py against fake debs, mirror and registry
bash test/image-in-docker.sh                           # IMAGE=1: the real inputs, build.sh in a container, both VMs under QEMU
python3 test/onevm_test.py                             # ONEVM=1: onevm.py's rows, kit.py's topology
bash test/onevm-in-docker.sh                           # ONEVM=1: zone-check.sh against privileged stand-ins (no Incus)
bash test/onevm-incus-qemu.sh                          # ONEVM=1: the vsock seccomp rule on real Incus 6.0.4, in a QEMU VM (~10 min)
python3.9 test/suspend_test.py                         # SUSPEND=1: sync across a suspend, a lost answer, the guest agent's clock
python3 test/disk_test.py                              # DISK=1: disk.py's rows and measurements
bash test/disk-incus-qemu.sh                           # DISK=1: disk-check.sh on real Incus with btrfs in QEMU, discards passed (~40 min)
```

`names-in-docker.sh` runs `names-setup.sh` for real in a privileged container with the host's pid and
network namespaces (as the VM's root), with the real dev image beside it (nginx:alpine loaded), and
`names.py` in a third container that reaches it only through a unix socket: the nested `docker run -p`
shows up as docker-proxy in dev's namespace (tcp and tcp6) within one poll, a process on 127.0.0.1 and
one on ::1 in dev are reached through `setns`, a VM-only listener is refused, a listener that goes away
gives `gone` and a 502, 16 requests at once pass, the hostile agent gets 502s only, and the audit shows
only the three sockets. `dry-run.sh` runs `NAMES=1 SPIKE_WIRES="a b"` with `test/fake-names-agent.py`
on each app VM's vsock socket.

`sync-in-docker.sh` runs `sync_check.py` (the Mac's checks) with a container as the VM: the real
agent in it as uid 1000 behind `docker exec -i` instead of vsock, its root making the hostile
fixtures (links, a device node, a FIFO, a socket, setuid), a 5,000-file tree with `.git` and
`node_modules` instead of git/git, `docker pause` instead of stopping vfkit, and the host side
under Python 3.9. `dry-run.sh` also runs `SYNC=1 SPIKE_WIRES=a`, the stand-in vfkit serving the
real agent on app-a's vsock 7000 socket.

```
```

`gvproxy-in-docker.sh` runs gvproxy v0.9.1 for Linux with `kit.py`'s config and a TAP device in a
network namespace, connected the way vfkit connects (its own unixgram socket, `VFKT` first):
the lease is 192.168.127.2 / router and DNS 192.168.127.1, deb.debian.org resolves and answers
over https, both positive controls connect, the API answers 401 and opens nothing, and the host's
127.0.0.1 is not reached via 192.168.127.254, nor by raw SYN frames (`test/raw-syn.py`, as a hostile
guest root could send) to 127.0.0.1, 0.0.0.0 or .254; a raw SYN to the host's own address gets its
SYN-ACK. With gvproxy's defaults (no config) the same guest reaches the host's 127.0.0.1 via .254
and opens a listener on the host through the API: the controls for those rows.

`dry-run.sh` runs with a stand-in gvproxy (it checks the config and logs what vfkit sends) and
once with `WAN=vznat`. It also runs `SHARE=1 SPIKE_WIRES=a` with a stand-in `mount_nfs` (a refused
`resvport`, a refused `nosymfollow`, a busy `umount`, an `ls` that hangs after the VM stops).
`share-in-docker.sh` runs the real `share-setup.sh` in one privileged container (nfsd + workfs,
unix sockets instead of vsock, a local 5,000-file repository instead of git/git) and, in another,
the forwarder as uid 501 and Linux's NFS client over v4 and v3: 58 checks, among them every link
hidden on the guarded export and followed to the canary on the plain one, `O_CREAT` refused
over a hidden FIFO, device node and link, no stale handle after `drop_caches`, uid 0 cut off in enforce mode, and a soft mount failing in seconds and unmounting
once the server is gone, over v4.0 and v3.

`gw-setup-in-docker.sh` runs the real `gw-setup.sh` (except `modprobe`, which a container
cannot do, and the vsock listener: `gw.vsock.listen` FAILs there, no systemd) with three wires and gets 20 PASS per host target (12, plus 4 for the two other
apps and 4 for the two other gateways), `deb.debian.org` over https and
http through the gateway, a download through gw-a, and iperf3 both ways over the cable with
`gw-iperf.sh` (a listening server is unreachable without the rule; 5201 is closed after `stop`). `dev-in-docker.sh` builds dev,
loads the host's alpine and nginx:alpine into it, runs the clone + compose block of
`app-setup.sh` (cloning straight from GitHub) and checks the compose network is in 172.29.0.0/16. The module names were checked against the 6.12.117 `cloud-arm64` package; the
image ships 6.12.122.

Only the Mac run can tell:

- that the downloaded `gvproxy-darwin` runs (curl sets no quarantine flag), vfkit's
  `unixSocketPath` with it, and the gw VM's WAN with a VPN up and without: DNS through gvproxy
  (the Mac's resolver, split DNS of the VPN), flows over the VPN's routes, the default route's
  address on a VPN interface; throughput against vz NAT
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

Only the Mac run can tell, for NAMES=1: Python's `AF_VSOCK` listener behind vfkit's `connect` socket
with many connections at once; detection times in a VM; Safari and Chrome on `*.localhost` and on
the cookies (by hand); `names-setup.sh` under systemd (`systemd-run` units; the docker test has no
systemd); the shape of `lsof -nP -a -p <pid> -iTCP -sTCP:LISTEN` (from memory), the
`open -na "Google Chrome" --args ...` line (from memory), that a browser sends `ws://` to a PAC
proxy as CONNECT (from memory) and whether macOS's curl resolves `*.localhost` itself
(`names.curl-resolve.*`, INFO). The nested `docker run -p` shows as a listener because dev's
dockerd uses its userland proxy (the default): without it there would be only NAT rules to see.

Only the Mac run can tell, for SYNC=1: whether macOS's python3 has `dir_fd` for every call
(`sync.platform.dir-fd`), APFS with case-insensitive and normalization-insensitive names (does it
list an NFD name as stored: `sync.names.nfd-only`; a case collision can only be seen by name, as
here), the agent on vsock (Python's `AF_VSOCK` in the guest) through vfkit's socket, whether
`kill -STOP` of vfkit stalls that link (from memory), timings over vsock (initial sync of git/git,
latency both ways, 2,000 files, 512 MiB each way), and the idle CPU and RSS of `folders.py` on
macOS. Whether FSEvents through `ctypes` starts and wakes the host (`sync.watch` says `fsevents`;
`sync.latency.host-to-vm*` near `--quiet`, not `--poll`): its function signatures are from memory
and nothing here runs it. The git/git clone needs the gateway, as in SHARE=1.

`dry-run.sh` runs `SUSPEND=1` with the suspend patch applied to a stand-in source tree and built
with `shims/go`. The stand-in vfkit serves `POST /vm/save`: it writes a state file, stops the
real guest agent (SIGSTOP), removes its vsock socket and exits. The launcher restores it on the
same cable end, and `--restore-from` continues the same guest agent. `test/fake-vm-exec.sh` stands
in for ssh: it fails while app-a is down and ends a session when app-a goes. Two cycles pass with
every row. `suspend_test.py` runs the real guest agent behind a proxy that goes away as vfkit's
socket does:
- a 24 MiB put cut by the suspend, host edits made meanwhile, and two suspends in a row: all
  arrive once, with no conflict copies or temp files;
- a put whose answer is lost: no conflict copy (it failed before folders.py's fix);
- the guest clock an hour behind or ahead;
- the guest agent with `CLOCK_MONOTONIC` jumping or standing still.

Only the Mac run can tell, for SUSPEND=1:
- whether the patched vfkit compiles (not compiled here: no Go and no macOS SDK). It applies to
  the v0.6.4 tarball (`patch --dry-run`), and the Go calls are the ones in vz v3.7.1's source.
- which devices `ValidateSaveRestoreSupport` refuses;
- whether the restore takes the identifier, the store and the fd NIC;
- whether the VirtualMachine process exits after the stop;
- the state file's size, the times, and what the guest clock and its RTC show after a resume;
- whether vz's vsock and the file-handle NIC come back;
- whether docker and nested containers mind.

Only the Mac run can tell, for MEM=1: whether the patched vfkit builds (Go, cgo with the command
line tools, the module downloads) and runs signed ad hoc; whether vz's initial target equals the
VM's memory (the stand-in assumes it); which balloon features vz negotiates and whether the cloud
kernel has `PAGE_REPORTING` and `zram`; whether inflating gives macOS the pages back and how fast;
whether vz takes a target equal to the VM's memory (`restore`) without complaint; whether `footprint` reads another process of the same user each time (the #7 run's rows say
`Footprint: N MB`; the rest of its output is from memory); and that each VM starts exactly one new
VirtualMachine process. `dry-run.sh` runs `MEM=1` with a stand-in source tree, `go` and
`codesign`, the stand-in vfkit serving `/vm/balloon`, and `mem-guest-in-docker.sh` runs the guest
helper in a privileged `debian:trixie` container (its zram falls back, and that fails there too:
no `modprobe`, no swap on overlayfs).
