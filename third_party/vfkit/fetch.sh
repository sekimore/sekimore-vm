#!/usr/bin/env bash
# Downloads the pinned vfkit (pin.json: our signed and notarized release build) to DEST, and with
# NOTICES also the licence texts that ship with it. Nothing is written to DEST unless the zip and
# the binary have the pinned sha256. A DEST that already matches is kept, without a download.
# Usage: fetch.sh DEST [NOTICES]
# Exit: 0 DEST is the pinned vfkit; 3 no build is pinned; 1 anything else.
set -euo pipefail

dest=${1:?usage: fetch.sh DEST [NOTICES]}
notices=${2:-}
here=$(cd "$(dirname "$0")" && pwd)
pin=$here/pin.json

fail() { echo "fetch.sh: $*" >&2; exit 1; }
sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
pinval() {
  python3 -c 'import json, sys
a = [a for a in json.load(open(sys.argv[1])).get("artifacts", []) if a["target"] == "aarch64-macos"]
print(a[0][sys.argv[2]] if a else "")' "$pin" "$1"
}

want=$(pinval sha256)
if [ -z "$want" ]; then
  echo "fetch.sh: no pinned vfkit build in third_party/vfkit/pin.json" >&2
  exit 3
fi
version=$("$here/version.sh")
check_version() {
  LC_ALL=C grep -aqF -- "$version" "$1" ||
    fail "the pinned build is not $version: pin.json, a patch or the entitlements changed after it was built"
}
if [ -z "$notices" ] && [ -f "$dest" ] && [ "$(sha256 "$dest")" = "$want" ]; then
  check_version "$dest"
  chmod 755 "$dest"
  exit 0
fi
url=$(pinval zip_url)
zip_want=$(pinval zip_sha256)

mkdir -p "$(dirname "$dest")"
work=$(mktemp -d "${TMPDIR:-/tmp}/vfkit-fetch.XXXXXX")
part=$dest.part.$$
trap 'rm -rf "$work" "$part"' EXIT
curl -fsSL --proto '=https' --retry 3 -o "$work/vfkit.zip" "$url" || fail "download failed: $url"
got=$(sha256 "$work/vfkit.zip")
[ "$got" = "$zip_want" ] || fail "$url: sha256 $got, want $zip_want"
unzip -p "$work/vfkit.zip" '*/vfkit' > "$part" || fail "$url: no vfkit in the zip"
got=$(sha256 "$part")
[ "$got" = "$want" ] || fail "vfkit in $url: sha256 $got, want $want"
check_version "$part"
if [ -n "$notices" ]; then
  unzip -p "$work/vfkit.zip" '*/vfkit-NOTICES.txt' > "$notices" || fail "$url: no vfkit-NOTICES.txt in the zip"
fi
chmod 755 "$part"
mv -f "$part" "$dest"
