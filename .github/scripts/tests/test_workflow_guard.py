import subprocess
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE.parent / "workflow_guard.py"
FIX = HERE / "fixtures"

GOOD = ["good_manual_selfhosted", "good_hosted_pull_request", "good_matrix_hosted"]
BAD = [
    "bad_push",
    "bad_pull_request",
    "bad_list_form",
    "bad_string_form",
    "bad_pull_request_target",
    "bad_matrix_selfhosted",
]


def run(path):
    return subprocess.run(
        [sys.executable, "-I", str(SCRIPT), str(path)], capture_output=True, text=True
    )


class GuardTest(unittest.TestCase):
    def test_good(self):
        for n in GOOD:
            with self.subTest(n):
                r = run(FIX / f"{n}.yml")
                self.assertEqual(r.returncode, 0, r.stderr)

    def test_bad(self):
        for n in BAD:
            with self.subTest(n):
                r = run(FIX / f"{n}.yml")
                self.assertEqual(r.returncode, 1, r.stdout)
                self.assertIn("ERROR", r.stderr)

    def test_fixture_lists_complete(self):
        names = {p.stem for p in FIX.glob("*.yml")}
        self.assertEqual(names, set(GOOD + BAD))

    def test_repo_workflows_pass(self):
        r = run(HERE.parents[1] / "workflows")
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
