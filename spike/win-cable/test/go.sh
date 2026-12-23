#!/bin/bash
# Run go in the golang container on the kit's module (no Go needed on the Linux host).
#   bash test/go.sh build|test|vet ...     e.g. bash test/go.sh test ./...
#   bash test/go.sh binaries               bin/sekivm-cable-<os>-<arch> for linux and windows, amd64 and arm64
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
GO_IMAGE=${GO_IMAGE:-golang:1.25-trixie}
run() {
  # the parent (spike/) is mounted too: the tests read spike/vz-wiring's guest scripts that the seed bundles
  docker run --rm -v "$(dirname "$here"):/spike" -w /spike/win-cable -v sekivm-gocache:/root/.cache/go-build \
    -e CGO_ENABLED=0 -e GOOS -e GOARCH -u "$(id -u):$(id -g)" -e HOME=/tmp -e GOCACHE=/tmp/gocache "$GO_IMAGE" "$@"
}
if [ "${1:-}" = binaries ]; then
  run sh -ec 'for t in linux/amd64 linux/arm64 windows/amd64 windows/arm64; do
    o=${t%/*}; a=${t#*/}; x=; [ "$o" = windows ] && x=.exe
    GOOS=$o GOARCH=$a go build -trimpath -ldflags=-s -o "bin/sekivm-cable-$o-$a$x" .
  done; ls -l bin'
else
  run go "$@"
fi
