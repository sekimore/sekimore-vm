#!/usr/bin/env python3
"""Tests of release-what.sh and third_party/vfkit's fetch.sh and pin-build.py, as they are run:
exit code, message and the files left. Works on a copy; a stub curl serves the "release"."""
import hashlib
import io
import json
import os
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
TAG = "vfkit-v0.6.4-1"


def sha(b):
    return hashlib.sha256(b).hexdigest()


def make_zip(files):
    b = io.BytesIO()
    with zipfile.ZipFile(b, "w", zipfile.ZIP_DEFLATED) as z:
        for n, c in files.items():
            z.writestr(f"{TAG}-macos-arm64/{n}", c)
    return b.getvalue()


class Case(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.d = Path(t.name)
        self.repo = self.d / "repo"
        for p in ("third_party/vfkit", ".github/scripts", "spike/vz-wiring"):
            shutil.copytree(ROOT / p, self.repo / p)
        self.vf = self.repo / "third_party/vfkit"
        self.pin = self.vf / "pin.json"
        # whatever is pinned today, start without a build
        p = json.loads(self.pin.read_text())
        p.pop("artifacts", None)
        p["tag"] = "v0.6.4"
        self.pin.write_text(json.dumps(p, indent=2) + "\n")
        self.version = subprocess.check_output([self.vf / "version.sh"], text=True).strip()
        self.bin = b"\xcf\xfa\xed\xfe " + self.version.encode() + b" signed"
        self.serve(make_zip({"vfkit": self.bin, "vfkit-NOTICES.txt": b"licences"}))
        stub = self.d / "stub"
        stub.mkdir()
        # the last two arguments are -o's file and the URL
        (stub / "curl").write_text(
            '#!/usr/bin/env bash\nn=$#\nout=${@:n-1:1}\necho "${@:n:1}" >> "$SERVE.log"\n'
            '[ -f "$SERVE" ] || exit 22\ncp "$SERVE" "$out"\n'
        )
        (stub / "curl").chmod(0o755)
        self.env = dict(os.environ, PATH=f"{stub}:{os.environ['PATH']}", SERVE=str(self.d / "zip"))
        self.dest = self.d / "vfkit"

    def serve(self, b):
        (self.d / "zip").write_bytes(b)

    def downloads(self):
        log = self.d / "zip.log"
        return log.read_text().splitlines() if log.exists() else []

    def run_(self, *a, **env):
        r = subprocess.run([str(x) for x in a], env=dict(self.env, **env), capture_output=True, text=True)
        return r.returncode, r.stdout + r.stderr

    def pin_it(self):
        rc, out = self.run_(self.vf / "pin-build.py", TAG, sha(self.bin))
        self.assertEqual(rc, 0, out)

    def test_fetch_without_a_pinned_build(self):
        rc, out = self.run_(self.vf / "fetch.sh", self.dest)
        self.assertEqual(rc, 3, out)
        self.assertIn("no pinned vfkit build", out)
        self.assertFalse(self.dest.exists())
        self.assertEqual(self.downloads(), [])

    def test_pin_then_fetch(self):
        self.pin_it()
        a = json.loads(self.pin.read_text())["artifacts"]
        self.assertEqual([(x["target"], x["sha256"]) for x in a], [("aarch64-macos", sha(self.bin))])
        self.assertTrue(a[0]["zip_url"].endswith(f"/{TAG}/{TAG}-macos-arm64.zip"))
        # mac-accept.yml looks for this word
        self.assertIn('"artifacts"', self.pin.read_text())
        notices = self.d / "NOTICES"
        rc, out = self.run_(self.vf / "fetch.sh", self.dest, notices)
        self.assertEqual(rc, 0, out)
        self.assertEqual(self.dest.read_bytes(), self.bin)
        self.assertTrue(os.access(self.dest, os.X_OK))
        self.assertEqual(notices.read_bytes(), b"licences")
        n = len(self.downloads())
        self.assertEqual(self.run_(self.vf / "fetch.sh", self.dest)[0], 0)
        self.assertEqual(len(self.downloads()), n, "a matching file was downloaded again")
        self.dest.write_bytes(b"changed")
        self.assertEqual(self.run_(self.vf / "fetch.sh", self.dest)[0], 0)
        self.assertEqual(self.dest.read_bytes(), self.bin)

    def test_fetch_refuses_another_zip_or_binary(self):
        self.pin_it()
        self.dest.write_bytes(b"old")
        other = make_zip({"vfkit": self.bin + b"x"})
        self.serve(other)
        rc, out = self.run_(self.vf / "fetch.sh", self.dest)
        self.assertEqual(rc, 1, out)
        self.assertIn(f"sha256 {sha(other)}, want ", out)
        p = json.loads(self.pin.read_text())
        p["artifacts"][0]["zip_sha256"] = sha(other)
        self.pin.write_text(json.dumps(p))
        rc, out = self.run_(self.vf / "fetch.sh", self.dest)
        self.assertEqual(rc, 1, out)
        self.assertIn(f"sha256 {sha(self.bin + b'x')}, want {sha(self.bin)}", out)
        (self.d / "zip").unlink()
        rc, out = self.run_(self.vf / "fetch.sh", self.dest)
        self.assertEqual(rc, 1, out)
        self.assertIn("download failed", out)
        self.assertEqual(self.dest.read_bytes(), b"old")
        self.assertEqual(sorted(p.name for p in self.d.glob("vfkit*")), ["vfkit"])

    def test_a_patch_changed_after_the_build_was_pinned(self):
        self.pin_it()
        cached = self.d / "new/folder/vfkit"
        self.assertEqual(self.run_(self.vf / "fetch.sh", cached)[0], 0)
        with open(self.repo / json.loads(self.pin.read_text())["patches"][0], "a") as f:
            f.write("\n")
        rc, out = self.run_(self.vf / "fetch.sh", self.dest)
        self.assertEqual(rc, 1, out)
        self.assertIn("changed after it was built", out)
        self.assertFalse(self.dest.exists())
        rc, out = self.run_(self.vf / "fetch.sh", cached)
        self.assertEqual(rc, 1, out)
        self.assertIn("changed after it was built", out)

    def test_every_input_of_the_build_changes_the_version(self):
        version = lambda: subprocess.check_output([self.vf / "version.sh"], text=True).strip()
        good = self.pin.read_text()
        self.assertRegex(self.version, r"^v0\.6\.4-sekimore-[0-9a-f]{8}$")
        seen = {self.version}

        def changed(what):
            v = version()
            self.assertNotIn(v, seen, what)
            seen.add(v)

        pin = json.loads(good)
        for k, v in pin.items():
            if isinstance(v, dict):
                variants = [{**v, x: v[x] + "x"} for x in v]
            elif isinstance(v, list):
                # patches: another order (each is a real file); flags: one more
                variants = [v[::-1]] if k == "patches" else [v + ["-x"]]
            else:
                variants = [v + "x"]
            for x in variants:
                self.pin.write_text(json.dumps({**pin, k: x}))
                changed(f"{k}: {x}")
        self.pin.write_text(json.dumps({**pin, "new_input": "x"}))
        changed("a key added later")
        self.pin.write_text(good)
        for f in [self.repo / p for p in pin["patches"]] + [self.vf / "vfkit.entitlements"]:
            before = f.read_bytes()
            f.write_bytes(before + b"\n")
            changed(f.name)
            f.write_bytes(before)
        # the build itself is no input
        self.assertEqual(version(), self.version)
        self.pin_it()
        self.assertEqual(version(), self.version)

    def test_check_zip(self):
        s = self.repo / ".github/scripts/macos-check-zip.sh"
        dist = self.d / "dist"
        dist.mkdir()
        (dist / "vfkit").write_bytes(self.bin)
        self.assertEqual(self.run_(s, self.d / "zip", dist)[0], 0)
        for files, msg in [
            ({"vfkit": b"other", "vfkit-NOTICES.txt": b"x"}, "want " + sha(self.bin)),
            ({"vfkit": self.bin, "a/vfkit": self.bin, "vfkit-NOTICES.txt": b"x"}, "2 entries"),
            ({"vfkit": self.bin}, "no vfkit-NOTICES.txt"),
        ]:
            self.serve(make_zip(files))
            rc, out = self.run_(s, self.d / "zip", dist)
            self.assertEqual(rc, 1, out)
            self.assertIn(msg, out)

    def test_pin_build_refuses(self):
        before = self.pin.read_text()
        good = sha(self.bin)
        for tag, want, msg in [
            ("vfkit-v0.6.3-1", good, "is not a vfkit-v0.6.4-<n> release"),
            ("v0.1.0", good, "is not a vfkit-v0.6.4-<n> release"),
            (TAG, "abc", "not a sha256"),
            (TAG, "1" * 64, f"sha256 {good}, want {'1' * 64}"),
        ]:
            rc, out = self.run_(self.vf / "pin-build.py", tag, want)
            self.assertEqual(rc, 1, out)
            self.assertIn(msg, out)
        old = b"v0.6.4-sekimore-00000000"
        self.serve(make_zip({"vfkit": old}))
        rc, out = self.run_(self.vf / "pin-build.py", TAG, sha(old))
        self.assertEqual(rc, 1, out)
        self.assertIn("is not built from this pin", out)
        (self.d / "zip").unlink()
        rc, out = self.run_(self.vf / "pin-build.py", TAG, good)
        self.assertEqual(rc, 1, out)
        self.assertIn("is the release published?", out)
        self.assertEqual(self.pin.read_text(), before)

    def test_release_what(self):
        s = self.repo / ".github/scripts/release-what.sh"
        for tag, want in [
            (TAG, "vfkit"),
            ("vfkit-v0.6.4-12", "vfkit"),
            ("v0.1.0", "sekimore-vm"),
            ("v0.1.0-beta.1", "sekimore-vm"),
            ("vfkit-v0.6.4", None),
            ("vfkit-v0.6.4-", None),
            ("vfkit-v0.6.4-0", None),
            ("vfkit-v0.6.4-1-x", None),
            ("vfkit-v0.6.3-1", None),
            ("vnext", None),
        ]:
            rc, out = self.run_(s, GITHUB_EVENT_NAME="push", GITHUB_REF_NAME=tag, WHAT="")
            self.assertEqual((rc, out.strip()) if want else rc, (0, want) if want else 1, f"{tag}: {out}")
        for what, rc_want in [("vfkit", 0), ("sekimore-vm", 0), ("", 1), ("x", 1)]:
            rc, out = self.run_(s, GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_NAME="main", WHAT=what)
            self.assertEqual(rc, rc_want, out)


if __name__ == "__main__":
    unittest.main()
