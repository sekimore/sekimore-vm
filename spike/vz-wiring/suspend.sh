# shellcheck shell=bash
# Host side of SUSPEND=1 (Issue #26), sourced by run.sh (bash 3.2): suspend a zone VM (app-a) to a
# file and resume it, twice. app-a runs vfkit v0.6.4 + vfkit-suspend.patch (built here as MEM=1
# builds its balloon vfkit: mem.sh's vfkit_build); kit.py's launcher restarts it from the saved
# state with the same cable end. suspend_check.py drives the cycles and prints the rows.
# Uses run.sh's W R PY HERE APP_MEM and hres / note / die, mem.sh's vfkit_build, share.sh's tmo.

SUSPEND_BIN=

# suspend_prepare: run.sh step 1. SUSPEND_VFKIT= uses a vfkit built earlier.
suspend_prepare() {
  # shellcheck disable=SC2154 # osv: run.sh, the macOS version
  [ "${osv%%.*}" -ge 14 ] 2>/dev/null || die "SUSPEND=1 needs macOS 14 or newer (vz's save and restore; have $osv)"
  if [ -n "${SUSPEND_VFKIT:-}" ]; then
    [ -x "$SUSPEND_VFKIT" ] || die "SUSPEND_VFKIT=$SUSPEND_VFKIT is not executable"
    SUSPEND_BIN=$SUSPEND_VFKIT; _b="given: $SUSPEND_VFKIT"
  elif vfkit_build "$HERE/vfkit-suspend.patch" suspend "$R/suspend-vfkit-build.log"; then
    SUSPEND_BIN=$VFKIT_OUT; _b=$VFKIT_BUILT
  else
    hres suspend.vfkit FAIL "no vfkit that can save and restore: $VFKIT_BUILD_ERR"
    exit 1
  fi
  hres suspend.vfkit PASS "vfkit $MEM_VFKIT_VERSION + vfkit-suspend.patch ($_b): $("$SUSPEND_BIN" --version 2>&1 | head -n 1)"
  _r="virtio-rng left out"
  [ "${SUSPEND_RNG:-0}" = 1 ] && _r="virtio-rng kept (SUSPEND_RNG=1)"
  hres prereq.suspend INFO "SUSPEND=1: one zone VM (app-a, ${APP_MEM} MiB, $_r) with the folder sync and dev, suspended ${SUSPEND_CYCLES:-2} times for ${SUSPEND_HOLD:-60}s each"
}

# suspend_validate: right after the app VMs start. vz's answer to ValidateSaveRestoreSupport is in
# app-a's vfkit log at once; when it is no, stop here, before the long guest setup.
suspend_validate() {
  _l="$W/run/app-a.vfkit.log" _v=
  for _ in $(seq 1 120); do
    _v=$(grep -a 'sekimore-vm: save/restore support: ' "$_l" 2>/dev/null | tail -n 1 | sed 's/.*save\/restore support: //; s/"$//')
    [ -n "$_v" ] && break
    sleep 0.5
  done
  case $_v in
    true) hres suspend.validate PASS "vz can save this configuration (ValidateSaveRestoreSupport)" ;;
    "") hres suspend.validate FAIL "no 'save/restore support' line in $_l within 60s: is app-a running the patched vfkit?"
        exit 1 ;;
    *) hres suspend.validate FAIL "vz: $_v"
       exit 1 ;;
  esac
}

# suspend_cleanup: a run cut short (finish, clean)
suspend_cleanup() {
  pkill -f "suspend_check.py --work $W" 2>/dev/null
  pkill -f "folders.py run --config $W/suspend-folders.json" 2>/dev/null
  return 0
}

# suspend_run: run.sh step 9
suspend_run() {
  note "9. suspend and resume app-a (SUSPEND=1)"
  if ! grep -aq "SPIKE app-a.sync.ready status=ok" "$W/vm/app-a/serial.log" 2>/dev/null; then
    hres suspend.setup FAIL "app-a did not start the sync guest agent (see the app-a.sync.* rows)"
    return
  fi
  # the guest's spike.log before the first save: the restore appends to serial.log
  fetch_spike_logs
  _ssh="ssh -F '$W/ssh/config' -o BatchMode=yes"
  # test knobs (test/dry-run.sh): SUSPEND_VM_EXEC, SUSPEND_VM_ROOT_EXEC, SUSPEND_DEV_EXEC, SUSPEND_VM_ROOT,
  # SUSPEND_VM_SYNC
  tmo "${SUSPEND_TIMEOUT:-7200}" "$W/run/suspend-check.out" "$PY" "$HERE/suspend_check.py" --work "$W" --vm app-a \
    --connect "unix:$W/run/app-a-7000.sock" --rest "$W/run/app-a-rest.sock" \
    --vm-exec "${SUSPEND_VM_EXEC-$_ssh spike-app-a}" \
    --vm-root-exec "${SUSPEND_VM_ROOT_EXEC-$_ssh spike-app-a sudo sh -c}" ${SUSPEND_VM_ROOT_EXEC+--no-quote-root} \
    --dev-exec "${SUSPEND_DEV_EXEC-$_ssh spike-dev-a}" --vm-root "${SUSPEND_VM_ROOT:-/srv/work}" \
    --vm-sync "${SUSPEND_VM_SYNC:-/opt/spike/sync/sync.py}" \
    --vm-mem "$APP_MEM" --cycles "${SUSPEND_CYCLES:-2}" --hold "${SUSPEND_HOLD:-60}" \
    ${SUSPEND_CLOCK_WAIT:+--clock-wait "$SUSPEND_CLOCK_WAIT"}
  _crc=$?
  _n=0
  while read -r _s _st _d; do
    case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d"; _n=$((_n + 1)) ;; esac
  done < "$W/run/suspend-check.out"
  case $_crc in
    0|1) ;;
    *) hres suspend.check FAIL "suspend_check.py rc $_crc after $_n rows: $(grep -v '^suspend\.' "$W/run/suspend-check.out" | tail -n 1 | cut -c1-200)" ;;
  esac
  cp "$W/sync-state/folders.log" "$R/sync-folders.log" 2>/dev/null
  cp "$W/run/suspend-check.out" "$R/suspend-check.out" 2>/dev/null
  suspend_cleanup
  return 0
}
