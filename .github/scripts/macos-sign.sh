#!/usr/bin/env bash
# Sign one macOS binary in DIR, FILE, with the hardened runtime and check the result. Signing
# changes the file's sha256: the pinned vfkit that ships with sekimore-vm must never come here.
#   vfkit        third_party/vfkit/vfkit.entitlements (com.apple.security.virtualization only)
#   sekimore-vm  no entitlements
# IDENTITY "-" signs ad hoc (no timestamp); anything else is the SHA-1 of a Developer ID
# Application identity in $KEYCHAIN, signed with a secure timestamp.
# Prints only the flags and entitlements, not the certificate's subject. Runs nothing it signed
# (macos-smoke.sh does, after the keychain is removed).
# Usage: macos-sign.sh IDENTITY DIR vfkit|sekimore-vm
set -euo pipefail

usage="usage: macos-sign.sh IDENTITY DIR vfkit|sekimore-vm"
identity=${1:?$usage}
dir=${2:?$usage}
f=${3:?$usage}
root=$(cd "$(dirname "$0")/../.." && pwd)
ent=$root/third_party/vfkit/vfkit.entitlements

args=(--force --sign "$identity")
if [ "$identity" = "-" ]; then
  args+=(--timestamp=none)
else
  args+=(--timestamp)
  [ -z "${KEYCHAIN:-}" ] || args+=(--keychain "$KEYCHAIN")
fi

case $f in
  vfkit)
    # from pin.json, so that third_party/vfkit/version.sh covers them
    signval() { python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["codesign"][sys.argv[2]])' "$root/third_party/vfkit/pin.json" "$1"; }
    options=$(signval options)
    identifier=$(signval identifier)
    args+=(--entitlements "$ent")
    want='{"com.apple.security.virtualization": true}'
    ;;
  sekimore-vm) options=runtime; identifier=io.github.sekimore.sekimore-vm; want='{}' ;;
  *) echo "$usage" >&2; exit 2 ;;
esac
p=$dir/$f
codesign "${args[@]}" --options "$options" --identifier "$identifier" "$p"

# entitlements of a signed file as JSON ({} when it has none)
entitlements_json() {
  codesign -d --entitlements - --xml "$1" 2>/dev/null | python3 -c '
import json, plistlib, sys
data = sys.stdin.buffer.read()
print(json.dumps(plistlib.loads(data) if data.strip() else {}, sort_keys=True))'
}

fail=0
echo "== $f"
codesign --verify --strict --deep --verbose=2 "$p"
# the flags line only: the Authority lines name the certificate's owner
info=$(codesign -dv "$p" 2>&1)
flags=$(printf '%s\n' "$info" | grep -E '^CodeDirectory ' || true)
ident=$(printf '%s\n' "$info" | sed -n 's/^Identifier=//p')
echo "$flags"
echo "Identifier=$ident"
if [ "$ident" != "io.github.sekimore.$f" ]; then
  echo "ERROR: $f has identifier $ident, want io.github.sekimore.$f" >&2; fail=1
fi
case $flags in
  *"(runtime)"* | *",runtime"* | *"runtime,"*) ;;
  *) echo "ERROR: $f is not signed with the hardened runtime" >&2; fail=1 ;;
esac
echo "entitlements:"
codesign -d --entitlements :- "$p" 2>/dev/null || true
echo
got=$(entitlements_json "$p")
if [ "$got" != "$want" ]; then
  echo "ERROR: $f has entitlements $got, want $want" >&2; fail=1
fi
exit $fail
