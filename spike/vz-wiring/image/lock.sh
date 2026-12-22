#!/bin/bash
# Dev time (Issue #24): resolve pins.json into lock.json. apt, in a debian container pointed at
# the pinned snapshot, picks every package (Essential: yes, plus the builder's and the zone
# VM's lists, no Recommends); image.py lock then checks each against the snapshot's Release
# (sha256 pinned) and Packages index, and pins the gateway's arm64 manifest, config and layers.
#   bash image/lock.sh                                  (docker and network)
#   bash image/lock.sh image/pins-amd64.json image/lock-amd64.json   (Linux hosts, Issue #39)
# Docker runs apt for the pins' arch (--platform linux/<arch>; emulated if it is not this machine's).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
pins=${1:-$here/pins.json}
out=${2:-$here/lock.json}
arch=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["arch"])' "$pins")
DOCKER_PLATFORM=${DOCKER_PLATFORM:-linux/$arch}
ts=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["snapshot"])' "$pins")
list() { python3 -c 'import json,sys; print(" ".join(json.load(open(sys.argv[1]))[sys.argv[2]]))' "$pins" "$1"; }
cat > "$tmp/resolve.sh" <<'IN'
set -eu
ts=$1; shift
rm -f /etc/apt/sources.list.d/* /etc/apt/apt.conf.d/docker-*
cat > /etc/apt/sources.list.d/snapshot.sources <<S
Types: deb
URIs: http://snapshot.debian.org/archive/debian/$ts
Suites: trixie
Components: main
Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg
Check-Valid-Until: no
S
apt-get -qq update
ess=$(awk 'BEGIN { RS = "" } /\nEssential: yes/ { split($0, a, "\n"); sub("Package: ", "", a[1]); print a[1] }' \
  /var/lib/apt/lists/*binary-*_Packages | sort -u)
: > /tmp/empty-status
# shellcheck disable=SC2086
apt-get -o Dir::State::status=/tmp/empty-status -o APT::Install-Recommends=false \
  -o APT::Get::Print-URIs=true -qq -y install $ess "$@"
IN
for set in builder include; do
  # shellcheck disable=SC2046
  docker run --rm ${DOCKER_PLATFORM:+--platform "$DOCKER_PLATFORM"} -v "$tmp:/w" debian:trixie \
    bash /w/resolve.sh "$ts" $(list $set) > "$tmp/$set.uris"
done
python3 "$kit/image.py" lock --pins "$pins" --uris "builder=$tmp/builder.uris" --uris "zone=$tmp/include.uris" \
  --out "$out"
