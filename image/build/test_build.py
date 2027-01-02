#!/usr/bin/env python3
"""The parts of image/build/ that run without a VM or the network (Issue #240).

  python3 image/build/test_build.py
"""
import io
import os
import shutil
import subprocess
import sys
import tempfile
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

    def test_deps_without_a_sum_are_marked(self):
        # as a program built from vendor/ has them: gosums fills them
        r = gomods(HEAD + "\tdep\tgithub.com/a/b\tv1.0.0\n\tdep\tgithub.com/c/d\tv1.0.0\th1:ccc=\n\tdep\tgithub.com/e/f\tv1.0.0\n"
                   "\t=>\tgithub.com/g/f\tv1.2.0\n\tdep\tgithub.com/h/i\tv0.1.0\n")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout, "docker-compose\tgithub.com/a/b\tv1.0.0\t-\ndocker-compose\tgithub.com/c/d\tv1.0.0\th1:ccc=\n"
                         "docker-compose\tgithub.com/g/f\tv1.2.0\t-\ndocker-compose\tgithub.com/h/i\tv0.1.0\t-\n")

    def test_a_main_module_with_a_version(self):
        r = gomods("/x: go1.25.5\n\tpath\tgithub.com/docker/buildx/cmd/buildx\n\tmod\tgithub.com/docker/buildx\tv0.30.1\n")
        self.assertEqual(r.stdout, "docker-compose\tgithub.com/docker/buildx\tv0.30.1\t-\n")

    def test_a_module_replaced_by_a_folder_stops(self):
        r = gomods(HEAD + "\tdep\tgithub.com/a/b\tv1.0.0\n\t=>\t../b\t\n")
        self.assertEqual(r.returncode, 1)
        self.assertIn("replaced by a folder", r.stderr)

    def test_no_module_stops(self):
        self.assertEqual(gomods("/x: go1.25.5\n\tpath\tx\n").returncode, 1)


# A stand-in for go: `go env -json` prints $FAKE_ENV, `go mod download -json <m>@<v>` prints a module
# with the sum h1:<m>= (or $FAKE_DL when it is set); each call is written to $FAKE_LOG
FAKE_GO = """#!/bin/sh
echo "$* GOENV=$GOENV GOMODCACHE=$GOMODCACHE" >> "$FAKE_LOG"
case "$1" in
  env) printf '%s' "$FAKE_ENV" ;;
  mod) if [ -n "$FAKE_DL" ]; then printf '%s' "$FAKE_DL"; exit 0; fi
       [ "$4" = -- ] || exit 9; m=${5%@*}; v=${5#*@}; printf '{"Path": "%s", "Version": "%s", "Sum": "h1:%s="}' "$m" "$v" "$m" ;;
esac
"""
GOOD_ENV = '{"GOFLAGS": "", "GONOSUMDB": "", "GOPRIVATE": "", "GOINSECURE": "", "GOSUMDB": "sum.golang.org"}'


