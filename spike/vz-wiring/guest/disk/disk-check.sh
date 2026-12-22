#!/bin/bash
# DISK=1 (Issue #34): disk growth in the zone VM, one step per call, run as root in the zone VM
# by the host (disk.sh, over ssh) or by test/incus-qemu/disk-in-vm.sh. The host measures the disk
# files on the Mac between the steps. Prints rows "disk.<step> PASS|FAIL|INFO <detail>" and values
# "kv <key> <value>". Every step bounds itself with timeout.
#
#   disk-check.sh info                    the devices' discard limits, mount options, the pool
#   disk-check.sh prep                    ext4 on the data disks (fstab, nofail), the vsock ssh
#                                         listener as a unit that survives a restart
#   disk-check.sh base|fill|free|trim <target> [MiB]
#                                         target: root (the VM's ext4), blk (virtio-blk data
#                                         disk), unc (the same, uncached: DISK_CACHE=1), nvme
#                                         (NVMe data disk), loop (sandbox's root on the btrfs
#                                         loop-file pool on the VM's root)
#   disk-check.sh size <target>           its size now (blockdev), "kv size <bytes>"
#   disk-check.sh rescan <target>         ask the driver to read the capacity again
#   disk-check.sh caps <secs>             journald and docker log caps, uncapped against capped
#   disk-check.sh overflow                fill sandbox to its quota; trusted, the VM, incusd; cleanup
#   disk-check.sh grow-live <pool GiB> <container root GiB>   (while the VM runs)
#   disk-check.sh grow-fs                                     (after the restart)
#                                         grow the filesystems, the pool and sandbox's root live
#   disk-check.sh poweroff                power the VM off in a second (the host restarts it)
# Env (/etc/spike/env when present): ZONE_CONTAINERS ("name,mac,n ..."; sandbox first) CT_DISK
#   NESTED_IMAGE DISK_CHATTY_LINES (lines per 0.1 s of the chatty logger) DISK_JOURNAL_MAX
#   DISK_OVERFLOW_SECS DISK_BLOB_MIB (each overflow build's layer) DISK_COMMON (common.sh)
#   DISK_LIB (zone-lib.sh)
set -o pipefail
# shellcheck disable=SC1091 # written by cloud-init
[ -f /etc/spike/env ] && . /etc/spike/env
# shellcheck source=SCRIPTDIR/../common.sh
. "${DISK_COMMON:-/opt/spike/common.sh}"
# shellcheck source=SCRIPTDIR/../onevm/zone-lib.sh
. "${DISK_LIB:-/opt/spike/onevm/zone-lib.sh}"
S=sandbox; T=trusted
if [ -n "${ZONE_CONTAINERS:-}" ]; then
  S=$(echo "$ZONE_CONTAINERS" | awk '{ split($1, a, ","); print a[1] }')
  T=$(echo "$ZONE_CONTAINERS" | awk '{ split($2, a, ","); print a[1] }')
fi
NESTED_IMAGE=${NESTED_IMAGE:-alpine:3.20}
CHATTY_LINES=${DISK_CHATTY_LINES:-1000}
JOURNAL_MAX=${DISK_JOURNAL_MAX:-32M}
POOL=default
MNT=/mnt/spike-disk
FILL=spike-disk-fill

row() { _s=$1; _st=$2; shift 2; echo "disk.$_s $_st $*"; }
kv() { echo "kv $1 $2"; }
mib() { awk -v b="$1" 'BEGIN { printf "%.0f", b / 1048576 }'; }
# one line, at most 160 characters (rows go into a table)
line() { tr '\n' ' ' | sed 's/  */ /g; s/ $//' | cut -c1-"${1:-160}"; }

# dev_of <target>: the block device (/dev/...) under it
dev_of() {
  case $1 in
    root|loop) _p=$(findmnt -no SOURCE /); _k=$(lsblk -no PKNAME "$_p" 2>/dev/null | head -n 1)
               [ -n "$_k" ] && echo "/dev/$_k" || echo "$_p" ;;
    blk|unc) for _d in /sys/block/vd*; do
           [ "$(cat "$_d/serial" 2>/dev/null)" = "sekimore-$1" ] && { echo "/dev/${_d##*/}"; return 0; }
         done
         [ -e "/dev/disk/by-id/virtio-sekimore-$1" ] && readlink -f "/dev/disk/by-id/virtio-sekimore-$1" ;;
    nvme) for _d in /sys/block/nvme*n1; do [ -e "$_d" ] && { echo "/dev/${_d##*/}"; return 0; }; done ;;
  esac
}
# part_of <target>: what the filesystem is on (root: the partition)
part_of() { case $1 in root|loop) findmnt -no SOURCE / ;; *) dev_of "$1" ;; esac; }
pool_mnt() { echo "/var/lib/incus/storage-pools/$POOL"; }
pool_src() { incus storage get "$POOL" source 2>/dev/null; }
# the loop file of the pool, its loop device
pool_file() {
  _f=$(pool_src)
  if [ -f "$_f" ]; then echo "$_f"; else ls /var/lib/incus/disks/"$POOL".img 2>/dev/null; fi
}
pool_loop() { losetup -j "$(pool_file)" -O NAME -n 2>/dev/null | head -n 1; }
# alloc <file>: bytes allocated to it (st_blocks), as the host measures its disk files
alloc() { echo $(( $(stat -c %b "$1" 2>/dev/null || echo 0) * $(stat -c %B "$1" 2>/dev/null || echo 512) )); }

