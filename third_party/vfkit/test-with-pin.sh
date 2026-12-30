#!/usr/bin/env bash
# Runs the tests as they will run once a build is pinned: writes the tests' stand-in
# (crates/cli/tests/fake/vfkit.py) into pin.json as the pinned build, runs cargo test, and puts
# pin.json back. The pin is compiled into sekimore-vm, so this needs no switch in the product.
# Usage: test-with-pin.sh [cargo test arguments]
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
pin=$here/pin.json
saved=$(mktemp "${TMPDIR:-/tmp}/vfkit-pin.XXXXXX")
cp "$pin" "$saved"
trap 'cp "$saved" "$pin"; rm -f "$saved"' EXIT
python3 - "$pin" "$root/crates/cli/tests/fake/vfkit.py" <<'PY'
import hashlib, json, sys
pin = json.load(open(sys.argv[1]))
sha = hashlib.sha256(open(sys.argv[2], "rb").read()).hexdigest()
pin["artifacts"] = [{"target": "aarch64-macos", "file": "vfkit", "sha256": sha}]
json.dump(pin, open(sys.argv[1], "w"), indent=2)
PY
cd "$root"
# without this a pin that did not reach the build would only skip the pinned cases
export VFKIT_TEST_EXPECT_PIN=1
cargo test "$@"
