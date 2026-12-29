#!/bin/bash
# Stands in for guest/disk/disk-check.sh in dry-run.sh (called by shims/ssh with its arguments):
# its output shapes, and what the guest's writes and discards do to the disk files on the "Mac"
# ($SPIKE_WORK/vm/zone/*.raw). root, blk, unc and loop pass discards; nvme does not (both outcomes).
# Sizes: the guest sees a file's size as it was at boot; nvme's after a rescan too.
set -u
z=$SPIKE_WORK/vm/zone
file() { case $1 in root|loop) echo "$z/disk.raw" ;; *) echo "$z/data-$1.raw" ;; esac; }
seen() { echo "$SPIKE_WORK/run/fake-seen-$1"; }
# past the fake base image (64 MiB, not sparse once untarred)
OFF=$((128 << 20))
case $1 in
  info)
    # the sizes the guest saw at boot (info is the first step)
    for t in root blk nvme; do stat -c %s "$(file "$t")" > "$(seen "$t")"; done
    echo "disk.dev.root INFO /dev/vda: discard_max_bytes 4294966784, granularity 4096 (fake)"
    echo "disk.dev.nvme INFO /dev/nvme0n1: discard_max_bytes 0 (fake); no discard: fstrim cannot reach the host"
    echo "kv discard.nvme 0" ;;
  prep) echo "disk.prep.blk PASS ext4 on /dev/vdc (fake)"; echo "disk.prep.nvme PASS ext4 on /dev/nvme0n1 (fake)" ;;
  base) echo "disk.trim.$2.base INFO fstrim (fake)"; [ "$2" = loop ] && echo "kv loopfile 1048576" ;;
  fill)
    [ -n "${FAKE_DISK_FILL_FAIL:-}" ] && [ "$2" = "$FAKE_DISK_FILL_FAIL" ] && { echo "disk.trim.$2.fill FAIL dd: No space left on device (fake)"; exit 1; }
    dd if=/dev/urandom of="$(file "$2")" bs=1M seek=$((OFF >> 20)) count="$3" conv=notrunc,fsync status=none
    echo "disk.trim.$2.fill INFO wrote $3 MiB (fake)"; [ "$2" = loop ] && echo "kv loopfile $((($3 + 1) << 20))" ;;
  free) echo "disk.trim.$2.free INFO deleted (fake)"; [ "$2" = loop ] && echo "kv loopfile 9437184" ;;
  trim)
    [ "$2" = nvme ] || fallocate --punch-hole --offset "$OFF" --length "$((${DISK_FILL_MIB:-8} << 20))" "$(file "$2")"
    echo "disk.trim.$2.fstrim INFO fstrim (fake)"; [ "$2" = loop ] && echo "kv loopfile 1048576" ;;
  size|rescan)
    t=$2
    [ "$1" = rescan ] && [ "$t" = nvme ] && rm -f "$(seen "$t")"
    [ -f "$(seen "$t")" ] || stat -c %s "$(file "$t")" > "$(seen "$t")"
    echo "kv size $(cat "$(seen "$t")")" ;;
  caps)
    echo "disk.caps.journal.vm PASS 60s of a chatty unit: journal +95 MiB with journald's defaults, +31 MiB with SystemMaxUse=32M (fake)"
    echo "disk.caps.docker PASS 60s: 120 MiB by default, 30 MiB in 3 files (fake)" ;;
  overflow)
    [ -n "${FAKE_DISK_HANG:-}" ] && sleep 30
    echo "disk.overflow.full PASS sandbox stopped at its quota (fake)"
    echo "disk.overflow.trusted.build PASS trusted builds (fake)"
    echo "disk.overflow.recover PASS (fake)" ;;
  grow-live) echo "disk.grow.pool PASS incus storage set default size=$2GiB live (fake)"; echo "disk.grow.container PASS root size=$3GiB (fake)" ;;
  grow-fs) echo "disk.grow.root INFO growpart (fake)" ;;
  poweroff)
    # the guest powers off: the VM (its vfkit) goes away, the next boot sees the files' sizes
    rm -f "$SPIKE_WORK"/run/fake-seen-*
    kill -TERM "$(cat "$SPIKE_WORK/run/zone.pid")"
    echo "disk.poweroff INFO in 1s" ;;
  *) echo "fake-disk-check.sh: $*" >&2; exit 2 ;;
esac
exit 0
