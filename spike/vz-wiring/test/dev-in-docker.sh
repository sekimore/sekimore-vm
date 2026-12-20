#!/bin/bash
# Linux check of dev (guest/dev) without VMs: builds the dev image, runs it privileged as
# app-setup.sh does (container name dev), loads the host's alpine and nginx:alpine into its
# dockerd (no Docker Hub pull from dev), then runs app-setup.sh's clone-compose block itself.
# The clone goes straight to GitHub, not through a gateway. Also checks that the compose network
# stays off dev's own 172.17.0.0/16.
#   bash test/dev-in-docker.sh            (ALPINE=alpine:3.20 to pick the local alpine image)
# shellcheck disable=SC2034,SC2329 # the variables and functions are used by the eval'd block
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
ALPINE=${ALPINE:-alpine:3.20}
die() { echo "dev-in-docker: $*" >&2; exit 1; }
docker inspect dev >/dev/null 2>&1 && die "a container named dev exists already"
docker image inspect "$ALPINE" >/dev/null 2>&1 || die "no local $ALPINE (ALPINE= to pick another)"
docker image inspect nginx:alpine >/dev/null 2>&1 || die "no local nginx:alpine (docker pull nginx:alpine)"

tmp=$(mktemp -d)
cleanup() { docker rm -f dev >/dev/null 2>&1; docker volume rm spike-dev-test-docker >/dev/null 2>&1; rm -rf "$tmp"; }
trap cleanup EXIT
cp "$here/guest/dev/Dockerfile" "$here/guest/dev/entry.sh" "$here/guest/dev/compose.yaml" "$tmp/"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTest test" > "$tmp/authorized_keys"
docker build -q -t spike-dev-test "$tmp" >/dev/null || die "build"
docker run -d --name dev --privileged -v spike-dev-test-docker:/var/lib/docker spike-dev-test >/dev/null || die "run dev"
for _ in $(seq 60); do docker exec dev docker info >/dev/null 2>&1 && break; sleep 1; done
docker save "$ALPINE" | docker exec -i dev docker load -q >/dev/null || die "loading $ALPINE"
docker exec dev docker tag "$ALPINE" alpine || die "tag alpine"
docker save nginx:alpine | docker exec -i dev docker load -q >/dev/null || die "loading nginx:alpine"

# what app-setup.sh has around the block: common.sh's helpers, rows on stdout, its env
# shellcheck source=SCRIPTDIR/../guest/common.sh
. "$here/guest/common.sh"
say() { printf 'SPIKE %s\n' "$*"; }
SPIKE_VM=dev-test COMPOSE=1
CLONE_URL=$(cd "$here" && python3 -B -c 'import kit; print(kit.CLONE_URL)')
SPIKE_LOG_DIR=$tmp SPIKE_CONSOLE=/dev/stderr
block=$(sed -n '/^# >>> clone-compose$/,/^# <<< clone-compose$/p' "$here/guest/app-setup.sh")
[ -n "$block" ] || die "no clone-compose block in app-setup.sh"

# the compose network, read while the project is up (from a second shell)
( for _ in $(seq 120); do
    s=$(docker exec dev docker network inspect -f '{{(index .IPAM.Config 0).Subnet}}' spike_default 2>/dev/null) \
      && { echo "$s" > "$tmp/subnet"; break; }
    sleep 0.5
  done ) &
out=$(eval "$block" 2>&1)
wait
echo "$out"
rc=0
for step in dev.git.clone dev.compose.up dev.compose.fetch dev.compose.down; do
  echo "$out" | grep -q "^SPIKE RESULT dev-test.$step PASS" || { echo "FAIL: $step"; rc=1; }
done
subnet=$(cat "$tmp/subnet" 2>/dev/null)
echo "compose network: ${subnet:-not seen}"
case $subnet in 172.29.*) ;; *) echo "FAIL: compose network not in 172.29.0.0/16"; rc=1 ;; esac
echo "dev-in-docker: exit $rc"
exit $rc
