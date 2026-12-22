#!/bin/bash
# ONEVM=1: the vsock seccomp rule on a real Incus 6.0.4 (Debian 13), here, without a Mac. Docker
# Desktop's cgroups are threaded, so Incus cannot start a container in a Docker container; this
# boots a Debian 13 VM in QEMU (TCG, no KVM needed) inside one, with the cloud kernel, and in it:
#   - a container with the bare rule as raw.seccomp: does not start ("Invalid version")
#   - one with Incus's generated policy plus the rule (what zone-setup.sh does): starts;
#     socket(AF_VSOCK) fails with EAFNOSUPPORT, AF_INET and AF_UNIX work, ssh through a proxy
#     device answers, docker in it runs a nested container (which inherits the filter)
# Needs docker and deb.debian.org. About 10 minutes. Usage: bash test/onevm-incus-qemu.sh
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
RULE=$(sed -n "s/^VSOCK_DENY='\(.*\)'$/\1/p" "$HERE/../guest/onevm/zone-setup.sh")
[ -n "$RULE" ] || { echo "no VSOCK_DENY in zone-setup.sh"; exit 2; }
W=$(mktemp -d)
IMG=spike-onevm-incus-qemu
NAME=spike-onevm-incus-qemu-$$
trap 'docker rm -f "$NAME" >/dev/null 2>&1; docker run --rm -v "$W:/w" debian:trixie rm -rf /w/* >/dev/null 2>&1; rm -rf "$W"' EXIT
fails=0
# shellcheck disable=SC2016 # the checks are eval'd strings
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }

docker build -q -t "$IMG" - >/dev/null <<'D' || exit 1
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      qemu-system-arm qemu-utils mmdebstrap e2fsprogs ca-certificates && rm -rf /var/lib/apt/lists/*
D
docker pull -q alpine:3.20 >/dev/null && docker save alpine:3.20 -o "$W/alpine.tar"
cp "$HERE/incus-qemu/in-vm.sh" "$W/"
printf '%s\n' "$RULE" > "$W/rule.txt"
echo "building the container image and the VM disk (mmdebstrap)"
docker run --rm --privileged -v "$W:/w" "$IMG" bash -euc '
  cd /w
  mmdebstrap -q --variant=minbase --include=systemd,systemd-sysv,dbus,iproute2,procps,docker.io,docker-cli,openssh-server \
    trixie rootfs.tar http://deb.debian.org/debian
  printf "architecture: aarch64\ncreation_date: %s\nproperties:\n  os: debian\n" "$(date +%s)" > metadata.yaml
  tar -czf meta.tar.gz metadata.yaml
  mkdir vmroot
  mmdebstrap -q --variant=minbase --include=systemd,systemd-sysv,udev,dbus,linux-image-cloud-arm64,incus-base,perl,iproute2,kmod,apparmor,procps \
    --customize-hook="cp /w/in-vm.sh /w/rule.txt /w/meta.tar.gz /w/rootfs.tar /w/alpine.tar \"\$1/root/\"" \
    --customize-hook="printf \"[Unit]\nAfter=multi-user.target\n[Service]\nType=oneshot\nExecStart=/bin/bash /root/in-vm.sh\n[Install]\nWantedBy=multi-user.target\n\" > \"\$1/etc/systemd/system/spike-test.service\"; chroot \"\$1\" systemctl enable -q spike-test.service; echo \"/dev/vda / ext4 defaults 0 1\" > \"\$1/etc/fstab\"" \
    --customize-hook="cp \"\$1\"/boot/vmlinuz-* /w/vmlinuz; cp \"\$1\"/boot/initrd.img-* /w/initrd" \
    trixie vmroot http://deb.debian.org/debian
  truncate -s 8G vm.img && mkfs.ext4 -q -d vmroot vm.img && rm -rf vmroot rootfs.tar' || { echo "FAIL  building the VM"; exit 1; }
echo "booting the VM (QEMU TCG)"
docker run --name "$NAME" -v "$W:/w" "$IMG" timeout 1500 qemu-system-aarch64 -machine virt -cpu max -smp 4 -m 4096 \
  -accel tcg,thread=multi -nic none -kernel /w/vmlinuz -initrd /w/initrd -append "root=/dev/vda rw console=ttyAMA0" \
  -drive file=/w/vm.img,format=raw,if=virtio -nographic -no-reboot > "$W/console.log" 2>&1
# the VM writes its result to /root/test.log on its disk (its serial console is not reliable:
# the incus CLI sends terminal queries to it) and powers off
docker run --rm -v "$W:/w" "$IMG" debugfs -R "cat /root/test.log" /w/vm.img > "$W/test.log" 2>/dev/null
sed -n 's/^TEST //p' "$W/test.log"
echo
r() { grep -q "^TEST $1" "$W/test.log"; }
check "Incus 6.0.4" 'r "incus .*Server version: 6.0.4"'
check "control: the VM's root creates a vsock socket" 'r "control vm-root socket ok"'
check "the bare rule as raw.seccomp does not start (raw.seccomp replaces the whole policy)" 'r "bare START FAILED" && r "bare log: .*Invalid version"'
check "Incus's policy plus the rule: the container starts" 'r "full START OK"'
check "in it, socket(AF_VSOCK) fails with EAFNOSUPPORT" 'r "full .*vsock: socket: Address family not supported by protocol"'
check "AF_INET and AF_UNIX still work" 'r "full .*inet+unix ok"'
check "ssh through the proxy device answers" 'r "full .*proxy ssh banner: SSH-2.0"'
check "docker in it runs a nested container, which has the filter too" 'r "full .*docker: nested-ok" && r "full .*Seccomp_filters:	[2-9]"'
echo
echo "onevm-incus-qemu: $fails failed"
[ "$fails" = 0 ]
