# shellcheck shell=bash
# Host side of SHARE=1 (Issue #4), sourced by run.sh (bash 3.2). As this user, without sudo,
# mount app-a's work folder over NFS through share.py's forwarder (127.0.0.1:<port> -> vfkit's
# vsock socket; the VM has no route to the Mac), and answer: which NFS version mounts, read-write
# and owners, symlinks / setuid / device files on the guarded and the plain export, who else can
# connect, timings, and what a stopped VM does to the mount.
# Every command that touches a mount runs under tmo: an NFS call can hang. Nothing here runs git
# on the share (hooks and core.fsmonitor would run on the Mac).
# Uses run.sh's W R PY HERE and hres / rsh / note / is_ours / pid_of / alive / fetch_spike_logs.

SH_MNT=$W/mnt
SH_CANARY=$W/canary
# the mount table shows physical paths (/tmp is /private/tmp on macOS): sh_phys switches SH_MNT
# to $W's physical path once $W exists
sh_phys() {
  _pw=$(cd "$W" 2>/dev/null && pwd -P) || return 0
  SH_MNT=$_pw/mnt
}
SH_PORTS="2049 20048"
# from memory, to be confirmed by the run: soft + timeo (tenths of a second) + retrans bound a
# call when the VM is gone; nobrowse keeps Finder and Spotlight off the mount
SH_OPTS=${SHARE_MOUNT_OPTS:-soft,intr,timeo=20,retrans=3,nosuid,nodev,nobrowse}

# tmo <seconds> <outfile> <command...>: run it with its output in outfile (never a pipe: a
# process stuck in an NFS call would hold the pipe open and freeze the caller).
# 124: killed at the time limit; 125: still there after SIGKILL (stuck in the kernel), left
# behind and listed in run/stuck.pids.
tmo() {
  _tt=$1; _to=$2; shift 2
  "$@" > "$_to" 2>&1 < /dev/null &
  _tp=$!
  _tn=$(( _tt * 5 ))
  while kill -0 "$_tp" 2>/dev/null; do
    if [ "$_tn" -le 0 ]; then
      kill -TERM "$_tp" 2>/dev/null; sleep 1
      kill -KILL "$_tp" 2>/dev/null; sleep 1
      if kill -0 "$_tp" 2>/dev/null; then
        echo "$_tp $*" >> "$W/run/stuck.pids" 2>/dev/null
        return 125
      fi
      wait "$_tp" 2>/dev/null
      return 124
    fi
    sleep 0.2
    _tn=$((_tn - 1))
  done
  wait "$_tp"
}

# sh_mounted <dir>: it is a mount point now. The mount table never blocks (df and stat would).
# (grep without -q: under pipefail an early exit would make mount's SIGPIPE read as "not mounted")
sh_mounted() { mount | grep -F " on $1 (" > /dev/null; }

# share_mounted: anything mounted under $W
share_mounted() { sh_phys; mount | grep -F " on ${SH_MNT%/mnt}/" > /dev/null; }

# sh_unmount <dir>: umount, then umount -f, then diskutil unmount force, each bounded; prints
# what worked (status 0) or why it is still mounted (status 1)
sh_unmount() {
  sh_mounted "$1" || { echo "not mounted"; return 0; }
  mkdir -p "$W/run" 2>/dev/null
  for _how in "umount" "umount -f" "diskutil unmount force"; do
    # shellcheck disable=SC2086 # _how is a command line
    tmo 30 "$W/run/umount.out" $_how "$1"
    _urc=$?
    if ! sh_mounted "$1"; then echo "$_how (rc $_urc)"; return 0; fi
  done
  echo "still mounted after umount, umount -f and diskutil unmount force: $(tail -n 1 "$W/run/umount.out" | cut -c1-160)"
  return 1
}

sh_fwd_stop() {
  for _f in "$W"/run/fwd-*.pid; do
    [ -f "$_f" ] || continue
    _p=$(cat "$_f")
    if is_ours "$_p" "share.py fwd"; then kill -TERM "$_p" 2>/dev/null; fi
    rm -f "$_f"
  done
}

