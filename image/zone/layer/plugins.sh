#!/bin/bash
# plugins.sh <new folder>: Docker Compose and buildx for this architecture, from their releases on GitHub:
# Debian's are too old for what projects use today. Each by version and SHA-256; both are static programs.
# For the containers' image (provision.sh) and the app layer (layer.sh).
#   docker-compose, docker-buildx      VERSIONS   as "<name> <version> <architecture>"      doc/<name>/copyright
# For a new version: the SHA-256 are in the release's checksums.txt. buildx has to be new enough for Compose.
set -euo pipefail
dest=${1:?usage: plugins.sh <new folder>}
fail() { echo "plugins.sh: $*" >&2; exit 1; }
compose=5.8.1 buildx=0.39.1
case $(uname -m) in
  x86_64) arch=amd64 c=x86_64
    compose_sum=cf2713394ca63900da5d00e0be12045634cea93a504e1ab2f2ae24eed7f2d359
    buildx_sum=903090816da68f8bc1a2ff5346dd163a5adacfce4548d003c75df42cd47a9bf4 ;;
  aarch64) arch=arm64 c=aarch64
    compose_sum=e169103deb35aa6633a78eca0a2a0658275d573dd689a33c839c71badfa00cce
    buildx_sum=05c88e0f9152825e609a1cdb391faf14d5f94d23d071eaecb87bae69d98da8b8 ;;
  *) fail "no Docker Compose for $(uname -m)" ;;
esac
mkdir -p "$dest"
# get <name> <version> <SHA-256> <repository> <file of the release>
get() {
  local url=https://github.com/$4/releases/download/v$2/$5 sum
  curl -fsSL --proto '=https' --retry 3 --retry-all-errors --retry-max-time 300 --connect-timeout 20 -m 300 -o "$dest/$1" "$url" || fail "cannot download $url"
  sum=$(sha256sum "$dest/$1" | cut -d' ' -f1)
  [ "$sum" = "$3" ] || fail "$url: sha256 $sum, not $3"
  chmod 0755 "$dest/$1"
  echo "$1 $2 $arch" >> "$dest/VERSIONS"
  mkdir -p "$dest/doc/$1"
  printf '%s %s, unchanged, from %s\nCopyright the %s authors. Licence: Apache-2.0, in common-licenses/Apache-2.0\nIts Go modules, each under its own licence: go version -m %s\n' \
    "$1" "$2" "$url" "$4" "$1" > "$dest/doc/$1/copyright"
}
: > "$dest/VERSIONS"
get docker-compose $compose "$compose_sum" docker/compose "docker-compose-linux-$c"
get docker-buildx $buildx "$buildx_sum" docker/buildx "buildx-v$buildx.linux-$arch"
