#!/usr/bin/env bash
# Downloads the unsigned build that the `build` job of this run uploaded into DIR and fails
# unless their sha256 is WANT_SHA256 (the build job's output). actions/download-artifact is not
# on the org's allow list, so this uses gh with the run's token (GH_TOKEN, actions: read).
# Usage: macos-fetch-build.sh DIR
set -euo pipefail
dir=${1:?usage: macos-fetch-build.sh DIR}
: "${WANT_SHA256:?}" "${GH_TOKEN:?}"
here=$(cd "$(dirname "$0")" && pwd)
gh run download "$GITHUB_RUN_ID" --repo "$GITHUB_REPOSITORY" --name macos-arm64-unsigned --dir "$dir"
got=$("$here/macos-hash.sh" "$dir")
if [ "$got" != "$WANT_SHA256" ]; then
  echo "ERROR: the downloaded build is not what the build job made" >&2
  echo "  got:  $got" >&2
  echo "  want: $WANT_SHA256" >&2
  exit 1
fi
# artifacts do not keep the mode bits
for f in vfkit sekimore-vm; do
  [ ! -f "$dir/$f" ] || chmod 755 "$dir/$f"
done
echo "$got"
