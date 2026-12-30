#!/usr/bin/env bash
# Build the macOS release binaries (arm64) into OUT_DIR: the sekimore-vm CLI and vfkit from the
# pin in third_party/vfkit/pin.json. Signs nothing (macos-sign.sh does).
# Usage: macos-build.sh OUT_DIR
set -euo pipefail

out=${1:?usage: macos-build.sh OUT_DIR}
root=$(cd "$(dirname "$0")/../.." && pwd)
pin=$root/third_party/vfkit/pin.json
mkdir -p "$out"
out=$(cd "$out" && pwd)

pinval() { python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$pin" "$1"; }

echo "== sekimore-vm"
(cd "$root" && cargo build --release --locked --target aarch64-apple-darwin -p sekimore-vm)
cp "$root/target/aarch64-apple-darwin/release/sekimore-vm" "$out/sekimore-vm"

echo "== vfkit $(pinval tag) ($(pinval commit))"
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/vfkit.XXXXXX")
trap 'chmod -R u+w "$work" 2>/dev/null; rm -rf "$work"' EXIT
curl -fsSL --retry 3 -o "$work/src.tar.gz" "$(pinval source_url)"
echo "$(pinval source_sha256)  $work/src.tar.gz" | shasum -a 256 -c -
mkdir "$work/src"
tar -xzf "$work/src.tar.gz" -C "$work/src" --strip-components 1

patch_ids=
while IFS= read -r p; do
  echo "patch: $p"
  (cd "$work/src" && patch -p1 --forward --batch < "$root/$p")
  patch_ids="$patch_ids$(shasum -a 256 "$root/$p" | cut -c1-8)"
done < <(python3 -c 'import json, sys; print("\n".join(json.load(open(sys.argv[1]))["patches"]))' "$pin")

# Any Go 1.21+ starts the build; the go command then fetches the pinned toolchain and checks it
# against the Go checksum database (actions/setup-go is not on the org's allow list). GitHub's
# macOS images keep Go in the tool cache, not on PATH.
if ! command -v go >/dev/null; then
  cached=$(printf '%s\n' "${RUNNER_TOOL_CACHE:-/nonexistent}"/go/*/arm64/bin | sort -V | tail -n 1)
  [ -x "$cached/go" ] || { echo "no go on PATH or in the runner's tool cache" >&2; exit 1; }
  PATH="$cached:$PATH"
fi
# Fixed here, not taken from the runner's go env: where modules and the toolchain come from and
# what checks them.
export GOTOOLCHAIN GOENV=off GOPROXY=https://proxy.golang.org GOSUMDB=sum.golang.org GONOSUMDB='' \
  GOPRIVATE='' GOINSECURE='' GOFLAGS=''
GOTOOLCHAIN=$(pinval go_toolchain)
(cd "$work/src" && go version)
# a source tarball reports the tag in gitArchiveVersion, which wins over gitVersion
version="$(pinval tag)-sekimore"
[ -z "$patch_ids" ] || version="$version-$(printf '%s' "$patch_ids" | shasum -a 256 | cut -c1-8)"
(
  cd "$work/src"
  GOPATH="$work/go" GOMODCACHE="$work/go/mod" GOCACHE="$work/go/cache" GOFLAGS="-mod=readonly" \
    CGO_ENABLED=1 CGO_CFLAGS=-mmacosx-version-min=13.0 GOOS=darwin GOARCH=arm64 \
    go build -trimpath -ldflags "-X github.com/crc-org/vfkit/pkg/cmdline.gitArchiveVersion=$version" \
    -o "$out/vfkit" ./cmd/vfkit
)

file "$out/sekimore-vm" "$out/vfkit"
