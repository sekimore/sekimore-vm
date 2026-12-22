# shellcheck shell=bash
# Host side of DISK=1 (Issue #34), sourced by run.sh (bash 3.2): disk growth in a zone VM. ONEVM=1's
# zone VM alone (sandbox and trusted on the btrfs loop-file pool, root size quotas), with two more
# sparse disks on the Mac (virtio-blk and NVMe). The guest does each step (guest/disk/disk-check.sh,
# over ssh); here, between the steps, the disk files' allocated size on the Mac (disk.py alloc),
# their growth (truncate), the restart and the suspend. Every step is bounded (tmo): a step that
# hangs is a FAIL row and the run goes on.
# Uses run.sh's W R PY HERE osv and hres / note / die, share.sh's tmo, mem.sh's vfkit_build.

DISK_DATA_GB=${DISK_DATA_GB:-8}
DISK_FILL_MIB=${DISK_FILL_MIB:-2048}
DISK_GROW_GB=${DISK_GROW_GB:-2}
DISK_CAP_SECS=${DISK_CAP_SECS:-60}
DISK_SUSPEND_BIN=

# disk_prepare: run.sh step 1. The suspend vfkit (vfkit-suspend.patch, as SUSPEND=1 builds it) for
# the grow across a suspend; DISK_SUSPEND=0 leaves it out, DISK_SUSPEND_VFKIT= uses one built earlier.
# DISK_CACHE=1 (needs the build): vfkit-diskcache.patch on top, and a third data disk on virtio-blk
# with cache=uncached (the stock vfkit attaches every disk image cached), measured as TRIM target unc.
disk_prepare() {
  hres prereq.disk INFO "DISK=1: one zone VM (sandbox, trusted), data disks ${DISK_DATA_GB} GiB on virtio-blk and NVMe$([ "${DISK_CACHE:-0}" = 1 ] && echo ' and virtio-blk uncached'); fill ${DISK_FILL_MIB} MiB per TRIM target, grow +${DISK_GROW_GB} GiB, caps ${DISK_CAP_SECS}s per case"
  _cache=${DISK_CACHE:-0}; DISK_CACHE=0; export DISK_CACHE
  # vz's NVMe controller needs macOS 14 (so does vz's save)
  # shellcheck disable=SC2154 # osv: run.sh, the macOS version
  [ "${osv%%.*}" -ge 14 ] 2>/dev/null || die "DISK=1 needs macOS 14 or newer (an NVMe data disk; have $osv)"
  [ "$_cache" = 1 ] && [ -n "${DISK_SUSPEND_VFKIT:-}" ] && die "DISK_CACHE=1 builds its own vfkit: unset DISK_SUSPEND_VFKIT"
  if [ "${DISK_SUSPEND:-1}" = 0 ]; then
    [ "$_cache" = 1 ] && die "DISK_CACHE=1 needs the suspend build (not with DISK_SUSPEND=0)"
    hres disk.suspend.vfkit INFO "DISK_SUSPEND=0: no grow across a suspend"; return 0
  fi
  _p=$HERE/vfkit-suspend.patch _n=suspend _pn=vfkit-suspend.patch
  if [ "$_cache" = 1 ]; then
    # one build with both (vfkit_build takes one patch file, cached by its sha256)
    _p=$W/vfkit-suspend-diskcache.patch _n=suspend-diskcache _pn="vfkit-suspend.patch + vfkit-diskcache.patch"
    cat "$HERE/vfkit-suspend.patch" "$HERE/vfkit-diskcache.patch" > "$_p" || die "cannot write $_p"
  fi
  if [ -n "${DISK_SUSPEND_VFKIT:-}" ]; then
    [ -x "$DISK_SUSPEND_VFKIT" ] || die "DISK_SUSPEND_VFKIT=$DISK_SUSPEND_VFKIT is not executable"
    DISK_SUSPEND_BIN=$DISK_SUSPEND_VFKIT; _b="given: $DISK_SUSPEND_VFKIT"
  elif vfkit_build "$_p" "$_n" "$R/disk-vfkit-build.log"; then
    DISK_SUSPEND_BIN=$VFKIT_OUT; _b=$VFKIT_BUILT
  else
    hres disk.suspend.vfkit INFO "no vfkit that can save ($VFKIT_BUILD_ERR): the zone VM runs the stock vfkit, no grow across a suspend$([ "$_cache" = 1 ] && echo ', no uncached disk')"
    return 0
  fi
  DISK_CACHE=$_cache
  hres disk.suspend.vfkit PASS "the zone VM runs vfkit $MEM_VFKIT_VERSION + $_pn ($_b) without virtio-rng"
}

