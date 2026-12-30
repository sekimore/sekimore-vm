#!/usr/bin/env bash
# Which product this release-macos run makes, on stdout: `vfkit` or `sekimore-vm`.
#   tag vfkit-<upstream tag>-<n>  our signed vfkit build, to be pinned in third_party/vfkit/pin.json
#   tag v<digit>...               sekimore-vm with the pinned vfkit
#   workflow_dispatch             WHAT, the run's input
# Any other tag fails. Both kinds match v*, so the tag ruleset and the `release` environment's
# deployment rule cover them.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
if [ "${GITHUB_EVENT_NAME:?}" = workflow_dispatch ]; then
  case ${WHAT:-} in
    vfkit | sekimore-vm) echo "$WHAT"; exit 0 ;;
    *) echo "ERROR: no such product: ${WHAT:-}" >&2; exit 1 ;;
  esac
fi
tag=${GITHUB_REF_NAME:?}
upstream=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["tag"])' "$root/third_party/vfkit/pin.json")
if [[ $tag == vfkit-* ]]; then
  n=${tag#"vfkit-$upstream-"}
  if [[ $n == "$tag" || ! $n =~ ^[1-9][0-9]*$ ]]; then
    echo "ERROR: $tag is not vfkit-$upstream-<n> (third_party/vfkit/pin.json builds $upstream)" >&2
    exit 1
  fi
  echo vfkit
elif [[ $tag =~ ^v[0-9] ]]; then
  echo sekimore-vm
else
  echo "ERROR: $tag is neither vfkit-$upstream-<n> nor v<version>" >&2
  exit 1
fi
