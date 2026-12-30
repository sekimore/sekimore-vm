#!/bin/bash
# lock-subset.sh <all> <part>: fails unless every package of the second Cargo.lock is in the first
# one with the same version, source and checksum.
set -eu
packages() {
  awk '/^\[\[package\]\]/ { if (p) print p; p = "" }
    /^(name|version|source|checksum) = / { p = p $3 " " }
    END { if (p) print p }' "$1" | LC_ALL=C sort
}
[ -n "$(packages "$2")" ] || { echo "no packages in $2" >&2; exit 1; }
new=$(LC_ALL=C comm -13 <(packages "$1") <(packages "$2"))
[ -z "$new" ] || { echo "not in $1: $new" >&2; exit 1; }