# disk_disks: run.sh step 3, the zone VM's data disks (sparse: nothing allocated yet)
disk_disks() {
  _ds="blk nvme"; [ "$DISK_CACHE" = 1 ] && _ds="$_ds unc"
  for _d in $_ds; do
    rm -f "$W/vm/zone/data-$_d.raw"
    "$PY" -c 'import os, sys; open(sys.argv[1], "wb").close(); os.truncate(sys.argv[1], int(sys.argv[2]) << 30)' \
      "$W/vm/zone/data-$_d.raw" "$DISK_DATA_GB" || die "creating data-$_d.raw failed"
  done
}

disk_cleanup() { return 0; }

# disk_file <target>: the disk file on the Mac that holds it
disk_file() {
  case $1 in
    root|loop) echo "$W/vm/zone/disk.raw" ;;
    *) echo "$W/vm/zone/data-$1.raw" ;;
  esac
}
# disk_alloc <target>: its file's allocated bytes, once settled
disk_alloc() { "$PY" "$HERE/disk.py" alloc --stable "${DISK_SETTLE:-30}" "$(disk_file "$1")"; }

# dg <secs> <name> <disk-check.sh args...>: one guest step, bounded; its rows become host rows,
# its output stays in $R/disk/<name>.txt. 0 when it ended with 0. The guest bounds the step too,
# 15s before the Mac does (a killed ssh does not stop the step in the guest).
dg() {
  _secs=$1; _n=$2; shift 2
  _gs=$_secs; [ "$_secs" -gt 30 ] && _gs=$((_secs - 15))
  tmo "$_secs" "$R/disk/$_n.txt" ssh -F "$W/ssh/config" -o BatchMode=yes -o ServerAliveInterval=10 -o ServerAliveCountMax=3 \
    spike-zone "sudo timeout -k 10 $_gs bash /opt/spike/disk/disk-check.sh $*"
  _rc=$?
  _rows=0
  while read -r _s _st _d; do
    case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d"; _rows=1 ;; esac
  done < "$R/disk/$_n.txt"
  case $_rc in
    0) ;;
    124|125) hres "disk.$_n" FAIL "disk-check.sh $* did not end within ${_secs}s" ;;
    *) [ $_rows = 1 ] || hres "disk.$_n" FAIL "disk-check.sh $*: rc $_rc, no row ($(tail -n 1 "$R/disk/$_n.txt" | cut -c1-120))" ;;
  esac
  return $_rc
}
# dkv <name> <key>: the last "kv <key> <value>" of that step
dkv() { awk -v k="$2" '$1 == "kv" && $2 == k { $1 = ""; $2 = ""; v = substr($0, 3) } END { print v }' "$R/disk/$1.txt"; }

disk_trim() {
  _t=$1
  dg 900 "trim-$_t-base" base "$_t"
  _l0=$(dkv "trim-$_t-base" loopfile)
  _a0=$(disk_alloc "$_t")
  if ! dg 900 "trim-$_t-fill" fill "$_t" "$DISK_FILL_MIB"; then
    # what the fill left: deleted, so the next target starts clean
    dg $((${DISK_ASYNC_WAIT:-150} + 300)) "trim-$_t-free" free "$_t" >/dev/null
    return
  fi
  _l1=$(dkv "trim-$_t-fill" loopfile)
  _a1=$(disk_alloc "$_t")
  dg $((${DISK_ASYNC_WAIT:-150} + 300)) "trim-$_t-free" free "$_t" || return
  _l2=$(dkv "trim-$_t-free" loopfile)
  _a2=$(disk_alloc "$_t")
  dg 900 "trim-$_t-trim" trim "$_t" || return
  _l3=$(dkv "trim-$_t-trim" loopfile)
  _a3=$(disk_alloc "$_t")
  _lf=
  [ "$_t" = loop ] && [ -n "$_l0" ] && [ -n "$_l3" ] && _lf="--loopfile $_l0 ${_l1:-0} ${_l2:-0} $_l3"
  # shellcheck disable=SC2086 # a list of flags
  "$PY" "$HERE/disk.py" trim-row --target "$_t" --fill-mib "$DISK_FILL_MIB" --alloc "$_a0" "$_a1" "$_a2" "$_a3" $_lf \
    > "$R/disk/trim-$_t.row" 2>&1 || hres "disk.trim.$_t" FAIL "disk.py trim-row: $(tail -n 1 "$R/disk/trim-$_t.row")"
  while read -r _s _st _d; do
    case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d" ;; esac
  done < "$R/disk/trim-$_t.row"
}

