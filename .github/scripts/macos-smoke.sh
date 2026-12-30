#!/usr/bin/env bash
# Starts each signed binary once (--version) under the hardened runtime. Run it only after the
# signing keychain is gone: these are the binaries we just built.
# Usage: macos-smoke.sh DIR
set -euo pipefail
dir=${1:?usage: macos-smoke.sh DIR}
for f in vfkit sekimore-vm; do
  "$dir/$f" --version
done
