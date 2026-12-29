#!/usr/bin/env python3
"""Checks for the UX mock: every journey runs, README.md shows exactly what the mock prints, and
what each product prints keeps to its own words.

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
PROMPT = re.compile(r"^(\$ |[a-z0-9-]+\.(sandbox|trusted):/work\$ \S)")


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
        """answer None: no terminal is attached (stdin is closed)."""
        r = subprocess.run([sys.executable, MOCK] + args, input="" if answer is None else answer.replace("|", "\n") + "\n",
                           capture_output=True, text=True, env=self.env)
        self.assertEqual(r.stderr, "", args)
        return r.returncode, r.stdout.rstrip("\n")

    def sv(self, line, answer=""):
        """A command line as typed; without a program in front it is a Desk command typed as `sekimore ...`."""
        words = line.split()
        if words[0] not in svm_mock.PROGRAMS + ("mock", "demo", "reset"):
            words = [svm_mock.ENTRY] + words
        return self.run_args(words, answer)

    def assertQuiet(self):
        """Bare `status` with nothing that needs the person: one `name  state` line per project, no pointer."""
        out = self.sv("status")[1]
        for line in out.splitlines():
            self.assertRegex(line, r"^[a-z0-9-]+ +(running|suspended|stopped)$", out)

    def test_readme_shows_what_the_mock_prints(self):
        steps = readme_steps()
        played = [(typed, answer) for _, js in svm_mock.JOURNEYS for typed, answer in js]
        self.assertEqual([t for t, _ in steps], [t for t, _ in played], "README.md and JOURNEYS list different commands")
        for (typed, expected), (_, answer) in zip(steps, played):
            args = svm_mock.to_args(typed)
            if typed.startswith("$ ") and typed.split()[1] in svm_mock.PROGRAMS + ("mock",):
                # exactly what a shell passes when the line is typed, with the README's aliases
                self.assertEqual(args, shlex.split(typed)[1:], typed)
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
        self.assertEqual(out.count("usage:"), 1)                # the one from `help`, no misuse
        # the demo keeps its own state: typed commands start clean
        self.assertEqual(self.sv("ls -a")[1], "NAME  STATUS")

    def test_success_is_quiet_and_lists_come_only_from_list_commands(self):
        self.sv("setup")
        self.assertEqual(self.sv("status"), (0, "no projects: sekimore clone <git-url>"))
        self.assertEqual(self.sv("ls -a"), (0, "NAME  STATUS"))
        out = self.sv("init notes")[1]
        self.assertEqual(out, "==> notes: building\n==> notes: up (ssh notes.sandbox)")
        for line in ("halt notes", "up notes", "reload notes"):
            self.assertEqual(self.sv(line), (0, "notes"), line)                # the name, as docker prints it
        self.sv("halt notes")
        for line in ("config notes.cpus 4", "config limits.memory 24G", "rename notes memo",
                     "config updates.auto off", "setup"):
            self.assertEqual(self.sv(line), (0, ""), line)                     # silent, as git config is
        self.assertEqual(self.sv("config memo.cpus"), (0, "4"))
        self.assertEqual(self.sv("ls -q -a"), (0, "memo"))
        self.assertEqual(self.sv("ls -a --format {{.Name}}={{.Status}}"), (0, "memo=stopped"))

    def test_memory_and_cpus_show_only_when_asked_or_when_they_are_the_cause(self):
        self.sv("setup")
        self.sv("config limits.memory 6G")
        out = self.sv("init one")[1] + self.sv("ls")[1] + self.sv("status")[1]
        self.assertNotRegex(out, r"\d+G|CPU")
        self.assertRegex(self.sv("ls -v")[1], r"one +running .* 4G +2")
        code, out = self.sv("init two")
        self.assertEqual(code, 1)
        self.assertIn("error: two: not enough memory (1G free, needs 4G)\nhint: sekimore halt <project>", out)
        self.assertEqual(self.sv("up two")[0], 1)
        self.sv("halt one")
        self.assertEqual(self.sv("up two")[0], 0)

    def test_errors_are_one_line_and_a_hint(self):
        self.sv("init notes")
        for line, hint in (("up nope", "hint: sekimore ls -a"), ("rename notes other", "hint: sekimore halt notes"),
                           ("open notes", "hint: sekimore port notes"), ("config nope.x 1", "hint: sekimore config --list")):
            code, out = self.sv(line)
            self.assertEqual(code, 1, line)
            self.assertEqual(len(out.splitlines()), 2, out)
            self.assertTrue(out.startswith("error: "), out)
            self.assertEqual(out.splitlines()[1], hint)

    def test_bad_input_is_refused_not_a_traceback(self):
        self.sv("init notes")
        for line in ("config notes.cpus abc", "config notes.memory 0", "config defaults.cpus x", "mock edit notes --port bad",
                     "mock edit notes --schema x", "mock edit notes --secret-to x", "mock in notes.trusted ls",
                     "mock in notes curl", "config --show-origin notes nope", "update --to 9", "rename notes notes",
                     "init Bad_Name", "config updates.auto maybe", "destroy", "ls extra"):
            code, out = self.sv(line)
            self.assertEqual(code, 1, line)
            self.assertNotIn("Traceback", out, line)
        self.assertEqual(self.sv("frobnicate")[0], 2)

    def test_declined_rules_mean_no_network_and_no_secret_prompt(self):
        code, out = self.sv("clone git@git.example.com:team/shop.git", "n|typed-too-early")
        self.assertIn("==> sekimore: fetching", out)                 # the first command sets up
        self.assertNotIn("secret npm_token", out)                       # no value asked for unapproved rules
        self.assertIn("==> shop: up, no network", out)
        self.assertIn("hint: sekimore approve shop", out)
        self.assertEqual(self.sv("status")[1], "shop  running  2 things: sekimore status shop")
        self.assertIn("  config.yml not approved: no network, Dockerfile changed (trusted zone): sekimore approve shop",
                      self.sv("status shop")[1])
        self.assertRegex(self.sv("secret ls")[1], r"npm_token +no +shop")

    def test_approve_shows_the_diff_first_and_no_changes_nothing(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.assertEqual(self.sv("approve shop"), (0, "nothing to approve"))
        self.sv("mock edit shop --allow example.org")
        code, out = self.sv("approve shop", "n")
        self.assertRegex(out, r"^--- shop: approved \w{7}\n\+\+\+ shop: \.sekimore/config\.yml\n\+allow   example\.org\napprove the rules\? \[y/N\] n$")
        self.assertIn("config.yml changed", self.sv("status")[1])
        self.assertEqual(self.sv("diff shop")[0], 2)                    # there is no separate diff command

    def test_help_lists_the_everyday_commands_and_all_lists_the_rest(self):
        short, full = self.sv("help")[1], self.sv("help --all")[1]
        for word in ("clone", "up <project>", "suspend <project>", "halt <project>", "ssh <project>", "code <project>",
                     "status", "approve"):
            self.assertIn(word, short)
        for word in ("secret", "config", "destroy", "inspect", "update"):
            self.assertNotIn(word, short)
            self.assertIn(word, full)
        # like `git help`: section headings, then one command per line, its words aligned on the right
        commands = [line for line in full.splitlines() if line.startswith("   ")]
        self.assertGreater(len(commands), 20)
        self.assertEqual(len({re.match(r"^   \S.*?\S {3,}", line).end() for line in commands}), 1, full)
        self.assertIn("\nproject lifecycle\n", full)
        self.assertLessEqual(len([line for line in short.split("\nproducts\n")[0].splitlines() if line.startswith("   ")]), 12)
        self.assertEqual(short.splitlines()[-1], "'sekimore help --all' lists every command.")

    def test_a_missing_secret_is_asked_for_at_up_and_ssh_only_with_a_terminal(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|")       # skipped at clone
        self.sv("halt shop")
        self.assertEqual(self.sv("up shop", None)[1], "shop")           # no terminal: nothing is asked
        self.assertIn("  secret npm_token missing: sekimore secret set npm_token", self.sv("status shop")[1])
        self.sv("halt shop")
        self.assertEqual(self.sv("up shop", "")[1], "secret npm_token (Enter to skip): \nshop")   # asked, skipped
        self.assertEqual(self.sv("mock ssh shop.sandbox", "x")[1], "shop.sandbox:/work$")           # not asked twice
        self.sv("halt shop")
        self.assertEqual(self.sv("ssh shop", "the-value")[1], "secret npm_token (Enter to skip): \n==> shop: starting\nshop.sandbox:/work$")
        self.assertQuiet()
        self.assertNotIn("the-value", self.sv("inspect shop")[1])

    def test_exec_runs_in_the_sandbox_and_cleans_its_output(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.assertEqual(self.sv("exec shop -- npm test"), (0, "12 passing"))
        self.sv("mock ssh shop.trusted")
        self.assertEqual(self.sv("mock in shop.trusted sekimore exec shop -- npm test"), (0, "12 passing"))
        clean = self.sv("mock in shop.trusted sekimore exec shop -- cat release-notes.txt")[1]
        self.assertNotIn("\x1b", clean)
        self.assertTrue(clean.startswith("Release 1.2: faster checkout\nwarning: removed 2 control sequences"), clean)
        raw = self.sv("mock in shop.trusted sekimore exec --raw shop -- cat release-notes.txt")[1]
        self.assertIn("\x1b]52;", raw)                                          # only when asked for
        self.assertEqual(self.sv("exec -it shop -- bash")[1], "shop.sandbox:/work$")
        # one direction only: the sandbox VM has no client, and the trusted VM's client does nothing else
        self.assertEqual(self.sv("mock in shop sekimore exec shop -- id"), (1, "bash: sekimore: command not found"))
        self.assertEqual(self.sv("mock in shop.trusted sekimore destroy shop")[0], 1)
        self.assertEqual(self.sv("mock in shop.trusted sekimore-desk status"), (1, "bash: sekimore-desk: command not found"))        # no host binary on the zone's PATH
        self.assertEqual(self.sv("exec shop npm test")[0], 1)                    # no `--`
        self.sv("halt shop")
        self.assertEqual(self.sv("exec shop -- npm test"), (0, "==> shop: starting\n12 passing"))     # starts it, no hint to type
        self.sv("halt shop")
        self.assertEqual(self.sv("code shop"), (0, "==> shop: starting"))

    def test_trusted_rules_are_the_sandboxes_plus_and_minus(self):
        self.assertIn("+trusted add *.cloud.example.com\n+trusted remove registry.npmjs.org\n+secret",
                      self.sv("clone git@git.example.com:team/shop.git", "y|y|v")[1])
        self.sv("mock ssh shop.trusted")
        curl = "mock in shop%s curl -sI https://%s/"
        self.assertEqual(self.sv(curl % (".trusted", "github.com")), (0, "HTTP/2 200"))            # the sandbox's rule
        self.assertIn("removed from the rules of shop.trusted", self.sv(curl % (".trusted", "registry.npmjs.org"))[1])
        self.assertEqual(self.sv(curl % (".trusted", "api.cloud.example.com")), (0, "HTTP/2 200"))     # project trusted +
        self.assertIn("shop.trusted only", self.sv(curl % ("", "api.cloud.example.com"))[1])
        self.assertEqual(self.sv(curl % (".trusted", "status.example.com"))[0], 1)
        self.assertEqual(self.sv("config shop.trusted.add status.example.com"), (0, ""))            # host trusted +, no approval
        self.assertEqual(self.sv(curl % (".trusted", "status.example.com")), (0, "HTTP/2 200"))
        self.assertEqual(self.sv(curl % ("", "status.example.com"))[0], 1)
        self.sv("config shop.trusted.remove github.com")
        out = self.sv("config --show-origin shop trusted")[1]
        for mark, rule in (("own trusted -", "github.com (removed)"), ("project trusted -", "registry.npmjs.org (removed)"),
                           ("project trusted +", "*.cloud.example.com"), ("own trusted +", "status.example.com")):
            self.assertRegex(out, r"(?m)^%s +trusted\.allow=%s$" % (re.escape(mark), re.escape(rule)))
        self.sv("config ceiling.deny_domains status.example.com")                                 # the ceiling cuts all of it
        self.assertIn("ceiling", self.sv(curl % (".trusted", "status.example.com"))[1])
        # a change under trusted: waits for approval like any rule; no trusted: section means the sandbox's rules
        self.sv("mock edit shop --trusted-add deploy.example.com")
        self.assertEqual(self.sv(curl % (".trusted", "deploy.example.com"))[0], 1)
        self.assertIn("+trusted add deploy.example.com", self.sv("approve shop", "y")[1])
        self.assertEqual(self.sv(curl % (".trusted", "deploy.example.com")), (0, "HTTP/2 200"))
        self.sv("clone git@git.example.com:team/tool.git")
        self.assertRegex(self.sv("config --show-origin tool trusted")[1], r"^sandbox \(base\) +trusted=the sandbox's rules$")

    def test_cloud_credentials_come_from_a_profile_after_a_host_prompt(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("mock ssh shop.trusted")
        self.assertEqual(self.sv("mock in shop.trusted ./deploy.sh"), (1, "deploy.sh: no credentials"))      # no profile, nothing asked
        self.sv("mock edit shop --profile dev-a")
        self.assertEqual(self.sv("mock in shop.trusted ./deploy.sh"), (1, "deploy.sh: no credentials"))      # not approved yet
        self.assertIn("+profile dev-a (aws, trusted, sign-in example.awsapps.com): s3:PutObject on shop-site/*", self.sv("approve shop", "y")[1])
        code, out = self.sv("mock in shop.trusted ./deploy.sh")                                              # no values of this person
        self.assertEqual(code, 1)
        self.assertIn("sekimore-gw: profile dev-a: no role\n(mock) host notice: shop: profile dev-a: no role: "
                      "sekimore config profiles.dev-a.role <arn>", out)
        self.sv("config profiles.dev-a.role arn:aws:iam::111122223333:role/shop-deploy")
        self.assertIn("profile dev-a: not signed in: sekimore login dev-a", self.sv("status shop")[1])
        self.sv("login dev-a")
        self.assertEqual(self.sv("mock in shop ./deploy.sh"), (1, "deploy.sh: no credentials"))              # never for the sandbox
        code, out = self.sv("mock in shop.trusted ./deploy.sh", "n")
        self.assertEqual(code, 1)
        self.assertIn("shop.trusted asks for profile dev-a (role arn:aws:iam::111122223333:role/shop-deploy): allow? [y/N] n", out)
        self.assertIn("not allowed on the host", out)
        self.assertTrue(self.sv("mock in shop.trusted ./deploy.sh", "y")[1].endswith("deploy.sh: deployed"))
        self.assertEqual(self.sv("mock in shop.trusted ./deploy.sh"), (0, "deploy.sh: deployed"))            # not asked again
        self.assertIn("shop.trusted  profile dev-a issued, allowed on the host", self.sv("sekimore gw log")[1])
        self.sv("halt shop")
        self.sv("mock ssh shop.trusted")
        self.assertIn("allow?", self.sv("mock in shop.trusted ./deploy.sh", "y")[1])                         # until a halt

    def test_a_profile_is_in_the_shared_file_and_a_persons_values_are_kept_by_desk(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("mock edit shop --profile dev-a")
        self.assertIn("profiles:\n  dev-a:\n    provider: aws\n    zone: trusted", self.sv("mock show shop")[1])  # shared: the file
        self.assertRegex(self.sv("status")[1], r"^shop +running +config\.yml changed: sekimore approve shop$")
        self.assertNotIn("role", self.sv("mock show shop")[1])                                              # values are not in the file
        self.assertEqual(self.sv("approve shop", "n")[1].splitlines()[-1], "approve the rules? [y/N] n")  # a rule change like any other
        self.sv("approve shop", "y")
        self.assertEqual(self.sv("config profiles.dev-a.role arn:aws:iam::111122223333:role/shop-deploy"), (0, ""))
        self.assertEqual(self.sv("config profiles.dev-a.role"), (0, "arn:aws:iam::111122223333:role/shop-deploy"))
        self.assertIn("profiles.dev-a.role=arn:aws:iam::111122223333:role/shop-deploy", self.sv("config --list")[1])
        out = self.sv("config --show-origin shop profile")[1]
        self.assertRegex(out, r"project:\.sekimore/config\.yml@\w+ +profile\.dev-a=trusted: s3:PutObject")
        self.assertRegex(out, r"gateway settings \[profiles\.dev-a\] +profile\.dev-a\.role=arn:")
        before = self.sv("config --list")[1]
        for line in ("config profiles.nope.role x", "config profiles.dev-a.password x", "config profiles.dev-a.source magic",
                     "config plugins.aws-sts.role x"):
            self.assertEqual(self.sv(line)[0], 1, line)
        self.assertEqual(self.sv("config --list")[1], before)                                               # nothing applied

    def test_no_word_human_and_no_bare_ssh_name(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.assertEqual(self.sv("mock ssh shop"), (1, "ssh: Could not resolve hostname shop"))
        self.assertEqual(self.sv("mock ssh shop.sekimore")[0], 1)
        self.assertEqual(self.sv("ssh shop --human")[0], 1)
        self.assertEqual(self.sv("ssh shop --trusted")[1], "shop.trusted:/work$")
        self.assertEqual(self.sv("ssh shop --zone trusted")[1], "shop.trusted:/work$")
        self.assertEqual(self.sv("ssh shop --zone sandbox")[1], "shop.sandbox:/work$")
        self.assertEqual(self.sv("ssh shop --zone side"), (1, "error: --zone: sandbox or trusted"))
        self.assertTrue(self.sv("port shop")[1].startswith("NAME") and " ZONE " in self.sv("port shop")[1].splitlines()[0])
        for name in ("sandbox", "trusted"):
            self.assertEqual(self.sv("init %s" % name)[0], 1)
        self.assertNotIn("human", (self.sv("demo")[1] + self.sv("help --all")[1]).lower())

    def test_a_skipped_secret_never_stops_a_project(self):
        out = self.sv("clone git@git.example.com:team/shop.git", "y|y|")[1]      # skipped at clone
        self.assertIn("==> shop: up (ssh shop.sandbox)", out)
        self.sv("mock edit shop --secret-to other_token=api.example.com")
        self.assertEqual(self.sv("approve shop", "y|")[0], 0)                  # skipped at approve
        self.assertRegex(self.sv("ls")[1], r"shop +running")
        self.sv("halt shop")
        self.assertEqual(self.sv("up shop", "|")[0], 0)                        # skipped twice at up
        self.assertRegex(self.sv("ls")[1], r"shop +running")
        out = self.sv("status shop")[1]
        self.assertIn("  secret npm_token missing: sekimore secret set npm_token\n", out)
        self.assertIn("  secret other_token missing: sekimore secret set other_token", out)

    def test_a_request_that_needs_a_missing_secret_fails_clearly_and_notifies_once(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|")
        first = self.sv("mock in shop curl -sI https://registry.npmjs.org/")
        self.assertEqual(first[0], 1)
        self.assertIn("sekimore-gw: secret npm_token not set\n", first[1])
        self.assertIn("(mock) host notice: shop: secret npm_token missing: sekimore secret set npm_token", first[1])
        again = self.sv("mock in shop curl -sI https://registry.npmjs.org/")[1]
        self.assertIn("not set", again)
        self.assertNotIn("notice", again)
        self.assertEqual(self.sv("secret set npm_token", None)[0], 1)   # no terminal, no value
        self.sv("secret set npm_token", "v")
        self.assertIn("HTTP/2 200", self.sv("mock in shop curl -sI https://registry.npmjs.org/")[1])

    def test_secret_values_are_never_printed(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|hunter2-value")
        self.sv("secret set npm_token --project shop", "other-value")
        for line in ("status", "secret ls", "config --show-origin shop", "inspect shop", "ls -a -v", "config --list",
                     "destroy shop --yes", "secret ls"):
            out = self.sv(line)[1]
            self.assertNotIn("hunter2", out, line)
            self.assertNotIn("other-value", out, line)
        self.assertEqual(self.sv("secret ls"), (0, "NAME  SET  USED BY"))   # destroying the last user leaves none

    def test_shared_secret_survives_while_another_project_uses_it(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("clone git@git.example.com:team/blog.git", "y|y|")
        self.sv("destroy shop", "shop")
        out = self.sv("secret ls")[1]
        self.assertRegex(out, r"npm_token +yes +blog")
        self.assertRegex(out, r"deploy_token +no +blog")

    def test_a_known_secret_sent_somewhere_new_is_flagged_and_asked_on_its_own(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("mock edit shop --secret-to npm_token=api.example.net")
        code, out = self.sv("approve shop", "y|n")
        self.assertIn("+secret  npm_token -> api.example.net (sandbox)", out)
        self.assertIn("\n!secret npm_token sent to a NEW destination: api.example.net\n", out)
        self.assertTrue(out.endswith("approve the rules? [y/N] y\nsend npm_token to api.example.net? [y/N] n"), out)
        self.assertIn("config.yml changed: sekimore approve shop", self.sv("status")[1])                       # declined: nothing approved
        self.assertIn("NEW destination", self.sv("approve shop", "y|n")[1])                  # and asked again
        self.assertNotIn("value", self.sv("approve shop", "y|y")[1])                          # typed once: no value asked
        self.assertQuiet()

    def test_the_new_destination_question_is_asked_even_with_yes_and_only_for_that(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("mock edit shop --allow api.example.com")
        out = self.sv("approve shop", "y")[1]                                                 # a plain rule: one question
        self.assertNotIn("NEW destination", out)
        self.assertNotIn("send ", out)
        self.sv("mock edit shop --secret-to npm_token=api.example.net")
        out = self.sv("approve shop --yes", "n")[1]
        self.assertIn("send npm_token to api.example.net? [y/N] n", out)
        self.assertEqual(self.sv("approve shop --yes", "y")[0], 0)
        self.assertQuiet()
        # a destination already approved somewhere is not new: no flag for a second project
        out = self.sv("clone git@git.example.com:team/blog.git", "y|y|y|")[1]                    # shop moved npm_token away: new for blog
        self.assertIn("!secret npm_token sent to a NEW destination: registry.npmjs.org", out)
        self.sv("mock edit blog --secret-to npm_token=api.example.net")                      # shop's approved destination
        self.assertNotIn("NEW", self.sv("approve blog", "y")[1])
        # a secret this computer lacks is not flagged: it is asked for after the approval
        self.sv("mock edit blog --secret-to deploy_token=other.example.net")
        self.assertNotIn("NEW", self.sv("approve blog", "n")[1])

    def test_a_vm_left_running_is_named_by_status_and_never_stopped(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("mock ssh shop.trusted")
        self.sv("mock wait %d" % (svm_mock.STALE_DAYS - 1))
        self.assertQuiet()                               # under the threshold
        self.sv("mock wait 7")
        # one zone VM per project: one line, and it suggests suspend
        self.assertRegex(self.sv("status")[1],
                         r"^shop +running +zone VM running %d days: sekimore suspend shop$" % (svm_mock.STALE_DAYS + 6))
        self.assertEqual(self.sv("status shop")[0], 0)
        self.assertRegex(self.sv("ls")[1], r"shop +running")                                  # still running
        self.sv("halt shop")
        self.assertQuiet()
        self.sv("up shop")                                                                    # the clock starts again
        self.assertQuiet()
        self.sv("mock wait %d" % svm_mock.STALE_DAYS)
        self.assertIn("zone VM running %d days: sekimore suspend shop" % svm_mock.STALE_DAYS, self.sv("status")[1])
        self.sv("suspend shop")
        self.assertQuiet()                                                                    # not stale while suspended
        self.sv("mock ssh shop.sandbox")                                                       # resumed: the clock starts again
        self.assertQuiet()

    def test_suspend_frees_memory_and_ssh_resumes(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("mock ssh shop.trusted")
        self.assertEqual(self.sv("suspend shop"), (0, "shop"))
        self.assertEqual(self.sv("suspend shop"), (0, ""))                                    # already: nothing to say
        self.assertEqual(self.sv("ls")[1], "NAME  STATUS\nshop  suspended")                  # like `docker ps` with a paused one
        self.assertEqual(self.sv("ls -a --format {{.Name}}={{.Status}}")[1], "shop=suspended")
        self.assertEqual(self.sv("status")[1], "shop  suspended")
        self.assertEqual(self.sv("status shop")[1], "shop: suspended\n  resume: ssh shop.sandbox | sekimore up shop")
        # nothing keeps running: a session open across suspend has ended
        self.assertEqual(self.sv("mock in shop.trusted git commit -m x"), (1, "Connection to shop.trusted closed by remote host."))
        self.assertEqual(self.sv("mock ssh shop.sandbox"), (0, "resumed shop (1.5s)\nshop.sandbox:/work$"))
        self.assertRegex(self.sv("ls")[1], r"shop +running$")
        self.assertEqual(self.sv("mock in shop.trusted git commit -m x")[0], 0)              # both zones came back
        self.sv("suspend shop")
        self.assertEqual(self.sv("ssh shop --trusted")[1], "resumed shop (1.5s)\nshop.trusted:/work$")
        self.sv("suspend shop")
        self.assertEqual(self.sv("up shop"), (0, "resumed shop (1.5s)"))
        self.sv("mock in shop docker compose up -d")
        self.sv("suspend shop")
        self.assertEqual(self.sv("open shop web"), (0, "resumed shop (1.5s)\nhttp://web.shop.localhost:8800/"))
        self.sv("suspend shop")
        self.assertEqual(self.sv("exec shop -- npm test"), (0, "resumed shop (1.5s)\n12 passing"))
        self.sv("suspend shop")
        self.assertEqual(self.sv("rename shop x"), (1, "error: shop: is suspended\nhint: sekimore halt shop"))
        self.assertEqual(self.sv("halt shop"), (0, "shop"))                                   # halt stops a suspended one fully
        self.assertEqual(self.sv("ls -a --format {{.Name}}={{.Status}}")[1], "shop=stopped")
        self.assertEqual(self.sv("ssh shop")[1], "==> shop: starting\nshop.sandbox:/work$")   # a cold start, not a resume

    def test_one_zone_vm_per_project_in_memory_list_and_status(self):
        self.sv("setup")
        self.sv("config limits.memory 5G")                    # the gateway (1G) and one zone VM (4G), nothing more
        self.sv("init one")
        self.assertEqual(self.sv("mock ssh one.trusted"), (0, "one.trusted:/work$"))          # the trusted zone needs no memory of its own
        self.assertEqual(self.sv("ls")[1], "NAME  STATUS\none   running")                      # one row, no second VM
        self.assertRegex(self.sv("ls -v")[1], r"\none +running .* 4G +2 +4G/40G$")
        self.sv("mock wait %d" % svm_mock.STALE_DAYS)
        self.assertEqual(len(self.sv("status")[1].splitlines()), 1)                           # one line per project, not per zone
        self.assertEqual(len(self.sv("status one")[1].splitlines()), 3)                       # state, get in, the stale line
        code, out = self.sv("init two")
        self.assertEqual(code, 1)
        self.assertIn("not enough memory", out)
        self.sv("suspend one")                                                                # memory returned at once
        self.assertEqual(self.sv("up two")[0], 0)
        self.assertEqual(self.sv("up one"), (1, "error: one: not enough memory (0G free, needs 4G)\nhint: sekimore halt <project>"))
        self.assertEqual(self.sv("ls -a --format {{.Name}}={{.Status}}")[1], "one=suspended\ntwo=running")

    def test_status_of_one_project_says_how_to_get_in(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.assertEqual(self.sv("status shop"),
                         (0, "shop: running\n  ssh shop.sandbox | ssh shop.trusted | sekimore code shop"))
        self.assertEqual(self.sv("status")[1], "shop  running")                               # only for one named project
        self.assertEqual(self.sv("ls")[1], "NAME  STATUS\nshop  running")                     # ls stays terse
        self.sv("halt shop")
        self.assertEqual(self.sv("ssh shop")[1], "==> shop: starting\nshop.sandbox:/work$")   # works without the ssh config line

    def test_status_names_every_state_and_its_next_command(self):
        sv = self.sv
        self.assertEqual(sv("status")[1], "no projects: sekimore clone <git-url>")
        walk = [                                       # (what moves the project, what `status shop` must then say)
            ("clone git@git.example.com:team/shop.git|n|n", ["shop: running", "not approved: no network", ": sekimore approve shop"]),
            ("approve shop|y|y|", ["ssh shop.sandbox | ssh shop.trusted", "secret npm_token missing: sekimore secret set npm_token"]),
            ("secret set npm_token|v", ["shop: running"]),
            ("mock in shop docker compose up -d", ["open: http://web.shop.localhost:8800/"]),
            ("mock edit shop --allow example.org", ["config.yml changed: sekimore approve shop"]),
            ("approve shop|y", []),
            ("mock edit shop --dockerfile RUN true", ["new Dockerfile built: sekimore reload shop",
                                                      "Dockerfile changed (trusted zone): sekimore approve shop"]),
            ("reload shop", ["Dockerfile changed (trusted zone): sekimore approve shop"]),
            ("approve shop|y", []),
            ("config shop.memory 2G", ["settings changed: sekimore reload shop"]),
            ("reload shop", []),
            ("mock mass-delete shop", ["412 files deleted: sekimore restore shop"]),
            ("restore shop", []),
            ("config shop.folders.work ~/shop", []),
            ("mock folder-gone shop", ["host folder is gone: sekimore config shop.folders.work <path>"]),
            ("config shop.folders.work ~/shop2", []),
            ("mock fill shop nested 30", ["disk 34G/40G: sekimore config shop.disk 60G"]),
            ("config shop.disk 60G", []),                                    # a quota applies at once
            ("mock wait %d" % svm_mock.STALE_DAYS, ["zone VM running 3 days: sekimore suspend shop"]),
            ("suspend shop", ["shop: suspended", "resume: ssh shop.sandbox | sekimore up shop"]),
            ("halt shop", ["shop: stopped", "start: ssh shop.sandbox | sekimore up shop"]),
            ("config updates.auto off", []),
            ("mock release 0.5.0", ["sekimore-desk 0.5.0 is out: sekimore update"]),
        ]
        for step, expected in walk:
            line, _, answer = step.partition("|")
            self.assertEqual(sv(line, answer)[0], 0, step)
            out = sv("status shop")[1]
            for text in expected:
                self.assertIn(text, out, step)
            gone = ("approve shop", "reload shop", "restore shop", "folders.work <path>", "disk ")
            if not expected:                            # a step that fixed something leaves no pointer to it
                for text in gone:
                    self.assertNotIn(text, out, step)
        sv("destroy shop --yes")
        self.assertEqual(sv("status shop"), (1, "error: shop: no such project\nhint: sekimore ls -a"))

    def test_what_a_command_prints_once_status_says_again(self):
        """Every `hint:` and every `(ssh X)` a successful command prints is in `status <project>` afterwards."""
        steps = [("clone git@git.example.com:team/shop.git", "n"), ("approve shop", "y|y|"), ("init notes", ""),
                 ("config notes.memory 2G", ""), ("mock mass-delete notes", ""), ("sync notes", "n")]
        for line, answer in steps:
            code, out = self.sv(line, answer)
            self.assertEqual(code, 0, line)
            name = "notes" if "notes" in line else "shop"
            status = self.sv("status " + name)[1]
            once = re.findall(r"^hint: (.*)$", out, re.M) + re.findall(r"\(ssh (\S+)\)", out)
            for text in once:
                self.assertIn(text, status, (line, text))

    def test_disk_shows_in_ls_v_inspect_doctor_and_in_status_only_when_nearly_full(self):
        import json
        self.sv("init shop")
        self.assertRegex(self.sv("ls -v")[1], r"DISK\nshop .* 4G/40G$")                 # the quota, not the 100G file
        info = json.loads(self.sv("inspect shop")[1])
        self.assertEqual(info["Disk"], {"limit": "40G", "used": "4G", "file": "100G, sparse",
                                        "sandbox": "2G", "trusted": "1G", "work": "1G", "nested": "0G"})
        self.assertEqual(info["SharedCache"], {"images": "0.4G", "tuned image cache": "1.6G"})
        self.assertEqual(self.sv("doctor")[1].splitlines()[-1], "ok  disk: 6.0G on this computer, the shared cache included")
        self.assertNotIn("disk", self.sv("status shop")[1])                       # not a line until it matters
        self.sv("mock fill shop work 29")                                           # 33G of 40G: under 85%
        self.assertNotIn("disk", self.sv("status shop")[1])
        self.sv("mock fill shop work 1")
        self.assertEqual(self.sv("status")[1], "shop  running  disk 34G/40G: sekimore config shop.disk 60G")
        self.assertEqual(self.sv("config shop.disk 20G"), (1, "error: shop.disk: 34G is already used"))
        self.assertEqual(self.sv("config shop.disk 60G"), (0, ""))                  # at once: no reload, no hint
        self.assertEqual(self.sv("status shop")[1].splitlines()[1:], ["  ssh shop.sandbox | ssh shop.trusted | sekimore code shop"])
        self.sv("init blog")
        self.assertEqual(self.sv("mock fill blog sandbox 100")[1], "(mock) blog: 18G more in sandbox")   # a zone's root stops at half
        self.assertIn("  disk 22G/40G, sandbox zone at its half: sekimore config blog.disk 60G", self.sv("status blog")[1])

    def test_the_disk_file_is_rare_and_needs_a_stop(self):
        self.sv("init shop")
        self.assertEqual(self.sv("config shop.disk 120G"),
                         (1, "error: shop.disk: more than the disk file (100G)\nhint: sekimore config shop.disk_file 120G"))
        self.sv("config shop.disk 100G")
        self.sv("mock fill shop work 90")
        self.assertIn("disk 94G/100G: sekimore config shop.disk_file 120G, then reload", self.sv("status shop")[1])
        self.sv("suspend shop")
        self.assertEqual(self.sv("config shop.disk_file 120G"), (1, "error: shop.disk_file: shop is suspended\nhint: sekimore halt shop"))
        self.sv("up shop")
        self.assertEqual(self.sv("config shop.disk_file 120G")[1], "hint: sekimore reload shop")
        self.assertIn("settings changed: sekimore reload shop", self.sv("status shop")[1])
        self.assertEqual(self.sv("config shop.disk_file 50G"), (1, "error: shop.disk_file: less than the quota (100G)"))
        self.sv("halt shop")
        self.assertEqual(self.sv("config shop.disk_file 140G"), (0, ""))           # stopped: used at the next start

    def test_a_setting_changed_while_suspended_keeps_its_reload_line(self):
        self.sv("init shop")
        self.sv("suspend shop")
        self.assertEqual(self.sv("config shop.memory 2G")[1], "hint: sekimore reload shop")
        self.assertIn("settings changed: sekimore reload shop", self.sv("status shop")[1])
        self.sv("up shop")
        self.assertIn("settings changed: sekimore reload shop", self.sv("status shop")[1])
        self.sv("reload shop")
        self.assertNotIn("reload", self.sv("status shop")[1])

    def test_normal_outputs_are_short(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("init notes")
        self.assertLessEqual(len(self.sv("status shop")[1].splitlines()), 3)
        self.assertLessEqual(len(self.sv("status")[1].splitlines()), 2)       # one line per project
        self.assertLessEqual(len(self.sv("ls")[1].splitlines()), 3)           # a header and one line per project
        self.sv("halt notes")
        self.assertEqual(len(self.sv("up notes")[1].splitlines()), 1)
        self.sv("suspend shop")
        self.assertEqual(len(self.sv("up shop")[1].splitlines()), 1)
        self.sv("suspend shop")
        self.assertEqual(len(self.sv("mock ssh shop.sandbox")[1].splitlines()), 2)   # the resume line and the prompt
        self.assertEqual(len(self.sv("suspend shop")[1].splitlines()), 1)

    def test_trusted_names(self):
        self.sv("clone git@git.example.com:team/blog.git", "y|y|v|v")
        self.assertEqual(self.sv("mock ssh blog.trusted")[1], "blog.trusted:/work$")
        self.assertEqual(self.sv("ssh blog --trusted")[1], "blog.trusted:/work$")
        self.assertEqual(self.sv("ssh blog")[1], "blog.sandbox:/work$")
        self.sv("mock in blog.trusted docker compose up -d")
        self.assertIn("http://web.blog.trusted.localhost:8800/", self.sv("port blog")[1])
        self.assertIn("ssh-remote+blog.trusted", self.sv("code blog --trusted -v")[1])
        self.assertEqual(self.sv("mock ssh blog")[0], 1)
        self.assertEqual(self.sv("mock edit blog --port trusted=1")[0], 1)

    def test_the_app_updates_itself_only_where_no_running_work_is_cut(self):
        self.sv("init one")
        self.sv("init two")
        self.assertNotIn("updated itself", self.sv("mock release 0.5.0")[1])     # something runs
        self.assertIn("sekimore-desk 0.5.0 downloaded: used from the next up", self.sv("status")[1])
        self.assertEqual(self.sv("halt one")[1], "one")                         # two still runs
        self.assertEqual(self.sv("version")[1], "sekimore-desk 0.4.0")
        self.assertEqual(self.sv("halt two")[1], "two\n==> sekimore: updated itself, 0.4.0 -> 0.5.0")
        self.assertQuiet()

    def test_a_release_while_idle_is_taken_at_once_and_a_bad_one_is_skipped(self):
        self.sv("init one")
        self.sv("halt one")
        self.assertIn("updated itself, 0.4.0 -> 0.5.0", self.sv("mock release 0.5.0")[1])
        self.sv("mock break 0.5.1")
        self.assertIn("warning: sekimore-desk 0.5.1 failed its health check; staying on 0.5.0", self.sv("mock release 0.5.1")[1])
        self.assertEqual(self.sv("up one")[1], "one")                           # not tried again
        self.assertEqual(self.sv("update")[1], "already up to date")

    def test_automatic_updates_can_be_turned_off(self):
        self.sv("setup")
        self.assertEqual(self.sv("config updates.auto off"), (0, ""))
        self.assertNotIn("updated itself", self.sv("mock release 0.5.0")[1])
        self.assertEqual(self.sv("status")[1].splitlines()[0], "sekimore-desk 0.5.0 is out: sekimore update")
        self.sv("init one")
        self.assertEqual(self.sv("update", "n")[1], "restart 1 running project now? [y/N] n")
        self.assertEqual(self.sv("version")[1], "sekimore-desk 0.4.0")
        self.sv("halt one")
        self.assertEqual(self.sv("update")[1], "updated to 0.5.0")              # nothing runs: no question

    def test_show_origin_names_the_layer_of_each_rule(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("config ceiling.deny_domains github.com")
        out = self.sv("config --show-origin shop")[1]
        self.assertRegex(out, r"sekimore-gw:0\.5\.0 +allow=deb\.debian\.org")
        self.assertRegex(out, r"project:\.sekimore/config\.yml@\w{7} +allow=registry\.npmjs\.org\n")
        self.assertRegex(out, r"project:.* +allow=github\.com \(cut by the ceiling\)")
        self.assertRegex(out, r"gateway settings \[ceiling\] +deny=github\.com")
        self.assertRegex(out, r"sekimore-vm:0\.1\.0 +environment\.layer=sshd, docker\n")
        self.assertRegex(self.sv("config --show-origin shop memory")[1], r"^sekimore-vm:\[defaults\] +memory=4G$")

    def test_a_repo_without_our_files_gets_nothing_written_and_nothing_to_approve(self):
        code, out = self.sv("clone git@git.example.com:team/tool.git")          # no answer is needed
        self.assertEqual(code, 0)
        self.assertNotIn("approve?", out)
        self.assertNotIn("warning:", self.sv("destroy tool", "x")[1])           # so the repo has no change of ours
        self.sv("mock edit tool --allow example.org")                           # the project adds its own rules later
        self.assertIn("config.yml changed: sekimore approve tool", self.sv("status")[1])

    def test_inspect_is_json_about_one_project(self):
        import json
        self.sv("clone git@git.example.com:team/blog.git", "y|y|")
        info = json.loads(self.sv("inspect blog")[1])
        self.assertEqual(info["Secrets"], {"deploy_token": "missing", "npm_token": "missing"})
        self.assertEqual(info["Ssh"]["trusted"], "blog.trusted")
        self.assertEqual(info["Rules"]["builtIn"], ["deb.debian.org"])
        self.assertIn({"what": "secret npm_token missing", "use": "sekimore secret set npm_token"}, info["Needs"])
        self.assertIn("build: FROM debian:13", self.sv("logs blog")[1])

    def test_old_app_refuses_a_newer_file_and_unknown_keys(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("mock edit shop --allow-url https://x.example.com/")
        self.assertEqual(self.sv("approve shop --yes"), (1, "error: shop: .sekimore/config.yml needs a newer gateway"))
        self.assertRegex(self.sv("status")[1], r"^shop +running +config\.yml needs a newer gateway$")   # no released app reads it: no command

    def test_folder_project_and_moved_folder(self):
        self.assertIn("==> tool: copying ~/code/Tool", self.sv("init ~/code/Tool")[1])
        self.assertRegex(self.sv("config --show-origin tool folders")[1], r"sekimore-desk:\[projects\.tool\] +folders\.work=~/code/Tool")
        self.sv("mock folder-gone tool")
        self.assertIn("host folder is gone: sekimore config tool.folders.work <path>", self.sv("status")[1])
        self.sv("config tool.folders.work ~/work/tool")
        self.assertQuiet()

    def test_setting_a_vm_size_hints_one_reload(self):
        self.sv("init notes")
        self.assertEqual(self.sv("config notes.memory 8G")[1], "hint: sekimore reload notes")
        self.assertIn("settings changed: sekimore reload notes", self.sv("status")[1])
        self.sv("reload notes")
        self.assertRegex(self.sv("ls -v")[1], r"notes .* 8G")
        self.assertRegex(self.sv("config --show-origin notes memory")[1], r"sekimore-desk:\[projects\.notes\] +memory=8G")

    def test_destroy_needs_the_name_and_rollback_needs_history(self):
        self.sv("init notes")
        self.assertEqual(self.sv("destroy notes", "y"), (1, "type the project name to destroy it: y\nerror: notes: not destroyed"))
        self.assertEqual(self.sv("ls -q"), (0, "notes"))
        self.assertEqual(self.sv("update --rollback")[0], 1)

    def test_restore_undoes_a_mass_delete_tersely(self):
        self.sv("init notes")
        self.assertEqual(self.sv("restore notes"), (1, "error: notes: nothing to restore"))
        self.sv("mock mass-delete notes")
        self.assertIn("files deleted: sekimore restore notes", self.sv("status")[1])
        self.assertEqual(self.sv("approve notes", "n")[1], "nothing to approve")            # a delete is not an approval
        self.assertEqual(self.sv("sync notes", "n")[1].splitlines()[-1], "hint: sekimore restore notes")
        self.assertEqual(self.sv("restore notes"), (0, "notes: restored src/ (412 files)"))
        self.assertQuiet()
        self.sv("mock mass-delete notes")
        code, out = self.sv("restore notes -v")
        self.assertEqual(code, 0)
        self.assertEqual(out.splitlines()[0], "notes: restored src/ (412 files)")
        self.assertGreater(len(out.splitlines()), 1)

    def test_approve_restore_is_gone(self):
        self.sv("init notes")
        self.sv("mock mass-delete notes")
        self.assertEqual(self.sv("approve notes --restore"),
                         (1, "error: unknown option '--restore'\nhint: sekimore restore <project>"))
        self.assertIn("sync to the host paused", self.sv("status")[1])
        self.assertNotIn("--restore", self.sv("help --all")[1])
        self.assertIn("restore <project>", self.sv("help --all")[1])

    def test_glossary_names_in_what_the_user_sees(self):
        self.sv("init notes")
        self.sv("up notes")
        text = "\n".join([self.sv("logs notes")[1], self.sv("exec notes -- ls -v")[1], self.sv("help --all")[1],
                          self.sv("config --list")[1], self.sv("config --show-origin notes")[1]])
        with open(os.path.join(HERE, "README.md"), encoding="utf-8") as f:
            text += f.read()
        self.assertNotRegex(text, r"(?i)dev container|devcontainer\b(?!\.json)|sync agent")
        # one zone VM per project: the zones are not VMs, and nothing syncs between them
        text += self.sv("demo")[1]
        self.assertNotRegex(text, r"(?i)(sandbox|trusted) VMs?\b|VMs? per project|(?<!no )sync(ed)? between (the )?zones|about 2 s")
        self.assertIn("names.port=8800", self.sv("config --list")[1])
        self.assertEqual(self.sv("config names.port 9000")[0], 1)
        self.assertIn("guest agent", self.sv("logs notes")[1])
        self.assertIn("notes's container", self.sv("exec notes -- true")[1])

    def test_bare_agent_is_not_a_term(self):
        with open(os.path.join(HERE, "README.md"), encoding="utf-8") as f:
            text = f.read()
        text = re.sub(r"AI agent|guest agent|ssh-agent|ForwardAgent", "", text)
        self.assertNotRegex(text, r"(?i)\bagents?\b")


    # ---- the three products ----------------------------------------------------------------

    def busy(self):
        """A state with something in every list: two projects, a listener, an approved profile."""
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("init notes")
        self.sv("mock in shop docker compose up -d")
        self.sv("mock ssh shop.trusted")
        self.sv("mock edit shop --profile dev-a")
        self.sv("approve shop", "y")

    def outputs(self, lines):
        return "\n".join(self.sv(line)[1] for line in lines)

    def test_sekimore_vm_never_says_project_rule_secret_tenant_or_zone(self):
        self.busy()
        text = self.outputs([
            "sekimore vm help", "sekimore vm help --all", "sekimore vm status", "sekimore vm ls",
            "sekimore vm container ls", "sekimore vm wire ls", "sekimore vm folder ls", "sekimore vm listener ls",
            "sekimore vm image ls", "sekimore vm disk ls", "sekimore vm doctor", "sekimore vm version",
            "sekimore vm config --list", "sekimore vm config limits.memory", "sekimore vm config nope.x 1",
            "sekimore vm suspend shop", "sekimore vm down desk-gw", "sekimore vm rm nope", "sekimore vm up",
            "sekimore vm debug shell shop", "sekimore vm debug shell notes", "sekimore vm frobnicate",
            "sekimore vm update", "sekimore vm container"])
        self.assertIn("shop", text)                                     # it did list things
        self.assertNotRegex(text, r"(?i)\b(projects?|rules?|secrets?|tenants?|zones?)\b")

    def test_sekimore_gw_never_says_vm_zone_or_project(self):
        self.busy()
        self.sv("mock edit shop --allow example.org")
        text = self.outputs([
            "sekimore gw help", "sekimore gw help --all", "sekimore gw status", "sekimore gw status shop.trusted",
            "sekimore gw status nope", "sekimore gw tenant ls", "sekimore gw tenant rm shop.sandbox", "sekimore gw log",
            "sekimore gw log -n 1 shop.sandbox", "sekimore gw version", "sekimore gw approve shop.sandbox",
            "sekimore gw secret set npm_token", "sekimore gw login dev-a", "sekimore gw config ceiling.deny_domains x",
            "sekimore gw frobnicate", "sekimore gw update"])
        # what the gateway says inside a zone, too: its 403 lines
        for url in ("https://example.org/", "https://registry.npmjs.org/", "https://api.cloud.example.com/", "https://nope.example/"):
            text += "\n".join(line for line in self.sv("mock in shop curl -sI %s" % url)[1].splitlines() if line.startswith("sekimore-gw:"))
        text += "\n".join(line for line in self.sv("mock in shop.trusted ./deploy.sh")[1].splitlines() if line.startswith("sekimore-gw:"))
        self.assertIn("shop.sandbox", text)
        self.assertNotRegex(text, r"(?i)\b(VMs?|zones?|projects?)\b")

    def test_desk_owned_vms_and_tenants_are_refused_with_one_error_and_one_sekimore_hint(self):
        self.busy()
        cases = {"sekimore vm suspend shop": "sekimore suspend shop", "sekimore vm down shop": "sekimore halt shop",
                 "sekimore vm stop notes": "sekimore halt notes", "sekimore vm rm shop": "sekimore destroy shop",
                 "sekimore vm up notes": "sekimore up notes", "sekimore vm down desk-gw": "sekimore status",
                 "sekimore vm update": "sekimore update", "sekimore gw update": "sekimore update",
                 "sekimore gw approve shop.trusted": "sekimore approve shop",
                 "sekimore gw secret set npm_token": "sekimore secret set npm_token",
                 "sekimore gw login dev-a": "sekimore login dev-a",
                 "sekimore gw config ceiling.deny_domains x": "sekimore config ceiling.deny_domains x",
                 "sekimore gw tenant rm shop.sandbox": "sekimore ls -a"}
        before = self.sv("ls -a --format {{.Name}}={{.Status}}")[1]
        for line, hint in cases.items():
            code, out = self.sv(line)
            self.assertEqual(code, 1, line)
            self.assertEqual(len(out.splitlines()), 2, out)
            self.assertTrue(out.startswith("error: "), out)
            self.assertEqual(out.splitlines()[1], "hint: " + hint, line)
        self.assertEqual(self.sv("ls -a --format {{.Name}}={{.Status}}")[1], before)      # nothing changed
        self.assertEqual(self.sv("config ceiling.deny_domains")[1], "")
        self.assertEqual(self.sv("sekimore vm rm nope"), (1, "error: nope: no such VM\nhint: sekimore vm ls"))

    def test_a_sign_in_page_never_opens_on_a_gateway_request_alone(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("mock edit shop --profile bedrock")
        self.sv("approve shop", "y")
        self.sv("config profiles.bedrock.role arn:aws:iam::111122223333:role/model-user")
        first = self.sv("mock in shop ./ask-model.sh")
        self.assertEqual(first, (1, "ask-model.sh: no credentials\nsekimore-gw: profile bedrock: not signed in\n"
                                    "(mock) host notice: shop: profile bedrock: not signed in: sekimore login bedrock"))
        self.assertNotIn("notice", self.sv("mock in shop ./ask-model.sh")[1])                 # one notice, not one per request
        text = self.outputs(["status", "status shop", "halt shop", "up shop", "mock ssh shop.sandbox", "ssh shop --trusted",
                             "mock in shop ./ask-model.sh", "inspect shop", "sekimore gw status shop.sandbox"])
        self.assertNotIn("browser", text)
        self.assertNotIn("https://", text)
        self.assertIn("profile bedrock: not signed in: sekimore login bedrock", self.sv("status shop")[1])   # still not signed in
        out = self.sv("login bedrock")[1].splitlines()
        self.assertEqual(out, ["https://example.awsapps.com/start/#/device?user_code=WDQB-XLRT", "(mock) browser opened"])
        self.assertEqual(self.sv("mock in shop ./ask-model.sh"), (0, "ask-model.sh: 200 OK"))
        self.sv("mock wait 1")                                                                 # the sign-in ends; asked again, never opened
        out = self.sv("mock in shop ./ask-model.sh")[1]
        self.assertIn("profile bedrock: sign-in expired: sekimore login bedrock", out)
        self.assertNotIn("browser", out + self.sv("status")[1])

    def test_login_opens_only_an_https_page_on_the_approved_host(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.assertEqual(self.sv("login legacy"), (1, "error: legacy: no approved project uses this profile\nhint: sekimore status"))
        self.sv("mock edit shop --profile legacy")
        self.sv("mock edit shop --profile drift")
        self.assertIn("+profile drift (aws, trusted, sign-in example.awsapps.com):", self.sv("approve shop", "y")[1])
        self.assertEqual(self.sv("login legacy"), (1, "error: legacy: no role\nhint: sekimore config profiles.legacy.role <arn>"))
        self.sv("config profiles.legacy.role arn:aws:iam::111122223333:role/old")
        self.sv("config profiles.drift.role arn:aws:iam::111122223333:role/drift")
        self.assertEqual(self.sv("login legacy"),
                         (1, "error: legacy: the sign-in page is not https (http://192.0.2.10/start); nothing opened"))
        self.assertEqual(self.sv("login drift"),         # https, but not the host shown at approval
                         (1, "error: drift: the sign-in page is not on the approved host example.awsapps.com "
                             "(https://login.example.net/start); nothing opened"))
        status = self.sv("status shop")[1]
        self.assertIn("profile legacy: not signed in", status)
        self.assertIn("profile drift: not signed in", status)

    def test_approve_asks_the_rules_and_the_dockerfile_separately(self):
        out = self.sv("clone git@git.example.com:team/shop.git", "y|n|v")[1]
        rules, env = out.index("approve the rules? [y/N] y"), out.index("approve the Dockerfile for the trusted zone? [y/N] n")
        self.assertLess(out.index("+allow   github.com"), rules)
        self.assertLess(rules, out.index("+FROM debian:13"))                                  # the rules first, then the Dockerfile
        self.assertLess(out.index("+FROM debian:13"), env)
        status = self.sv("status shop")[1]
        self.assertIn("Dockerfile changed (trusted zone): sekimore approve shop", status)        # a no to one keeps the other
        self.assertNotIn("config.yml", status)
        self.assertEqual(self.sv("mock in shop curl -sI https://github.com/")[1], "HTTP/2 200")
        out = self.sv("approve shop", "y")[1]
        self.assertNotIn("config.yml", out)                                                   # only what waits is asked
        self.assertEqual(out.count("? [y/N]"), 1)
        self.sv("clone git@git.example.com:team/blog.git", "n|y")
        self.assertIn("config.yml not approved: no network: sekimore approve blog", self.sv("status blog")[1])
        self.assertNotIn("Dockerfile", self.sv("status blog")[1])
        self.sv("mock mass-delete blog")
        self.assertNotIn("delete", self.sv("approve blog", "n")[1])                           # a mass delete is never part of it

    def test_a_key_nothing_reads_applies_nothing(self):
        self.sv("clone git@git.example.com:team/shop.git", "y|y|v")
        self.sv("mock in shop docker compose up -d")
        self.sv("mock edit shop --allow example.org")
        self.sv("mock edit shop --port admin2=3000")
        self.sv("mock edit shop --key frobnicate")
        code, out = self.sv("approve shop", "y")
        self.assertEqual((code, out), (1, "error: shop: .sekimore/config.yml: unknown key frobnicate; nothing applied"))
        self.assertIn("403", self.sv("mock in shop curl -sI https://example.org/")[1])        # the valid line is not applied either
        self.assertNotIn("admin2", self.sv("port shop")[1])                                   # nor Desk's own key
        self.assertIn("config.yml has an unknown key (frobnicate): nothing applied", self.sv("status shop")[1])
        before = self.sv("config --list")[1]
        for line in ("config nope.x 1", "config shop.colour red", "config ceiling.deny x", "config updates.when now"):
            code, out = self.sv(line)
            self.assertEqual(code, 1, line)
            self.assertEqual(out.splitlines()[-1], "hint: sekimore config --list", line)
        self.assertEqual(self.sv("config --list")[1], before)

    def test_vm_settings_belong_to_sekimore_vm(self):
        self.sv("init notes")
        self.assertEqual(self.sv("config limits.memory 24G"), (0, ""))                         # Desk passes it on
        self.assertEqual(self.sv("sekimore vm config limits.memory"), (0, "24G"))
        self.assertEqual(self.sv("config defaults.memory 2G"), (0, ""))
        self.assertEqual(self.sv("sekimore vm config defaults.cpus 3"), (0, ""))              # still works alone
        self.assertEqual(self.sv("config defaults.cpus"), (0, "3"))
        self.assertIn("limits.memory=24G", self.sv("config --list")[1])
        self.assertRegex(self.sv("config --show-origin notes memory")[1], r"^sekimore-vm:\[defaults\] +memory=2G$")
        self.assertEqual(self.sv("config limits.disk 9G"), (1, "error: limits.disk: no such setting\nhint: sekimore config --list"))
        self.assertEqual(self.sv("sekimore vm config notes.memory 8G")[0], 1)                 # a project's size is Desk's
        self.assertEqual(self.sv("config notes.memory 8G")[1], "hint: sekimore reload notes")

    def test_status_lines_point_at_sekimore_commands_only(self):
        self.sv("clone git@git.example.com:team/shop.git", "n|n")
        self.sv("mock edit shop --profile bedrock")
        self.sv("mock mass-delete shop")
        self.sv("mock fill shop nested 30")
        self.sv("config shop.memory 2G")
        self.sv("mock edit shop --dockerfile RUN true")
        self.sv("mock wait 4")
        self.sv("config updates.auto off")
        self.sv("mock release 0.5.0")
        texts = [self.sv("status shop")[1], self.sv("status")[1]]
        self.sv("approve shop", "y|y|")
        texts.append(self.sv("status shop")[1])
        text = "\n".join(texts)
        self.assertGreater(text.count(": sekimore "), 8)
        self.assertNotRegex(text, r"sekimore-(vm|gw) |\bgw ")
        for line in text.splitlines():
            if line.startswith("  ") and ":" in line and not line.startswith(("  ssh ", "  open: ", "  start: ", "  resume: ")):
                self.assertRegex(line, r": sekimore [a-z]", line)

    def test_one_visible_update(self):
        self.sv("init one")
        self.assertEqual(self.sv("version -v")[1], "sekimore-desk 0.4.0\nsekimore-vm 0.1.0\nsekimore-gw 0.5.0")
        self.sv("mock release 0.5.0")
        self.assertEqual(self.sv("status")[1].splitlines()[0], "sekimore-desk 0.5.0 downloaded: used from the next up")
        out = self.sv("update", "y")[1]
        self.assertEqual(out, "restart 1 running project now? [y/N] y\nupdated to 0.5.0; restarted one")
        self.assertNotRegex(out, r"sekimore-(vm|gw)")
        self.assertEqual(self.sv("version")[1], "sekimore-desk 0.5.0")
        self.assertEqual(self.sv("sekimore vm version")[1], "sekimore-vm 0.1.1")               # moved with Desk
        self.assertEqual(self.sv("sekimore gw version")[1], "sekimore-gw 0.5.1")
        for prog in ("sekimore-vm", "sekimore-gw"):
            self.assertEqual(self.sv(prog + " update"), (1, "error: %s is updated by sekimore-desk\nhint: sekimore update" % prog))
        self.assertNotIn("update", self.sv("sekimore vm help --all")[1] + self.sv("sekimore gw help --all")[1])

    def test_one_entry_command_routes_to_each_product(self):
        self.busy()
        for short, long in (("status", "sekimore desk status"), ("ls -a", "sekimore desk ls -a"),
                            ("status shop", "sekimore-desk status shop"), ("version", "sekimore desk version")):
            self.assertEqual(self.sv(short), self.sv(long), short)                            # Desk with or without `desk`
        self.assertEqual(self.sv("sekimore vm ls"), self.sv("sekimore-vm ls"))
        self.assertEqual(self.sv("sekimore gw tenant ls"), self.sv("sekimore-gw tenant ls"))
        # vm and gw commands always need their word
        self.assertEqual(self.sv("container ls"), (2, "sekimore: 'container' is not a sekimore command. See 'sekimore help'."))
        self.assertEqual(self.sv("sekimore vm nope")[0], 2)
        self.assertIn("usage: sekimore vm <command>", self.sv("sekimore vm help")[1])

    def test_a_product_that_is_not_installed_gives_one_error_line(self):
        self.busy()
        self.sv("mock uninstall vm")
        self.assertEqual(self.sv("sekimore vm ls"), (1, "error: sekimore-vm is not installed"))
        self.assertEqual(self.sv("sekimore-vm ls"), (1, "error: sekimore-vm is not installed"))
        self.sv("mock uninstall desk")
        for line in ("status", "sekimore desk status", "up shop"):
            self.assertEqual(self.sv(line), (1, "error: sekimore-desk is not installed"), line)
        self.assertEqual(self.sv("sekimore gw tenant ls")[0], 0)                               # the gateway still answers

    def test_sekimore_help_lists_the_installed_products_only(self):
        self.sv("setup")
        products = lambda: [line.split()[0] for line in self.sv("help")[1].split("\nproducts\n")[1].splitlines()
                            if line.startswith("   ")]
        self.assertEqual(products(), ["desk", "vm", "gw"])
        self.sv("mock uninstall gw")
        self.assertEqual(products(), ["desk", "vm"])
        self.sv("mock uninstall desk")
        out = self.sv("help")[1]
        self.assertEqual(out, "usage: sekimore <command> [-v]\n\nproducts\n   vm <command>   the VM runtime (sekimore-vm)")

    def test_success_is_quiet_in_every_product(self):
        self.busy()
        for line in ("config profiles.dev-a.role arn:aws:iam::111122223333:role/x", "config shop.trusted.add a.example.com",
                     "config ceiling.deny_domains b.example.com", "sekimore vm config limits.memory 20G",
                     "sekimore vm config defaults.cpus 4", "approve shop", "secret rm npm_token"):
            code, out = self.sv(line)
            self.assertEqual(code, 0, line)
            self.assertIn(out, ("", "nothing to approve"), line)
        self.sv("secret set npm_token", "s3cret-value")
        text = self.outputs(["status", "status shop", "inspect shop", "config --list", "config --show-origin shop",
                             "secret ls", "sekimore gw status", "sekimore gw log", "sekimore vm status"])
        self.assertNotIn("s3cret-value", text)


if __name__ == "__main__":
    unittest.main()
