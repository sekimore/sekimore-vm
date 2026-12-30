#!/usr/bin/env bash
# Prints the version the build in pin.json reports (vfkit --version): the upstream tag and a hash
# of what the build is made from, e.g. v0.6.4-sekimore-0123abcd. The string is inside the binary,
# so it tells whether a built vfkit was made from this pin. The hash covers every key of pin.json
# but `artifacts` (the build itself), the patches and the entitlements. A new input of the build
# or of its signature goes into pin.json, where it is covered, not into a script.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
python3 - "$here" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

here = Path(sys.argv[1])
pin = json.loads((here / "pin.json").read_text())
pin.pop("artifacts", None)
files = [here.parents[1] / p for p in pin["patches"]] + [here / "vfkit.entitlements"]
inputs = [pin, [hashlib.sha256(f.read_bytes()).hexdigest() for f in files]]
digest = hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest()
print(f"{pin['tag']}-sekimore-{digest[:8]}")
PY
