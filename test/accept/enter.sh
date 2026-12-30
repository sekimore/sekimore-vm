#!/usr/bin/env bash
# exec and shell (enter.*) on macOS, as enter.ps1 on Windows: the guest agent's source for the zone
# VM's image (image/zone/agent.sh builds it there), and the rows. For accept-gw.sh, which sources
# this after lib.sh and calls: agent_hash in the zone's recipe, push_agent before the image stage,
# enter_rows once both containers run. macOS bash 3.2.
# shellcheck disable=SC2154 # REPO, R, SVM, CARGO: lib.sh

# agent_files: <file> <its place next to the image script>, one per line
agent_files() {
  echo "$REPO/image/zone/agent.sh agent.sh"
  echo "$REPO/image/zone/layer.sh layer.sh"
  for _f in "$REPO/image/zone/layer"/*; do echo "$_f layer/${_f##*/}"; done
  for _c in proto guest-agent; do
    for _f in "$REPO/crates/$_c/src"/*.rs; do echo "$_f agent/$_c/${_f##*/}"; done
  done
}
# agent_hash: changes with any of them
agent_hash() { agent_files | while read -r _f _to; do echo "$_to $(sha256 "$_f")"; done > "$R/agent.txt"; sha256 "$R/agent.txt"; }
# push_agent <socket>: into the VM; prints the errors
push_agent() { agent_files | while read -r _f _to; do push_file "$1" "$_f" "/opt/sekivm/image/$_to" 0644 < /dev/null; done; }

# enter_rows: crates/cli/tests/live.rs runs the CLI under test against the running VMs, shell in a
# pseudo terminal, and prints the rows
enter_rows() {
  _out=$R/enter.txt
  if [ -n "${CARGO:=$(command -v cargo)}" ]; then
    # a debug build: the daemon runs from target/release
    (cd "$REPO" && SEKIMORE_VM_EXE=$SVM "$CARGO" test --locked -p sekimore-vm --test live -- --ignored --nocapture) > "$_out" 2>&1
  else
    echo 'no cargo to build the test with' > "$_out"
  fi
  while read -r _k _s _r _d; do
    [ "$_k" = ROW ] && case $_r in PASS|FAIL|INFO) row "$_s" "$_r" "$_d" ;; esac
  done < "$_out"
  for _k in exec.sandbox exec.trusted exec.bytes exec.arguments exec.codes exec.root exec.killed way-in shell shell.closed time; do
    grep -qE "^ROW enter\.${_k//./\\.} (PASS|FAIL|INFO) " "$_out" || row "enter.$_k" FAIL "not checked: $(tail_of "$_out" 5)"
  done
}
