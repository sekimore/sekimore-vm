#!/usr/bin/env bash
# Starts each named binary in DIR once (--version) under the hardened runtime. Run it only after
# the signing keychain is gone: these are the binaries we just built.
# Usage: macos-smoke.sh DIR FILE...
set -euo pipefail
dir=${1:?usage: macos-smoke.sh DIR FILE...}
shift
for f in "$@"; do
  "$dir/$f" --version
done
