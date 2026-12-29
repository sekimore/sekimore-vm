#!/bin/bash
# The folders sync against the real guest agent (spike/vz-wiring/guest/sync/sync.py) on Linux:
# go test in the golang image (it has python3), with spike/ mounted so the test finds sync.py.
# Also the unit tests, go vet, and the Windows builds (amd64, arm64). No VM, no network.
#   bash test/folders-in-docker.sh
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
spike=$(cd "$here/.." && pwd)
GO_IMAGE=${GO_IMAGE:-golang:1.25-trixie}
docker run --rm -v "$spike:/spike" -w /spike/win-cable -v sekivm-gocache:/root/.cache/go-build \
  -e CGO_ENABLED=0 -e SEKIVM_SYNC_PY=/spike/vz-wiring/guest/sync/sync.py -u "$(id -u):$(id -g)" \
  -e HOME=/tmp -e GOCACHE=/tmp/gocache -e PYTHONDONTWRITEBYTECODE=1 "$GO_IMAGE" sh -ec '
    python3 --version
    go vet ./...
    GOOS=windows GOARCH=amd64 go vet ./...
    for a in amd64 arm64; do GOOS=windows GOARCH=$a go build -o /dev/null . && echo "ok    windows/$a build"; done
    go test -count=1 -v -timeout 600s -run "Folders|SyncFrame|KeyJSON|NameRules|Decide|HostKey" . 2>&1 |
      grep -E "^(=== RUN|--- |ok|FAIL|PASS)|INFO|refused|conflict|_test.go" || true
    go test -count=1 -timeout 600s ./...
  '
