# shellcheck shell=bash
# Host side of HUMAN=1 (Issue #9), sourced by run.sh (bash 3.2). The agent's environment
# definition (a Dockerfile in app-a's work folder) is fetched to the Mac, checked (defcheck.py),
# summarised (HUMAN_SUMMARY_CMD, a stub here), approved by the person, built from the approved copy
# in app-c (the build VM, on a wire with the agent's gateway rules), carried through the Mac to
# app-b (the human VM, whose gateway also allows the person's domains) and run there.
# human_check.py drives it and prints the rows. Uses run.sh's W R PY HERE WIRES and hres / note.

# the VMs' roles (names in one place: other branches rename VMs)
HU_AGENT=app-a
HU_HUMAN=app-b
HU_BUILD=app-c
HU_STORE=$W/human
HU_PROBE=${HUMAN_PROBE_URL:-https://www.debian.org/}

# human_prereq: before anything starts (run.sh step 1)
human_prereq() {
  [ "$SHARE" = 1 ] && die "HUMAN=1 and SHARE=1: run one at a time"
  [ "$SYNC" = 1 ] && die "HUMAN=1 and SYNC=1: run one at a time"
  [ "${MEM:-0}" = 1 ] && die "HUMAN=1 and MEM=1: run one at a time"
  [ "${NAMES:-0}" = 1 ] && die "HUMAN=1 and NAMES=1: run one at a time"
  for _v in $HU_AGENT $HU_HUMAN $HU_BUILD; do
    case " $APPS " in *" $_v "*) ;; *) die "HUMAN=1 needs $HU_AGENT, $HU_HUMAN and $HU_BUILD (SPIKE_WIRES unset or \"a b c\")" ;; esac
  done
  if [ "${HUMAN_AUTO_APPROVE:-0}" = 1 ]; then
    hres prereq.human INFO "HUMAN=1: definitions are approved WITHOUT ASKING (HUMAN_AUTO_APPROVE=1, for tests only)"
  else
    hres prereq.human INFO "HUMAN=1: you will be asked to approve two definitions near the end (y/N)"
  fi
}

# human_wire_n <vm>: the N of the VM's wire (10.100.N.0/24)
human_wire_n() {
  for _wn in $WIRES; do
    [ "app-${_wn%%:*}" = "$1" ] && { echo "${_wn#*:}"; return 0; }
  done
  return 1
}

human_run() {
  note "11. the human VM's environment from the agent's definition (HUMAN=1)"
  _ssh="ssh -F '$W/ssh/config' -o BatchMode=yes"
  _n=$(human_wire_n "$HU_HUMAN")
  rm -rf "$HU_STORE"
  mkdir -p "$HU_STORE"
  _auto=
  [ "${HUMAN_AUTO_APPROVE:-0}" = 1 ] && _auto=--auto-approve
  _pull=
  [ "${HUMAN_BUILD_PULL:-1}" = 1 ] || _pull=--no-pull
  # test knobs (test/dry-run.sh): HUMAN_AGENT_EXEC, HUMAN_BUILD_EXEC, HUMAN_HUMAN_EXEC, HUMAN_DEF_PATH
  # (stdout: the rows; stderr: the approval screen, on the terminal)
  # shellcheck disable=SC2086 # _auto and _pull are single flags or empty
  "$PY" "$HERE/human_check.py" --store "$HU_STORE" \
    --agent-exec "${HUMAN_AGENT_EXEC-$_ssh spike-$HU_AGENT sudo sh -c}" \
    --build-exec "${HUMAN_BUILD_EXEC-$_ssh spike-$HU_BUILD sudo sh -c}" \
    --human-exec "${HUMAN_HUMAN_EXEC-$_ssh spike-$HU_HUMAN sudo sh -c}" \
    --def-path "${HUMAN_DEF_PATH:-/srv/work/.sekimore/env}" \
    --probe-url "$HU_PROBE" --run-args "--dns 10.100.$_n.1" \
    --build-where "$HU_BUILD (build VM; its gateway has the agent's rules)" \
    --human-where "$HU_HUMAN (human VM; its gateway adds the person's domains)" \
    $_auto $_pull > "$W/run/human-check.out"
  _crc=$?
  _k=0
  while read -r _s _st _d; do
    case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d"; _k=$((_k + 1)) ;; esac
  done < "$W/run/human-check.out"
  case $_crc in
    0|1) ;;
    *) hres human.check FAIL "human_check.py rc $_crc after $_k rows: $(grep -v '^human\.' "$W/run/human-check.out" | tail -n 1 | cut -c1-200)" ;;
  esac
  # the approval screens and build logs, next to summary.md
  mkdir -p "$R/human"
  cp "$HU_STORE"/review-*.txt "$HU_STORE"/build-*.log "$HU_STORE"/approvals.jsonl "$HU_STORE"/images.jsonl "$R/human/" 2>/dev/null
  return 0
}