# disk_sizes <name>: each target's size as the guest sees it, into disk_seen_<t>
disk_sizes() {
  for _t in root blk nvme; do
    dg 60 "$1-$_t" size "$_t" >/dev/null
    eval "disk_seen_$_t=\$(dkv \"$1-$_t\" size)"
  done
}
# disk_seen_rows <step> <how>: for each target whether the guest sees its file's size
disk_seen_rows() {
  _ts="root blk nvme"; [ "$1" = rescan ] && _ts="blk nvme"
  for _t in $_ts; do
    eval "_g=\${disk_seen_$_t:-}"
    _f=$("$PY" "$HERE/disk.py" size "$(disk_file "$_t")")
    if [ -z "$_g" ]; then hres "disk.grow.$_t.$1" FAIL "no size from the guest ($2)"
    elif [ "$_g" = "$_f" ]; then hres "disk.grow.$_t.$1" PASS "the guest sees $((_g / 1048576)) MiB, the file's new size ($2)"
    else
      # live and after a rescan, "not seen" is an answer; after a restart it is a fault
      _s=INFO; [ "$1" = restart ] && _s=FAIL
      hres "disk.grow.$_t.$1" "$_s" "the guest sees $((_g / 1048576)) MiB, the file is $((_f / 1048576)) MiB ($2)"
    fi
  done
}

# disk_wait_exit <secs>: the zone VM's vfkit has exited
disk_wait_exit() {
  _i=0; _p=$(pid_of zone)
  while alive "$_p" && [ $_i -lt "$1" ]; do sleep 1; _i=$((_i + 1)); done
  ! alive "$_p"
}
# disk_wait_ssh <secs>: ssh to the zone VM answers again
disk_wait_ssh() {
  _i=0
  while [ $_i -lt "$1" ]; do
    tmo 20 "$W/run/disk-ssh.out" ssh -F "$W/ssh/config" -o BatchMode=yes spike-zone "echo spike-ready" \
      && grep -q spike-ready "$W/run/disk-ssh.out" && return 0
    sleep 5; _i=$((_i + 5))
    # the VM's vfkit has exited (a refused restore): no point waiting on
    [ $_i -ge 15 ] && ! alive "$(pid_of zone)" && return 1
  done
  return 1
}