# share_cleanup: unmount everything under $W/mnt, then stop the forwarders (finish, clean)
share_cleanup() {
  sh_phys
  if [ -d "$SH_MNT" ]; then
    # no test -d on the entries: a stat of a mount whose server is gone can hang
    for _m in "$SH_MNT"/*; do
      sh_mounted "$_m" || continue
      if ! _r=$(sh_unmount "$_m"); then
        echo "WARNING: $_m is still mounted ($_r). Run: umount -f '$_m'   (or: sudo umount -f '$_m')"
      fi
    done
  fi
  sh_fwd_stop
}

# share_prepare: before the app seeds (run.sh step 5)
share_prepare() {
  mkdir -p "$SH_CANARY" "$SH_MNT" "$W/vm/app-a/vfs"
  sh_phys
  echo "sekimore-vm canary $$-$(date +%s)" > "$SH_CANARY/secret.txt"
}

# share_seed_args: kit.py seed arguments for app-a. Mounts are $W/mnt/<name>, so the canary is
# ../../../canary from <mount>/hostile.
share_seed_args() { echo "--share-canary $SH_CANARY --share-canary-rel ../../../canary"; }

sh_fwd_start() {
  for _p in $SH_PORTS; do
    rm -f "$W/run/fwd-$_p.port"
    "$PY" "$HERE/share.py" fwd --unix "$W/run/app-a-$_p.sock" --port-file "$W/run/fwd-$_p.port" \
      --uid "$(id -u)" --log "$W/run/fwd-$_p.log" --enforce-file "$W/run/fwd-enforce" > "$W/run/fwd-$_p.out" 2>&1 &
    echo $! > "$W/run/fwd-$_p.pid"
  done
  _i=0
  while [ $_i -lt 50 ] && { [ ! -s "$W/run/fwd-2049.port" ] || [ ! -s "$W/run/fwd-20048.port" ]; }; do
    sleep 0.2; _i=$((_i + 1))
  done
  SH_P=$(cat "$W/run/fwd-2049.port" 2>/dev/null)
  SH_MP=$(cat "$W/run/fwd-20048.port" 2>/dev/null)
  if [ -n "$SH_P" ]; then
    hres share.fwd INFO "127.0.0.1:$SH_P -> vsock 2049 (nfsd), 127.0.0.1:${SH_MP:-(none)} -> vsock 20048 (mountd, v3 only)"
  else
    hres share.fwd FAIL "the forwarder did not start: $(tail -n 1 "$W/run/fwd-2049.out" 2>/dev/null)"
    return 1
  fi
  [ -n "$SH_MP" ] || hres share.fwd.mountd FAIL "the mountd forwarder did not start (no v3): $(tail -n 1 "$W/run/fwd-20048.out" 2>/dev/null)"
  return 0
}

# sh_mount <name> <3|4> <export path> <FAIL|INFO when none works> [extra options]: mount
# 127.0.0.1:<path> on $W/mnt/<name> as this user, first with a reserved source port (the
# default), then noresvport. A row per failed try with mount_nfs's words.
sh_mount() {
  _n=$1; _v=$2; _path=$3; _st=$4; _extra=${5:-}
  _m=$SH_MNT/$_n
  mkdir -p "$_m"
  case $_v in
    4) _o="vers=4,port=$SH_P" ;;
    *) _o="vers=3,tcp,port=$SH_P,mountport=$SH_MP,locallocks" ;;
  esac
  for _r in resvport noresvport; do
    _all="$_o,$_r,$SH_OPTS${_extra:+,$_extra}"
    tmo 40 "$W/run/mount-$_n.out" mount_nfs -o "$_all" "127.0.0.1:$_path" "$_m"
    _mrc=$?
    if [ $_mrc = 0 ] && sh_mounted "$_m"; then
      hres "share.mount.$_n" PASS "as $(id -un) (uid $(id -u)), no sudo: mount_nfs -o $_all 127.0.0.1:$_path -> $(mount | grep -F " on $_m (" | sed 's/.* (/(/')"
      return 0
    fi
    hres "share.mount.$_n.$_r" INFO "rc $_mrc: $(tr '\n' ' ' < "$W/run/mount-$_n.out" | cut -c1-200)"
    sh_mounted "$_m" && sh_unmount "$_m" > /dev/null
  done
  hres "share.mount.$_n" "$_st" "no option set mounted 127.0.0.1:$_path (rows share.mount.$_n.*)"
  return 1
}

# sh_check <name> <guarded|plain> [early|late]: share.py check on the mount; its lines as rows
sh_check() {
  tmo 300 "$W/run/check-$1.out" "$PY" "$HERE/share.py" check "$SH_MNT/$1" --mode "$2" --canary "$SH_CANARY" \
    --phase "${3:-early}" --tag "$1"
  _crc=$?
  while read -r _s _st _d; do
    case $_st in PASS|FAIL|INFO) hres "share.$1.$_s" "$_st" "$_d" ;; esac
  done < "$W/run/check-$1.out"
  [ $_crc = 0 ] || hres "share.$1.check-${3:-early}" FAIL "share.py check rc $_crc: $(tail -n 1 "$W/run/check-$1.out" | cut -c1-200)"
}

# sh_vm_view <name>: how the VM sees what the host just wrote through that mount (share.py check
# --tag <name> puts the name in its files and in vm-script.sh)
sh_vm_view() {
  if _out=$(rsh spike-app-a "cd /srv/work && stat -c '%n %u:%g %a' mac-created-$1.txt mac-script-$1.sh vm-script.sh && grep -c 'edited on the host $1\$' vm-script.sh" 2>&1); then
    hres "share.$1.vm-view" INFO "in the VM: $(echo "$_out" | sed '$d' | tr '\n' ';')"
    if echo "$_out" | grep -q '^vm-script.sh [0-9:]* 755$' && [ "$(echo "$_out" | tail -n 1)" = 1 ]; then
      hres "share.$1.vm.edit-keeps-mode" PASS "vm-script.sh holds this mount's edit and is still 755"
    else hres "share.$1.vm.edit-keeps-mode" FAIL "vm-script.sh: $(echo "$_out" | grep '^vm-script') (edit seen: $(echo "$_out" | tail -n 1))"; fi
    if echo "$_out" | grep -q "^mac-script-$1.sh [0-9:]* 755\$"; then hres "share.$1.vm.chmod" PASS "chmod 755 on the host is 755 in the VM"
    else hres "share.$1.vm.chmod" FAIL "$(echo "$_out" | grep mac-script)"; fi
  else
    hres "share.$1.vm-view" INFO "ssh to app-a failed: $(echo "$_out" | tail -n 1)"
  fi
}

sh_bench() {
  tmo 900 "$W/run/bench-$1.out" "$PY" "$HERE/guest/share/bench.py" "$SH_MNT/$1" --files "${SHARE_FILES:-2000}" --walk repo
  _brc=$?
  hres "share.bench.mac-$1" INFO "$(tail -n 1 "$W/run/bench-$1.out" | cut -c1-200)$([ $_brc = 0 ] || echo " (rc $_brc)") (the Mac over NFS, $1)"
}

# sh_probes: what this macOS's man pages list, and whether a user may bind a reserved port
sh_probes() {
  hres share.client.user INFO "$(id -un) uid $(id -u) gid $(id -g)"
  for _t in mount_nfs mount; do
    tmo 30 "$R/man-$_t.txt" sh -c "man $_t 2>/dev/null | col -b"
  done
  _found=; _missing=
  for _w in resvport noresvport locallocks nobrowse deadtimeout nosymfollow quarantine; do
    if grep -qw -- "$_w" "$R/man-mount_nfs.txt" "$R/man-mount.txt" 2>/dev/null; then _found="$_found $_w"; else _missing="$_missing $_w"; fi
  done
  hres share.client.man INFO "in man mount_nfs / mount:${_found:- none}; not there:${_missing:- none} (both saved next to the summary)"
}

# sh_rejected: how many connections the forwarders have cut off so far
sh_rejected() { cat "$W/run/fwd-2049.log" "$W/run/fwd-20048.log" 2>/dev/null | grep -c 'rejected='; }

# sh_multiuser: the forwarder's view of the kernel's connections, and its enforce mode
sh_multiuser() {
  for _p in $SH_PORTS; do
    _l=$W/run/fwd-$_p.log
    [ -f "$_l" ] || continue
    _open=$(grep -c ' open src=' "$_l")
    _res=$(grep -c ' open src=.* reserved=yes' "$_l")
    _seen=$(grep ' seen ' "$_l" | sed 's/.* prog=//' | sort -u | tr '\n' ';' | cut -c1-200)
    hres "share.fwd.$_p.peers" INFO "$_open connections, $_res from a reserved source port; calls: $_seen"
  done
  tmo 20 "$W/run/lsof.out" lsof -nP -iTCP:"$SH_P"
  hres share.fwd.lsof INFO "lsof -iTCP:$SH_P as $(id -un): $(awk 'NR > 1 { print $1 "/" $3 " " $9 }' "$W/run/lsof.out" | sort -u | tr '\n' ';' | cut -c1-250)"
  tmo 20 "$W/run/probe.out" "$PY" "$HERE/share.py" rpcprobe --port "$SH_P" --uid "$(id -u)" --src-port low
  hres share.fwd.lowport INFO "a user process binding a source port below 1024: $(cat "$W/run/probe.out")"

  touch "$W/run/fwd-enforce"
  sleep 1
  # the control first: this uid gets a reply, so a cut-off below is the forwarder's doing
  tmo 20 "$W/run/probe-own.out" "$PY" "$HERE/share.py" rpcprobe --port "$SH_P" --uid "$(id -u)"
  hres share.fwd.enforce.owner INFO "a user process claiming uid $(id -u): $(cat "$W/run/probe-own.out") (the uid alone cannot tell this user's kernel from another user's process)"
  _r0=$(sh_rejected)
  tmo 20 "$W/run/probe.out" "$PY" "$HERE/share.py" rpcprobe --port "$SH_P" --uid 0
  sleep 1   # the forwarder logs the rejection when it closes
  if grep -q '^reply' "$W/run/probe-own.out" && grep -q '^closed' "$W/run/probe.out" \
     && [ "$(grep -c 'rejected=prog_100003_proc_0_flavor_sys_uid_0' "$W/run/fwd-2049.log")" -gt 0 ] && [ "$(sh_rejected)" -gt "$_r0" ]; then
    hres share.fwd.enforce.uid0 PASS "a call claiming uid 0 is cut off by the forwarder: $(cat "$W/run/probe.out")"
  else
    hres share.fwd.enforce.uid0 FAIL "own uid: $(cat "$W/run/probe-own.out"); uid 0: $(cat "$W/run/probe.out"); rejections logged: $(( $(sh_rejected) - _r0 ))"
  fi
  # a real round trip through the kernel's mount (ls could be answered from its cache)
  _before=$(sh_rejected)
  # shellcheck disable=SC2016 # $1 is for sh -c
  tmo 30 "$W/run/enforce-rt.out" sh -c 'echo x > "$1/enforce-probe" && rm "$1/enforce-probe"' sh "$SH_MNT/$1"
  _erc=$?
  sleep 1
  _after=$(sh_rejected)
  if [ $_erc = 0 ] && [ "$_after" = "$_before" ]; then
    hres share.fwd.enforce.mount PASS "create + delete on the mount still work with only uid $(id -u) allowed"
  else
    hres share.fwd.enforce.mount FAIL "create + delete rc $_erc, $((_after - _before)) calls rejected: $(grep -h 'rejected=' "$W/run/fwd-2049.log" "$W/run/fwd-20048.log" 2>/dev/null | tail -n 1)"
  fi
  rm -f "$W/run/fwd-enforce"
}

# sh_vm_stop <name>: stop app-a under a mounted share; then how ls and umount behave
sh_vm_stop() {
  _m=$SH_MNT/$1
  fetch_spike_logs
  _p=$(pid_of app-a)
  if ! is_ours "$_p" vfkit; then hres share.vmstop INFO "app-a's vfkit is not running; not measured"; return; fi
  kill -TERM "$_p" 2>/dev/null
  _i=0; while alive "$_p" && [ $_i -lt 30 ]; do sleep 1; _i=$((_i + 1)); done
  if alive "$_p"; then kill -KILL "$_p" 2>/dev/null; _how=SIGKILL; else _how=SIGTERM; fi
  hres share.vmstop INFO "stopped app-a ($_how) with $_m mounted"
  _t=$(date +%s)
  _ht=${SHARE_HANG_TIMEOUT:-120}
  tmo "$_ht" "$W/run/vmstop-ls.out" ls "$_m/repo"
  _lrc=$?
  _el=$(( $(date +%s) - _t ))
  case $_lrc in
    0) hres share.vmstop.ls INFO "ls still answered (from the cache) in ${_el}s" ;;
    124) hres share.vmstop.ls INFO "ls hung for ${_ht}s and was killed" ;;
    125) hres share.vmstop.ls INFO "ls hung for ${_ht}s and could not be killed (stuck in the kernel)" ;;
    *) hres share.vmstop.ls INFO "ls failed after ${_el}s: $(tail -n 1 "$W/run/vmstop-ls.out" | cut -c1-160)" ;;
  esac
  if _r=$(sh_unmount "$_m"); then hres share.vmstop.umount PASS "unmounted as $(id -un): $_r"
  else hres share.vmstop.umount FAIL "$_r; run: umount -f '$_m' (or sudo umount -f '$_m')"; fi
}

# share_run: run.sh step 9
share_run() {
  note "9. work folder share (SHARE=1)"
  if ! grep -aq "SPIKE RESULT app-a.share.server PASS" "$W/vm/app-a/serial.log" 2>/dev/null; then
    hres share.server FAIL "app-a did not start the NFS server (see the app-a.share.* rows)"
    return
  fi
  sh_probes
  sh_fwd_start || return
  # the fixtures must be there, or "not visible" on the guarded export proves nothing
  _nl=$(rsh spike-app-a "sudo find /srv/work/hostile -type l | wc -l" 2>/dev/null | tr -d ' ')
  if [ "${_nl:-0}" -ge 5 ]; then hres share.fixtures PASS "$_nl symlinks, setuid, device, FIFO and socket in the VM's hostile/"
  else hres share.fixtures FAIL "only ${_nl:-no} symlinks in the VM's hostile/: the link rows below prove nothing"; fi
  _gs=
  sh_mount g4 4 /guarded FAIL && _gs="$_gs g4"
  if [ -n "$SH_MP" ]; then sh_mount g3 3 /srv/export/guarded FAIL && _gs="$_gs g3"; fi
  if [ -z "$_gs" ]; then share_cleanup; return; fi
  # shellcheck disable=SC2086 # a list
  set -- $_gs
  _first=$1
  case $_first in g4) _pv=4; _pp=/plain ;; *) _pv=3; _pp=/srv/export/plain ;; esac
  for _g in $_gs; do
    sh_check "$_g" guarded
    sh_vm_view "$_g"
  done
  _ps=
  sh_mount plain "$_pv" "$_pp" FAIL && { sh_check plain plain; _ps="plain"; }
  # a client-side guard, if this macOS has it: the plain export with nosymfollow
  if sh_mount plain-nosymfollow "$_pv" "$_pp" INFO nosymfollow; then
    sh_check plain-nosymfollow plain
    _ps="$_ps plain-nosymfollow"
  fi

  if rsh spike-app-a "sudo bash /opt/spike/share/hostile.sh late" > "$W/run/late.out" 2>&1; then
    sleep 3   # past the attribute cache
    for _g in $_gs; do sh_check "$_g" guarded late; done
    for _x in $_ps; do sh_check "$_x" plain late; done
  else
    hres share.late FAIL "hostile.sh late: $(tail -n 1 "$W/run/late.out")"
  fi

  tmo 20 "$W/run/xattr.out" xattr -w org.sekimore.spike 1 "$SH_MNT/$_first/mac-created.txt"
  _xrc=$?
  _ad=$(rsh spike-app-a "ls -a /srv/work | grep -c '^\\._'; ls -a /srv/work | grep -c '^\\.DS_Store'" 2>/dev/null | tr '\n' ' ')
  hres share.appledouble INFO "xattr -w on the host: rc $_xrc; in the VM's /srv/work: ._* and .DS_Store counts: ${_ad:-n/a}"

  for _g in $_gs; do sh_bench "$_g"; done
  case " $_ps " in *" plain "*) sh_bench plain ;; esac

  sh_multiuser "$_first"

  for _x in $_gs $_ps; do
    [ "$_x" = "$_first" ] && continue
    if _r=$(sh_unmount "$SH_MNT/$_x"); then hres "share.umount.$_x" PASS "as $(id -un): $_r"
    else hres "share.umount.$_x" FAIL "$_r"; fi
  done
  if [ "${SHARE_FINDER:-0}" = 1 ] && [ -t 0 ]; then
    echo
    echo "Try Finder now (Go > Connect to Server): nfs://127.0.0.1:$SH_P/guarded"
    echo "(v4 only: a URL has no place for v3's mountport). Note what it says, then press Enter. "
    read -r _
  fi
  sh_vm_stop "$_first"
  share_cleanup
  [ -f "$W/run/stuck.pids" ] && hres share.stuck INFO "processes left stuck in an NFS call: $(tr '\n' ';' < "$W/run/stuck.pids" | cut -c1-200)"
  return 0
}
