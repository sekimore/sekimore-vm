#!/usr/bin/env bash
# Submit ZIP to Apple's notary service and wait. Fails unless the status is Accepted, and then
# prints the notary log. Reads the App Store Connect API key from the environment:
#   NOTARY_KEY_P8 (the .p8 file's contents), NOTARY_KEY_ID, NOTARY_ISSUER_ID.
# The key is written to $RUNNER_TEMP with umask 077 and removed on exit.
# Usage: macos-notarize.sh ZIP
set -euo pipefail

zip=${1:?usage: macos-notarize.sh ZIP}
: "${NOTARY_KEY_P8:?}" "${NOTARY_KEY_ID:?}" "${NOTARY_ISSUER_ID:?}"

key=$(umask 077 && mktemp "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/notary.XXXXXX")
trap 'rm -f "$key"' EXIT
printf '%s\n' "$NOTARY_KEY_P8" > "$key"
auth=(--key "$key" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID")

# notarytool can exit 0 for an Invalid submission: read the status from its JSON.
res=$(xcrun notarytool submit "$zip" "${auth[@]}" --wait --timeout 1h --output-format json) || true
read -r id status < <(printf '%s' "$res" | python3 -c '
import json, sys
try:
    d = json.load(sys.stdin)
except ValueError:
    d = {}
print(d.get("id") or "-", d.get("status") or "-")')
echo "submission: $id status: $status"
if [ "$status" != "Accepted" ]; then
  if [ "$id" != "-" ]; then
    xcrun notarytool log "$id" "${auth[@]}" || true
  else
    printf '%s\n' "$res"
  fi
  exit 1
fi
