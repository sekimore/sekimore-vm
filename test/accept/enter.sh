#!/usr/bin/env bash
# exec and shell (enter.*) on macOS, as enter.ps1 on Windows: the guest agent's source for the
# images of both VMs (image/zone/agent.sh builds it there), and the rows. For accept-gw.sh, which sources
# this after lib.sh and calls: agent_hash in the images' recipes, push_agent before the image stage,
# enter_rows once both containers run, enter_open and enter_closed around the last down. macOS bash 3.2.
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

BUILT_IN='incus stop sandbox --timeout 30; /usr/local/lib/sekivm/ct-start.sh sandbox'
BUILT_OUT="/usr/local/lib/sekivm/ct-make.sh sandbox sekivm-zone; $BUILT_IN; for i in \$(seq 60); do incus exec sandbox -- docker info > /dev/null 2>&1 && break; sleep 2; done; incus exec sandbox -- rm -rf /work/svm-kept /home/dev/svm-kept /home/builder; incus exec sandbox -- docker image rm svm-build-base"
# enter_rows: crates/cli/tests/live.rs runs the CLI under test against the running VMs, shell in a
# pseudo terminal, and prints the rows
enter_rows() {
  _out=$R/enter.txt
  if [ -n "${CARGO:=$(command -v cargo)}" ]; then
    # the control of enter.way-in: the VM's own sockets and processes of it
    _sees=$(ex zone "grep -cE '[s]ekivm|[i]ncus' /proc/net/unix; ps -eo args | grep -cE '[s]ekivm|[i]ncus'")
    # enter.variables: the gateway's file for sandbox; without one, one of ours with quotes to lose
    _sum=$(ex zone 'd=/run/sekivm/gateway; f=$d/sandbox.env; [ -e $f ] || { mkdir -p $d; echo R0lUX0NPTkZJR19QQVJBTUVURVJTPSd1c2VyLnN2bW9uZT1hIGInICd1c2VyLnN2bXR3bz0kKGlkKSAieCIgXCBgeWAgIycK | base64 -d > $f; touch /run/svm-env-of-test; }; sed -n "s/^GIT_CONFIG_PARAMETERS=//p" $f | tr -d "\n" | sha256sum | cut -c1-16')
    # a debug build: the daemon runs from target/release
    (cd "$REPO" && SEKIMORE_VM_EXE=$SVM SVM_VM_SEES=$_sees SVM_GIT_SUM=$_sum "$CARGO" test --locked -p sekimore-vm --test live -- --ignored --nocapture rows) > "$_out" 2>&1
    # a build that waits is taken as the build says: at the next down and up. After it the image's own
    # sandbox again, in the VM
    { svm down; svm up && zn ready 110; } > "$R/enter-build.txt" 2>&1
    (cd "$REPO" && SEKIMORE_VM_EXE=$SVM "$CARGO" test --locked -p sekimore-vm --test live -- --ignored --nocapture rebuilt) >> "$_out" 2>&1
    ex zone "$BUILT_OUT" 300 >> "$R/enter-build.txt"
    # the image's own sandbox is a new container, without the rows' helpers that the rows after these use
    _o=$(zn push 60); [ "$_o" = ok ] || row enter.helpers FAIL "not copied into the containers again: $_o"
    ex zone '[ ! -e /run/svm-env-of-test ] || rm -f /run/sekivm/gateway/sandbox.env /run/svm-env-of-test' > /dev/null
  else
    echo 'no cargo to build the test with' > "$_out"
  fi
  while read -r _k _s _r _d; do
    [ "$_k" = ROW ] && case $_r in PASS|FAIL|INFO) row "$_s" "$_r" "$_d" ;; esac
  done < "$_out"
  for _k in exec.sandbox exec.trusted exec.bytes exec.arguments exec.codes exec.root exec.killed way-in shell shell.closed shell.paste ssh.sandbox ssh.trusted variables ssh.editor ssh.refused ssh.plain ssh.person ssh.removed time build.fails build.cancelled build.made build build.ssh build.path; do
    grep -qE "^ROW enter\.${_k//./\\.} (PASS|FAIL|INFO) " "$_out" || row "enter.$_k" FAIL "not checked: $(tail_of "$_out" 5)"
  done
}

# enter_open, enter_closed: a session that runs while 'down' does, of a command that ignores the hang-up
# and the TERM. enter_closed <what down printed>. 'down' gives the VMs 60 s, then stops them by force.
# With it an operation that Incus keeps from a closed window: its shutdown would wait for that
enter_open() {
  _kept=0
  [ -n "${CARGO:-}" ] && (cd "$REPO" && SEKIMORE_VM_EXE=$SVM "$CARGO" test --locked -p sekimore-vm --test live -- --ignored leftover) > "$R/enter-leftover.txt" 2>&1
  _kept=$(ex zone "incus operation list -f csv | grep -c ,RUNNING,")
  "$SVM" exec sandbox -- sh -c 'trap "" HUP INT TERM; echo in; while :; do sleep 1; done' < /dev/null > "$R/enter-down.out" 2> "$R/enter-down.err" &
  _session=$!
  sleep 5
  _ran=no; kill -0 "$_session" 2>/dev/null && [ "$(cat "$R/enter-down.out")" = in ] && _ran=yes
  _opened=$(date +%s)
}
enter_closed() {
  _took=$(( $(date +%s) - _opened ))
  for _i in $(seq 15); do kill -0 "$_session" 2>/dev/null || break; sleep 1; done
  kill "$_session" 2>/dev/null
  wait "$_session"; _code=$?
  _says=$(tail_of "$R/enter-down.err"); _v=FAIL
  [ "$_ran" = yes ] && [ "$_code" = 125 ] && [ -n "$_says" ] && [ "$_took" -lt 60 ] && [ "${_kept:-0}" -ge 1 ] \
    && ! printf '%s\n' "$1" | grep -q 'by force' && _v=PASS
  row enter.down "$_v" "operations left in Incus before: $_kept (want some); exec ran in sandbox before down: $_ran; it ended with $_code (want 125) and says: $_says; the VMs were off after $_took s (want under 60), down: $(printf '%s' "$1" | tr '\n' ' ')"
}
