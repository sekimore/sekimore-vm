#!/usr/bin/env python3
"""Checks for the UX mock: every journey runs, and README.md shows exactly what the mock prints.

    python3 test_mock.py
"""
import os
import re
import shlex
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
            args = svm_mock.to_args(typed)
            if typed.startswith("$ sekimore-vm "):
                # exactly what a shell passes when the line is typed
                self.assertEqual(args, shlex.split(typed)[2:], typed)
            code, out = self.run_args(args, answer)
            self.assertIn(code, (0, 1), typed)
            self.assertEqual("\n".join(line.rstrip() for line in out.splitlines()), expected, typed)

    def test_readme_is_what_make_readme_writes(self):
        r = subprocess.run([sys.executable, "-c", "import make_readme, sys; sys.stdout.write(make_readme.render())"],
                           capture_output=True, text=True, cwd=HERE, env=self.env)
        with open(os.path.join(HERE, "README.md"), encoding="utf-8") as f:
            self.assertEqual(r.stdout, f.read(), "run: python3 make_readme.py")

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
        self.assertIn("team/shop @main", out)                    # where the project came from
        self.assertIn("sekimore-vm secret set npm_token", out)   # missing secret: named, no value

    def test_add_sets_up_first_and_declined_rules_mean_no_network(self):
        code, out = self.sv("add git@git.example.com:team/shop.git", "n|typed-too-early")
        self.assertIn("First run", out)
        self.assertNotIn("Value (not shown", out)      # no secret is asked for unapproved rules
        self.assertIn("npm_token  no   shop", self.sv("secret ls")[1])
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

    def test_a_known_secret_sent_somewhere_new_is_flagged_at_approval(self):
        self.sv("add git@git.example.com:team/shop.git", "y|v")
        out = self.sv("add git@git.example.com:team/shop.git --name copy", "n")[1]
        self.assertIn("(already set on this computer)", out)
        self.sv("mock edit copy --secret-to npm_token=elsewhere.example.net")
        out = self.sv("approve copy", "n")[1]
        self.assertIn("! secret  npm_token -> elsewhere.example.net", out)
        self.assertIn("other projects send it to registry.npmjs.org only", out)

    def test_human_names(self):
        self.sv("add git@git.example.com:team/blog.git", "y|v|v")
        self.assertIn("human@blog:/work$", self.sv("mock ssh blog.human.sekimore")[1])
        self.sv("mock in blog.human docker compose up -d")
        self.assertIn("http://web.blog.human.localhost:8800/", self.sv("port ls blog")[1])
        self.assertIn("ssh-remote+blog.human.sekimore", self.sv("code blog --human")[1])
        self.assertEqual(self.sv("mock ssh human.blog.sekimore")[0], 1)
        self.assertEqual(self.sv("mock edit blog --port human=1")[0], 1)

    def test_bad_input_is_refused_in_one_line_not_a_traceback(self):
        self.sv("add notes --yes")
        for line in ("set notes.cpus abc", "set notes.memory 0", "set defaults.cpus x", "mock edit notes --port bad",
                     "mock edit notes --schema x", "mock edit notes --secret-to x", "mock in notes.human ls",
                     "mock in notes curl", "where notes nope", "update --to 9", "rename notes notes", "add Bad_Name"):
            code, out = self.sv(line)
            self.assertEqual(code, 1, line)
            self.assertNotIn("Traceback", out, line)

    def test_the_app_updates_itself_only_where_no_running_work_is_cut(self):
        self.sv("add one --yes")
        self.sv("add two --yes")
        out = self.sv("mock release 0.5.0")[1]
        self.assertNotIn("updated itself", out)                       # something runs
        self.assertIn("0.5.0 downloaded: used from the next start", self.sv("status")[1])
        self.assertNotIn("updated itself", self.sv("stop one")[1])    # two still runs
        self.assertIn("sekimore-vm 0.4.0", self.sv("version")[1])
        out = self.sv("stop two")[1]                                  # the last one stops
        self.assertIn("sekimore-vm updated itself: 0.4.0 -> 0.5.0", out)
        self.assertIn("sekimore-vm 0.5.0, up to date", self.sv("status")[1])

    def test_a_release_while_idle_is_taken_at_once_and_a_bad_one_is_skipped(self):
        self.sv("add one --yes")
        self.sv("stop one")
        self.assertIn("updated itself: 0.4.0 -> 0.5.0", self.sv("mock release 0.5.0")[1])
        self.sv("mock break 0.5.1")
        out = self.sv("mock release 0.5.1")[1]
        self.assertIn("0.5.1 did not pass its health check: staying on 0.5.0", out)
        self.assertIn("0.5.1 failed its health check here and is skipped", self.sv("status")[1])
        self.assertEqual(self.sv("start one")[1], "one: running (4G, 2 CPU)")   # not tried again

    def test_automatic_updates_can_be_turned_off(self):
        self.sv("setup")
        self.assertIn("Nothing changes until: sekimore-vm update", self.sv("set updates.auto off")[1])
        self.assertNotIn("updated itself", self.sv("mock release 0.5.0")[1])
        self.assertIn("0.5.0 is out (automatic updates are off): sekimore-vm update", self.sv("status")[1])
        self.sv("add one --yes")
        self.assertIn("sekimore-vm 0.4.0", self.sv("version")[1])
        out = self.sv("update", "n")[1]
        self.assertIn("Restart what runs now? [y/N] n", out)
        self.assertIn("Nothing changed.", out)
        self.assertIn("updated itself: 0.4.0 -> 0.5.0", self.sv("set updates.auto on")[1] + self.sv("stop one")[1])

    def test_where_names_the_layer_of_each_rule(self):
        self.sv("add git@git.example.com:team/shop.git", "y|v")
        self.sv("set ceiling.deny_domains github.com")
        out = self.sv("where shop")[1]
        self.assertRegex(out, r"allow +deb\.debian\.org +app 0\.4\.0, built in")
        self.assertRegex(out, r"allow +registry\.npmjs\.org +project: \.sekimore/config\.yml, approved \w{7}\n")
        self.assertRegex(out, r"allow +github\.com +project: .*; cut by the ceiling")
        self.assertRegex(out, r"deny +github\.com +ceiling: host config \[ceiling\]")
        self.assertRegex(out, r"environment +sshd, docker, sync agent +app 0\.4\.0, added on top at build")

    def test_a_repo_without_our_files_gets_nothing_written_and_nothing_to_approve(self):
        code, out = self.sv("add git@git.example.com:team/tool.git")   # no answer is needed
        self.assertEqual(code, 0)
        self.assertNotIn("Approve?", out)
        self.assertIn("nothing is written into it", out)
        self.assertNotIn("not pushed", self.sv("remove tool", "x")[1])   # so the repo has no change of ours
        self.sv("mock edit tool --allow example.org")                  # the project adds its own rules later
        self.assertIn("sekimore-vm approve tool", self.sv("status")[1])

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
