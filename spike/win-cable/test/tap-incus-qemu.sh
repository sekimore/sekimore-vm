#!/bin/bash
# The onevm mode's wiring in the zone VM, here, without Windows: does Incus take the forwarder's
# TAP as a container's NIC (nictype=physical, as zone-setup.sh does with a wire), does it carry
# frames there, does it survive "incus restart", and what happens when the forwarder restarts
# (the TAP goes with the process: the container loses its NIC until the new TAP is handed over).
# Boots a Debian 13 VM in QEMU (TCG, no KVM) inside a container, with Incus and sekivm-cable;
# unix sockets stand in for vsock (test/tap-incus/in-vm.sh). Needs docker and deb.debian.org.
# About 15 minutes. Usage: bash test/tap-incus-qemu.sh
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
case $(uname -m) in
  aarch64|arm64) A=arm64; Q="qemu-system-aarch64 -machine virt -cpu max"; CON=ttyAMA0; K=linux-image-cloud-arm64; QP=qemu-system-arm; IA=aarch64 ;;
  x86_64) A=amd64; Q="qemu-system-x86_64 -machine q35 -cpu max"; CON=ttyS0; K=linux-image-cloud-amd64; QP=qemu-system-x86; IA=x86_64 ;;
  *) echo "arch $(uname -m)"; exit 2 ;;
esac
W=$(mktemp -d)
IMG=spike-tap-incus-qemu-$A
NAME=spike-tap-incus-qemu-$$
trap 'docker rm -f "$NAME" >/dev/null 2>&1; docker run --rm -v "$W:/w" debian:trixie rm -rf /w/* >/dev/null 2>&1; rm -rf "$W"' EXIT
fails=0
# shellcheck disable=SC2016 # the checks are eval'd strings
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }
timeout 600 bash "$here/test/go.sh" build -trimpath -o "bin/sekivm-cable-linux-$A" . || { echo "go build failed"; exit 1; }
cp "$here/bin/sekivm-cable-linux-$A" "$W/sekivm-cable"
cp "$here/test/tap-incus/in-vm.sh" "$W/"
docker build --network host -q -t "$IMG" - >/dev/null <<D || exit 1
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      $QP qemu-utils mmdebstrap e2fsprogs ca-certificates && rm -rf /var/lib/apt/lists/*
D
echo "building the container image and the VM disk (mmdebstrap)"
# shellcheck disable=SC2016 # expanded in the container
timeout 1800 docker run --rm --privileged --network host -v "$W:/w" -e IA="$IA" -e K="$K" "$IMG" bash -euc '
  cd /w
  mmdebstrap -q --variant=minbase --include=systemd,systemd-sysv,dbus,iproute2,iputils-ping \
    trixie rootfs.tar http://deb.debian.org/debian
  printf "architecture: %s\ncreation_date: %s\nproperties:\n  os: debian\n" "$IA" "$(date +%s)" > metadata.yaml
  tar -czf meta.tar.gz metadata.yaml
  mkdir vmroot
  mmdebstrap -q --variant=minbase --include=systemd,systemd-sysv,udev,dbus,$K,incus-base,iproute2,iputils-ping,kmod,apparmor,procps \
    --customize-hook="cp /w/in-vm.sh /w/sekivm-cable /w/meta.tar.gz /w/rootfs.tar \"\$1/root/\"" \
    --customize-hook="printf \"[Unit]\nAfter=multi-user.target\n[Service]\nType=oneshot\nExecStart=/bin/bash /root/in-vm.sh\n[Install]\nWantedBy=multi-user.target\n\" > \"\$1/etc/systemd/system/spike-test.service\"; chroot \"\$1\" systemctl enable -q spike-test.service; echo \"/dev/vda / ext4 defaults 0 1\" > \"\$1/etc/fstab\"" \
    --customize-hook="cp \"\$1\"/boot/vmlinuz-* /w/vmlinuz; cp \"\$1\"/boot/initrd.img-* /w/initrd" \
    trixie vmroot http://deb.debian.org/debian
  truncate -s 6G vm.img && mkfs.ext4 -q -d vmroot vm.img && rm -rf vmroot rootfs.tar' || { echo "FAIL  building the VM"; exit 1; }
echo "booting the VM (QEMU TCG)"
# shellcheck disable=SC2086 # Q is a command line
docker run --name "$NAME" -v "$W:/w" "$IMG" timeout 1500 $Q -smp 4 -m 3072 \
  -accel tcg,thread=multi -nic none -kernel /w/vmlinuz -initrd /w/initrd -append "root=/dev/vda rw console=$CON" \
  -drive file=/w/vm.img,format=raw,if=virtio -nographic -no-reboot > "$W/console.log" 2>&1
docker run --rm -v "$W:/w" "$IMG" debugfs -R "cat /root/test.log" /w/vm.img > "$W/test.log" 2>/dev/null
sed -n 's/^TEST //p' "$W/test.log"
echo
r() { grep -q "^TEST $1" "$W/test.log"; }
check "the zone VM bootstraps over the TAP (wire a, before it is given away)" 'r "bootstrap ok"'
check "Incus takes the TAP as the container's NIC (nictype=physical)" 'r "device add ok"'
check "frames cross: sandbox pings the gw side over the TAP" 'r "physical tap ok"'
check "the TAP left the zone VM's own netns" 'r "vm-netns: wire-a gone"'
check "incus restart: the TAP comes back into the container" 'r "restart ok"'
grep "^TEST fwd restart\|^TEST after fwd restart" "$W/test.log" | sed 's/^TEST /INFO  /'
check "after a forwarder restart, handing the new TAP over again reconnects the running container" 'r "re-add ok"'
r DONE || { echo "FAIL  the VM did not finish; console:"; tail -n 20 "$W/console.log"; fails=$((fails + 1)); }
echo
echo "tap-incus-qemu: $fails failed"
[ "$fails" = 0 ]
