#!/usr/bin/env bash
# The README's commands to start the two VMs by hand, run as they stand there, for accept-gw.sh,
# which sources this after lib.sh. When both VMs are down and their disks are made.
# shellcheck disable=SC2154,SC2086,SC2319

# the block after "To start the two VMs by hand", a command per line
by_hand_block() { awk '/^To start the two VMs by hand/ { on = 1; next } on && /^```/ { if (inside) exit; inside = 1; next } inside' "$HERE/README.md"; }

by_hand_rows() {
  _f=$R/by-hand.sh
  # each line, then its exit code. The work folder is this run's, should it be another one
  by_hand_block | WORK=$WORK awk '/^W=/ { $0 = "W=" ENVIRON["WORK"] } { print; print "echo \"@@ $? line " NR "\"" }' > "$_f"
  _n=$(grep -c '^echo "@@' "$_f")
  # nothing of this run's environment: the commands must bring what they need
  (cd "$REPO" && env -u SEKIMORE_VM_HOME -u SEKIMORE_VM_DISKS -u SEKIMORE_VM_VFKIT -u SEKIMORE_VM_GVPROXY -u SEKIMORE_VM_CONFIG \
    WORK="$WORK" bash "$_f" </dev/null) > "$R/by-hand.log" 2>&1
  _bad=$(grep '^@@ ' "$R/by-hand.log" | grep -v '^@@ 0 ' | tr '\n' ' ')
  # its results are a part of this run's, and not the newest run
  _d=$(ls -d "$RESULTS"/*/ | tail -n 1); _d=${_d%/}
  _sum="no results of its own"
  if [ "$_d" != "$R" ]; then
    mv "$_d" "$R/by-hand-images"
    _sum="$(grep -c ' | PASS | ' "$R/by-hand-images/summary.md") PASS, $(grep -c ' | FAIL | ' "$R/by-hand-images/summary.md") FAIL"
  fi
  [ "$_n" -gt 0 ] && [[ $(grep -m 1 '^@@ ' "$R/by-hand.log") == '@@ 0 '* ]] && [[ $_sum == *' PASS, 0 FAIL' && $_sum != 0* ]]
  row by-hand.images-only "$(verdict_of $?)" "accept-gw.sh --images-only over the disks of this run: $_sum"
  _h=$(grep -m 1 '^HTTP/' "$R/by-hand.log" | tr -d '\r'); _l=$(ours)
  [ "$_n" -gt 0 ] && [ -z "$_bad" ] && [ "$(grep -c '^@@ ' "$R/by-hand.log")" = "$_n" ] && [[ $_h =~ ^HTTP/[0-9.]+\ [23][0-9][0-9] ]] && [ -z "$_l" ]
  row by-hand.readme "$(verdict_of $?)" "the README's $_n commands as they stand there: failed: ${_bad:-none}; sandbox's https://$ALLOW/: ${_h:-no answer}; processes left after its down: ${_l:-none}$([ -z "$_bad$_l" ] && [ -n "$_h" ] || echo "; $(tail_of "$R/by-hand.log" 6)")"
}
