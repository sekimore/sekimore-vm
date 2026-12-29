#!/bin/bash
# DISK=1 (Issue #34): the guest side on a real Incus (Debian 13), here, without a Mac. As
# test/onevm-incus-qemu.sh: a Debian 13 VM in QEMU (TCG) inside a Docker container, with the
# zone VM's btrfs loop-file pool and two containers (root size quota, docker inside), and
# guest/disk/disk-check.sh step by step. QEMU's disks pass discards to the files (discard=unmap):
# this checks the chain btrfs -> loop -> ext4 -> virtio-blk / NVMe -> the host file and how the
# script measures it, not what vz does (only the Mac can tell). The VM's requests between the
# steps (the files' allocated size, a live resize) go to test/incus-qemu/disk-host.py over a
# virtio-serial port.
# Needs docker and deb.debian.org. About 40 minutes. Usage: bash test/disk-incus-qemu.sh
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
G=$HERE/../guest
W=$(mktemp -d)
IMG=spike-disk-incus-qemu
NAME=spike-disk-incus-qemu-$$
FILL_MIB=${FILL_MIB:-256}
CAPS_SECS=${CAPS_SECS:-40}
trap 'docker rm -f "$NAME" >/dev/null 2>&1; docker run --rm -v "$W:/w" debian:trixie rm -rf /w/* >/dev/null 2>&1; rm -rf "$W"' EXIT
fails=0
# shellcheck disable=SC2016 # the checks are eval'd strings
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }

docker build -q -t "$IMG" - >/dev/null <<'D' || exit 1
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      qemu-system-arm qemu-utils mmdebstrap e2fsprogs ca-certificates python3 && rm -rf /var/lib/apt/lists/*
D
docker pull -q alpine:3.20 >/dev/null && docker save alpine:3.20 -o "$W/alpine.tar"
cp "$HERE/incus-qemu/disk-in-vm.sh" "$HERE/incus-qemu/disk-host.py" "$G/disk/disk-check.sh" "$G/common.sh" "$G/onevm/zone-lib.sh" "$W/"
printf 'FILL_MIB=%s\nCAPS_SECS=%s\n' "$FILL_MIB" "$CAPS_SECS" > "$W/test.env"
echo "building the container image and the VM disk (mmdebstrap)"
docker run --rm --privileged -v "$W:/w" "$IMG" bash -euc '
  cd /w
  mmdebstrap -q --variant=minbase --include=systemd,systemd-sysv,dbus,iproute2,procps,docker.io,docker-cli \
    trixie rootfs.tar http://deb.debian.org/debian
  printf "architecture: aarch64\ncreation_date: %s\nproperties:\n  os: debian\n" "$(date +%s)" > metadata.yaml
  tar -czf meta.tar.gz metadata.yaml
  mkdir vmroot
  mmdebstrap -q --variant=minbase --include=systemd,systemd-sysv,udev,dbus,linux-image-cloud-arm64,incus-base,btrfs-progs,e2fsprogs,cloud-guest-utils,iproute2,kmod,apparmor,procps \
    --customize-hook="cp /w/disk-in-vm.sh /w/disk-check.sh /w/common.sh /w/zone-lib.sh /w/test.env /w/meta.tar.gz /w/rootfs.tar /w/alpine.tar \"\$1/root/\"" \
    --customize-hook="printf \"[Unit]\nAfter=multi-user.target\n[Service]\nType=oneshot\nExecStart=/bin/bash /root/disk-in-vm.sh\n[Install]\nWantedBy=multi-user.target\n\" > \"\$1/etc/systemd/system/spike-test.service\"; chroot \"\$1\" systemctl enable -q spike-test.service; echo \"/dev/vda / ext4 defaults 0 1\" > \"\$1/etc/fstab\"" \
    --customize-hook="cp \"\$1\"/boot/vmlinuz-* /w/vmlinuz; cp \"\$1\"/boot/initrd.img-* /w/initrd" \
    trixie vmroot http://deb.debian.org/debian
  truncate -s 16G vm.img && mkfs.ext4 -q -E nodiscard -d vmroot vm.img && rm -rf vmroot rootfs.tar
  truncate -s 4G blk.img nvme.img' || { echo "FAIL  building the VM"; exit 1; }
echo "booting the VM (QEMU TCG)"
docker run --name "$NAME" -v "$W:/w" "$IMG" bash -c '
  timeout 3600 qemu-system-aarch64 -machine virt -cpu max -smp 4 -m 4096 -accel tcg,thread=multi -nic none \
    -kernel /w/vmlinuz -initrd /w/initrd -append "root=/dev/vda rw console=ttyAMA0" \
    -drive file=/w/vm.img,format=raw,if=none,id=root,discard=unmap -device virtio-blk-pci,drive=root \
    -drive file=/w/blk.img,format=raw,if=none,id=blk,discard=unmap -device virtio-blk-pci,drive=blk,serial=sekimore-blk \
    -drive file=/w/nvme.img,format=raw,if=none,id=nv,discard=unmap -device nvme,drive=nv,serial=spike-nvme \
    -device virtio-serial-pci -chardev socket,id=sp,path=/w/port.sock,server=on,wait=off \
    -device virtserialport,chardev=sp,name=spike -qmp unix:/w/qmp.sock,server=on,wait=off \
    -nographic -no-reboot > /w/console.log 2>&1 &
  q=$!
  python3 /w/disk-host.py --port /w/port.sock --qmp /w/qmp.sock --file root=/w/vm.img --file blk=/w/blk.img \
    --file nvme=/w/nvme.img --drive blk=blk --drive nvme=nv 2> /w/host.log &
  wait $q'
docker run --rm -v "$W:/w" "$IMG" debugfs -R "cat /root/test.log" /w/vm.img > "$W/test.log" 2>/dev/null
sed -n 's/^TEST //p' "$W/test.log"
echo
r() { grep -q "^TEST $1" "$W/test.log"; }
fill=$((FILL_MIB * 1048576))
# returned <target>: the fill grew the file by most of FILL_MIB and the fstrim took most of it back
returned() {
  # shellcheck disable=SC2046 # four numbers
  set -- $(sed -n "s/^TEST measure $1 //p" "$W/test.log")
  [ $# = 4 ] && [ $(($2 - $1)) -ge $((fill * 8 / 10)) ] && [ $(($2 - $4)) -ge $((fill * 8 / 10)) ]
}
# loopfile_back: the loop file's allocation after the delete is back near where it was before the fill
loopfile_back() {
  # shellcheck disable=SC2046 # four numbers
  set -- $(sed -n 's/^TEST kv loopfile //p' "$W/test.log" | tail -n 4)
  [ $# = 4 ] && [ $(($2 - $1)) -ge $((fill * 8 / 10)) ] && [ $(($2 - $3)) -ge $((fill * 8 / 10)) ]
}
check "the containers run docker" 'r "sandbox docker ready" && r "trusted docker ready"'
check "info: discard limits of vda, the blk and NVMe disks, the loop device" 'r "disk.dev.root INFO /dev/vda: discard_max_bytes [1-9]" && r "disk.dev.blk INFO /dev/vd.: discard_max_bytes [1-9]" && r "disk.dev.nvme INFO /dev/nvme0n1: discard_max_bytes [1-9]" && r "disk.pool INFO default: btrfs on /dev/loop"'
check "prep: ext4 on both data disks" 'r "disk.prep.blk PASS" && r "disk.prep.nvme PASS"'
for t in root blk nvme loop; do
  # shellcheck disable=SC2016 # eval'd by check
  check "trim $t: the fill reached the file, fstrim gave it back" 'returned $t'
done
check "loop: btrfs's async discard punched the loop file after the delete (kv loopfile goes down)" 'loopfile_back'
check "loop: fstrim of the pool and of / (after the sync)" 'r "disk.trim.loop.fstrim INFO fstrim: btrfs pool: .* trimmed; then /: /: [1-9].* trimmed"'
check "caps: journald capped in the VM and in sandbox" 'r "disk.caps.journal.vm PASS" && r "disk.caps.journal.sandbox PASS"'
check "caps: docker log-opts cap the chatty container" 'r "disk.caps.docker PASS"'
check "overflow: sandbox stops at its quota" 'r "disk.overflow.full PASS"'
check "overflow: trusted writes and builds, the VM writes, incusd answers" 'r "disk.overflow.trusted.write PASS" && r "disk.overflow.trusted.build PASS" && r "disk.overflow.vm.write PASS" && r "disk.overflow.incusd PASS"'
check "overflow: sandbox recovers after the cleanup" 'r "disk.overflow.recover PASS"'
check "grow: QEMU's live resize reaches the guest (virtio-blk)" 'r "grow blk 4294967296 5368709120"'
check "grow: the NVMe rescan finds the controller's sysfs file" 'r "disk.rescan.nvme INFO rescan_controller on nvme[0-9]"'
check "grow: resize2fs online on the grown disk; the other: nothing to grow" 'r "disk.grow.blk.fs PASS" && r "disk.grow.nvme.fs INFO .*nothing to grow"'
check "grow: the loop-file pool grows live" 'r "disk.grow.pool PASS"'
check "grow: sandbox's root size goes up live (qgroup, then a write of the old size)" 'r "disk.grow.container PASS"'
check "grow: after the live steps, growpart and resize2fs of / (nothing to grow), sandbox running" 'r "disk.grow.root INFO growpart" && r "disk.grow.container.boot INFO sandbox came back by itself"'
check "caps: the journal's defaults and storage reported" 'r "disk.caps.journal.vm.default INFO persistent (/var/log/journal); journald: .*max"'
echo
echo "disk-incus-qemu: $fails failed"
[ "$fails" = 0 ]