disk_grow() {
  # zone-setup.sh's pool (16GiB) and kit.py's CT_DISK (4GiB): 4 and 2 GiB more
  _pool=16; _ct=${CT_DISK:-4GiB}; _ct=${_ct%GiB}
  case $_ct in ''|*[!0-9]*) hres disk.grow FAIL "CT_DISK=$CT_DISK: DISK=1 needs whole GiB (e.g. 4GiB)"; return ;; esac
  # live: the files grow while the VM runs
  for _t in root blk nvme; do
    "$PY" "$HERE/disk.py" grow "$(disk_file "$_t")" "$DISK_GROW_GB" > /dev/null \
      || hres "disk.grow.$_t" FAIL "truncate of $(basename "$(disk_file "$_t")") failed"
  done
  sleep 5
  disk_sizes live
  disk_seen_rows live "${DISK_GROW_GB} GiB more on the Mac while the VM runs, 5s later"
  for _t in blk nvme; do dg 60 "rescan-$_t" rescan "$_t" >/dev/null; eval "disk_seen_$_t=\$(dkv \"rescan-$_t\" size)"; done
  disk_seen_rows rescan "after a rescan in the guest"
  # the pool and sandbox's root size grow live, inside the VM's disk: before the restart, so a
  # restart that does not come back does not take them along
  dg 600 grow-live grow-live "$((_pool + 4))" "$((_ct + 2))"
  # the zone VM's setup log before the restart (a restart starts serial.log afresh)
  ssh -F "$W/ssh/config" -o BatchMode=yes spike-zone "sudo cat /var/log/spike.log" > "$R/spike-zone.log" 2>/dev/null \
    || rm -f "$R/spike-zone.log"
  # a restart: the guest powers off, the launcher starts the VM again on the same cables
  dg 60 poweroff poweroff >/dev/null
  if ! disk_wait_exit 120; then
    hres disk.restart FAIL "the zone VM's vfkit did not exit within 120s of the guest's poweroff: no restart"; return
  fi
  _t0=$(date +%s)
  echo boot > "$W/run/restore-zone"
  if ! disk_wait_ssh 300; then
    hres disk.restart FAIL "ssh to the zone VM did not answer within 300s of the restart"; return
  fi
  hres disk.restart PASS "poweroff in the guest, vfkit exited, started again on the same cables: ssh after $(( $(date +%s) - _t0 ))s"
  disk_sizes restart
  disk_seen_rows restart "after the restart"
  dg 900 grow-fs grow-fs
  # across a suspend: grow the blk disk while the VM is saved, then restore
  if [ -z "$DISK_SUSPEND_BIN" ]; then
    hres disk.grow.suspend INFO "not measured (no suspend vfkit: see disk.suspend.vfkit)"; return
  fi
  _v=$(grep -a 'sekimore-vm: save/restore support: ' "$W/run/zone.vfkit.log" 2>/dev/null | tail -n 1 | sed 's/.*save\/restore support: //; s/"$//')
  hres disk.suspend.validate INFO "vz: ${_v:-no answer in zone.vfkit.log} (ValidateSaveRestoreSupport, the zone VM with an NVMe disk)"
  _st=$W/vm/zone/saved.vzvmsave
  rm -f "$_st"
  if ! tmo 300 "$R/disk/save.txt" "$PY" "$HERE/disk.py" save --sock "$W/run/zone-rest.sock" --path "$_st" --timeout 280; then
    hres disk.grow.suspend FAIL "POST /vm/save: $(tail -n 1 "$R/disk/save.txt" | cut -c1-160)"; return
  fi
  if ! disk_wait_exit 120; then hres disk.grow.suspend FAIL "vfkit did not exit after the save"; return; fi
  "$PY" "$HERE/disk.py" grow "$(disk_file blk)" 1 > /dev/null
  echo "$_st" > "$W/run/restore-zone"
  if ! disk_wait_ssh 300; then
    # vz refuses to restore a VM whose disk changed size: a finding (a grow needs a stop and a
    # start), not a fault of the kit
    if grep -aq 'failed to restore' "$W/run/zone.vfkit.log"; then
      hres disk.grow.suspend INFO "saved, blk grown by 1 GiB: vz refuses the restore (expected: a disk grows only across a stop and a start; $(grep -a 'failed to restore' "$W/run/zone.vfkit.log" | tail -n 1 | sed 's/.*failed to restore/failed to restore/' | cut -c1-100))"; return
    fi
    hres disk.grow.suspend FAIL "saved, blk grown by 1 GiB, restored: ssh did not answer within 300s ($(grep -aE 'restore|error' "$W/run/zone.vfkit.log" | tail -n 1 | cut -c1-120))"; return
  fi
  dg 60 suspend-blk size blk >/dev/null
  _g=$(dkv suspend-blk size); _f=$("$PY" "$HERE/disk.py" size "$(disk_file blk)")
  if [ "$_g" = "$_f" ]; then hres disk.grow.suspend PASS "saved, blk grown by 1 GiB, restored: the guest sees $((_g / 1048576)) MiB"
  else hres disk.grow.suspend FAIL "saved, blk grown by 1 GiB, restored: the guest sees $((${_g:-0} / 1048576)) MiB, the file is $((_f / 1048576)) MiB"; fi
}

# disk_host_rows <when>: every disk file's size and allocation on the Mac
disk_host_rows() {
  _o=
  for _f in disk.raw data-blk.raw data-nvme.raw data-unc.raw; do
    [ -f "$W/vm/zone/$_f" ] || continue
    _o="$_o; $_f $(( $("$PY" "$HERE/disk.py" alloc --stable 0 "$W/vm/zone/$_f") / 1048576 )) MiB of $(( $("$PY" "$HERE/disk.py" size "$W/vm/zone/$_f") / 1048576 ))"
  done
  hres "disk.host.$1" INFO "allocated on the Mac (du): ${_o#; }"
}

# disk_run: after the zone VM is done (run.sh steps 6-7)
disk_run() {
  mkdir -p "$R/disk"
  note "6. DISK=1: TRIM to the Mac, log caps, overflow, grow"
  disk_host_rows setup
  dg 120 info info
  if ! dg 300 prep prep; then hres disk.prep FAIL "the data disks or the vsock unit: the restart may not reconnect"; fi
  _ts="root blk nvme loop"; [ "$DISK_CACHE" = 1 ] && _ts="root blk unc nvme loop"
  for _t in $_ts; do
    note "   TRIM: $_t"
    disk_trim "$_t"
  done
  note "   caps"
  dg $((DISK_CAP_SECS * 6 + 600)) caps caps "$DISK_CAP_SECS"
  note "   overflow"
  dg $((${DISK_OVERFLOW_SECS:-900} + 900)) overflow overflow
  note "   grow"
  disk_grow
  disk_host_rows end
}