# dq <dev>: its queue's discard limits, one phrase
dq() {
  _q=/sys/block/${1##*/}/queue
  [ -d "$_q" ] || { echo "no $_q"; return; }
  echo "discard_max_bytes $(cat "$_q/discard_max_bytes"), granularity $(cat "$_q/discard_granularity"), write_zeroes_max_bytes $(cat "$_q/write_zeroes_max_bytes" 2>/dev/null || echo '?'), size $(mib "$(blockdev --getsize64 "$1" 2>/dev/null || echo 0)") MiB"
}

info() {
  for t in root blk unc nvme; do
    d=$(dev_of "$t")
    if [ -z "$d" ]; then [ "$t" = unc ] || row "dev.$t" INFO "no device"; continue; fi
    m=$(cat "/sys/block/${d##*/}/queue/discard_max_bytes" 2>/dev/null || echo 0)
    kv "discard.$t" "$m"
    row "dev.$t" INFO "$d: $(dq "$d")$([ "$m" = 0 ] && echo '; no discard: fstrim cannot reach the host')"
  done
  # how discards are sent: an fs mount option (online) or fstrim (the timer, or the agent)
  row mount.root INFO "/ $(findmnt -no SOURCE,FSTYPE,OPTIONS / | line); fstrim.timer $(systemctl is-enabled fstrim.timer 2>/dev/null) ($(systemctl show -p NextElapseUSecRealtime --value fstrim.timer 2>/dev/null | line 40))"
  if f=$(pool_file) && [ -n "$f" ]; then
    l=$(pool_loop)
    row pool INFO "$POOL: btrfs on $l, loop file $f ($(mib "$(stat -c %s "$f")") MiB, $(mib "$(alloc "$f")") MiB allocated); loop queue: $(dq "$l"); dio $(cat "/sys/block/${l##*/}/loop/dio" 2>/dev/null || echo '?'); mount $(findmnt -no OPTIONS "$(pool_mnt)" | line 120)"
    kv discard.loop "$(cat "/sys/block/${l##*/}/queue/discard_max_bytes" 2>/dev/null || echo 0)"
  else
    row pool INFO "no loop-file pool ($(incus storage show "$POOL" 2>&1 | line 120))"
  fi
}

# the vsock ssh listener (zone-setup.sh's is a transient unit) and the data disks, kept across a restart
prep() {
  ok=1
  cat > /etc/systemd/system/spike-vsock-22b.service <<'U'
[Unit]
Description=ssh over vsock 22 (DISK=1, survives a restart)
[Service]
ExecStartPre=-/sbin/modprobe vmw_vsock_virtio_transport
ExecStart=/usr/bin/socat VSOCK-LISTEN:22,fork,reuseaddr TCP:127.0.0.1:22
Restart=always
RestartSec=1
StartLimitIntervalSec=0
[Install]
WantedBy=multi-user.target
U
  systemctl daemon-reload && systemctl enable -q spike-vsock-22b.service || ok=
  for t in blk unc nvme; do
    d=$(dev_of "$t")
    [ -n "$d" ] || { [ "$t" = unc ] || row "prep.$t" INFO "no device"; continue; }
    mkdir -p "$MNT-$t"
    findmnt -n "$MNT-$t" >/dev/null && continue
    # nodiscard: mkfs would discard the whole device first; the base trim does that, timed
    if timeout 120 mkfs.ext4 -q -F -E nodiscard -L "spike-$t" "$d" && mount "$d" "$MNT-$t"; then
      grep -q " $MNT-$t " /etc/fstab || echo "LABEL=spike-$t $MNT-$t ext4 defaults,nofail 0 2" >> /etc/fstab
      row "prep.$t" PASS "ext4 on $d at $MNT-$t ($(findmnt -no OPTIONS "$MNT-$t"))"
    else row "prep.$t" FAIL "mkfs.ext4 or mount of $d failed"; ok=; fi
  done
  [ -n "$ok" ]
}

# where a target's fill file goes; loop: in sandbox's root (cx)
fill_path() { case $1 in root|loop) echo "/var/tmp/$FILL" ;; *) echo "$MNT-$1/$FILL" ;; esac; }
fstrim_of() { case $1 in root) echo / ;; loop) pool_mnt ;; *) echo "$MNT-$1" ;; esac; }
# trim1 <mountpoint>: fstrim, "N bytes" or the error
trim1() {
  _o=$(timeout 300 fstrim -v "$1" 2>&1); _r=$?
  echo "$_o" | line 120
  return $_r
}

