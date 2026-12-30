#!/usr/bin/env bash
# Prints the version the build in pin.json reports (vfkit --version): the upstream tag and a hash
# of our patches, e.g. v0.6.4-sekimore-0123abcd. The string is inside the binary, so it tells
# whether a built vfkit was made from this pin's source.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
ids=
while IFS= read -r p; do
  [ -n "$p" ] || continue
  ids="$ids$(shasum -a 256 "$root/$p" | cut -c1-8)"
done < <(python3 -c 'import json, sys; print("\n".join(json.load(open(sys.argv[1]))["patches"]))' "$here/pin.json")
v="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["tag"])' "$here/pin.json")-sekimore"
[ -z "$ids" ] || v="$v-$(printf '%s' "$ids" | shasum -a 256 | cut -c1-8)"
echo "$v"
