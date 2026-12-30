#!/usr/bin/env bash
# Sign the macOS binaries in DIR with the hardened runtime and check the result.
#   vfkit        third_party/vfkit/vfkit.entitlements (com.apple.security.virtualization only)
#   sekimore-vm  no entitlements
# IDENTITY "-" signs ad hoc (no timestamp); anything else is the SHA-1 of a Developer ID
# Application identity in $KEYCHAIN, signed with a secure timestamp.
# Prints only the flags and entitlements, not the certificate's subject.
# Usage: macos-sign.sh IDENTITY DIR
set -euo pipefail

identity=${1:?usage: macos-sign.sh IDENTITY DIR}
dir=${2:?usage: macos-sign.sh IDENTITY DIR}
root=$(cd "$(dirname "$0")/../.." && pwd)
ent=$root/third_party/vfkit/vfkit.entitlements

args=(--force --options runtime --sign "$identity")
if [ "$identity" = "-" ]; then
  args+=(--timestamp=none)
else
  args+=(--timestamp)
  [ -z "${KEYCHAIN:-}" ] || args+=(--keychain "$KEYCHAIN")
fi

codesign "${args[@]}" --entitlements "$ent" "$dir/vfkit"
codesign "${args[@]}" "$dir/sekimore-vm"

# entitlements of a signed file as JSON ({} when it has none)
entitlements_json() {
  codesign -d --entitlements - --xml "$1" 2>/dev/null | python3 -c '
import json, plistlib, sys
data = sys.stdin.buffer.read()
print(json.dumps(plistlib.loads(data) if data.strip() else {}, sort_keys=True))'
}

fail=0
for f in vfkit sekimore-vm; do
  p=$dir/$f
  echo "== $f"
  codesign --verify --strict --deep --verbose=2 "$p"
  # the flags line only: the Authority lines name the certificate's owner
  flags=$(codesign -dv "$p" 2>&1 | grep -E '^CodeDirectory ' || true)
  echo "$flags"
  case $flags in
    *"(runtime)"* | *",runtime"* | *"runtime,"*) ;;
    *) echo "ERROR: $f is not signed with the hardened runtime" >&2; fail=1 ;;
  esac
  echo "entitlements:"
  codesign -d --entitlements :- "$p" 2>/dev/null || true
  echo
  got=$(entitlements_json "$p")
  case $f in
    vfkit) want='{"com.apple.security.virtualization": true}' ;;
    *) want='{}' ;;
  esac
  if [ "$got" != "$want" ]; then
    echo "ERROR: $f has entitlements $got, want $want" >&2; fail=1
  fi
  # starts under the hardened runtime
  "$p" --version || { echo "ERROR: $f --version failed" >&2; fail=1; }
done
exit $fail
