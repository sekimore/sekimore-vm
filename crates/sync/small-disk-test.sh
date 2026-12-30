#!/bin/bash
# The tests with a full disk, with a tmpfs of 8 MiB for one side. Needs Docker, not root.
#   crates/sync/small-disk-test.sh
set -eu
cd "$(dirname "$0")/../.."
bin=$(cargo test -p sekimore-vm-sync --test cut_short --no-run --message-format=json |
  sed -n 's/.*"name":"cut_short".*"executable":"\([^"]*\)".*/\1/p' | tail -n 1)
exec docker run --rm --tmpfs /small:size=8m,mode=1777 -e SEKIMORE_SYNC_TEST_SMALL_DISK=/small \
  -v "$bin:/test:ro" --user 1000:1000 debian:trixie-slim /test --exact a_full_disk_on_either_side --nocapture
