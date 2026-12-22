#!/bin/bash
# G15 (Issue #44): the guest agent against a hostile sandbox. A privileged container plays the zone
# VM (the agent is root there; the jail needs mount, pid and net namespaces); guest/sync/g15-guest.py
# runs the races in it (SYNC=1 runs the same in the Mac kit's app VM).
#   bash test/g15-in-docker.sh [jail|root|both] [g15-guest.py options, e.g. --bench --secs 6]
# jail (the default) must pass. root (--no-jail) shows what the jail is for: its git.filter rows
# FAIL. G15_SYNC=<path to a sync.py> tests another version (the one before the fix).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
img=spike-g15-test
c=spike-g15-vm-$$
modes=${1:-jail}
[ $# -gt 0 ] && shift
sync=${G15_SYNC:-$kit/guest/sync/sync.py}
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() { docker rm -f "$c" >/dev/null 2>&1 || true; }
trap cleanup EXIT

docker build -q -t "$img" - >/dev/null <<'DOCKERFILE'
FROM debian:trixie
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    python3 git procps util-linux iproute2 >/dev/null && rm -rf /var/lib/apt/lists/*
DOCKERFILE
docker run -d --name "$c" --privileged "$img" sleep infinity >/dev/null
docker exec "$c" sh -c 'useradd -u 1000 -m dev && mkdir -p /opt/spike/sync'
docker cp "$sync" "$c:/opt/spike/sync/sync.py"
docker cp "$kit/guest/sync/g15-guest.py" "$c:/opt/spike/sync/g15-guest.py"
echo "kernel $(docker exec "$c" uname -r), $(docker exec "$c" python3 --version), $(docker exec "$c" git --version)"
rc=0
case $modes in both) modes="root jail" ;; esac
for m in $modes; do
  echo "--- $m"
  docker exec "$c" python3 /opt/spike/sync/g15-guest.py --sync /opt/spike/sync/sync.py --mode "$m" --prefix /srv "$@" || rc=1
done
exit "$rc"
