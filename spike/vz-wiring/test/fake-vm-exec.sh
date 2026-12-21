#!/bin/bash
# Stand-in for ssh into the suspended zone VM (SUSPEND=1 in dry-run.sh): fake-vm-exec.sh vm|root|dev CMD
# runs CMD here with test/suspend-shims first on PATH (docker, curl, free, date -s), as long as
# app-a's stand-in vfkit runs: none running (suspended) is ssh's exit 255, and a command still
# running when it goes ends with 255 too (its vsock socket is gone).
mode=$1; shift
here=$(cd "$(dirname "$0")" && pwd)
up() { p=$(cat "$SPIKE_WORK/run/app-a.pid" 2>/dev/null) && [ -n "$p" ] && kill -0 "$p" 2>/dev/null \
  && ! grep -q '^State:.*Z' "/proc/$p/status" 2>/dev/null; }
up || { echo "ssh: connection closed (stand-in: app-a is not running)" >&2; exit 255; }
vf=$(cat "$SPIKE_WORK/run/app-a.pid")
FAKE_EXEC_MODE=$mode PATH="$here/suspend-shims:$PATH" sh -c "$1" &
c=$!
while kill -0 "$c" 2>/dev/null; do
  if ! kill -0 "$vf" 2>/dev/null || grep -q '^State:.*Z' "/proc/$vf/status" 2>/dev/null; then
    pkill -P "$c" 2>/dev/null; kill "$c" 2>/dev/null; exit 255
  fi
  sleep 0.1
done
wait "$c"
