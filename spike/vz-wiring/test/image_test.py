#!/usr/bin/env python3
"""Unit tests of image.py (IMAGE=1, Issue #24) against test/image-fixture.py's fake debs, mirror
and registry on 127.0.0.1 (real curl). python3 test/image_test.py"""

import gzip
import hashlib
import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
KIT = os.path.dirname(HERE)
sys.path.insert(0, KIT)
spec = importlib.util.spec_from_file_location("fixture", os.path.join(HERE, "image-fixture.py"))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


def load_image(env):
    """image.py with this environment (module-level settings read it)"""
    old = {k: os.environ.get(k) for k in env}
    os.environ.update(env)
    try:
        spec = importlib.util.spec_from_file_location("image_under_test", os.path.join(KIT, "image.py"))
        m = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(m)
        return m
    finally:
        for k, v in old.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v


class Fixture:
    """one fixture dir and its server for the whole run"""
    dir = None
    srv = None
    env = None


def setUpModule():
    Fixture.dir = tempfile.mkdtemp(prefix="image-test-")
    fixture.make(Fixture.dir)
    Fixture.srv = fixture.server(Fixture.dir)
    threading.Thread(target=Fixture.srv.serve_forever, daemon=True).start()
    Fixture.env = fixture.env_for(Fixture.srv.server_address[1])
    for k, v in Fixture.env.items():
        os.environ[k] = v


def tearDownModule():
    Fixture.srv.shutdown()
    shutil.rmtree(Fixture.dir)


def requests():
    with open(os.path.join(Fixture.dir, "requests.log")) as f:
        return f.read().splitlines()


class Lock(unittest.TestCase):
    def make_lock(self, pins=None):
        im = load_image(Fixture.env)
        d = tempfile.mkdtemp(dir=Fixture.dir)
        p = os.path.join(Fixture.dir, "pins.json")
        if pins:
            p = os.path.join(d, "pins.json")
            with open(p, "w") as f:
                json.dump(pins, f)
        out = os.path.join(d, "lock.json")
        args = type("A", (), {"pins": p, "uris": ["builder=" + os.path.join(Fixture.dir, "builder.uris"),
                                                   "zone=" + os.path.join(Fixture.dir, "zone.uris")], "out": out})
        im.cmd_lock(args)
        with open(out) as f:
            return json.load(f), out

    def test_lock_names_every_deb_by_sha256(self):
        lock, _ = self.make_lock()
        self.assertEqual(sorted(lock["sets"]["builder"]), ["base-passwd", "busybox-static", "coreutils"])
        self.assertEqual(sorted(lock["sets"]["zone"]), ["base-passwd", "coreutils", "systemd"])
        self.assertIn(fixture.KERNEL, lock["debs"])
        for name, d in lock["debs"].items():
            with open(os.path.join(Fixture.dir, "www", "debian", d["filename"]), "rb") as f:
                data = f.read()
            self.assertEqual(d["sha256"], hashlib.sha256(data).hexdigest(), name)
            self.assertEqual(d["size"], len(data), name)
        # the epoch in the version went through the %3a of apt's URI
        self.assertEqual(lock["debs"]["busybox-static"]["version"], "1:1.0-1")

    def test_lock_pins_the_arm64_manifest_through_the_index(self):
        lock, _ = self.make_lock()
        gw = lock["gateway"]
        self.assertEqual(gw["ref"], fixture.REF)
        self.assertNotEqual(gw["manifest"], gw["digest"])
        self.assertEqual(len(gw["layers"]), 2)
        self.assertTrue(any("/v2/" in r and "auth=yes" in r for r in requests()))

    def test_lock_refuses_a_release_that_is_not_the_pinned_one(self):
        with open(os.path.join(Fixture.dir, "pins.json")) as f:
            pins = json.load(f)
        pins["release_sha256"] = "0" * 64
        with self.assertRaises(SystemExit) as e:
            self.make_lock(pins)
        self.assertIn("pinned", str(e.exception))


def fixture_lock():
    """a lock made from the fixture (once)"""
    if not getattr(fixture_lock, "path", None):
        lock, path = Lock("test_lock_names_every_deb_by_sha256").make_lock()
        fixture_lock.path = path
    with open(fixture_lock.path) as f:
        return json.load(f), fixture_lock.path


