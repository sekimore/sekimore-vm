# shellcheck shell=bash
# Host side of GITSYNC=1 (Issue #25), sourced by run.sh (bash 3.2). app-a is the sandbox VM, app-b
# the trusted VM. gitsync_check.py runs the randomized trials on the real VMs: two folders.py
# processes keep $W/gitsync/relay in sync with each VM's /srv/work (the guest agent over ssh,
# --stdio), once with .git synced as any folder (plain) and once git-aware (aware). Then
# gitshare.sh, when present, compares the shared-folder candidates (virtio-fs, VM-to-VM NFS).
# Uses run.sh's W R PY HERE and hres / note / fetch_spike_logs, and share.sh's tmo.

GS_SSH_A="ssh -F '$W/ssh/config' -o BatchMode=yes spike-app-a"
GS_SSH_B="ssh -F '$W/ssh/config' -o BatchMode=yes spike-app-b"

gitsync_wipe() {
  [ -d "$W/gitsync" ] || return 0
  chmod -R u+w "$W/gitsync" 2>/dev/null
  rm -rf "$W/gitsync"
}

# gitsync_cleanup: the trials and their host processes, if a run is cut short (finish, clean)
gitsync_cleanup() {
  pkill -f "gitsync_check.py .*--work $W/gitsync" 2>/dev/null
  pkill -f "folders.py run --config $W/gitsync/" 2>/dev/null
  [ "$(type -t gitshare_cleanup)" = function ] && gitshare_cleanup
  return 0
}

# gitsync_prepare: before the app VMs start (run.sh step 5)
gitsync_prepare() {
  gitsync_wipe
  mkdir -p "$W/gitsync" "$W/vm/gitsync-vfs"
  [ "$(type -t gitshare_prepare)" = function ] && gitshare_prepare
  return 0
}

# gitsync_run: run.sh step 10
gitsync_run() {
  note "10. git over sync (GITSYNC=1)"
  for _vm in app-a app-b; do
    if ! grep -aq "SPIKE $_vm.gitsync.ready status=ok" "$W/vm/$_vm/serial.log" 2>/dev/null; then
      hres gitsync.setup FAIL "$_vm is not ready (see its gitsync.* rows)"
      return
    fi
  done
  fetch_spike_logs
  # the fixture (built in the sandbox VM) to the Mac and the trusted VM
  _t=$(date +%s)
  if tmo 900 "$W/gitsync/pristine.tar" sh -c "$GS_SSH_A \"\$0\" 2> \"\$1\"" "cat /srv/pristine.tar" "$W/run/gitsync-copy.err" \
     && tmo 900 "$W/run/gitsync-copy.out" sh -c "$GS_SSH_B \"\$0\" < \"\$1\"" "cat > /srv/pristine.tar" "$W/gitsync/pristine.tar"; then
    hres gitsync.fixture.copy PASS "$(( $(ls -l "$W/gitsync/pristine.tar" | awk '{ print $5 }') / 1048576 )) MB to the Mac and app-b in $(( $(date +%s) - _t ))s"
  else
    hres gitsync.fixture.copy FAIL "could not copy /srv/pristine.tar from app-a to the Mac and app-b"
    return
  fi
  _agent="python3 /opt/spike/sync/sync.py agent --stdio --base /srv/work --trash /srv/sync-trash"
  for _v in ${GITSYNC_VARIANTS:-plain aware}; do
    [ "$_v" = none ] && continue  # GITSYNC_VARIANTS=none: only the shared-copy part (gitshare.sh)
    tmo "${GITSYNC_TIMEOUT:-10800}" "$W/run/gitsync-$_v.out" "$PY" "$HERE/gitsync_check.py" --variant "$_v" \
      --scenario "${GITSYNC_SCENARIO:-all}" --trials "${GITSYNC_TRIALS:-10}" --seconds "${GITSYNC_SECONDS:-60}" \
      --rounds "${GITSYNC_ROUNDS:-8}" --work "$W/gitsync/w-$_v" --host-pristine "$W/gitsync/pristine.tar" \
      --jsonl "$R/gitsync-trials-$_v.jsonl" \
      --sandbox-exec "${GITSYNC_SANDBOX_EXEC-$GS_SSH_A}" --trusted-exec "${GITSYNC_TRUSTED_EXEC-$GS_SSH_B}" \
      --sandbox-connect "cmd:${GITSYNC_SANDBOX_EXEC-$GS_SSH_A} $_agent" \
      --trusted-connect "cmd:${GITSYNC_TRUSTED_EXEC-$GS_SSH_B} $_agent" \
      ${GITSYNC_CLONES:+--clones "$GITSYNC_CLONES"} ${GITSYNC_WORKTREES:+--worktrees "$GITSYNC_WORKTREES"} \
      ${GITSYNC_ARGS:-}
    _crc=$?
    pkill -f "folders.py run --config $W/gitsync/w-$_v/" 2>/dev/null  # links a timeout left running
    _n=0
    while read -r _s _st _d; do
      case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d"; _n=$((_n + 1)) ;; esac
    done < "$W/run/gitsync-$_v.out"
    [ "$_crc" = 0 ] || hres "gitsync.$_v.check" FAIL "gitsync_check.py rc $_crc after $_n rows: $(grep -v '^gitsync\.' "$W/run/gitsync-$_v.out" | tail -n 1 | cut -c1-200)"
    cp "$W/gitsync/w-$_v"/folders-*.log "$R/" 2>/dev/null
    for _f in "$R"/folders-sandbox.log "$R"/folders-trusted.log; do
      [ -f "$_f" ] && mv "$_f" "${_f%.log}-$_v.log"
    done
  done
  [ "$(type -t gitshare_run)" = function ] && gitshare_run
  gitsync_cleanup
  return 0
}