base() {
  t=$1
  o=$(trim1 "$(fstrim_of "$t")"); r=$?
  [ "$t" = loop ] && { o="$o; / $(trim1 /)"; kv loopfile "$(alloc "$(pool_file)")"; }
  if [ $r = 0 ]; then row "trim.$t.base" INFO "fstrim before the fill (frees what the image left): $o"
  else row "trim.$t.base" INFO "fstrim failed: $o"; fi
}

fill() {
  t=$1; n=${2:-1024}; p=$(fill_path "$t")
  # random data: nothing on the way can compress or skip it
  st=$(date +%s.%N)
  if [ "$t" = loop ]; then
    o=$(cx "$S" timeout 600 dd if=/dev/urandom of="$p" bs=1M count="$n" conv=fsync status=none 2>&1); r=$?
    btrfs filesystem sync "$(pool_mnt)" >/dev/null 2>&1; sync
    kv loopfile "$(alloc "$(pool_file)")"
  else
    o=$(timeout 600 dd if=/dev/urandom of="$p" bs=1M count="$n" conv=fsync status=none 2>&1); r=$?
    sync
  fi
  s=$(awk -v a="$st" -v b="$(date +%s.%N)" 'BEGIN { printf "%.1f", b - a }')
  if [ $r = 0 ]; then row "trim.$t.fill" INFO "wrote $n MiB of random data to $p$([ "$t" = loop ] && echo " in $S") in ${s}s"
  else row "trim.$t.fill" FAIL "dd of $n MiB to $p: $(echo "$o" | line 120)"; fi
  return $r
}

free_fill() {
  t=$1; p=$(fill_path "$t")
  if [ "$t" = loop ]; then
    cx "$S" rm -f "$p"; cx "$S" sync
    btrfs filesystem sync "$(pool_mnt)" >/dev/null 2>&1; sync
    # btrfs's async discard (on by default for a device that takes discards) sends a freed
    # extent's discard about 2 minutes after the free: wait for it, then the loop file shows it
    sleep "${DISK_ASYNC_WAIT:-150}"
    kv loopfile "$(alloc "$(pool_file)")"
  else
    rm -f "$p"; sync
  fi
  row "trim.$t.free" INFO "deleted $p (no fstrim yet$([ "$t" = loop ] && echo ", ${DISK_ASYNC_WAIT:-150}s for btrfs's async discard"))"
}

trim() {
  t=$1
  o=$(trim1 "$(fstrim_of "$t")"); r=$?
  if [ "$t" = loop ]; then
    kv loopfile "$(alloc "$(pool_file)")"
    # the loop file's punched blocks are free in ext4 once its journal commits: fstrim before
    # that skips them
    sync
    o2=$(trim1 /); r2=$?
    o="btrfs pool: $o; then /: $o2"; [ $r = 0 ] && r=$r2
  fi
  if [ $r = 0 ]; then row "trim.$t.fstrim" INFO "fstrim: $o"; else row "trim.$t.fstrim" FAIL "fstrim: $o"; fi
}