class Fetch(unittest.TestCase):
    def test_fetch_falls_back_to_the_snapshot_and_then_uses_the_cache(self):
        im = load_image(Fixture.env)
        lock, _ = fixture_lock()
        cache = tempfile.mkdtemp(dir=Fixture.dir)
        n, got, _ = im.fetch_all(lock, cache)
        want = sum(d["size"] for d in lock["debs"].values()) + lock["gateway"]["config"]["size"] + \
            sum(l["size"] for l in lock["gateway"]["layers"])
        self.assertEqual(n, len(lock["debs"]) + 3)
        self.assertEqual(got, want)
        # systemd is not on the "deb.debian.org" mirror: it came from the snapshot's redirect
        log = requests()
        self.assertTrue(any(r.startswith("/archive/debian/%s/pool/main/s/systemd/" % fixture.SNAPSHOT) for r in log))
        self.assertTrue(any(r.startswith("/file/") for r in log))
        # a second fetch downloads nothing
        n2, got2, _ = im.fetch_all(lock, cache)
        self.assertEqual((n2, got2), (n, 0))

    def test_a_file_with_the_wrong_bytes_is_refused_and_replaced(self):
        im = load_image(Fixture.env)
        lock, _ = fixture_lock()
        cache = tempfile.mkdtemp(dir=Fixture.dir)
        im.fetch_all(lock, cache)
        p = os.path.join(cache, "debs", os.path.basename(lock["debs"]["coreutils"]["filename"]))
        with open(p, "ab") as f:
            f.write(b"tampered")
        _, got, _ = im.fetch_all(lock, cache)
        self.assertEqual(got, lock["debs"]["coreutils"]["size"])
        self.assertEqual(im.sha256_file(p), lock["debs"]["coreutils"]["sha256"])

    def test_no_mirror_with_the_right_bytes_is_an_error(self):
        im = load_image(Fixture.env)
        lock, _ = fixture_lock()
        lock = json.loads(json.dumps(lock))
        lock["debs"]["coreutils"]["sha256"] = "1" * 64
        cache = tempfile.mkdtemp(dir=Fixture.dir)
        with self.assertRaises(im.FetchError) as e:
            im.fetch_all(lock, cache)
        self.assertIn("no source had the right bytes", str(e.exception))
        self.assertFalse(os.path.exists(os.path.join(cache, "debs", os.path.basename(lock["debs"]["coreutils"]["filename"]))))

    def test_files_of_an_older_lock_are_removed(self):
        im = load_image(Fixture.env)
        lock, _ = fixture_lock()
        cache = tempfile.mkdtemp(dir=Fixture.dir)
        os.makedirs(os.path.join(cache, "debs"))
        old = os.path.join(cache, "debs", "old_1.0_arm64.deb")
        open(old, "w").close()
        im.fetch_all(lock, cache)
        self.assertFalse(os.path.exists(old))

    def test_no_network_names_the_need(self):
        im = load_image({})
        lock, _ = fixture_lock()
        off = {"IMAGE_DEB_MIRRORS": "http://127.0.0.1:9/debian", "IMAGE_REGISTRY": "http://127.0.0.1:9"}
        os.environ.update(off)
        try:
            with self.assertRaises(im.FetchError):
                im.fetch_all(lock, tempfile.mkdtemp(dir=Fixture.dir))
        finally:
            os.environ.update(Fixture.env)


class Cpio(unittest.TestCase):
    def build(self, fill):
        im = load_image(Fixture.env)
        p = os.path.join(tempfile.mkdtemp(dir=Fixture.dir), "t.cpio")
        with open(p, "wb") as f:
            cp = im.Cpio(f)
            fill(im, cp)
            cp.close()
        return im, p, {n: (m, s, t) for n, m, s, t in im.cpio_list(p)}

    def test_parents_first_merged_usr_links_and_modes(self):
        coreutils = [d for (p, _), d in fixture.debs().items() if p == "coreutils"][0]
        path = os.path.join(Fixture.dir, "coreutils.deb")
        with open(path, "wb") as f:
            f.write(coreutils)

        def fill(im, cp):
            cp.add_tar(im.deb_tar(path))
            cp.node("dev/console", stat.S_IFCHR, 5, 1)
        im, p, e = self.build(fill)
        names = [n for n, _, _, _ in im.cpio_list(p)]
        for i, n in enumerate(names):
            parent = os.path.dirname(n)
            if parent:
                self.assertIn(parent, names[:i], "%s before its directory" % n)
        self.assertEqual(e["bin"][2], "usr/bin")
        self.assertIn("usr/bin/true", e)          # ./bin/true went to usr/bin
        self.assertNotIn("bin/true", e)
        self.assertEqual(e["usr/bin/also-true"][1], e["usr/bin/true"][1])   # the hard link is a copy
        self.assertEqual(e["usr/bin/link"][2], "true")
        self.assertEqual(stat.S_IMODE(e["usr/bin/su"][0]), 0o4755)
        self.assertTrue(stat.S_ISCHR(e["dev/console"][0]))
        self.assertEqual(os.path.getsize(p) % 512, 0)

    def test_gnu_cpio_reads_it(self):
        if not shutil.which("cpio"):
            self.skipTest("no cpio here (test/image-in-docker.sh unpacks the builder initrd with it)")

        def fill(im, cp):
            cp.file("etc/hello", b"hi\n", 0o640)
            cp.symlink("etc/link", "hello")
        _, p, _ = self.build(fill)
        out = subprocess.run(["cpio", "-it", "--quiet"], stdin=open(p, "rb"), stdout=subprocess.PIPE).stdout.decode()
        self.assertIn("etc/hello", out.split())


