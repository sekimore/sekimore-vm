#!/usr/bin/env bash
# The folder sync (sync.*) on macOS, as sync.ps1 on Windows: the source of the guest's half for the
# zone VM's image (image/zone/sync.sh builds it there), and the rows. For accept-gw.sh, which sources
# this after lib.sh and calls: sync_hash in the zone's recipe, push_sync before the image stage,
# sync_rows while both containers run. macOS bash 3.2.
# shellcheck disable=SC2154 # REPO, R, SVM, WORK: lib.sh

# sync_files: <file> <its place next to the image script>, one per line
sync_files() {
  echo "$REPO/image/zone/sync.sh sync.sh"
  echo "$REPO/image/zone/lock-subset.sh lock-subset.sh"
  for _f in Cargo.toml Cargo.lock crates/sync/Cargo.toml; do echo "$REPO/$_f sync/$_f"; done
  (cd "$REPO" && find crates/sync/src -name '*.rs' | LC_ALL=C sort) | while read -r _f; do echo "$REPO/$_f sync/$_f"; done
}
sync_hash() { sync_files | while read -r _f _to; do echo "$_to $(sha256 "$_f")"; done > "$R/sync-files.txt"; sha256 "$R/sync-files.txt"; }
# push_sync <socket>: into the VM; prints the errors
push_sync() { sync_files | while read -r _f _to; do push_file "$1" "$_f" "/opt/sekivm/image/$_to" 0644 < /dev/null; done; }

# sync_rows: crates/cli/tests/live_sync.rs runs the CLI under test against the running VMs and
# prints the rows. SVM_SYNC_FILES: how many small files sync.many takes each way
sync_rows() {
  _out=$R/sync.txt
  if [ -n "${CARGO:=$(command -v cargo)}" ]; then
    (cd "$REPO" && SEKIMORE_VM_EXE=$SVM "$CARGO" test --locked -p sekimore-vm --test live_sync -- --ignored --nocapture) > "$_out" 2>&1
  else
    echo 'no cargo to build the test with' > "$_out"
  fi
  while read -r _k _s _r _d; do
    [ "$_k" = ROW ] && case $_r in PASS|FAIL|INFO) row "$_s" "$_r" "$_d" ;; esac
  done < "$_out"
  for _k in refused start both-ways conflict hostile question many stop zone-folder; do
    grep -qE "^ROW sync\.$_k (PASS|FAIL|INFO) " "$_out" || row "sync.$_k" FAIL "not checked: $(tail_of "$_out" 5)"
  done
}
