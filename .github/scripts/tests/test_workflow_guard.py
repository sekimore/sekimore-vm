import subprocess
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE.parent / "workflow_guard.py"
FIX = HERE / "fixtures"

GOOD = [
    "good_manual_selfhosted",
    "good_manual_selfhosted_windows",
    "good_hosted_pull_request",
    "good_matrix_hosted",
    "good_release_hosted",
    "good_release_hosted_list",
    "good_local_reusable",
]
BAD = [
    "bad_push",
    "bad_pull_request",
    "bad_list_form",
    "bad_string_form",
    "bad_pull_request_target",
    "bad_matrix_selfhosted",
    "bad_schedule_windows",
    "bad_release_selfhosted",
    "bad_release_selfhosted_object",
    "bad_release_expression",
    "bad_release_case",
    "bad_release_unknown_label",
    "bad_release_matrix",
    "bad_release_home_label",
    "bad_selfhosted_case",
    "bad_remote_reusable",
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

    def test_home_runner_workflows_are_seen_as_self_hosted(self):
        sys.path.insert(0, str(SCRIPT.parent))
        import yaml
        import workflow_guard

        for n in ["mac-spike", "win-accept"]:
            with self.subTest(n):
                doc = yaml.safe_load((HERE.parents[1] / "workflows" / f"{n}.yml").read_text())
                reasons = [workflow_guard.self_hosted_reason(j) for j in doc["jobs"].values()]
                self.assertTrue(all(reasons), reasons)

    def test_repo_workflows_pass(self):
        r = run(HERE.parents[1] / "workflows")
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