class Kernel(unittest.TestCase):
    def test_formats(self):
        im = load_image({})
        raw = bytearray(4096)
        raw[0x38:0x3C] = b"ARMd"
        self.assertEqual(im.kernel_image(bytes(raw)), bytes(raw))
        self.assertEqual(im.kernel_image(gzip.compress(bytes(raw))), bytes(raw))
        zboot = bytearray(64)
        zboot[0:2] = b"MZ"
        zboot[4:8] = b"zimg"
        zboot[24:28] = b"zstd"
        with self.assertRaisesRegex(ValueError, "zboot.*zstd"):
            im.kernel_image(bytes(zboot))
        with self.assertRaises(ValueError):
            im.kernel_image(b"\0" * 4096)

    def test_module_order_follows_depends_and_softdep(self):
        im = load_image({})
        path = os.path.join(Fixture.dir, "kernel.deb")
        with open(path, "wb") as f:
            f.write(fixture.kernel_deb())
        mods = im.Modules(im.deb_tar(path), fixture.ABI)
        order = mods.closure(["virtio_blk", "ext4"])
        self.assertEqual(order[0], "virtio_blk")
        self.assertEqual(order[-1], "ext4")
        self.assertEqual(set(order), {"virtio_blk", "ext4", "jbd2", "mbcache", "crc16", "crc32c_generic"})
        self.assertNotIn("big", order)
        with self.assertRaisesRegex(ValueError, "no module nosuch"):
            mods.closure(["nosuch"])


class Initrds(unittest.TestCase):
    def test_boot_and_builder_initrds(self):
        im = load_image(Fixture.env)
        lock, _ = fixture_lock()
        cache = tempfile.mkdtemp(dir=Fixture.dir)
        im.fetch_all(lock, cache)
        out = os.path.join(cache, "out")
        os.makedirs(out)
        img, order = im.build_initrds(lock, cache, out)
        self.assertEqual(img[0x38:0x3C], b"ARMd")
        boot = {n: (m, s, t) for n, m, s, t in im.cpio_list(os.path.join(out, "boot.cpio"))}
        self.assertTrue(stat.S_IMODE(boot["init"][0]) & 0o100)
        self.assertIn("sekimore/busybox", boot)
        self.assertIn("sekimore/modules/ext4.ko", boot)
        self.assertNotIn("sekimore/modules/overlay.ko", boot)
        self.assertNotIn("in", boot)
        b = {n: (m, s, t) for n, m, s, t in im.cpio_list(os.path.join(out, "builder.cpio"))}
        self.assertIn("sekimore/modules/overlay.ko", b)
        for n in ("in/build.sh", "in/customize.sh", "in/build.env", "in/kernel.deb", "in/gateway.tar",
                  "in/components/root/usr/lib/sekimore/config.sh", "in/components/root/opt/spike/gw-setup.sh",
                  "etc/passwd", "etc/group", "var/lib/dpkg/status"):
            self.assertIn(n, b)
        self.assertEqual(b["usr/bin/awk"][2], "mawk")
        repo = sorted(n for n in b if n.startswith("in/repo/"))
        self.assertEqual(len(repo), len(lock["sets"]["zone"]))
        # build.env: the snapshot as SOURCE_DATE_EPOCH (2099-01-01)
        with open(os.path.join(out, "builder.cpio"), "rb") as f:
            data = f.read()
        self.assertIn(b"SOURCE_DATE_EPOCH='4070908800'", data)

    def test_gateway_archive_is_docker_load_shaped(self):
        im = load_image(Fixture.env)
        lock, _ = fixture_lock()
        cache = tempfile.mkdtemp(dir=Fixture.dir)
        im.fetch_all(lock, cache)
        p = os.path.join(cache, "gw.tar")
        im.gateway_archive(lock, cache, p)
        with tarfile.open(p) as tf:
            man = json.load(tf.extractfile("manifest.json"))
            self.assertEqual(man[0]["RepoTags"], [fixture.REF])
            for layer in man[0]["Layers"] + [man[0]["Config"]]:
                data = tf.extractfile(layer).read()
                self.assertEqual("blobs/sha256/" + hashlib.sha256(data).hexdigest(), layer)


