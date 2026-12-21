#!/bin/bash
# MEM=1 (Issue #8), in an app VM as root: what the guest says about its memory, and the loads
# mem.sh drives over ssh. Every line it prints goes into a summary row.
#   mem-guest.sh info          kernel config, the balloon device's negotiated features, zram/swap
#   mem-guest.sh state         one line (MiB): total, free, cache, available, anon, swap, zram, balloon
#   mem-guest.sh prep <MiB>    write /var/tmp/mem-load (random data, O_DIRECT: not cached)
#   mem-guest.sh load          read it through the page cache
#   mem-guest.sh drop          sync; echo 3 > /proc/sys/vm/drop_caches
#   mem-guest.sh zram <MiB>    swap on zram (zstd), or a swap file when zram is missing
set -u
LOAD=/var/tmp/mem-load
# test/mem-guest-in-docker.sh points this at a fixture
VIRTIO_DEVICES=${MEM_VIRTIO_DEVICES:-/sys/bus/virtio/devices}

# secs <command...>: run it, print "<seconds>s" (or "failed: <last line>")
secs() {
  _t0=$(date +%s.%N)
  if _o=$("$@" 2>&1); then
    awk -v a="$_t0" -v b="$(date +%s.%N)" 'BEGIN { printf "%.1fs", b - a }'
  else
    echo "failed: $(echo "$_o" | tail -n 1)"
    return 1
  fi
}

# mib <field>: a /proc/meminfo field in MiB
mib() { awk -v f="$1:" '$1 == f { printf "%d", $2 / 1024; exit }' /proc/meminfo; }

# The balloon device: virtio device id 5. Its sysfs "features" are the negotiated bits, one
# character per bit from bit 0 (include/uapi/linux/virtio_balloon.h).
balloon_dev() {
  for _d in "$VIRTIO_DEVICES"/*; do
    [ "$(cat "$_d/device" 2>/dev/null)" = 0x0005 ] && { echo "$_d"; return 0; }
  done
  return 1
}

info() {
  k=$(uname -r)
  echo "kernel: $k"
  cfg=/boot/config-$k
  if [ -r "$cfg" ]; then
    echo "config: $(grep -E '^(# )?CONFIG_(VIRTIO_BALLOON|PAGE_REPORTING|BALLOON_COMPACTION|MEMORY_BALLOON|ZRAM|ZSWAP|VIRTIO_MEM)[= ]' "$cfg" \
      | sed -e 's/^# CONFIG_\([A-Z_]*\) is not set/\1=n/' -e 's/^CONFIG_//' | tr '\n' ' ')"
  else
    echo "config: $cfg not readable"
  fi
  if d=$(balloon_dev); then
    f=$(cat "$d/features" 2>/dev/null)
    names="MUST_TELL_HOST STATS_VQ DEFLATE_ON_OOM FREE_PAGE_HINT PAGE_POISON REPORTING"
    on=; off=; i=0
    for n in $names; do
      if [ "${f:$i:1}" = 1 ]; then on="$on $n"; else off="$off $n"; fi
      i=$((i + 1))
    done
    drv=$(basename "$(readlink "$d/driver" 2>/dev/null)" 2>/dev/null)
    echo "balloon: $(basename "$d") driver ${drv:-none}; negotiated:${on:- none}; not:${off:- none}"
  else
    echo "balloon: no virtio balloon device"
  fi
  o=/sys/module/page_reporting/parameters/page_reporting_order
  if [ -r "$o" ]; then echo "page_reporting_order: $(cat "$o")"
  else echo "page_reporting_order: none (no CONFIG_PAGE_REPORTING)"; fi
  s=$(swapon --show=NAME,TYPE,SIZE,USED --noheadings 2>/dev/null | tr -s ' ' | tr '\n' ';')
  echo "swap: ${s:-none}"
}

state() {
  sw_used=$(( $(mib SwapTotal) - $(mib SwapFree) ))
  z=
  if [ -e /sys/block/zram0/mm_stat ]; then
    # orig_data_size compr_data_size mem_used_total ... (bytes)
    z=$(awk '{ printf ", zram %d->%d MiB", $1 / 1048576, $3 / 1048576 }' /sys/block/zram0/mm_stat)
  fi
  # pages the balloon holds now: its inflate and deflate counters (MemTotal shrinks only when
  # DEFLATE_ON_OOM was not negotiated)
  b=$(awk -v ps="$(getconf PAGESIZE)" '$1 == "balloon_inflate" { i = $2 } $1 == "balloon_deflate" { d = $2 }
           END { if (i != "") printf ", balloon %d MiB (+%s -%s pages)", (i - d) * ps / 1048576, i, d }' /proc/vmstat)
  echo "total $(mib MemTotal), free $(mib MemFree), cache $(( $(mib Cached) + $(mib Buffers) )), available $(mib MemAvailable), anon $(mib AnonPages), swap used $sw_used MiB$z$b"
}

zram() {
  size=$1
  step="modprobe zram"
  if modprobe zram 2>/dev/null; then
    step="zramctl --algorithm zstd"
    if dev=$(zramctl --find --size "${size}M" --algorithm zstd 2>/dev/null); then
      step="mkswap $dev"
      if mkswap "$dev" >/dev/null 2>&1; then
        step="swapon $dev"
        if swapon -p 100 "$dev" 2>/dev/null; then
          echo "zram: $dev ${size} MiB zstd, swap priority 100"
          return 0
        fi
      fi
    fi
  fi
  # a swap file of the same size instead
  f=/var/swap-mem
  if fallocate -l "${size}M" "$f" 2>/dev/null && chmod 600 "$f" && mkswap "$f" >/dev/null 2>&1 && swapon "$f" 2>/dev/null; then
    echo "no zram ($step failed): swap file $f ${size} MiB instead"
    return 0
  fi
  echo "neither zram ($step failed) nor a swap file could be set up"
  return 1
}

case "${1:-}" in
  info) info ;;
  state) state ;;
  prep)
    rm -f "$LOAD"
    secs timeout 600 dd if=/dev/urandom of="$LOAD" bs=1M count="$2" oflag=direct status=none \
      && echo " to write $2 MiB of random data uncached" ;;
  load) secs timeout 600 dd if="$LOAD" of=/dev/null bs=1M status=none && echo " to read $(( $(stat -c %s "$LOAD") / 1048576 )) MiB through the page cache" ;;
  drop) secs sh -c 'sync && echo 3 > /proc/sys/vm/drop_caches' && echo " for sync and drop_caches" ;;
  zram) zram "$2" ;;
  *) echo "usage: $0 info|state|prep MiB|load|drop|zram MiB" >&2; exit 2 ;;
esac