class GoSums(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.go = os.path.join(self.d, "go")
        with open(self.go, "w") as f:
            f.write(FAKE_GO)
        os.chmod(self.go, 0o755)
        self.log = os.path.join(self.d, "log")

    def tearDown(self):
        shutil.rmtree(self.d)

    def run_(self, rows, cache=None, **env):
        e = {k: v for k, v in os.environ.items() if k not in ("GOFLAGS", "GONOSUMDB", "GOPRIVATE", "GOINSECURE", "GOSUMDB")}
        e.update(FAKE_ENV=GOOD_ENV, FAKE_LOG=self.log, FAKE_DL="")
        e.update(env)
        return subprocess.run([sys.executable, "-I", os.path.join(HERE, "files.py"), "gosums", self.go, cache or os.path.join(self.d, "cache")],
                              input=rows, capture_output=True, text=True, env=e)

    def test_fills_only_the_missing_sums(self):
        r = self.run_("p\tgithub.com/a/b\tv1.0.0\t-\np\tgithub.com/c/d\tv1.0.0\th1:ccc=\n")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout, "p\tgithub.com/a/b\tv1.0.0\th1:github.com/a/b=\tsum.golang.org\np\tgithub.com/c/d\tv1.0.0\th1:ccc=\tprogram\n")
        with open(self.log) as f:
            log = f.read()
        self.assertIn("mod download -json -- github.com/a/b@v1.0.0 GOENV=off GOMODCACHE=" + os.path.join(self.d, "cache"), log)
        self.assertNotIn("github.com/c/d", log)

    def test_a_module_or_version_of_another_shape_stops(self):
        for m, v in [("-json", "v1.0.0"), ("../x", "v1.0.0"), ("github.com/a/../b", "v1.0.0"), ("github.com/a/./b", "v1.0.0"),
                     ("GitHub.com/a", "v1.0.0"), ("github.com//a", "v1.0.0"), ("github.com/a", "latest"), ("github.com/a", "-x"),
                     ("github.com/a", "v1.0.0@v2"), ("github.com/a b", "v1.0.0")]:
            r = self.run_("p\t%s\t%s\t-\n" % (m, v))
            self.assertEqual(r.returncode, 1, (m, v))
            self.assertIn("not a module path and version", r.stderr)
            self.assertFalse(os.path.exists(self.log) and "mod download" in open(self.log).read(), (m, v))

    def test_versions_of_real_modules(self):
        r = self.run_("p\tgolang.org/x/sys\tv0.0.0-20240513163218-0867130f1c46\t-\np\tgithub.com/docker/docker\tv28.0.0+incompatible\t-\n"
                      "p\tgopkg.in/yaml.v3\tv3.0.1\t-\np\tgithub.com/Masterminds/semver/v3\tv3.4.0\t-\n")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout.count("\tsum.golang.org\n"), 4)

    def test_a_setting_that_skips_the_check_stops(self):
        for k, v in [("GONOSUMDB", "github.com"), ("GOPRIVATE", "*"), ("GOINSECURE", "x"), ("GOFLAGS", "-mod=mod"), ("GOSUMDB", "off")]:
            r = self.run_("p\tgithub.com/a/b\tv1.0.0\t-\n", **{k: v})
            self.assertEqual(r.returncode, 1, k)
            self.assertIn(k, r.stderr)
            self.assertFalse(os.path.exists(self.log), k)

    def test_go_env_that_skips_the_check_stops(self):
        r = self.run_("p\tgithub.com/a/b\tv1.0.0\t-\n", FAKE_ENV=GOOD_ENV.replace('"GOSUMDB": "sum.golang.org"', '"GOSUMDB": "off"'))
        self.assertEqual(r.returncode, 1)
        self.assertIn("not the default check", r.stderr)

    def test_a_cache_that_is_not_empty_stops(self):
        c = os.path.join(self.d, "used")
        os.makedirs(os.path.join(c, "github.com"))
        r = self.run_("p\tgithub.com/a/b\tv1.0.0\t-\n", cache=c)
        self.assertEqual(r.returncode, 1)
        self.assertIn("new, empty folder", r.stderr)

    def test_a_download_error_or_another_module_stops(self):
        for dl in ['{"Path": "github.com/a/b", "Version": "v1.0.0", "Error": "verifying module: checksum mismatch"}',
                   '{"Path": "github.com/x/y", "Version": "v1.0.0", "Sum": "h1:x="}',
                   '{"Path": "github.com/a/b", "Version": "v1.0.0"}', 'not json']:
            r = self.run_("p\tgithub.com/a/b\tv1.0.0\t-\n", cache=tempfile.mkdtemp(dir=self.d), FAKE_DL=dl)
            self.assertEqual(r.returncode, 1, dl)
            self.assertIn("go mod download github.com/a/b@v1.0.0", r.stderr)
            self.assertEqual(r.stdout, "", dl)


class GoModulesTsv(unittest.TestCase):
    def test_where_each_program_took_its_sums(self):
        h = "h1:" + "A" * 43 + "="
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "go-modules.tsv")
            with open(p, "w") as f:
                f.write("docker-compose\tgithub.com/a/b\tv1.0.0\t%s\tprogram\n" % h)
                f.write("docker-buildx\tgithub.com/c/d\tv1.0.0\t%s\tsum.golang.org\n" % h)
            want, origin = sources.go_modules(p)
            self.assertEqual(want, {("github.com/a/b", "v1.0.0", h), ("github.com/c/d", "v1.0.0", h)})
            notes = sources.go_note(origin)
            self.assertTrue(notes[0].startswith("docker-buildx: built from vendor/"), notes)
            self.assertIn("sum.golang.org gives", notes[0])
            self.assertEqual(notes[1], "docker-compose: each module's zip checked against the h1 sum the program carries")

    def test_a_row_without_its_origin_stops(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "go-modules.tsv")
            with open(p, "w") as f:
                f.write("docker-compose\tgithub.com/a/b\tv1.0.0\th1:%s=\n" % ("A" * 43))
            with self.assertRaises(SystemExit):
                sources.go_modules(p)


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
