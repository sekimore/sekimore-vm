#!/bin/bash
# Runs in a container with qemu-system-aarch64 (test/image-in-docker.sh): boots the tuned image's
# gw VM and app-a VM under QEMU (TCG, no KVM needed), the way vz boots them: the kernel directly
# with boot.cpio, root / config / data as virtio-blk disks with the same serials, the console
# on hvc0, and one cable between them (a QEMU socket netdev instead of a socketpair). The WAN is
# QEMU's user network. Waits for "SPIKE app-a.done" (after the checks through the gateway).
#   image-qemu.sh <kernel> <boot.cpio> <work dir with vm/gw and vm/app-a> <timeout>
#   image-qemu.sh build <kernel> <builder.cpio> <out dir> <timeout>   the builder VM instead
set -u
vm() {  # vm <dir> <mem> <net args...>
  d=$1; m=$2; shift 2
  : > "$d/serial.log"
  qemu-system-aarch64 -M virt -accel tcg,thread=multi -cpu max -smp 2 -m "$m" -display none -monitor none -serial null \
    -kernel "$K" -initrd "$I" -append "console=hvc0 root=/dev/vda rw quiet" \
    -device virtio-serial-pci -chardev "file,id=c0,path=$d/serial.log" -device virtconsole,chardev=c0 \
    -drive "if=none,id=d0,file=$d/root.raw,format=raw" -device virtio-blk-pci,drive=d0,serial=sekimore-root \
    -drive "if=none,id=d1,file=$d/config.tar,format=raw,readonly=on" -device virtio-blk-pci,drive=d1,serial=sekimore-config \
    -drive "if=none,id=d2,file=$d/data.raw,format=raw" -device virtio-blk-pci,drive=d2,serial=sekimore-data \
    -device virtio-rng-pci "$@" &
}
if [ "$1" = build ]; then
  K=$2; I=$3; o=$4; to=$5
  : > "$o/build-serial.log"
  qemu-system-aarch64 -M virt -accel tcg,thread=multi -cpu max -smp 4 -m 4096 -display none -monitor none -serial null \
    -kernel "$K" -initrd "$I" -append "console=hvc0 quiet sekimore.build=1" -nic none \
    -device virtio-serial-pci -chardev "file,id=c0,path=$o/build-serial.log" -device virtconsole,chardev=c0 \
    -drive "if=none,id=d0,file=$o/gw.raw,format=raw" -device virtio-blk-pci,drive=d0,serial=sekimore-out-gw \
    -drive "if=none,id=d1,file=$o/app.raw,format=raw" -device virtio-blk-pci,drive=d1,serial=sekimore-out-app \
    -device virtio-rng-pci &
  q=$!
  s=$(date +%s)
  while kill -0 $q 2>/dev/null && [ $(( $(date +%s) - s )) -lt "$to" ]; do sleep 2; done
  kill $q 2>/dev/null
  echo "builder VM ran $(( $(date +%s) - s ))s"
  exit 0
fi
K=$1; I=$2; w=$3; to=$4
vm "$w/vm/gw" 2048 -netdev user,id=wan -device virtio-net-pci,netdev=wan,mac=02:5e:c0:00:00:01,romfile= \
  -netdev socket,id=ca,listen=127.0.0.1:47001 -device virtio-net-pci,netdev=ca,mac=02:5e:c0:00:01:01,romfile=
g=$!
sleep 1
vm "$w/vm/app-a" 2048 -netdev socket,id=ca,connect=127.0.0.1:47001 -device virtio-net-pci,netdev=ca,mac=02:5e:c0:00:01:02,romfile=
a=$!
s=$(date +%s)
while [ $(( $(date +%s) - s )) -lt "$to" ]; do
  grep -aq 'SPIKE app-a.done' "$w/vm/app-a/serial.log" && grep -aq 'SPIKE RESULT gw.mem.vm' "$w/vm/gw/serial.log" && break
  if ! kill -0 $g 2>/dev/null || ! kill -0 $a 2>/dev/null; then break; fi
  sleep 2
done
echo "QEMU pair ran $(( $(date +%s) - s ))s"
kill $g $a 2>/dev/null
wait 2>/dev/null
