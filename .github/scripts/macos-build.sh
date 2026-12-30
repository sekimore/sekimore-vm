#!/usr/bin/env bash
# Build one macOS release binary (arm64) into OUT_DIR: `sekimore-vm`, the CLI, or `vfkit`, from the
# source in third_party/vfkit/pin.json, with vfkit-NOTICES.txt, the licence texts of what it is
# built from. Signs nothing (macos-sign.sh does).
# Usage: macos-build.sh OUT_DIR vfkit|sekimore-vm
set -euo pipefail

out=${1:?usage: macos-build.sh OUT_DIR vfkit|sekimore-vm}
what=${2:?usage: macos-build.sh OUT_DIR vfkit|sekimore-vm}
root=$(cd "$(dirname "$0")/../.." && pwd)
pin=$root/third_party/vfkit/pin.json
mkdir -p "$out"
out=$(cd "$out" && pwd)

pinval() { python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$pin" "$1"; }

case $what in
  sekimore-vm)
    echo "== sekimore-vm"
    (cd "$root" && cargo build --release --locked --target aarch64-apple-darwin -p sekimore-vm)
    cp "$root/target/aarch64-apple-darwin/release/sekimore-vm" "$out/sekimore-vm"
    file "$out/sekimore-vm"
    exit 0
    ;;
  vfkit) ;;
  *) echo "no such product: $what" >&2; exit 1 ;;
esac

echo "== vfkit $(pinval tag) ($(pinval commit))"
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/vfkit.XXXXXX")
trap 'chmod -R u+w "$work" 2>/dev/null; rm -rf "$work"' EXIT
curl -fsSL --retry 3 -o "$work/src.tar.gz" "$(pinval source_url)"
echo "$(pinval source_sha256)  $work/src.tar.gz" | shasum -a 256 -c -
mkdir "$work/src"
tar -xzf "$work/src.tar.gz" -C "$work/src" --strip-components 1

while IFS= read -r p; do
  echo "patch: $p"
  (cd "$work/src" && patch -p1 --forward --batch < "$root/$p")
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
version=$("$root/third_party/vfkit/version.sh")
(
  cd "$work/src"
  export GOPATH="$work/go" GOMODCACHE="$work/go/mod" GOCACHE="$work/go/cache"
  # what changes the binary comes from pin.json, so that version.sh covers it
  while IFS= read -r kv; do export "${kv?}"; done < <(
    python3 -c 'import json, sys; print("\n".join(f"{k}={v}" for k, v in json.load(open(sys.argv[1]))["go_env"].items()))' "$pin")
  flags=()
  while IFS= read -r x; do flags+=("$x"); done < <(
    python3 -c 'import json, sys; print("\n".join(json.load(open(sys.argv[1]))["go_build_flags"]))' "$pin")
  echo "go build ${flags[*]} (GOOS=$GOOS GOARCH=$GOARCH CGO_ENABLED=$CGO_ENABLED CGO_CFLAGS=$CGO_CFLAGS GOFLAGS=$GOFLAGS)"
  go build "${flags[@]}" -ldflags "-X github.com/crc-org/vfkit/pkg/cmdline.gitArchiveVersion=$version" \
    -o "$out/vfkit" ./cmd/vfkit

  # the licence and notice files of vfkit, of each module linked into it and of Go
  {
    echo "vfkit $version: https://github.com/crc-org/vfkit $(pinval tag), modified by the patches in"
    echo "third_party/vfkit/pin.json of https://github.com/sekimore/sekimore-vm."
    {
      go list -deps -f '{{with .Module}}{{.Path}} {{.Version}}|{{.Dir}}{{end}}' ./cmd/vfkit | sed '/^$/d' | sort -u
      echo "Go $(pinval go_toolchain)|$(go env GOROOT)"
    } | while IFS='|' read -r name dir; do
      n=0
      for f in "$dir"/LICEN[CS]E* "$dir"/NOTICE* "$dir"/COPYING*; do
        [ -f "$f" ] || continue
        n=$((n + 1))
        printf '\n==== %s: %s\n\n' "$name" "$(basename "$f")"
        cat "$f"
      done
      [ "$n" -gt 0 ] || { echo "no licence file for $name in $dir" >&2; exit 1; }
    done
  } > "$out/vfkit-NOTICES.txt"
)
grep '^====' "$out/vfkit-NOTICES.txt"
file "$out/vfkit"
