#!/usr/bin/env bash
# Prints the sha256 of the release binaries in DIR on one line: "<sha> <file>,<sha> <file>".
# Usage: macos-hash.sh DIR
set -euo pipefail
cd "${1:?usage: macos-hash.sh DIR}"
shasum -a 256 sekimore-vm vfkit | tr -s ' ' | paste -s -d , -
