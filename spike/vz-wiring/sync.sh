# shellcheck shell=bash
# Host side of SYNC=1 (Issue #14), sourced by run.sh (bash 3.2). folders.py keeps app-a's work
# folder in sync with a normal folder on the Mac, $W/sync/app-a (two-way), and its build/ with
# $W/sync/app-a-build (vm-to-host, read-only on the Mac), over vfkit's vsock socket. sync_check.py
# drives the checks on both sides (the VM over ssh) and prints the rows.
# Uses run.sh's W R PY HERE and hres / note / pid_of / fetch_spike_logs, and share.sh's tmo.

SY_CANARY=$W/sync-canary
SY_SSH="ssh -F '$W/ssh/config' -o BatchMode=yes spike-app-a"

# the sync folders' leftovers (vm-to-host folders are read-only: chmod before rm)
sync_wipe() {
  for _d in "$W"/sync "$W"/sync-state "$W"/sync-state-* "$W"/sync-outside "$W"/sync-cfgtest "$W"/sync-*.json; do
    [ -e "$_d" ] || continue
    chmod -R u+w "$_d" 2>/dev/null
    rm -rf "$_d"
  done
}

# sync_cleanup: the checks and the host process, if a run is cut short (finish, clean)
sync_cleanup() {
  pkill -f "sync_check.py --work $W" 2>/dev/null
  pkill -f "folders.py run --config $W/" 2>/dev/null
  return 0
}

# sync_prepare: before the app seeds (run.sh step 5)
sync_prepare() {
  sync_wipe
  mkdir -p "$SY_CANARY"
  echo "sekimore-vm sync canary $$-$(date +%s)" > "$SY_CANARY/secret.txt"
}

# sync_seed_args: kit.py seed arguments for app-a. The host folder is $W/sync/app-a, so the
# canary is ../../../sync-canary from its hostile/.
sync_seed_args() { echo "--sync-canary $SY_CANARY --sync-canary-rel ../../../sync-canary"; }

# sync_run: run.sh step 10
sync_run() {
  note "10. work folder sync (SYNC=1)"
  if ! grep -aq "SPIKE app-a.sync.ready status=ok" "$W/vm/app-a/serial.log" 2>/dev/null; then
    hres sync.setup FAIL "app-a did not start the sync agent (see the app-a.sync.* rows)"
    return
  fi
  fetch_spike_logs   # the last check stops app-a
  _p=$(pid_of app-a)
  # test knobs (test/dry-run.sh): SYNC_VM_EXEC, SYNC_VM_ROOT_EXEC, SYNC_VM_ROOT, SYNC_VM_TRASH,
  # SYNC_VM_SYNC, SYNC_EVIL, SYNC_FREEZE, SYNC_KILL_AGENT, SYNC_STOP_VM
  tmo "${SYNC_TIMEOUT:-5400}" "$W/run/sync-check.out" "$PY" "$HERE/sync_check.py" --work "$W" --vm app-a \
    --connect "unix:$W/run/app-a-7000.sock" \
    --vm-exec "${SYNC_VM_EXEC-$SY_SSH}" --vm-root-exec "${SYNC_VM_ROOT_EXEC-$SY_SSH sudo sh -c}" ${SYNC_VM_ROOT_EXEC+--no-quote-root} \
    --vm-root "${SYNC_VM_ROOT:-/srv/work}" --vm-trash "${SYNC_VM_TRASH:-/srv/sync-trash}" \
    --vm-sync "${SYNC_VM_SYNC:-/opt/spike/sync/sync.py}" \
    --freeze "${SYNC_FREEZE-kill -STOP $_p}" --thaw "kill -CONT $_p" \
    --kill-agent "${SYNC_KILL_AGENT-$SY_SSH sudo systemctl kill -s KILL spike-sync-agent}" \
    --evil "${SYNC_EVIL-$SY_SSH sudo python3 /opt/spike/sync/evil.py --stdio}" \
    --stop-vm "${SYNC_STOP_VM-kill -KILL $_p}" \
    --files "${SYNC_FILES:-2000}" --big-mb "${SYNC_BIG_MB:-512}" --interval "${SYNC_INTERVAL:-1}" --idle "${SYNC_IDLE:-30}" \
    ${SYNC_QUIET:+--quiet "$SYNC_QUIET"} ${SYNC_POLL:+--poll "$SYNC_POLL"} ${SYNC_WATCH:+--watch "$SYNC_WATCH"}
  _crc=$?
  _n=0
  while read -r _s _st _d; do
    case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d"; _n=$((_n + 1)) ;; esac
  done < "$W/run/sync-check.out"
  case $_crc in
    0|1) ;;
    *) hres sync.check FAIL "sync_check.py rc $_crc after $_n rows: $(grep -v '^sync\.' "$W/run/sync-check.out" | tail -n 1 | cut -c1-200)" ;;
  esac
  # into this run's results/<timestamp>/, next to summary.md
  cp "$W/sync-state/folders.log" "$R/sync-folders.log" 2>/dev/null
  cp "$W/run/sync-check.out" "$R/sync-check.out" 2>/dev/null
  sync_cleanup
  return 0
}