class Key(unittest.TestCase):
    def test_key_follows_the_lock_and_the_components(self):
        im = load_image({})
        lock, path = fixture_lock()
        k1 = im.cache_key(path)
        self.assertEqual(k1, im.cache_key(path))
        p2 = path + ".2"
        with open(p2, "w") as f:
            json.dump(dict(lock, snapshot="20990102T000000Z"), f)
        self.assertNotEqual(k1, im.cache_key(p2))
        files = im.component_files()
        self.assertIn("components/root/opt/spike/gw-setup.sh", files)
        tmp = os.path.join(Fixture.dir, "comp.sh")
        with open(tmp, "w") as f:
            f.write("changed\n")
        im.component_files = lambda: dict(files, **{"components/root/x": tmp})
        self.assertNotEqual(k1, im.cache_key(path))


class ConfigDisk(unittest.TestCase):
    def test_tar_padded_and_reproducible(self):
        im = load_image({})
        d = tempfile.mkdtemp(dir=Fixture.dir)
        for n, t in (("vm.env", "SEKIMORE_ROLE='app'\n"), ("authorized_keys", "ssh-ed25519 AAAA test\n")):
            with open(os.path.join(d, n), "w") as f:
                f.write(t)
        files = [("vm.env", os.path.join(d, "vm.env")), ("authorized_keys", os.path.join(d, "authorized_keys"))]
        a, b = os.path.join(d, "a.tar"), os.path.join(d, "b.tar")
        im.write_config_disk(a, files)
        time.sleep(1.1)
        im.write_config_disk(b, files)
        with open(a, "rb") as f1, open(b, "rb") as f2:
            da = f1.read()
            self.assertEqual(da, f2.read())
        self.assertEqual(len(da) % (1 << 20), 0)
        with tarfile.open(fileobj=io.BytesIO(da)) as tf:
            self.assertEqual(tf.extractfile("vm.env").read(), b"SEKIMORE_ROLE='app'\n")
            self.assertEqual(tf.getmember("authorized_keys").mode, 0o600)


class Wait(unittest.TestCase):
    def run_wait(self, text, ok, fail="", timeout=1.0):
        d = tempfile.mkdtemp(dir=Fixture.dir)
        serial, t0 = os.path.join(d, "serial.log"), os.path.join(d, "t0")
        with open(serial, "w") as f:
            f.write(text)
        with open(t0, "w") as f:
            f.write("%.3f\n" % (time.time() - 2))
        p = subprocess.run([sys.executable, os.path.join(KIT, "image.py"), "wait", "--file", serial, "--ok", ok,
                            "--fail", fail, "--t0", t0, "--timeout", str(timeout)], stdout=subprocess.PIPE)
        return p.returncode, p.stdout.decode().split()

    def test_found_with_the_guest_number(self):
        rc, out = self.run_wait("\x1b[6nSPIKE gw.ready=3.25\r\n", r"SPIKE gw\.ready=([0-9.]+)")
        self.assertEqual(rc, 0)
        self.assertGreaterEqual(float(out[0]), 2.0)
        self.assertEqual(out[1], "3.25")

    def test_fail_pattern_and_timeout(self):
        self.assertEqual(self.run_wait("SPIKE config.failed x\n", "SPIKE gw.ready=", "config.failed")[0], 1)
        self.assertEqual(self.run_wait("nothing\n", "SPIKE gw.ready=", "", 0.3)[0], 1)


if __name__ == "__main__":
    unittest.main(verbosity=1)
