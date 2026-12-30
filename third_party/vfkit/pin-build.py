#!/usr/bin/env python3
"""Pins a published vfkit release in pin.json.

Usage: pin-build.py TAG SHA256

TAG is the release (vfkit-<upstream tag>-<n>) and SHA256 the signed binary's, as the release-macos
run that signed it printed it. Downloads the release's zip and writes `artifacts` only if the
vfkit inside has that sha256 and was built from this pin's source and patches.
"""
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
RELEASES = "https://github.com/sekimore/sekimore-vm/releases/download"


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: pin-build.py TAG SHA256")
    tag, want = sys.argv[1:]
    path = HERE / "pin.json"
    pin = json.loads(path.read_text())
    if not re.fullmatch(rf"vfkit-{re.escape(pin['tag'])}-[1-9][0-9]*", tag):
        sys.exit(f"pin-build.py: {tag} is not a vfkit-{pin['tag']}-<n> release")
    if not re.fullmatch(r"[0-9a-f]{64}", want):
        sys.exit(f"pin-build.py: not a sha256 (64 lowercase hex digits): {want}")
    url = f"{RELEASES}/{tag}/{tag}-macos-arm64.zip"
    with tempfile.TemporaryDirectory() as d:
        z = Path(d) / "vfkit.zip"
        r = subprocess.run(["curl", "-fsSL", "--proto", "=https", "--retry", "3", "-o", str(z), url])
        if r.returncode:
            sys.exit(f"pin-build.py: download failed (is the release published?): {url}")
        zip_sha = hashlib.sha256(z.read_bytes()).hexdigest()
        with zipfile.ZipFile(z) as f:
            names = [n for n in f.namelist() if n.endswith("/vfkit")]
            if len(names) != 1:
                sys.exit(f"pin-build.py: {url}: want one vfkit in the zip, found {names}")
            vfkit = f.read(names[0])
    got = hashlib.sha256(vfkit).hexdigest()
    if got != want:
        sys.exit(f"pin-build.py: vfkit in {url}: sha256 {got}, want {want}")
    version = subprocess.check_output([str(HERE / "version.sh")], text=True).strip()
    if version.encode() not in vfkit:
        sys.exit(f"pin-build.py: {tag} is not built from this pin ({version})")
    pin["artifacts"] = [
        {
            "target": "aarch64-macos",
            "file": "vfkit",
            "sha256": got,
            "zip_url": url,
            "zip_sha256": zip_sha,
        }
    ]
    path.write_text(json.dumps(pin, indent=2) + "\n")
    print(f"pinned {tag} ({version}), sha256 {got}")


if __name__ == "__main__":
    main()
