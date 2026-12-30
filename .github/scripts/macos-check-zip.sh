#!/usr/bin/env bash
# Fails unless vfkit comes out of ZIP the way third_party/vfkit/fetch.sh and pin-build.py take it
# out: exactly one entry .../vfkit, with the bytes of DIR/vfkit. Checked before notarization, not
# after a person has published the zip.
# Usage: macos-check-zip.sh ZIP DIR
set -euo pipefail
zip=${1:?usage: macos-check-zip.sh ZIP DIR}
dir=${2:?usage: macos-check-zip.sh ZIP DIR}
n=$(python3 -c 'import sys, zipfile
print(sum(n.endswith("/vfkit") for n in zipfile.ZipFile(sys.argv[1]).namelist()))' "$zip")
[ "$n" = 1 ] || { echo "ERROR: $zip has $n entries named vfkit, want 1" >&2; exit 1; }
got=$(unzip -p "$zip" '*/vfkit' | shasum -a 256 | cut -d' ' -f1)
want=$(shasum -a 256 "$dir/vfkit" | cut -d' ' -f1)
[ "$got" = "$want" ] || { echo "ERROR: vfkit in $zip: sha256 $got, want $want" >&2; exit 1; }
[ -n "$(unzip -p "$zip" '*/vfkit-NOTICES.txt' | head -c 1)" ] || { echo "ERROR: no vfkit-NOTICES.txt in $zip" >&2; exit 1; }
echo "vfkit in the zip: sha256 $got"
