# image/build: the published VM images

The gw and zone VM images that `sekimore-vm fetch` takes are built here, on Linux with QEMU, by
`sekimore/sekimore-images` (Issue #240). The steps are the acceptance kit's provisioning
(`test/accept/accept-gw.sh`): the same seed, image scripts and files, over the same control channel.

```
image/build/qemu.sh --arch amd64 --base debian-13-genericcloud-amd64.raw --go /usr/local/go/bin/go --snapshot 20270101T000000Z --out out
python3 image/build/sources.py out/licences.tsv third_party/sekimore-gw/pin.json src 20270101T000000Z
```

| Script | What |
|---|---|
| `qemu.sh` | builds `sekimore-vm` and `sekivm-cable`, boots both provisioning VMs, runs the image stages, takes the gw's kernel and initrd, lists the packages, makes the disks generic, compresses them |
| `apt-snapshot.sh` | as root, on a disk before its first boot: apt takes the packages of snapshot.debian.org at the given time; `generic.sh` puts the image's own sources back |
| `snapshot-zone.py` | the zone's image script with mmdebstrap given the same snapshot, pushed in its place (the kit's recipe hashes the script, so it stays as it is) |
| `inventory.sh` | in each VM: every package of the VM, the containers' image and the app layer, with its source package and the licences of its copyright file |
| `generic.sh` | as root, on a disk whose VM is off: the image's own apt sources, no SSH host keys, machine ID, systemd seed and credential secret, Incus certificate, cloud-init and journal data of the build; lists key-like file names that are left |
| `files.py` | sha256, size and sparse size of each file; `licences.tsv` |
| `sources.py` | the corresponding source: the Debian source package of each version in `licences.tsv` (every `.dsc` checked against snapshot.debian.org's index), the Go modules of Compose and buildx (`go-modules.tsv`, checked against the h1 sums in the programs, or for a program built from vendor/ the sums Go checked against sum.golang.org) with their licence texts, and the sekimore-gw tarball |

`python3 image/build/test_build.py`: the parts that run without a VM or the network (the Go module list, module paths, the h1 sum).

The gw image gets the `gateway.yml` of `sekimore-vm gw-config` with no names allowed (the kit
builds its own with test names): until a project's rules are approved (`sekimore-vm approve`),
the zones reach nothing.

With `--snapshot`, every Debian package comes from snapshot.debian.org at that time: two builds of
one commit and one snapshot take the same packages (the files still differ: time stamps, keys made
at boot). Without it, the mirrors of the day, as the acceptance kit. `licences.tsv` records the
versions, and `sources.py` fetches their sources, from the same snapshot first.
