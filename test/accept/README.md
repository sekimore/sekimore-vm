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
   - The disks are reused; `-Reprovision` redoes them. In `accept-gw` a finished zone disk whose recipe has changed is redone only with it: without, the script refuses (Issue #148). `-RedoChanged`, for the runner only, redoes it too. Another reason to redo them: a `-WireMtu` (the wires' MTU, 65520 by default, Issue #67) other than the one the disk was provisioned with.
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
| `console.bound` | (slice 2 too) the zone VM writes on its console without end: its files in `log\` stay under 5 MiB together, the VM answers, the start of its boot stays, and a line it writes afterwards is on the disk within a second; the CPU that reading costs the PC |
| `down.left` | (slice 2 too) the moment `down` returns, none of the VMs' processes is there any more: openvmm and the worker of each VM, which holds its memory and disk |
| `down.clean` | after `down` there are no openvmm or daemon processes (the relays run in the daemon), no sockets, and the disks are kept; a second `up` works |
| `daemon.crash` | killing the daemon takes openvmm and its workers with it (and the relays, its threads); the next `up` boots from the disks |
| `vms.approved`, `vms.slots`, `vms.start-named`, `vms.two-at-once`, `vms.stop-one`, `vms.too-big`, `vms.down-named`, `vms.slots-most`, `vms.rules-back` | (Issue #101; `accept-gw.sh`, `lib.sh`, after `approve.sh`) approve.sh's version is approved again, as the gateway takes tenants over its API only when managed, and the image's own rules are back at the end; the gw VM's vfkit has the vsock ports of 4 slots; `up accept-n1` starts a named zone VM from the zone image (`<disks>/image/zone`, placed by the kit) while the gw and the default zone VM keep running, its containers run with wires 3 and 4; a second one gets wires 5 and 6; each container pings its own gateway, not the other zone VM's addresses, and marked frames from one are seen on its own wire at the gw VM (the control) and on none of the other's; `down accept-n1` leaves the other's ping and the default sandbox's https without a gap, and a running one is neither renamed nor destroyed; `up` of one larger than what is free is refused with the numbers and nothing stops; `down` of the last named one leaves the gw VM running for the default one; `vms.slots-most` (INFO) restarts the gw VM with `vm.zones.max 31` (62 vsock ports) and tells whether this Mac's VMM takes them, then with 4 again |
| `vms.ls`, `vms.create`, `vms.rename`, `vms.destroy`, `vms.default-kept` | (Issue #101; in `accept.sh` and in slice 2's `accept-gw.sh` and `accept-gw.ps1` too, `lib.sh` and `lib.ps1`) while both VMs run: `ls` lists the default zone VM `zone` as running; `create accept-a --memory 4G --cpus 1` records a zone VM that `ls` shows stopped with those sizes and no disk yet, and a second `create accept-a`, `create gw` and `create Bad_Name` are refused; `rename accept-a accept-b` keeps its disk and sizes, `rename accept-b zone` and `rename zone accept-c` are refused; `destroy accept-a` without a terminal deletes nothing, with `--yes` it goes, a second one and `destroy zone` are refused; afterwards both VMs still run with their control channel and both wires are linked On Windows, `vms.start-named`: `up accept-a` is refused as not yet on this system, and `ls` still has zone running and accept-a stopped. |

## Slice 2: the gw VM image with sekimore-gw, the zone VM image with Incus (Issues #62, #78)

```
powershell -ExecutionPolicy Bypass -File test\accept\accept-gw.ps1
```

Which images (Issue #240), on both systems (`-Images` here, `--images` in `accept-gw.sh`):

| Value | Images |
|---|---|
| `fetched` (default) | those that `third_party/vm-images/pin.json` pins, taken by `sekimore-vm fetch`; the kit's `gateway.yml` goes into the gw VM after `up`. Built here instead, and `images.way` says why, while the pin has none for this system or when the image inputs (`image/`, the guest agent, sync, cable, the sekimore-gw pin, ...) differ from the commit the images were made from: a change to them is tested with its own images |
| `built` | built here, as below |


Same prerequisites as slice 1. Its own disks (`vm-gw\` in the work folder), so slice 1's stay.

- The gw VM: Debian 13 genericcloud, the guest provisioning of slice 1, then `image\gw\provision.sh` in the same boot. It builds the sekimore-gw `.deb` from `third_party\sekimore-gw\pin.json` with Debian's cargo, installs it and `gateway.yml` (`sekimore-vm gw-config`: one tenant per wire, found by MAC), and removes the toolchain. At boot each wire's TAP is created down; the gateway moves it into its tenant's namespace, and the wire's forwarder attaches to it there. No Docker.
- How the gw VM boots (`crates/vmm/src/boot.rs`, `image\gw\boot.sh`): OpenVMM loads the image's kernel and initrd itself, without UEFI and GRUB. The host takes both files once, at the end of the provisioning, to `vm-gw\gw\boot\`, with their sha256 in `boot.json`; it checks them at every start and never reads them from the VM again.
  - Without `boot.json` the VM boots with UEFI (the zone VM does). `sekimore-vm status -v` says which.
  - A file that is missing or differs: the VM does not start. `restart` finds it before it stops the running VM.
  - The kernel changes with the image: its packages are held in the VM, and the disk, kernel and initrd are made together. For a newer kernel, build the image again (`-Reprovision`): `boot.sh` installs Debian's current one, security fixes included, whatever the cached base image has, and fails when it cannot get it.
  - A disk without that kernel's modules: the initrd says so on the console and powers off, and `restart` fails with the kernel's name.
- The zone VM: the guest provisioning of slice 1, then `image\zone\provision.sh`: Incus with two unprivileged containers, sandbox (wire a) and trusted (wire b), each with its own uid range, dockerd, limits and disk space, `/work` shared by both, no AF_VSOCK (AppArmor and seccomp). A container whose init would not be under its own AppArmor profile and a seccomp filter does not start: the hook that makes its wire refuses (the reason: `journalctl -t sekivm-wire`). A second check judges the init that runs, and stops the container. A probe runs in the container (`guest\zone.sh`).
- The zone VM's image holds Incus's seccomp policy as it was when the image was made (`raw.seccomp` replaces Incus's own). Make the image again (`-Reprovision`) when Incus is upgraded.
- The wires in the zone VM: eth0 is a TAP that the container's start hook makes inside its network namespace, with address and route; it is never in the VM's own. Its forwarder attaches to it there. What a restart does to it:

  | What restarts | eth0 | The forwarder |
  |---|---|---|
  | the gw VM | stays | the same process, still connected: the relay on the host keeps its side |
  | the forwarder | stays, with its address and routes | a new process attaches to it again |
  | the container, or the zone VM | ends; a new one at the start: nothing the container's root did to the old one is left | started again, on the new one |
  | the container's root deletes eth0 | gone until the container's next start: only that container is cut off | waits |

- After a restart of incusd, `incus exec` into a container can fail ("Failed to retrieve PID of executing child process"): when the container made a call that Incus answers for it (`mknod`, `setxattr`) while incusd was away, LXC has no connection to incusd until its next such call. The container and its wire go on. It ends by itself, or with a restart of the container.
- The zone VM's disk (20 GB): each part is a loop file with a size of its own, and all of them full still leave the VM its reserve (`disk-room.sh` in the VM prints it; provisioning fails when it does not fit).

  | Part | Size | Bounds |
  |---|---|---|
  | sandbox's btrfs pool, trusted's btrfs pool | 4 GiB each, 256 MiB of it kept back | a container's root (quota 3 GiB) with the image, and the subvolumes it makes, which the quota does not count |
  | `/work` (ext4, `nosuid,nodev`) | 4 GiB | what the two containers share: one can fill it for both, the other can delete |
  | the VM | the rest, at least 2 GiB | Incus, logs, the guest agent |

  `/usr/local/lib/sekivm/work-grow.sh <MiB>` in the VM makes `/work` larger while the containers run, as far as the reserve allows. It cannot shrink. The rows grow it, then set it back with both containers stopped, so a run leaves the disk no larger.
- A container that filled its root (3 GiB) or its own pool mostly does not start again: Incus writes there at each start. From the VM:

  ```
  /usr/local/lib/sekivm/pool-spare.sh sandbox open    # lends it the 256 MiB kept back, for the pool and the root
  incus start sandbox                                 # then delete files in it
  /usr/local/lib/sekivm/pool-spare.sh sandbox close   # takes them back; fails while they are needed, and says how much to delete
  ```

  If it filled those as well, the last resort is a larger pool, as far as the VM's disk allows. A pool does not shrink again:

  ```
  incus stop -f sandbox
  /usr/local/lib/sekivm/disk-room.sh 1024             # is there room for 1 GiB more?
  incus storage set sandbox size=5120MiB
  incus config device set sandbox root size=4GiB      # when it is the root that is full
  incus start sandbox                                 # then delete files in it
  /usr/local/lib/sekivm/pool-spare.sh sandbox close
  ```

  `incus storage set <pool> size=` always hands the container the whole pool, the part kept back too: run `close` after it, whatever it was for.
- The two provisioning boots run together, each with half the host's CPUs (8 at most), and take 1 to 2 minutes, more when Debian's mirrors are slow. When one fails, the other is stopped at once and reported as stopped, not finished; a disk already finished is kept. Nothing is kept between builds: the packages come from Debian and sekimore-gw is built from source each time (Issue #86 has the numbers).
- A container can be replaced from any Incus image in the zone VM. `/work`, `/home` and `/var/lib/docker` stay; the rest of its root does not. In the zone VM:

  ```
  /usr/local/lib/sekivm/ct-make.sh sandbox <image>    # makes the new one; the one in use works on
  incus stop sandbox
  /usr/local/lib/sekivm/ct-start.sh sandbox           # takes it; if it does not start, the one before runs again (exit 3)
  ```

  A boot of the zone VM takes it too; `incus start` and `incus restart` do not.
- `sandbox` can be made from a Dockerfile, built in its own dockerd: what the file runs has the wire, the rules and the limits of `sandbox`. In the zone VM:

  ```
  /usr/local/lib/sekivm/ct-build.sh sandbox VERSION=3 < Dockerfile    # VERSION=3: a build argument
  /usr/local/lib/sekivm/ct-build.sh --cancel sandbox
  ```

  - A good build is taken like any other new container, with the image's ENV and USER. A failed one names the step; the container in use stays. The log is in `/var/lib/sekivm/build/sandbox/log`.
  - Nothing is sent along with the Dockerfile, so COPY and ADD of local files fail. ENTRYPOINT and CMD do not run.
  - It ends after an hour, or when less than 512 MiB are free in the pool. An image is in the pool up to three times: allow 16 GiB for one of 4 GiB.
- With `ct-make.sh --layer sandbox <image>` the image can be another Linux, without systemd and docker. The app layer (`image/zone/layer.sh`) is mounted read-only at `/opt/sekimore`; its init runs instead of the image's `ENTRYPOINT`, `CMD` or systemd. By hand, on other images, in docker only:

  ```
  bash test/image/layer.sh ubuntu:22.04=1000:1000 alpine:3.20=1000
  ```

  SSH into such containers, on eight kinds of image: `bash test/image/ssh.sh <volume>`, with the layer's tree in a docker volume.
- The disks are sparse files (gw 8 GB, zone 20 GB); the rows fill the zone's, so allow 30 GB for both.
- A disk is provisioned again when its recipe changes: the image script, the wires, the MTU, for the gw VM also `gateway.yml` and the pin, for the zone VM the disk's size.
- Rows in a file of their own: every `rows-<name>.ps1` in this folder runs after the direct boot's rows, with all helpers of `accept-gw.ps1` and `lib.ps1`. It must leave both VMs and both containers running. A file that throws, exits with a code or reports no row is a FAIL. `rows-files` (INFO) names those that ran.
- The rows' helpers (`guest\*`, spike/vz-wiring's `wire-attack.py` and `zone-lib.sh`) are copied into the guests at each run, the zone's into both containers too.

| Row | PASS when |
|---|---|
| `gw.config` | `gw-config` writes one tenant per wire with every wire MAC of the seeds |
| `*.provision`, `*.image` | both disks provisioned; the image stage done (the gw VM's build time in the detail) |
| `*.shutdown` | after its image stage the VM shut down by itself within 90 s, and openvmm exited with 0; otherwise its disk is not used |
| `provision.time` | INFO, when all of that went well: the time until both VMs were off, and each one's parts |
| `provision.stopped` | only when it did not (a VM failed, the time ran out, no clean shutdown): neither provisioning VM runs any more |
| `zone.containers` | both containers run after `up`, started at boot |
| `gw.wires`, `relay.*.link`, `zone.cable.*` | each wire is `lan0` in its tenant's namespace and up, none in the gw VM's own namespace; the forwarders connected |
| `gw.no-docker` | no docker, dockerd, containerd or podman, and no toolchain left in the gw VM |
| `gw.systemd`, `gw.systemd.boot` | the service is active under systemd with its `SystemCallFilter` (seccomp mode 2) and `NoNewPrivileges`, both tenants up at boot, no restart, no EPERM in its log; again after the gw VM restarts |
| `gw.systemd.restart`, `gw.systemd.reload` | `systemctl restart` adopts both tenants, `systemctl reload` reloads them; sandbox still reaches the allowed host |
| `zones.a.dns.allow`, `zones.a.dns.deny` | the sandbox's gateway answers the allowed name and refuses (NXDOMAIN) another |
| `zones.a.https.allow`, `zones.a.sni.deny` | https to the allowed host passes through the gateway (certificate checked); the same address with another SNI, or none, is refused (certificate not checked, so only the gateway can refuse) |
| `zones.gw.by-wire` | a name allowed on wire b only: trusted gets it, sandbox gets neither the DNS answer nor the connection |
| `zones.deny.host`, `zones.deny.lan` | from sandbox through the gateway to this machine's LAN address (a port that Windows serves itself: nothing new listens, so the firewall asks nobody) and to the LAN's gateway, by address and for the first also under the allowed name: no answer, and the gateway's records give the address as the reason each time, not the port or the name. The gw VM itself reaches both (the control) |
| `gw.api.not-on-wire` | from the sandbox only DNS answers on the gateway's address; the service listens on IP only in the tenants' namespaces; the API is the unix socket, for root and one group, not in a tenant's namespace |
| `gw.api.version`, `gw.api.standalone` | the API answers on the unix socket in the gw VM and names the approval format it knows; with the image's standalone `gateway.yml` it refuses a change (that it takes signed rules, and only those: `rules.*`) |
| `gw.records`, `gw.records.room`, `gw.records.restart` | the records name the allowed host (asked for, connected to) and the refused one; at their bound (512 MiB for both tenants) they leave the disk 512 MiB or more; after a restart of the gw VM they are still there, under the same source |
| `rules.look` | `approve` without a terminal: shows what the project's file would open, with its lines and their number, says that the image's own rules are in force, and changes nothing |
| `rules.whole-version` | the 12 digits that are shown approve nothing: `--id` takes the whole sha256 |
| `rules.approve` | the version shown, given by its id, is in force in the running gw VM: sandbox gets the common host only, trusted also its own |
| `rules.open.taken-away`, `rules.open.withdraw` | connections that are open when the rules change: an approval that takes a host away cuts the one to it within 2 s and leaves those still allowed, a withdrawal cuts both zones' (the gw VM's own to the same servers go on, and the gateway is the same process) |
| `rules.request` | a later edit of the file opens nothing; `status` says that it waits |
| `rules.restart-gw.first` | right after `restart gw` returned, the first DNS query of each zone is answered (Issue #138); with the times at which the gw VM's forwarders were connected |
| `rules.restart-gw`, `rules.gateway-crash` | after `restart gw` the approved version is in force again without a question; after a crash of the service the zones are closed, `status` says so, `up` brings it back |
| `rules.ceiling-gone` | when an entry of the person's ceiling is gone, `up` closes both zones in the running gateway and says how to approve again; that opens them |
| `rules.key-acl` | `approvals\` has a protected access list with this user alone, and the key in it no other entry |
| `rules.withdraw-failed` | a withdrawal that does not reach the gateway fails; `status` says that the rules are still in force without an approval; `up` closes the zones |
| `rules.forge` | rules for two repositories of a forge: `approve` names them once, says first what can do harm, and `--all` has a line for each |
| `secrets.not-signed-in` | rules with a forge and a secret that nobody signed in for: `status` has the command, git in sandbox, which trusts the gateway's certificate by the files it got, is refused and shows the same command, which is the host's own answer; the gateway's log has it too. So the question went to the host and back; nothing goes to the forge, and there is no token |
| `rules.private` | hosts at private addresses, one for both zones and one for trusted: `approve` says first what they open and counts them, then they are in the gateway's own list and in `status`, each only for its zone. No host is there: that a connection gets through is tested in sekimore-gw |
| `proxy.on` | an upstream proxy in the host config (`config proxy.url`), running in the gw VM itself: after `up` both zones reach the allowed host, and the proxy was asked for that and nothing else. It wants no password: the keychain is not tried here |
| `proxy.away`, `proxy.none` | the proxy is stopped: nothing gets out another way, and `status` and `proxy check` say why; with `proxy.url` unset, `up` makes the way straight again |
| `rules.large` | a file of over 200 KB gets through the control channel whole: its last line is in force |
| `rules.withdraw`, `rules.back` | after `approve --withdraw` the gateway itself has both tenants stopped, `status` says so and no name resolves; then the image's own rules again, for the rows that follow |
| `rules.withdraw.start` | with nothing approved `down` and `up`, and `restart gw`, end with 0 and both zones stay closed; `approve` then opens them without another `up` |
| `sizes.given` | (Windows: `sizes.ps1`, macOS: `sizes.sh`) the zone VM and its containers have the sizes of `small.toml`, which all other rows use: asked inside (memory, CPUs, processes, file systems) |
| `sizes.keep` | on a copy of the disks, the sizes gone from the settings: the disk and its parts stay as they are, memory follows the default, files are there |
| `sizes.no-record` | the same with the disk's record gone: nothing grows, and `up` says what to write to make it larger |
| `sizes.old-file` | a settings file of before (`SEKIMORE_VM_CONFIG`) with a wrong line: `up` refuses it and names the line, no VM starts, the file stays and nothing of it is in the host config |
| `sizes.default`, `sizes.default.net` | the same copy marked as new, as the image build leaves it, and without sizes in the settings: this computer's defaults are in force inside, each part as large as the README says (worked out in the test, not taken from `status`), no note on sizes in `status`, files from before are there, sandbox has its network |
| `sizes.memory` | INFO: with the defaults, what the zone VM takes of the computer's memory when idle, while sandbox does what a large build does to memory and files, at its end, a minute later, and once the caches in the VM are dropped |
| `sizes.both-full` | with the defaults, sandbox and trusted at their memory limits at the same time, then over them: each is stopped by its own limit, the VM as a whole does not run out of memory, sandbox has its network after it |
| `sizes.again` | `down` and `up` twice more: the same sizes, no note, and no process of the VMs left as `down` returns |
| `sizes.shrink` | a smaller disk in the settings: `up` refuses it and starts nothing |
| `sizes.grow` | larger sizes in the settings are there after the next start, with the files |
| `files.approve` | each container uses the files of its own gateway in `/opt/sekimore/gateway`: it trusts that certificate alone (in the one file and by the folder), git reads its settings, `sekimore` runs; its root cannot change them, also not after a remount |
| `files.restart-gw`, `files.down-up` | the gateway makes new certificates at each start: containers that ran on trust the new ones and not the old ones; the same as soon as `up` returned |
| `files.withdraw` | after `approve --withdraw` the containers have none of it and trust no gateway |
| `files.trust-is-seen` | with a command for certificates in sandbox that does nothing and ends with 0, an approval, a withdrawal and the `up` after it end with 1; with the real one again, `up` ends with 0 and the trust is right |
| `files.withdraw-down` | the same after an approval, `down`, `approve --withdraw` and `up` |
| `rules.tty.no`, `.typed-ahead`, `.yes` | macOS: `approve` on a terminal (a pty, `at-tty.py`): `n` and Enter alone approve nothing, a `y` typed before the question does not answer it, `y` after it puts the version in force |
| `rules.key-mode`, `rules.key-readable` | macOS, instead of `rules.key-acl`: `approvals/` is 700 and the key 600, this user's, without an access list; `up` refuses a key that others can read |
| `rules.down-up` | after `down` and `up` the approved version is in force again without a question |
| `sign.sandbox` | macOS: `git_signing: true` approved, the key in a throwaway ssh-agent on the host (not the person's): a commit in sandbox is signed without any other setting, and good by the key's public half; the host's log has one signature more |
| `sign.trusted` | a commit in trusted is not signed; one with sandbox's settings for it fails, and trusted's own gateway says that git_signing is not in its approved rules |
| `sign.no-rule` | an approval without `git_signing`: a commit in the same container is not signed, one with the settings of before fails with the same words, the rest of the rules works, the host's log has no signature more |
| `sign.back` | the image's own rules, without the files and the agent, for the rows that follow |
| `trusted.from-digest-refused` | (Issue #227; macOS, `trusted.sh`; Windows: INFO, not yet) a `trusted.Dockerfile` beside the rules whose `FROM` has no digest: `approve` refuses it with the line, nothing is approved |
| `trusted.dockerfile-approve` | one pinned by digest (busybox, pulled in trusted through its gateway for the digest): `approve` shows all of it, the warning and both ids; before, `status` and `status --json` say it waits (`versions[].waiting.trusted_dockerfile`, warning `trusted_image`); approved by `--id` and `--trusted-id`, `status` names it |
| `trusted.build` | `sekimore-vm build trusted` builds in trusted; after `down` and `up` trusted is the built image, with `/work` and `/home` kept |
| `trusted.build-after-change` | the file changed after the approval and not approved: the build's log has the approved bytes only, `status` says the file waits, trusted has what was approved |
| `trusted.withdraw-down` | `approve --withdraw` while the VMs are down: the next `up` starts the image's own trusted at once (the zone VM holds a built trusted at its boot until `up` says what is approved), `/work` kept |
| `trusted.withdraw` | v2 approved and built: after `down` and `up` trusted is v2 (a built trusted that is approved starts); `approve --withdraw` while it runs makes the image's own trusted wait, after `down` and `up` it is there, `/work` kept |
| `wire.guarded.*` | from the zone side of wire a: IPv6 to the link-local address, an RA, forged ARP, spoofed IPv4 sources, another source MAC, a DHCP server: none has an effect, each moved a guard counter; none of the marked frames reached wire b; sandbox still works after |
| `zones.<c>.unprivileged`, `zones.idmap`, `zones.escape.uid-to-trusted-rootfs` | neither container's root is the VM's; their uid ranges do not overlap; sandbox's root uid outside its container cannot write trusted's root (trusted's can: the control) |
| `zones.<c>.wire`, `zones.vm.no-wire`, `zones.vm.no-bridge`, `zones.sandbox.to-trusted-wire`, `zones.escape.nic` | each container has its wire as eth0, address and route from its config; the VM has neither wire nor a bridge; sandbox gets neither a page from trusted nor an answer from trusted's gateway (trusted gets each: the control). A TCP connection alone says nothing: the gateway takes it itself, then judges it |
| `zones.<c>.dind.*`, `zones.gw.by-wire.nested`, `zones.nested.*` | dockerd with overlay2 runs containers, also `--privileged`; it has resolved through the wire's gateway since its first start; nested containers leave by their container's wire and stay inside it |
| `zones.<c>.vsock`, `zones.sandbox.vsock.*` | no AF_VSOCK socket for root, for dev, or in a nested container (`--privileged`, `seccomp=unconfined`, the host's namespaces), by `socket`, io_uring or the 32-bit calls; the zone VM's root gets one by the same probe (the control) |
| `zones.<c>.confined`, `zones.<c>.incus-api`, `zones.escape.kernel`, `zones.escape.paths`, `zones.sandbox.sees-trusted` | AppArmor and seccomp; no Incus API; none of the VM's kernel settings, disk or files; nothing of trusted's processes, environment or files. The VM's root, or trusted, gets each (the control) |
| `zones.<c>.work`, `zones.work.*`, `zones.escape.suid-in-work`, `zones.escape.mknod`, `zones.escape.work-mount` | `/work` is dev's (1000) in both and in the VM, `nosuid,nodev`, which sandbox's root cannot take off; a setuid-root file there runs as dev; no usable device; git works on the other's repository |
| `zones.<c>.apt-sources` | trixie, trixie-security and trixie-updates (provisioning fails without them) |
| `zones.escape.pids`, `zones.escape.hog` | sandbox stops at its process and memory limits while trusted works |
| `zones.escape.disk-full`, `zones.escape.disk-full.subvolume` | sandbox stops at its root's quota, and at its pool's size in a btrfs subvolume it made; trusted (and the VM, as an ordinary user) still write |
| `zones.work.full`, `zones.vm.reserve`, `zones.work.grow`, `zones.work.grow.interrupted`, `zones.work.size` | sandbox fills `/work`: "no space", while the VM and both roots still write; trusted deletes the file and the space is back. Both pools and `/work` full at once: the VM still writes 1 GiB. `/work` grows while both run, and not beyond the disk; after a run killed half way the next adds what it was asked for and no more; then it goes back to the image's size, its files kept |
| `zones.restart.*`, `zones.wire.gw-restart`, `zones.reboot` | the table above, with nothing configured again by hand; trusted works on while sandbox restarts; incusd's restart touches neither, and `incus exec` works again (`restart.incusd.exec`: after the failure above too) |
| `zones.restart.tainted.<c>` | the container's root names its eth0 like the other wire, sets an alias, MTU, address and queue, and powers off: the other container restarts on its wire, and this one starts with none of it |
| `suspend.save`, `resume.restore`, `resume.gw-fresh`, `resume.stale-refused` | (Issue #204; macOS only, INFO on Windows: not yet. INFO "runner cannot save: locked keychain, no GUI user" where vz refuses the save with nobody at the GUI and the login keychain locked, as on a runner: `bash test/accept/suspend-probe.sh` in Terminal on a person's Mac gives the verdict, a save and a restore of a small VM) `suspend` saves the zone VM's state under `vm/zone/saved/` (the file 0600, the folder 0700), powers the gw VM off with nothing of it saved, and the daemon exits; `status` says `suspended` and since when. The next `up` (a new daemon, as after a host restart) restores it: the same boot id, a process started in sandbox before runs on with the same PID, the guest clock within 1.5 s of the host's, the state file gone. The gw VM boots anew: new boot id, both wires linked, the allowed host reached from both containers and the denied name refused. A disk changed since the save (touched): `up` exits 1 and says so, the zone VM boots from its disk, the containers run, the state file gone |
| `suspend.diag.paths`, `suspend.diag.context`, `suspend.diag.process` | (Issue #204; macOS, only after `suspend.save` failed on a Mac with a GUI user or an unlocked keychain; always INFO) The context: macOS version, user and console user, launchd manager, whether a `gui/<uid>` domain exists, the login keychain, the process ancestry. The same zone VM saved by hand over vfkit's REST socket to other folders until one works (the saved folder at 0755, its physical path, a hidden and a plain folder in the home at 0755, `$TMPDIR`, `/private$TMPDIR`), with vfkit's log, its command line and signature. Then VMs the kit starts from its shell (no daemon, no guard), each booting a clone of the kit's image under EFI and saved to a folder like the zone VM's once vfkit says it runs: the pinned vfkit alone (when it does not run, its exit code and log, and nothing more is tried); a copy signed as the spike's was (ad hoc, vfkit's own `vf.entitlements`, no hardened runtime); the pinned one with one more kind of the zone VM's devices each (the serial console to a file and to a pipe, vsock, a NIC); the copy with the pipe |
| `zones.console` | 100 mounts that fail in sandbox: the kernel's lines about them are in the zone VM's journal, and no kernel line is added to its console, a file on the host (anything else there, such as a login prompt, up to 2000 bytes, is shown); a critical line still gets there (the control). On macOS the kernel prints on that console only if it is one of its own; a line that a program writes to it is the control |
| `zones.restart.reboot` | `reboot` by root in sandbox: a new init, confined, on its wire, with dockerd; trusted untouched |
| `zones.restart.unconfined`, `zones.restart.no-seccomp`, `zones.restart.no-profile`, `zones.restart.profile-gone` | sandbox set to run without its AppArmor profile, without a seccomp filter, under an incusd that loads no profile, or with its own profile named but no longer loaded: `incus start` fails and the hook says why; as it was before, it runs again (the control) |
| `zones.restart.no-devices`, `zones.restart.bad-devices` | sandbox without its device limit does not start (the hook tries the zone VM's disk from the container's cgroup), nor with one that lets the disk through; as it was before, it does |
| `zones.restart.frozen` | sandbox's root freezes its own init: the check of what runs does not wait for it, and trusted starts in time |
| `zones.escape.devices`, `zones.escape.devices.both` | device nodes of the zone VM's disk, memory and console, put into sandbox's root and a docker volume by the zone VM's root: sandbox's root, a nested and a privileged nested container are refused each one, also after restarts of incusd and sandbox; both containers have the limit |
| `zones.escape.devices.console` | the zone VM's console (5:1), a node that a container's root can make itself: not opened in sandbox, in trusted, in a nested or a privileged nested container |
| `zones.escape.devices.docker` | docker in sandbox gets at none of them: images that carry such nodes (`docker load`, `import`, `ADD` in a build), a build step and `--privileged` containers that make one or mount devtmpfs, `--device` |
| `zones.container.docker` | docker's usual work in sandbox: run, a terminal, build, a tmpfs in a `--privileged` container, compose with a build and a volume |
| `zones.container.compose` | Docker Compose and buildx in sandbox are the versions of `image/zone/layer/plugins.sh`, and `docker compose config --no-env-resolution` works |
| `zones.restart.unconfined.forwarder`, `zones.restart.unconfined.boot` | sandbox started without the hook and without its profile is stopped by the second check, from the wire's forwarder and from the unit that starts both at boot; as it was before, it runs again (the control) |
| `zones.container.new` | a new sandbox is made while the one in use works on, and taken at its next start: `/home`, `/work` and docker's images are there, a file elsewhere in the old root is not; confined and on its wire, trusted untouched |
| `zones.container.back` | a new sandbox whose init ends at once, and one without an init: the one before runs again with all its files, and the reason is given |
| `zones.container.layer` | a new sandbox from an image that holds one static program and no libc, a link for `/run` and an `apparmor_parser` that does nothing: init and docker come from the app layer (`/opt/sekimore`, ro,nosuid,nodev); confined; nested containers with a limit, an AppArmor profile, `docker exec` and the wire's network; a killed dockerd is started again; then sandbox is ours again |
| `zones.container.layer.link` | an image whose `/opt` is a link: the new sandbox does not start, and the one before runs again |
| `zones.container.layer.compose` | the same as `zones.container.compose`, from the app layer in an image without docker |
| `zones.container.layer.compose.own` | an image that brings a Compose and a buildx of its own: docker takes those before the layer's |
| `zones.container.hostile-git` | a `git` in sandbox that prints control characters, and one that prints without end, while sandbox starts and takes the gateway's files: the program that starts it stays under 200 MiB, says what is wrong in plain characters and gives up after 90 s, and sandbox runs on its wire; control: with its own git nothing is said; trusted untouched |
| `zones.container.cut` | the change to a new sandbox killed after each of its steps, then two more: one that does not start brings the sandbox in use back, never an older one, and a good one is taken; no other is left |
| `zones.container.home-blocked` | read-only btrfs subvolumes that sandbox's root left in `/home` and in its root, and all of `/home` read-only: the new sandbox is taken all the same, and a home that cannot be copied is told |
| `zones.container.build.fails` | a Dockerfile with a step that fails: the step is named and its output is in the log; a download from a name that is not allowed fails; trusted is not built. sandbox works on |
| `zones.container.build.cancel` | a build cancelled while a step runs: that step ends, sandbox works on and no new one waits |
| `zones.container.build.devices` | a build's output with device nodes, as sandbox's docker could be made to give: none is in the new sandbox. Nor is a FIFO, on which reading `/etc/group` would hang |
| `zones.container.build.hostile` | a `docker` in sandbox that answers without end or never: the build fails, in time, and the zone VM keeps its memory; `--cancel` ends one that waits for it |
| `zones.container.build` | sandbox from a Dockerfile: the file's sha256, a build argument, ENV, USER and a home of the image are there; confined, limited and on its wire as before, and docker runs a nested container |
| `zones.container.build.compose` | the same as `zones.container.compose`, in that sandbox from a Dockerfile |
| `zones.container.devices` | an image with device nodes of the zone VM's disk, memory and console in `/`, `/etc` and `/home`: none is in the new sandbox or its volume; control: the zone VM's root opens them |
| `zones.container.setuid` | an image's setuid-root program and one with file capabilities: the first is sandbox's own root, never the zone VM's, the second has them in sandbox's user namespace alone; neither opens those devices |
| `zones.restart.pool-full`, `zones.restart.root-full` | sandbox filled its own pool, or its root up to the quota, with data and small files and stopped: it does not start; after `pool-spare.sh open` it does, deletes them, and the spare goes back; its other files kept, trusted untouched. INFO when it started although full: that run does not show the recovery |
| `zones.restart.*.close-in-use` | what was lent is full too: `pool-spare.sh close` is refused and the container runs on. For the pool it may also succeed, when btrfs had room without the spare: then sandbox must restart, reach the allowed host and make 200 new files. The row says which of the two happened |
| `zones.restart.*.close-room` | the files are deleted bit by bit: right after the first `close` that succeeds, sandbox restarts, reaches the allowed host and makes 200 new files; for the root, `close` is refused while it is only just below its quota. The pool and the root have their bounds again |
| `zones.restart.pool-full.close-given-back` | sandbox filled what was lent with small files and deleted only them: `close` succeeds, its data whole |
| `gw.kernel` | INFO, when the image is built: its kernel, and the base image's |
| `gw.boot`, `gw.boot.held` | the gw VM runs the image's kernel, booted directly, by the status and by the guest itself, with its modules on the disk; the two files cannot be written, renamed or deleted while it runs |
| `enter.exec.sandbox`, `enter.exec.trusted` | `exec` runs in the container it names, as `dev` in `/work` with the docker group; stdout and stderr apart, the exit code comes back |
| `enter.exec.bytes`, `enter.exec.arguments`, `enter.exec.codes` | 8 MiB of every byte value through `cat` and back unchanged; arguments with spaces, quotes, `$`, `*`, a newline and a leading dash arrive as given; exit 0, 255, 137 (killed) and 127 (no such program) |
| `enter.exec.root` | `--root` is uid 0 of the container only, another uid in the zone VM |
| `enter.exec.killed`, `enter.shell.closed` | the client killed, or its window closed: the program in the container ends too, also one that ignores the hang-up |
| `enter.way-in` | what a session shows sandbox: three streams, nothing of the host's environment, no socket and no process of the way in; the same lists taken in the VM do show them (the control) |
| `enter.shell` | in a pseudo console: a login shell with the window's size, a new size, Ctrl-C (also in a flood of output), the exit code; the title and the clipboard are dropped, and `exec --raw` shows them (the control) |
| `enter.shell.paste` | 200 kB at once arrive unchanged; a program that does not read them still ends with its window |
| `enter.build.fails`, `enter.build.cancelled` | `sekimore-vm build sandbox`: a failed build names its step, one whose client is killed ends with its step; sandbox runs on as it was |
| `enter.build.made`, `enter.build` | a good build, and after `sekimore-vm down` and `up` `exec` and `shell` in the new one: the image's USER, HOME, ENV and build argument, `/work` and `/home` kept |
| `enter.build.ssh` | ssh to `sekimore-vm.sandbox` in that container: the image's user, its home and ENV, the exit code; the client says `dev` |
| `enter.build.path` | `exec`, `shell`, ssh and `$SHELL -lc` over ssh see one PATH there, with the image's own directory from its ENV on it |
| `enter.down` | `down` with an operation that Incus keeps from a closed window and a command in sandbox that ignores the signals: both VMs off by themselves in under 60 s; the client ends with 125 and says why |
| `enter.ssh.sandbox`, `enter.ssh.trusted` | the `ssh` of the host with the configuration of `ssh-config --sandbox`: no question, in the container it names as `dev`, streams and exit code |
| `enter.variables` | the gateway's `GIT_CONFIG_PARAMETERS` arrives byte for byte through `exec`, `shell` and `ssh`, and git takes it |
| `enter.ssh.editor` | what VS Code does: a server started over one connection lives on after it and answers over the SOCKS port (`-D`) of the next |
| `enter.ssh.refused` | a port of the zone to the host (`-R`), and root |
| `enter.ssh.plain` | the machine's own `ssh` with the `ssh_config` it has for everybody: the check passes and it connects; the version is in the row |
| `enter.ssh.person` | a person's `Host *` with `RemoteForward` and `SendEnv`: no connection, and both are named; with `Host * !sekimore-vm.*` it connects |
| `enter.ssh.removed` | `ssh-config --remove` leaves no file |
| `sync.refused` | the folder sync does not take the home folder, `~/.ssh` or the approvals |
| `sync.start`, `sync.stop` | a new folder (in cargo's target folder) and `/work` become the same, readable and writable in both zones; `status` has its line; after `--unset` nothing comes over |
| `sync.both-ways` | changes, a rename and a delete arrive on the other side; the times of six changes |
| `sync.conflict` | changed on both sides: the zone's version has the name, the person's is next to it, and `status` counts and names it |
| `sync.hostile` | links to a folder outside, a directory swapped for one, a pipe, `.git`, device, stream and short names: none is on the host, nothing outside changed, and `status` counts them |
| `sync.question` | the zone deletes 300 files: none goes before an answer; `restore` brings them back, `sync` deletes them; both only with the number of the question that is open |
| `sync.many` | 5000 small files each way at once (`SVM_SYNC_FILES` for another number), and how long they took |
| `sync.zone-folder` | with `--vm` only that folder in `/work` is synced, without what lies beside it and without `.cache`; a link in the place of its parent is not followed, `status` says so, and nothing goes over until the folder is back |
| `enter.time` | INFO: `exec sandbox -- true` from start to end |
| `gw.boot.mismatch` | a kernel that is not the pinned one: `restart gw` is refused and the running VM stays |
| `gw.boot.uefi`, `gw.boot.time.*` | without `boot.json` it boots with UEFI and says so, and directly again with it; INFO: where the time of each goes, from openvmm's start |
| `gw.boot.no-modules` | a disk without the kernel's modules: `restart gw` fails at once, the console says why; it boots again with the modules back |
| `gw.kernel.checked`, `gw.kernel.newer` | the gw VM has looked which kernel Debian has now, and its timer runs; `status` and its JSON name one that is newer than the image's, with what to do, and pass on nothing malformed. It is the VM's word, so a hint |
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
| `%LOCALAPPDATA%\sekimore-vm-accept\` | the work folder: tools, Go, the OpenVMM zip, disks (about 25 GB, with slice 2 up to 55 GB) |
| `%USERPROFILE%\.cargo\`, `%USERPROFILE%\.rustup\`, `%LOCALAPPDATA%\go-build\` | the toolchains' caches |

To check on the machine before the first run: that the service session is not elevated (medium integrity), and that Windows Hypervisor Platform works from it.

## Slice 1b: up / status / down on macOS (Issue #59)

One command, as a normal user (no sudo), at the repository root:

```
VFKIT=/opt/homebrew/bin/vfkit bash test/accept/accept.sh   # while no vfkit build is pinned
bash test/accept/accept.sh                                 # once one is
```

Prerequisites:

- A Mac with Apple silicon, python3 and curl. Rust and Go are used from PATH, else installed
  into the work folder (`~/.sekimore-vm-accept`; `--work DIR` for another, without spaces or
  commas).
- vfkit: the build pinned in `third_party/vfkit/pin.json`, downloaded from its release and refused
  unless its sha256 matches; or `VFKIT=` names a copy with that sha256. `vfkit.pin` is then PASS or
  FAIL. While the pin has no build, `VFKIT=` is required: the script gives its sha256 to the daemon
  as `SEKIMORE_VM_VFKIT_SHA256`, which has no effect once a build is pinned, and reports
  `vfkit.pin` as INFO. `mac-accept.yml` does the same with the runner's Homebrew vfkit.
- gvproxy: downloaded from the release in `third_party/gvproxy/pin.json` and refused unless its
  sha256 matches; or `GVPROXY=` names a copy with that sha256.
- About 20 GB free. The first run takes 15 to 25 minutes, later runs a few minutes.

What it does, as on Windows:

1. Builds `sekimore-vm` with cargo, and spike/win-cable's `sekivm-cable` with Go: for linux/arm64
   it is the guests' forwarder and control agent, for darwin/arm64 only the kit's helper (seed,
   summary).
2. Disks: Debian 13 genericcloud arm64, a cloud-init seed and one provisioning boot (vfkit with
   a NIC on a gvproxy of its own, so the downloads go where this Mac's own connections go, through a
   VPN too: Issue #174). `--reprovision` redoes them.
3. `sekimore-vm up`, `status` and `down`, with the rows of slice 1. The guest commands go over the
   control channel through vfkit's socket for port 1025 (`ctl.py`; no handshake on macOS).

How the runtime differs from Windows:

- vfkit has one virtio-vsock device per VM. The control port is vfkit's `connect` socket
  (`run/<vm>.sock`); each wire's port is `listen`, so vfkit dials the relay's socket
  (`run/<vm>.sock_<port>`). No other host port is reachable from a guest (`*.vsock.scan`).
- vfkit's REST endpoint is only on a unix socket, `run/<vm>-vfkit.sock`.
- The gw VM's WAN is a NIC on gvproxy, which the daemon starts with the VM; its socket, config and
  token are in `net/`.
- Each vfkit and gvproxy runs under a guard (`sekimore-vm __guard`) that holds a pipe from the
  daemon: when the daemon dies, also by SIGKILL, the guard ends its process. All of them stay in
  the daemon's process group. The guard locks the VM's disk (`disk.raw.lock`, flock) before it
  starts vfkit, and vfkit inherits the lock: a next `up` waits until a vfkit left from before has
  ended, so two never share a disk.
- vfkit and gvproxy are copied into `exe/` (mode 700) while their sha256 is checked; the copies
  run, so a change to `VFKIT` after the check does not change what starts. So are the kernel and
  the initrd of a VM that boots directly: before the running VM is stopped, and until theirs ends.
- A guest that resets or panics does not end vfkit: the VM boots again under the same pid, and the
  daemon does not notice. Where rules were approved (`sekimore-vm approve`) the zones are then
  closed until `up`, and `status` says `approved, not in force: run up`.

| Row | PASS when |
|---|---|
| `admin.elevated`, `admin.none` | not root; `admin.none` from `admin.elevated` and the users of the processes checked (`host.users`) |
| `vfkit.pin`, `vfkit.pin.mismatch`, `vfkit.exec`, `vmm.locks` | vfkit matches the pin (INFO while no build is pinned); `up` refuses a modified copy and starts nothing; the copies in `exe/` run; each vfkit holds its disk's lock and gvproxy its NAT's |
| `gw.network`, `zone.network` | in the provisioning boot only, before the long part: the VM fetches a file from Debian's mirror. A FAIL says what did not work (address, name, connection, certificate, answer), whether this Mac gets there itself, and what to look at. When a provisioning boot fails, the VM's log is in the results as `<vm>-provision.log`, if the VM still answered. `<vm>-provision-gvproxy.log` is there always; it can name this Mac's addresses and its DNS server, so read it before you pass it on |
| `gw.start`, `zone.start`, `*.ctl` | both VMs run (vfkit as this user, its parent the guard, the guard's the daemon) and answer on the control channel; `up.time` says how long `up` took |
| `*.cable.a`, `*.cable.b`, `relay.a.link`, `relay.b.link` | both wires connected at both ends |
| `cable.ping.*`, `cable.tcp.*`, `cable.mtu` | ping and TCP (iperf3) cross each wire both ways; the wires' MTU is 65520 |
| `gvproxy.api`, `gvproxy.host-loopback`, `host.tcp-listen` | the gw VM gets no answer but 401 from gvproxy's API, and cannot reach the Mac's loopback through gvproxy's host address; no process of ours listens on TCP |
| `zone.links`, `*.routes`, `zone.deny.*` | the zone VM has no NIC and reaches neither the Mac's LAN address (a listener this script opens), the LAN gateway nor a public address over either wire. Each destination is first reached from the gw VM (else FAIL, or SKIP for the LAN gateway when no port answers), and each probe first reaches iperf3 on the gw VM's wire address |
| `*.vsock.scan`, `host.run-dir` | a guest can connect to no host vsock port but the wires'. The home, `api/`, `run/`, `net/`, `log/`, `exe/` and the disks' folder are mode 700 and the user's; `run/` and `net/` hold only the VMs' sockets and the NAT's files |
| `relay.bad-frames`, `relay.counters` | no malformed frame on either wire; the counters (INFO) |
| `down.left` | (slice 2 too) the moment `down` returns, none of the VMs' processes is there any more: guards, vfkit, gvproxy, and Apple's process of each VM |
| `down.clean` | after `down` there are no daemon, guard, vfkit or gvproxy processes, no sockets, and the disks are kept; a second `up` works |
| `daemon.crash` | SIGKILL to the daemon alone takes the guards, vfkit and gvproxy with it; the next `up` boots from the disks |
| `disk.lock` | SIGKILL to the daemon and `up` at once, while the old vfkit still runs: never two vfkit on one disk; both VMs come back with a writable root and no disk errors |

## Slice 2 on macOS (Issue #79)

```
bash test/accept/accept-gw.sh                  # --images fetched|built, --reprovision, --images-only, --remove-disks
```

Prerequisites, tools and environment variables are slice 1b's (`lib.sh` is what the two scripts share). The images are made by the scripts of slice 2, unchanged, in Debian's arm64 image; the disks (`vm-gw/` in the work folder) are made again when a recipe changes, and `--remove-disks` removes them at the end of the run.

The rows are slice 2's, by the same names. What differs:

| Row | On macOS |
|---|---|
| `openvmm.pin`, `host.smart-app-control` | no counterpart: `vfkit.pin` for the first; Smart App Control is Windows'. The row `windows.only` says so |
| `gw.boot.held` | INFO: macOS cannot hold a file against writing. vfkit boots from private copies instead: `gw.boot.copies` |
| `gw.boot.cmdline` | PASS when the guest's `/proc/cmdline` is the whole command line, spaces included, that vfkit was given in its one `--bootloader` option |
| `gw.boot.copies`, `gw.boot.copies.gone` | the kernel and the initrd in vfkit's command line are copies in `exe/` with the pinned sha256, readable by this user only; there are only those of the running VM, and none after `down` |
| `gw.boot.no-copy` | the copies for the next boot cannot be made (as with a full disk): `restart gw` is refused and the running VM stays |
| `gw.boot.time.*`, `gw.restart.*` | INFO, from vfkit's start and exit |
| `zones.deny.host`, `zones.deny.lan` | on macOS also: nothing arrives at a listener on this Mac's LAN address, the LAN's gateway does not answer, and the gateway's records give the address as the reason each time (not the port or the name); the gw VM itself reaches both (the control) |
| `gw.way-out` | only here: a connection of the gw VM leaves this Mac from the same address as one of this Mac's own to the same host. It does not show a VPN: for that a person runs [`test/vpn`](../vpn/README.md) |
| `gw.panic` | only here: a kernel panic in the gw VM. vfkit boots it again by itself, under the same pid; sandbox is cut off meanwhile and gets through again |
| `by-hand.images-only`, `by-hand.readme` | the commands below, taken from this file and run in a new shell (only `W` is this run's work folder): `--images-only` and each other one exits 0, sandbox reaches github.com, and nothing is left running |
| `cleanup.down` | only as a FAIL: the `down` at the end of the run failed, so VMs may still run, and `--remove-disks` keeps the disks |

To start the two VMs by hand from those disks:

```
bash test/accept/accept-gw.sh --images-only
W=~/.sekimore-vm-accept
export SEKIMORE_VM_HOME=$W/home SEKIMORE_VM_DISKS=$W/vm-gw SEKIMORE_VM_VFKIT=$W/bin/vfkit-pinned
SEKIMORE_VM_GVPROXY=$(ls -t $W/bin/gvproxy-v* | head -n 1)
export SEKIMORE_VM_GVPROXY SEKIMORE_VM_CONFIG=$W/no-settings.toml
target/release/sekimore-vm config --import test/accept/small.toml
target/release/sekimore-vm up
python3 test/accept/ctl.py $W/home/run/zone.sock 120 'systemctl is-system-running --wait; incus exec sandbox -- curl -sSI --retry 20 --retry-delay 1 --retry-all-errors https://github.com/'
target/release/sekimore-vm down
```

The first command makes the images and starts nothing. After a `git pull` it refuses when the zone's image has changed: a new one deletes everything in the zone (Issue #148). Take your work out, then `--reprovision`. Without the import the disks would grow to this Mac's defaults, and they do not shrink. `SEKIMORE_VM_CONFIG` names a settings file that is not there, so no `~/.config/sekimore-vm/config.toml` of yours is taken into this home's host config. `up` returns when the containers can be used. The gateway lets sandbox reach github.com, and trusted also api.github.com.

### A person's first day, command by command (`test/walk`)

```
bash test/walk/walk.sh
```

Runs on macOS what a person types on the first day, each command as one row `walk.NN.<name>` with its exit code and its time: make the images, `up`, approve rules on a terminal, install tools, put a repository in as a git bundle, close github.com, build, run a container, `shell` and ssh, take a commit out, `down` and `up`, a larger disk, `restart gw`, withdraw. It says nothing about a sign-in or an editor: those need a person.

The disks have the Mac's default sizes. The folder is its own, `~/.sekimore-vm-walk`, and goes at the end; it refuses to run for a user with a `~/.config/sekimore-vm/config.toml`. It makes and deletes the branches `zone-base` and `zone/try` in this clone, so use a clone that has no such branches of yours.

### On the self-hosted runner (`mac-accept` workflow)

`.github/workflows/mac-accept.yml` runs these scripts on a maintainer's Mac (labels `self-hosted,
macOS, ARM64, vm-mac-arm64`, the runner of `mac-spike`; the two share the concurrency group
`mac-vm`). It is started by hand only:

```
gh workflow run mac-accept.yml --repo sekimore/sekimore-vm --ref main
gh workflow run mac-accept.yml --repo sekimore/sekimore-vm --ref main -f reprovision=true
gh workflow run mac-accept.yml --repo sekimore/sekimore-vm --ref main -f gw_image=true
gh workflow run mac-accept.yml --repo sekimore/sekimore-vm --ref main -f walk=true
```

It uses the runner's Homebrew vfkit (`VFKIT=/opt/homebrew/bin/vfkit`) until a build is pinned.
Only `summary.md` is printed in the job log and uploaded; the console (unmasked addresses and
paths) stays in `test/accept/results/console.log` of the workspace until the next checkout
cleans it. The disks stay in `~/.sekimore-vm-accept` between runs; those of `gw_image`
(`accept-gw.sh`) are made anew and removed each time.

## Linux check of the scripts

`accept.ps1`, `accept-gw.ps1`, `lib.ps1` (their shared helpers), `boot.ps1` (the direct boot's rows) and every other `.ps1` here: parse, 5.1 syntax, ASCII, variable spellings:

```
bash test/accept/ps-check-in-docker.sh
```
