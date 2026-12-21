#!/usr/bin/env python3
"""Checks for the UX mock: every journey runs, and README.md shows exactly what the mock prints.

    python3 test_mock.py
"""
import os
import re
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import svm_mock  # noqa: E402

MOCK = os.path.join(HERE, "svm_mock.py")
PROMPT = re.compile(r"^(\$ |(agent|human)@[a-z0-9-]+:/work\$ \S)")


def readme_steps():
    """[(typed, expected output)] from the ```console blocks of README.md, in order."""
    with open(os.path.join(HERE, "README.md"), encoding="utf-8") as f:
        text = f.read()
    steps = []
    for block in re.findall(r"```console\n(.*?)```", text, re.S):
        for line in block.splitlines():
            if PROMPT.match(line):
                steps.append([line, []])
            else:
                steps[-1][1].append(line)
    return [(typed, "\n".join(out)) for typed, out in steps]


class Mock(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.env = dict(os.environ, SEKIMORE_VM_MOCK_HOME=self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def run_args(self, args, answer=""):
        r = subprocess.run([sys.executable, MOCK] + args, input=answer.replace("|", "\n") + "\n",
                           capture_output=True, text=True, env=self.env)
        self.assertEqual(r.stderr, "", args)
        return r.returncode, r.stdout.rstrip("\n")

    def sv(self, line, answer=""):
        return self.run_args(line.split(), answer)

    def test_readme_shows_what_the_mock_prints(self):
        steps = readme_steps()
        played = [(typed, answer) for _, js in svm_mock.JOURNEYS for typed, answer in js]
        self.assertEqual([t for t, _ in steps], [t for t, _ in played], "README.md and JOURNEYS list different commands")
        for (typed, expected), (_, answer) in zip(steps, played):
            code, out = self.run_args(svm_mock.to_args(typed), answer)
            self.assertIn(code, (0, 1), typed)
            self.assertEqual("\n".join(line.rstrip() for line in out.splitlines()), expected, typed)

    def test_demo_plays_every_journey(self):
        code, out = self.run_args(["demo"])
        self.assertEqual(code, 0)
        for title, steps in svm_mock.JOURNEYS:
            self.assertIn("## " + title, out)
            for typed, _ in steps:
                self.assertIn(typed, out)
        self.assertNotIn("Traceback", out)
        self.assertNotIn("usage:", out)
        # the demo keeps its own state: typed commands start clean
        self.assertIn("Not set up yet", self.sv("status")[1])

    def test_status_with_no_project_and_one(self):
        self.assertIn("Not set up yet: sekimore-vm setup", self.sv("status")[1])
        self.sv("setup")
        self.assertIn("No projects yet", self.sv("status")[1])
        self.sv("add git@git.example.com:team/shop.git", "y|")
        code, out = self.sv("status")
        self.assertEqual(code, 0)
        self.assertEqual(len(out.splitlines()), 3)
        self.assertIn("sekimore-vm secret set npm_token", out)   # missing secret: named, no value

    def test_add_sets_up_first_and_declined_rules_mean_no_network(self):
        code, out = self.sv("add git@git.example.com:team/shop.git", "n|")
        self.assertIn("First run", out)
        self.assertIn("It has no network until: sekimore-vm approve shop", out)
        self.assertIn("none approved", self.sv("status")[1])

    def test_secret_values_are_never_printed(self):
        self.sv("add git@git.example.com:team/shop.git", "y|hunter2-value")
        self.sv("secret set npm_token --project shop", "other-value")
        for line in ("status", "secret ls", "where shop", "remove shop --yes", "secret ls"):
            out = self.sv(line)[1]
            self.assertNotIn("hunter2", out, line)
            self.assertNotIn("other-value", out, line)
        self.assertIn("No secrets", self.sv("secret ls")[1])   # removing the last user leaves none

    def test_shared_secret_survives_while_another_project_uses_it(self):
        self.sv("add git@git.example.com:team/shop.git", "y|v")
        self.sv("add git@git.example.com:team/blog.git", "y|")
        self.assertIn("kept, still used by blog", self.sv("remove shop", "shop")[1])
        self.assertIn("npm_token     yes  blog", self.sv("secret ls")[1])
        self.assertIn("deploy_token  no   blog", self.sv("secret ls")[1])

    def test_remove_needs_the_name(self):
        self.sv("add notes", "y")
        self.assertIn("Nothing removed.", self.sv("remove notes", "y")[1])
        self.assertIn("notes", self.sv("status")[1])

    def test_memory_limit_refuses_and_names_the_way_out(self):
        self.sv("setup")
        self.sv("set limits.memory 6G")
        self.sv("add one", "y")
        code, out = self.sv("add two", "y")
        self.assertIn("two: does not fit. It needs 4G; 1G of 6G is free", out)
        self.assertIn("sekimore-vm start two", out)
        self.assertEqual(self.sv("start two")[0], 1)
        self.sv("stop one")
        self.assertEqual(self.sv("start two")[0], 0)

    def test_old_app_refuses_a_newer_file_and_unknown_keys(self):
        self.sv("add git@git.example.com:team/shop.git", "y|v")
        self.run_args(["mock", "edit", "shop", "--allow-url", "https://x.example.com/"])
        code, out = self.sv("approve shop --yes")
        self.assertEqual(code, 1)
        self.assertIn("does not know", out)
        self.assertIn("no released app reads schema 2 yet", out)
        self.assertIn("file needs a newer app", self.sv("status")[1])

    def test_folder_project_and_moved_folder(self):
        code, out = self.sv("add ~/code/Tool --yes")
        self.assertIn("tool: copied ~/code/Tool", out)
        self.assertIn("~/code/Tool", self.sv("where tool folder")[1])
        self.sv("mock folder-gone tool")
        self.assertIn("sekimore-vm set tool.folder <path>", self.sv("status")[1])
        self.sv("set tool.folder ~/work/tool")
        self.assertNotIn("set tool.folder", self.sv("status")[1])

    def test_setting_a_vm_size_asks_for_one_restart(self):
        self.sv("add notes --yes")
        self.assertIn("In effect after: sekimore-vm restart notes", self.sv("set notes.memory 8G")[1])
        self.assertIn("sekimore-vm restart notes", self.sv("status")[1])
        self.assertIn("8G", self.sv("restart notes")[1])
        self.assertIn("host config [projects.notes]", self.sv("where notes memory")[1])

    def test_remove_all_and_rollback_without_history(self):
        self.sv("add one --yes")
        self.sv("add two --yes")
        self.assertIn("Nothing to roll back to", self.sv("update --rollback")[1])
        self.assertIn("Nothing removed.", self.sv("remove --all", "one")[1])
        out = self.sv("remove --all", "remove-all")[1]
        self.assertIn("one: removed", out)
        self.assertIn("two: removed", out)
        self.assertIn("No projects yet", self.sv("status")[1])


if __name__ == "__main__":
    unittest.main()
