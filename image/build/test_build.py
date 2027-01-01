#!/usr/bin/env python3
"""The parts of image/build/ that run without a VM or the network (Issue #240).

  python3 image/build/test_build.py
"""
import io
import os
import subprocess
import sys
import unittest
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import sources  # noqa: E402

HEAD = "/x: go1.25.5\n\tpath\tgithub.com/docker/compose/v5/cmd\n\tmod\tgithub.com/docker/compose/v5\t(devel)\t\n"


def gomods(text):
    return subprocess.run([sys.executable, "-I", os.path.join(HERE, "files.py"), "gomods", "docker-compose"],
                          input=text, capture_output=True, text=True)


class GoMods(unittest.TestCase):
    def test_deps_and_a_replaced_one(self):
        r = gomods(HEAD + "\tdep\tgithub.com/a/b\tv1.0.0\th1:aaa=\n\tdep\tgithub.com/c/d\tv1.0.0\n\t=>\tgithub.com/e/d\tv1.1.0\th1:bbb=\n\tbuild\t-trimpath=true\n")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout, "docker-compose\tgithub.com/a/b\tv1.0.0\th1:aaa=\ndocker-compose\tgithub.com/e/d\tv1.1.0\th1:bbb=\n")

    def test_a_dep_without_a_sum_stops(self):
        # as a program built from vendor/ has them
        r = gomods(HEAD + "\tdep\tgithub.com/a/b\tv1.0.0\n\tdep\tgithub.com/c/d\tv1.0.0\th1:ccc=\n")
        self.assertEqual(r.returncode, 1)
        self.assertIn("github.com/a/b v1.0.0 has no sum", r.stderr)

    def test_a_dep_without_a_sum_at_the_end_stops(self):
        r = gomods(HEAD + "\tdep\tgithub.com/a/b\tv1.0.0\n")
        self.assertEqual(r.returncode, 1)
        self.assertIn("has no sum", r.stderr)

    def test_a_module_replaced_by_a_folder_stops(self):
        r = gomods(HEAD + "\tdep\tgithub.com/a/b\tv1.0.0\n\t=>\t../b\t\n")
        self.assertEqual(r.returncode, 1)
        self.assertIn("replaced by a folder", r.stderr)

    def test_no_module_stops(self):
        self.assertEqual(gomods("/x: go1.25.5\n\tpath\tx\n").returncode, 1)


class ModulePath(unittest.TestCase):
    def test_paths_of_real_modules(self):
        for m in ["golang.org/x/text", "github.com/BurntSushi/toml", "gopkg.in/yaml.v3", "go.opencensus.io", "github.com/moby/sys/user"]:
            self.assertTrue(sources.module_path(m), m)

    def test_paths_that_would_leave_the_folder_or_are_not_modules(self):
        for m in ["../x", "github.com/../../etc", "github.com/a/..", "/etc/passwd", "github.com//a", "github.com/a/.", "localhost/a",
                  "github.com/a/.hidden", "github.com/a\\b", "GitHub.com/a", ".github.com/a", "github.com/a/b."]:
            self.assertFalse(sources.module_path(m), m)


class H1(unittest.TestCase):
    def test_the_sum_go_gives(self):
        # a module made here; `go mod download` from a file GOPROXY gave this sum for it
        b = io.BytesIO()
        with zipfile.ZipFile(b, "w") as z:
            z.writestr("example.com/Foo/bar@v1.2.3/go.mod", "module example.com/Foo/bar\n")
            z.writestr("example.com/Foo/bar@v1.2.3/LICENSE", "MIT text\n")
            z.writestr("example.com/Foo/bar@v1.2.3/a/b.go", "package a\n")
        self.assertEqual(sources.h1(zipfile.ZipFile(b)), "h1:uqbHGRbBJDFZQB3xrLiTj+w7mAQKYRFYQ0OrKJafrS8=")
        self.assertEqual(sources.go_escape("example.com/Foo/bar"), "example.com/!foo/bar")


if __name__ == "__main__":
    unittest.main()