size() {
  d=$(dev_of "$1"); [ -n "$d" ] || { row "size.$1" FAIL "no device"; return 1; }
  kv size "$(blockdev --getsize64 "$d")"
  kv dmesg "$(dmesg 2>/dev/null | grep -iE "${d##*/}.*(capacity|new size|size change)|${d##*/}: detected capacity" | tail -n 1 | line 120)"
}

rescan() {
  d=$(dev_of "$1")
  case $1 in
    nvme) c=$(basename "$(readlink -f "/sys/block/${d##*/}/device")" 2>/dev/null)
          if [ -w "/sys/class/nvme/$c/rescan_controller" ]; then echo 1 > "/sys/class/nvme/$c/rescan_controller"; sleep 2; row "rescan.nvme" INFO "rescan_controller on $c"
          else row "rescan.nvme" INFO "no rescan_controller for $d"; fi ;;
    *) # virtio-blk has no rescan: the device announces a new capacity with a config interrupt
       # (Linux then logs "new size"); BLKRRPART re-reads only the partition table
       blockdev --rereadpt "$d" 2>/dev/null
       row "rescan.$1" INFO "virtio-blk has no rescan (capacity changes come as a config interrupt); BLKRRPART on $d" ;;
  esac
  size "$1"
}

# ---- caps --------------------------------------------------------------------------------------
# chatty: what the chatty logger runs (CHATTY_LINES lines of ~100 bytes every 0.1 s)
chatty() { echo "while :; do i=0; while [ \$i -lt $CHATTY_LINES ]; do echo \"chatty \$i 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789\"; i=\$((i + 1)); done; sleep 0.1; done"; }
# jdu <in>: bytes of the journal (persistent and volatile), in the VM ("") or a container
jdu() { $1 sh -c 'du -sb /var/log/journal /run/log/journal 2>/dev/null' | awk '{ s += $1 } END { print s + 0 }'; }
# jmax <in>: what journald says it may use
jmax() { $1 sh -c 'journalctl -b -u systemd-journald -o cat --no-pager 2>/dev/null | grep -iE "journal.* is .*max" | tail -n 2' | line 200; }
# jstore <in>: where the journal is kept
jstore() { $1 sh -c 'if [ -d /var/log/journal ]; then echo "persistent (/var/log/journal)"; else echo "volatile (/run/log/journal)"; fi'; }

# journal_run <in> <label> <secs>: the chatty logger as a unit for secs. Prints "<journal bytes
# before> <after> <lines of the unit kept>" (-1 when the unit did not start). (No variables named
# like zone-lib.sh's: cx sets _c, wait_for _n and _i.)
journal_run() {
  jin=$1; jl=$2; jsecs=$3
  $jin journalctl --rotate >/dev/null 2>&1; $jin journalctl --vacuum-time=1s >/dev/null 2>&1
  ja=$(jdu "$jin")
  # no rate limit for this unit: the raw volume (journald's default limit, 10000 per 30 s, would
  # make the uncapped case look capped)
  if ! $jin systemd-run -q --unit="spike-chatty-$jl" -p LogRateLimitIntervalSec=0 sh -c "$(chatty)" >/dev/null 2>&1; then
    echo "-1 -1 0"; return
  fi
  sleep "$jsecs"
  $jin systemctl stop "spike-chatty-$jl" >/dev/null 2>&1
  $jin journalctl --sync >/dev/null 2>&1; sleep 1
  jb=$(jdu "$jin")
  jn=$($jin sh -c "journalctl -u spike-chatty-$jl -o cat --no-pager 2>/dev/null | wc -l")
  echo "$ja $jb $jn"
}

# caps_journal <where> <in> <secs>: journald's defaults against SystemMaxUse=JOURNAL_MAX, the same
# chatty unit for secs each. The journal's size at the end is what counts: a cap deletes the oldest
# files, so the growth alone says nothing.
caps_journal() {
  jw=$1; jin2=$2; jsecs2=$3
  row "caps.journal.$jw.default" INFO "$(jstore "$jin2"); journald: $(jmax "$jin2" | cut -c1-200)"
  read -r ua ub un <<EOF
$(journal_run "$jin2" u "$jsecs2")
EOF
  cap=$(numfmt --from=iec "$JOURNAL_MAX" 2>/dev/null || echo 33554432)
  # a quarter of the cap per file: journald deletes whole archived files
  jf=$(( cap / 4 ))
  $jin2 sh -c "mkdir -p /etc/systemd/journald.conf.d && printf '[Journal]\nSystemMaxUse=$cap\nSystemMaxFileSize=$jf\nRuntimeMaxUse=$cap\nRuntimeMaxFileSize=$jf\n' > /etc/systemd/journald.conf.d/spike-cap.conf && systemctl restart systemd-journald"
  sleep 2
  read -r ca cb cn <<EOF
$(journal_run "$jin2" c "$jsecs2")
EOF
  $jin2 sh -c 'rm -f /etc/systemd/journald.conf.d/spike-cap.conf; systemctl restart systemd-journald'
  kv "journal.$jw.uncapped" "$ub"; kv "journal.$jw.capped" "$cb"
  d="${jsecs2}s of a chatty unit: the journal $(mib "$ua") -> $(mib "$ub") MiB with journald's defaults ($un lines kept), $(mib "$ca") -> $(mib "$cb") MiB with SystemMaxUse=$JOURNAL_MAX ($cn lines kept)"
  if [ "$ub" -lt 0 ] || [ "$cb" -lt 0 ]; then row "caps.journal.$jw" FAIL "the chatty unit did not start (systemd-run)"
  elif [ "$cb" -gt $(( cap + cap / 4 )) ]; then row "caps.journal.$jw" FAIL "$d: over the cap"
  elif [ "$ub" -le "$cap" ]; then row "caps.journal.$jw" INFO "$d: the defaults stayed under the cap too (not exercised; raise DISK_CAP_SECS or DISK_CHATTY_LINES)"
  else row "caps.journal.$jw" PASS "$d"; fi
}

# docker_logs <c> <name>: bytes of that nested container's log files
docker_logs() { cx "$1" sh -c "d=\$(docker inspect -f '{{.LogPath}}' $2 2>/dev/null) && du -cb \"\$d\"* 2>/dev/null | tail -n 1 | cut -f1" | tail -n 1; }

docker_ready() { wait_for "${1:-90}" cx "$2" docker info; }
# have_image <c>: NESTED_IMAGE is there, pulled if it was not
have_image() { cx "$1" sh -c "docker image inspect $NESTED_IMAGE >/dev/null 2>&1 || timeout 300 docker pull -q $NESTED_IMAGE >/dev/null 2>&1"; }

caps_docker() {
  c=$1; secs=$2
  docker_ready 90 "$c" || { row caps.docker FAIL "dockerd in $c does not answer"; return; }
  have_image "$c" || { row caps.docker FAIL "docker pull $NESTED_IMAGE in $c failed"; return; }
  cx "$c" docker rm -f spike-chatty-u spike-chatty-c >/dev/null 2>&1
  cx "$c" docker run -d --name spike-chatty-u "$NESTED_IMAGE" sh -c "$(chatty)" >/dev/null
  sleep "$secs"; cx "$c" docker stop -t 1 spike-chatty-u >/dev/null 2>&1
  u=$(docker_logs "$c" spike-chatty-u)
  # log-opts apply to containers created after dockerd read them
  cx "$c" sh -c 'cp /etc/docker/daemon.json /etc/docker/daemon.json.spike-orig 2>/dev/null || echo "{}" > /etc/docker/daemon.json.spike-orig
    sed "s/^{/{\"log-driver\": \"json-file\", \"log-opts\": {\"max-size\": \"10m\", \"max-file\": \"3\"}, /; s/, }/}/" /etc/docker/daemon.json.spike-orig > /etc/docker/daemon.json
    systemctl restart docker'
  docker_ready 90 "$c" || { row caps.docker FAIL "dockerd in $c did not come back with log-opts: $(cx "$c" journalctl -u docker -n 2 --no-pager -o cat 2>&1 | line 120)"; return; }
  cx "$c" docker run -d --name spike-chatty-c "$NESTED_IMAGE" sh -c "$(chatty)" >/dev/null
  sleep "$secs"; cx "$c" docker stop -t 1 spike-chatty-c >/dev/null 2>&1
  k=$(docker_logs "$c" spike-chatty-c)
  f=$(cx "$c" sh -c "ls \$(dirname \$(docker inspect -f '{{.LogPath}}' spike-chatty-c)) | grep -c json.log")
  cx "$c" docker rm -f spike-chatty-u spike-chatty-c >/dev/null 2>&1
  cx "$c" sh -c 'mv /etc/docker/daemon.json.spike-orig /etc/docker/daemon.json; systemctl restart docker'
  docker_ready 90 "$c"
  kv docker.uncapped "${u:-0}"; kv docker.capped "${k:-0}"
  d="${secs}s of a chatty nested container in $c: $(mib "${u:-0}") MiB of json-file logs by default, $(mib "${k:-0}") MiB in $f file(s) with log-opts max-size 10m, max-file 3"
  if [ "${k:-0}" -le 0 ] || [ "$k" -gt $(( 32 * 1048576 )) ]; then row caps.docker FAIL "$d (want 0 < capped <= 30 MiB)"
  elif [ "${u:-0}" -le $(( 30 * 1048576 )) ]; then row caps.docker INFO "$d: the default stayed under 30 MiB too (not exercised; raise DISK_CAP_SECS or DISK_CHATTY_LINES)"
  else row caps.docker PASS "$d"; fi
}

caps() {
  secs=${1:-60}
  row caps.rate INFO "the chatty logger: $CHATTY_LINES lines of ~100 bytes every 0.1 s, ${secs}s per case"
  caps_journal vm "" "$secs"
  caps_journal "$S" "cx $S" "$secs"
  caps_docker "$S" "$secs"
}

# ---- overflow ----------------------------------------------------------------------------------
# ct_quota <c>: the btrfs qgroup of its root subvolume, "<referenced> of <limit> MiB" (df in the
# container shows the whole pool, not its root size)
ct_quota() {
  qid=$(btrfs subvolume show "$(pool_mnt)/containers/$1" 2>/dev/null | awk '/Subvolume ID:/ { print $3 }')
  btrfs qgroup show -re --raw "$(pool_mnt)" 2>/dev/null \
    | awk -v q="0/$qid" '$1 == q { printf "%.0f of %s MiB", $2 / 1048576, ($4 == "none" ? "no limit" : sprintf("%.0f", $4 / 1048576)) }'
}
# ct_limit <c>: its qgroup's max_rfer in bytes (0: none)
ct_limit() {
  qid=$(btrfs subvolume show "$(pool_mnt)/containers/$1" 2>/dev/null | awk '/Subvolume ID:/ { print $3 }')
  btrfs qgroup show -re --raw "$(pool_mnt)" 2>/dev/null | awk -v q="0/$qid" '$1 == q { print ($4 == "none" ? 0 : $4) }'
}
# ct_ref <c>: its qgroup's referenced bytes
ct_ref() {
  qid=$(btrfs subvolume show "$(pool_mnt)/containers/$1" 2>/dev/null | awk '/Subvolume ID:/ { print $3 }')
  btrfs qgroup show -re --raw "$(pool_mnt)" 2>/dev/null | awk -v q="0/$qid" '$1 == q { print $2 }'
}
# df_free <c>: bytes free on / in the container
df_free() { cx "$1" df -B1 --output=avail / 2>/dev/null | tail -n 1 | tr -d ' '; }
small_build() {
  # a build that writes a layer: the builder in that container works
  cx "$1" sh -c "d=\$(mktemp -d) && printf 'FROM $NESTED_IMAGE\nRUN head -c 8388608 /dev/urandom > /x\n' > \$d/Dockerfile && timeout 300 docker build -q -t spike-small \$d >/dev/null 2>/tmp/spike-build.err; r=\$?; rm -rf \$d; docker rmi -f spike-small >/dev/null 2>&1; [ \$r = 0 ] || tail -n 1 /tmp/spike-build.err; exit \$r"
}

overflow() {
  secs=${DISK_OVERFLOW_SECS:-900}
  for c in "$S" "$T"; do
    if ! docker_ready 90 "$c" || ! have_image "$c"; then
      row "overflow.$c" FAIL "dockerd or docker pull $NESTED_IMAGE in $c failed"; return 1
    fi
  done
  bk=$(cx "$S" sh -c 'docker buildx version >/dev/null 2>&1 && echo "BuildKit (buildx)" || echo "the legacy builder"')
  f0=$(df_free "$S")
  # logs: a chatty container without caps; image layers and build cache: builds of 256 MiB of
  # random data each (DISK_BLOB_MIB), until a build fails or the time is up
  cx "$S" docker rm -f spike-flood-log >/dev/null 2>&1
  cx "$S" docker run -d --name spike-flood-log "$NESTED_IMAGE" sh -c "$(chatty)" >/dev/null
  end=$(( $(date +%s) + secs )); i=0; why=
  while [ "$(date +%s)" -lt "$end" ]; do
    i=$((i + 1))
    why=$(cx "$S" sh -c "d=\$(mktemp -d /var/tmp/b.XXXX) && printf 'FROM $NESTED_IMAGE\nARG N\nRUN head -c $(( ${DISK_BLOB_MIB:-256} * 1048576 )) /dev/urandom > /blob-\$N\n' > \$d/Dockerfile && timeout 300 docker build -q --build-arg N=$i -t spike-fill:$i \$d >/dev/null 2>\$d/err; r=\$?; [ \$r = 0 ] || { grep -viE 'buildx|deprecat|^ *\$' \$d/err | grep -iE 'quota|space|error' || tail -n 2 \$d/err; } | tail -n 2 | tr '\n' ' '; rm -rf \$d; exit \$r" 2>&1) || break
    why=
    [ "$(df_free "$S")" -lt 67108864 ] 2>/dev/null && { why="under 64 MiB free"; break; }
  done
  # a write by root that also hits the quota (what is left after the build that failed)
  wr=$(cx "$S" timeout 120 dd if=/dev/zero of=/var/tmp/spike-last bs=1M count=1024 conv=fsync 2>&1 | grep -iE 'quota|space' | head -n 1 | line 80)
  f1=$(df_free "$S")
  lg=$(docker_logs "$S" spike-flood-log)
  used=$(cx "$S" sh -c "docker system df --format '{{.Type}} {{.Size}}' 2>/dev/null" | line 120)
  # at its quota: the build or the write says so, or the qgroup is (nearly) at its limit
  lim=$(ct_limit "$S"); ref=$(ct_ref "$S")
  full=0
  echo "$why $wr" | grep -qiE 'quota|no space|EDQUOT' && full=1
  [ "${lim:-0}" -gt 0 ] && [ "${ref:-0}" -ge $(( lim - 67108864 )) ] && full=1
  if [ $full = 1 ]; then
    row overflow.full PASS "$S stopped at its quota (root size ${CT_DISK:-?}, qgroup $(ct_quota "$S")): $i builds of ${DISK_BLOB_MIB:-256} MiB, logs $(mib "${lg:-0}") MiB, df / in $S (the pool's) free $(mib "${f0:-0}") -> $(mib "${f1:-0}") MiB; the build: '$(echo "$why" | cut -c1-100)'; dd: '$wr'; docker system df: $used (builder: $bk)"
  else
    row overflow.full FAIL "$S did not reach its quota in ${secs}s: $i builds, qgroup $(ct_quota "$S"), free $(mib "${f0:-0}") -> $(mib "${f1:-0}") MiB; the build: '$(echo "$why" | cut -c1-100)'"
  fi
  # while sandbox is full
  if o=$(cx "$T" sh -c 'dd if=/dev/zero of=/var/tmp/spike-w bs=1M count=64 conv=fsync status=none && rm -f /var/tmp/spike-w' 2>&1); then
    row overflow.trusted.write PASS "$T writes 64 MiB while $S is full"
  else row overflow.trusted.write FAIL "$T: $(echo "$o" | line 120)"; fi
  if o=$(small_build "$T" 2>&1); then row overflow.trusted.build PASS "$T builds an image (8 MiB layer) while $S is full"
  else row overflow.trusted.build FAIL "$T: docker build: $(echo "$o" | line 120)"; fi
  if o=$(timeout 60 sh -c 'dd if=/dev/zero of=/var/tmp/spike-w bs=1M count=64 conv=fsync status=none && rm -f /var/tmp/spike-w' 2>&1); then
    row overflow.vm.write PASS "the zone VM's root writes 64 MiB ($(df -h --output=avail / | tail -n 1 | tr -d ' ') free on /)"
  else row overflow.vm.write FAIL "the zone VM's root: $(echo "$o" | line 120)"; fi
  if o=$(timeout 30 incus list -c ns -f csv 2>&1); then row overflow.incusd PASS "incusd answers: $(echo "$o" | line 80)"
  else row overflow.incusd FAIL "incus list: $(echo "$o" | line 120)"; fi
  if cx "$S" timeout 30 docker info >/dev/null 2>&1; then row overflow.sandbox.dockerd INFO "dockerd in $S answers while full"
  else row overflow.sandbox.dockerd INFO "dockerd in $S does not answer while full"; fi
  # cleanup: btrfs may refuse even a delete at the quota (EDQUOT): report it, do not assume
  e=
  cx "$S" docker rm -f spike-flood-log >/dev/null 2>&1 || e="$e rm-container"
  o=$(cx "$S" rm -f /var/tmp/spike-last 2>&1) || e="$e rm-file($(echo "$o" | line 60))"
  # the fill's images and the build cache; not the base image (the next build needs it)
  # shellcheck disable=SC2016 # expanded in the container
  o=$(cx "$S" sh -c 'docker rmi -f $(docker images -q spike-fill) >/dev/null; docker builder prune -af >/dev/null && docker container prune -f >/dev/null' 2>&1) || e="$e prune($(echo "$o" | line 60))"
  cx "$S" sync
  q=$(ct_quota "$S")
  if ! o=$(cx "$S" sh -c 'dd if=/dev/zero of=/var/tmp/spike-w bs=1M count=256 conv=fsync status=none && rm -f /var/tmp/spike-w' 2>&1); then
    row overflow.recover FAIL "after the cleanup in $S (quota: $q${e:+; failed:$e}): a 256 MiB write: $(echo "$o" | line 100)"
  elif ! o=$(small_build "$S" 2>&1); then
    row overflow.recover FAIL "after the cleanup in $S (quota: $q${e:+; failed:$e}): writes 256 MiB, docker build: $(echo "$o" | line 100)"
  else
    row overflow.recover PASS "after removing the fill's images, the build cache and containers in $S: writes 256 MiB and builds again (quota: $q)${e:+; failed on the way:$e}"
  fi
}

# ---- grow --------------------------------------------------------------------------------------
# grow_fs: after the restart, the root (growpart, resize2fs) and the data disks (resize2fs), and
# whether sandbox came back by itself
grow_fs() {
  if [ "$(incus list "$S" -c s -f csv 2>/dev/null)" != RUNNING ]; then
    o=$(timeout 120 incus start "$S" 2>&1)
    row grow.container.boot INFO "$S was not running after the restart; incus start: $(echo "${o:-ok}" | line 80)"
  else
    row grow.container.boot INFO "$S came back by itself after the restart"
  fi
  # the root: cloud-init's growpart and resize_rootfs run at every boot
  p=$(part_of root); d=$(dev_of root)
  row grow.root.boot INFO "after the restart: $d $(mib "$(blockdev --getsize64 "$d")") MiB, $p $(mib "$(blockdev --getsize64 "$p")") MiB, / $(df -BM --output=size / | tail -n 1 | tr -d ' ') ($(journalctl -b -o cat --no-pager 2>/dev/null | grep -iE 'growpart|resize' | tail -n 1 | line 100))"
  n=${p##*[!0-9]}
  o=$(timeout 60 growpart "$d" "$n" 2>&1); r=$?
  o2=$(timeout 300 resize2fs "$p" 2>&1 | tail -n 1)
  row grow.root INFO "growpart $d $n: $(echo "$o" | line 80) (rc $r); resize2fs: $(echo "$o2" | line 80); / now $(df -BM --output=size / | tail -n 1 | tr -d ' ')"
  for t in blk nvme; do
    d=$(dev_of "$t"); [ -n "$d" ] || continue
    a=$(df -BM --output=size "$MNT-$t" | tail -n 1 | tr -d ' ')
    if o=$(timeout 300 resize2fs "$d" 2>&1); then
      b=$(df -BM --output=size "$MNT-$t" | tail -n 1 | tr -d ' ')
      if [ "${b%M}" -gt "${a%M}" ] 2>/dev/null; then row "grow.$t.fs" PASS "resize2fs online on $d: $MNT-$t $a -> $b"
      else row "grow.$t.fs" INFO "resize2fs on $d: nothing to grow, $MNT-$t stays $a ($(echo "$o" | tail -n 1 | line 80))"; fi
    else row "grow.$t.fs" FAIL "resize2fs $d: $(echo "$o" | line 120)"; fi
  done
}

# grow_live <poolGiB> <ctGiB>: while the VM runs, the pool and sandbox's root size
grow_live() {
  pool_gib=${1:-20}; ct_gib=${2:-6}
  # the pool: Incus grows a loop-file pool when its size goes up
  f=$(pool_file); a=$(stat -c %s "$f" 2>/dev/null)
  ab=$(btrfs filesystem show --raw "$(pool_mnt)" 2>/dev/null | awk '/devid/ { print $4; exit }')
  o=$(timeout 120 incus storage set "$POOL" size="${pool_gib}GiB" 2>&1); r=$?
  b=$(stat -c %s "$f" 2>/dev/null)
  bb=$(btrfs filesystem show --raw "$(pool_mnt)" 2>/dev/null | awk '/devid/ { print $4; exit }')
  if [ $r = 0 ] && [ "${bb:-0}" -gt "${ab:-0}" ]; then
    row grow.pool PASS "incus storage set $POOL size=${pool_gib}GiB live: loop file $(mib "$a") -> $(mib "$b") MiB, btrfs $(mib "$ab") -> $(mib "$bb") MiB"
  else
    # by hand: the file, the loop device, btrfs
    l=$(pool_loop)
    o2=$(truncate -s "${pool_gib}G" "$f" && losetup -c "$l" && btrfs filesystem resize max "$(pool_mnt)" 2>&1); r2=$?
    bb=$(btrfs filesystem show --raw "$(pool_mnt)" 2>/dev/null | awk '/devid/ { print $4; exit }')
    [ $r2 = 0 ] && st=INFO || st=FAIL
    row grow.pool "$st" "incus storage set size=${pool_gib}GiB: $(echo "$o" | line 80) (rc $r); by hand (truncate, losetup -c, btrfs filesystem resize max): $(echo "$o2" | line 60) (rc $r2), btrfs $(mib "${ab:-0}") -> $(mib "${bb:-0}") MiB"
  fi
  # sandbox's root size, live: its qgroup limit, then a write bigger than the old limit
  a=$(ct_limit "$S"); qa=$(ct_quota "$S")
  o=$(timeout 60 incus config device set "$S" root size="${ct_gib}GiB" 2>&1); r=$?
  b=$(ct_limit "$S"); qb=$(ct_quota "$S")
  w=$(( ${a:-0} / 1048576 ))
  if [ $r = 0 ] && [ "${b:-0}" -gt "${a:-0}" ]; then
    if o2=$(cx "$S" timeout 300 dd if=/dev/zero of=/var/tmp/spike-grow bs=1M count="$w" conv=fsync status=none 2>&1); then
      row grow.container PASS "incus config device set $S root size=${ct_gib}GiB while it runs: qgroup $qa -> $qb; then $S writes $w MiB (the old limit) at once"
    else
      row grow.container FAIL "root size=${ct_gib}GiB set (qgroup $qa -> $qb) but a $w MiB write fails: $(echo "$o2" | line 80)"
    fi
    cx "$S" rm -f /var/tmp/spike-grow
  else
    row grow.container FAIL "root size=${ct_gib}GiB: $(echo "$o" | line 100) (rc $r); qgroup $qa -> $qb"
  fi
}

case ${1:-} in
  info) info ;;
  prep) prep ;;
  base) base "$2" ;;
  fill) fill "$2" "$3" ;;
  free) free_fill "$2" ;;
  trim) trim "$2" ;;
  size) size "$2" ;;
  rescan) rescan "$2" ;;
  caps) caps "$2" ;;
  overflow) overflow ;;
  grow-live) grow_live "$2" "$3" ;;
  grow-fs) timeout 120 incus admin waitready >/dev/null 2>&1; grow_fs ;;
  poweroff) systemd-run -q --on-active=1 systemctl poweroff; row poweroff INFO "in 1s" ;;
  *) echo "usage: disk-check.sh info|prep|base|fill|free|trim|size|rescan|caps|overflow|grow-live|grow-fs|poweroff ..." >&2; exit 2 ;;
esac
