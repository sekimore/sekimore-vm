#!/bin/bash
# G15 (Issue #44) on aarch64 and Debian's cloud kernel (the Mac's VMs), here, without a Mac: boots
# a Debian 13 VM in QEMU (TCG) as test/onevm-incus-qemu.sh does, and in it (incus-qemu/g15-in-vm.sh):
#   - guest/sync/g15-guest.py against the jailed agent (the arm64 seccomp numbers, the jail on
#     that kernel; the timings are TCG's, not a Mac's)
#   - Incus 6.0.4 with a zone container's settings: what its root can mknod in /work (Incus
#     intercepts mknod), and that the jailed agent never opens those nodes
# Needs docker and deb.debian.org. About 15 minutes. Usage: bash test/g15-incus-qemu.sh
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
KIT=$(dirname "$HERE")
W=$(mktemp -d)
IMG=spike-onevm-incus-qemu
NAME=spike-g15-incus-qemu-$$
trap 'docker rm -f "$NAME" >/dev/null 2>&1; docker run --rm -v "$W:/w" debian:trixie rm -rf /w/* >/dev/null 2>&1; rm -rf "$W"' EXIT
fails=0
# shellcheck disable=SC2016 # the checks are eval'd strings
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }

docker build -q -t "$IMG" - >/dev/null <<'D' || exit 1
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      qemu-system-arm qemu-utils mmdebstrap e2fsprogs ca-certificates && rm -rf /var/lib/apt/lists/*
D
cp "$HERE/incus-qemu/g15-in-vm.sh" "$KIT/guest/sync/sync.py" "$KIT/guest/sync/g15-guest.py" "$W/"
echo "building the container image and the VM disk (mmdebstrap)"
docker run --rm --privileged -v "$W:/w" "$IMG" bash -euc '
  cd /w
  mmdebstrap -q --variant=minbase --include=systemd,systemd-sysv,dbus trixie rootfs.tar http://deb.debian.org/debian
  printf "architecture: aarch64\ncreation_date: %s\nproperties:\n  os: debian\n" "$(date +%s)" > metadata.yaml
  tar -czf meta.tar.gz metadata.yaml
  mkdir vmroot
  mmdebstrap -q --variant=minbase --include=systemd,systemd-sysv,udev,dbus,linux-image-cloud-arm64,incus-base,python3,git,iproute2,procps,kmod,apparmor \
    --customize-hook="cp /w/g15-in-vm.sh /w/sync.py /w/g15-guest.py /w/meta.tar.gz /w/rootfs.tar \"\$1/root/\"" \
    --customize-hook="printf \"[Unit]\nAfter=multi-user.target\n[Service]\nType=oneshot\nExecStart=/bin/bash /root/g15-in-vm.sh\n[Install]\nWantedBy=multi-user.target\n\" > \"\$1/etc/systemd/system/spike-test.service\"; chroot \"\$1\" systemctl enable -q spike-test.service; echo \"/dev/vda / ext4 defaults 0 1\" > \"\$1/etc/fstab\"" \
    --customize-hook="cp \"\$1\"/boot/vmlinuz-* /w/vmlinuz; cp \"\$1\"/boot/initrd.img-* /w/initrd" \
    trixie vmroot http://deb.debian.org/debian
  truncate -s 8G vm.img && mkfs.ext4 -q -d vmroot vm.img && rm -rf vmroot rootfs.tar' || { echo "FAIL  building the VM"; exit 1; }
echo "booting the VM (QEMU TCG)"
docker run --name "$NAME" -v "$W:/w" "$IMG" timeout 2400 qemu-system-aarch64 -machine virt -cpu max -smp 4 -m 4096 \
  -accel tcg,thread=multi -nic none -kernel /w/vmlinuz -initrd /w/initrd -append "root=/dev/vda rw console=ttyAMA0" \
  -drive file=/w/vm.img,format=raw,if=virtio -nographic -no-reboot > "$W/console.log" 2>&1
docker run --rm -v "$W:/w" "$IMG" debugfs -R "cat /root/test.log" /w/vm.img > "$W/test.log" 2>/dev/null
sed -n 's/^TEST //p' "$W/test.log"
echo
r() { grep -q "^TEST $1" "$W/test.log"; }
check "aarch64" 'r "kernel .* aarch64"'
check "g15-guest.py: no FAIL, under the jail (arm64 seccomp filter)" 'r "g15 0 FAIL" && r "g15 g15.jail.process *PASS"'
check "sandbox's root cannot mknod in /work, with Incus's mknod interception on" 'r "mknod c 1:3" && ! r "mknod .*: made"'
check "the jailed agent never sends a device node" 'r "jailed agent: .*sent: none"'
echo
echo "g15-incus-qemu: $fails failed"
[ "$fails" = 0 ]
