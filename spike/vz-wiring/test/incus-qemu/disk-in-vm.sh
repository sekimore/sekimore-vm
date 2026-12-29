#!/bin/bash
# test/disk-incus-qemu.sh, in its VM: Incus with the zone VM's btrfs loop-file pool, sandbox and
# trusted with the zone containers' settings (root size quota, nesting, docker inside), then
# guest/disk/disk-check.sh step by step, as DISK=1 runs it on the Mac. Between the steps it asks
# the host (disk-host.py, over the virtio-serial port "spike") for the allocated size of the
# disk files, and for a live resize of the data disks. Rows: "TEST ..." in /root/test.log.
exec > /root/test.log 2>&1 < /dev/null
say() { echo "TEST $*"; }
exec 3<> /dev/virtio-ports/spike
# ask <request>: one line to the host, its one-line answer
ask() { echo "$*" >&3; read -r _a <&3; echo "$_a"; }
export DISK_COMMON=/root/common.sh DISK_LIB=/root/zone-lib.sh CT_DISK=1GiB DISK_BLOB_MIB=128 \
  DISK_CHATTY_LINES=${DISK_CHATTY_LINES:-2000} DISK_JOURNAL_MAX=8M DISK_OVERFLOW_SECS=900 NESTED_IMAGE=alpine:3.20
# shellcheck disable=SC1091 # the test's own settings (fill size, caps time)
. /root/test.env
# dc "<disk-check.sh args>" [secs]
# shellcheck disable=SC2086 # the step's words
dc() { timeout "${2:-600}" bash /root/disk-check.sh $1 | sed 's/^/TEST /'; }

modprobe btrfs; modprobe loop
for f in /etc/subuid /etc/subgid; do echo 'root:1000000:1000000000' >> "$f"; done
systemctl start incus.socket incus.service
incus admin waitready --timeout 120
incus storage create default btrfs size=6GiB >/dev/null || say "pool FAILED"
incus profile device add default root disk path=/ pool=default >/dev/null
incus image import /root/meta.tar.gz /root/rootfs.tar --alias t >/dev/null
for c in sandbox trusted; do
  incus init t "$c" -c security.nesting=true -c security.syscalls.intercept.mknod=true \
    -c security.syscalls.intercept.setxattr=true -c security.idmap.isolated=true -c security.guestapi=false \
    -c limits.memory=1GiB -c limits.processes=4096 >/dev/null
  incus config device override "$c" root size="$CT_DISK" >/dev/null
  incus start "$c" || say "$c START FAILED"
done
for c in sandbox trusted; do
  for _ in $(seq 1 180); do incus exec "$c" -- docker info >/dev/null 2>&1 && break; sleep 1; done
  incus file push /root/alpine.tar "$c/root/alpine.tar" >/dev/null
  incus exec "$c" -- docker load -i /root/alpine.tar >/dev/null 2>&1 && say "$c docker ready"
done
say "incus $(incus version | tr '\n' ' ')"

dc info
dc prep
for t in root blk nvme loop; do
  dc "base $t"
  m0=$(ask "MEASURE $t")
  dc "fill $t $FILL_MIB"
  m1=$(ask "MEASURE $t")
  dc "free $t"
  m2=$(ask "MEASURE $t")
  dc "trim $t"
  m3=$(ask "MEASURE $t")
  say "measure $t $m0 $m1 $m2 $m3"
done
dc "caps $CAPS_SECS" 900
dc overflow 1500
# a live resize: QEMU's block_resize (vz's answer is the Mac's question). QEMU's NVMe device
# refuses block_resize ("permissions 'resize' ... unshared"): virtio-blk only
a=$(bash /root/disk-check.sh size blk | awk '$2 == "size" { print $3 }')
r=$(ask "GROW blk 1073741824")
sleep 3
b=$(bash /root/disk-check.sh size blk | awk '$2 == "size" { print $3 }')
say "grow blk $a $b ($r)"
# the NVMe rescan path (sysfs) on a real kernel; nothing to see grow here
dc "rescan nvme"
dc "grow-live 8 2"
dc "grow-fs"
say DONE
sync
systemctl poweroff
