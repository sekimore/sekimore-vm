#!/usr/bin/env python3
"""Test fixtures for IMAGE=1 (Issue #24): a few small fake debs (a kernel with modules whose
.modinfo is real-shaped, busybox, base-passwd, a package with links), a snapshot.debian.org-shaped
mirror and a registry, served over http on 127.0.0.1.

  image-fixture.py make DIR            DIR/www (the files), DIR/pins.json, DIR/{builder,zone}.uris
  image-fixture.py serve DIR PORTFILE  serve DIR/www until killed; the port goes to PORTFILE

The server, shaped like the real ones (from the responses seen while writing image/lock.sh):
  /archive/debian/<ts>/<path>  302 to /file/<sha1> (snapshot.debian.org), which serves the bytes
  /debian/<path>               the bytes (deb.debian.org); names in DIR/www/missing-from-debian are 404
  /token?scope=...             {"token": ...}; /v2/... needs "Authorization: Bearer <it>", else 401
  /v2/<repo>/manifests/<digest>, /v2/<repo>/blobs/<digest>
Every request is appended to DIR/requests.log.
"""

import gzip
import hashlib
import http.server
import io
import json
import lzma
import os
import socketserver
import sys
import tarfile
import threading

SNAPSHOT = "20990101T000000Z"
ABI = "6.0.0-test-arm64"
KERNEL = "linux-image-" + ABI
REPO = "amakata/sekimore-gw"
REF = "ghcr.io/%s:test" % REPO
TOKEN = "fixture-token"


def tar_bytes(entries, compress=None):
    """entries: [(name, kind, data_or_target, mode)] kind f (file), d (dir), l (symlink), h (hard link)"""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.GNU_FORMAT) as tf:
        for name, kind, data, mode in entries:
            ti = tarfile.TarInfo(name)
            ti.mode = mode
            ti.mtime = 1700000000
            if kind == "d":
                ti.type = tarfile.DIRTYPE
                tf.addfile(ti)
            elif kind == "l":
                ti.type = tarfile.SYMTYPE
                ti.linkname = data
                tf.addfile(ti)
            elif kind == "h":
                ti.type = tarfile.LNKTYPE
                ti.linkname = data
                tf.addfile(ti)
            else:
                ti.size = len(data)
                tf.addfile(ti, io.BytesIO(data))
    raw = buf.getvalue()
    if compress == "xz":
        return lzma.compress(raw)
    if compress == "gz":
        return gzip.compress(raw, mtime=0)
    return raw


def ar(members):
    out = b"!<arch>\n"
    for name, data in members:
        hdr = "%-16s%-12d%-6d%-6d%-8s%-10d`\n" % (name, 0, 0, 0, "100644", len(data))
        out += hdr.encode() + data + (b"\n" if len(data) % 2 else b"")
    return out


def deb(pkg, version, entries, extra_control=""):
    control = "Package: %s\nVersion: %s\nArchitecture: arm64\nMaintainer: test\n%sDescription: fixture\n" % (
        pkg, version, extra_control)
    return ar([("debian-binary", b"2.0\n"),
               ("control.tar.xz", tar_bytes([("./control", "f", control.encode(), 0o644)], "xz")),
               ("data.tar.xz", tar_bytes(entries, "xz"))])


def module(name, depends="", softdep="", aliases=()):
    """a fake .ko: an ELF-looking blob with .modinfo strings (NUL-separated key=value)"""
    info = [b"license=GPL", b"name=" + name.encode(), b"depends=" + depends.encode()]
    if softdep:
        info.append(b"softdep=" + softdep.encode())
    info += [b"alias=" + a.encode() for a in aliases]
    return lzma.compress(b"\x7fELF" + b"\0" * 60 + b"\0".join(info) + b"\0" + b"\0" * 16)


def kernel_deb():
    image = bytearray(4096)
    image[0:2] = b"MZ"
    image[0x38:0x3C] = b"ARMd"
    m = "./usr/lib/modules/%s/kernel/" % ABI
    entries = [("./boot", "d", None, 0o755), ("./boot/vmlinuz-" + ABI, "f", bytes(image), 0o644)]
    for path, name, dep, soft, al in (
            ("drivers/block/virtio_blk.ko.xz", "virtio_blk", "", "", ()),
            ("fs/ext4/ext4.ko.xz", "ext4", "jbd2,mbcache,crc16", "pre: crc32c", ()),
            ("fs/jbd2/jbd2.ko.xz", "jbd2", "", "", ()),
            ("fs/mbcache.ko.xz", "mbcache", "", "", ()),
            ("lib/crc16.ko.xz", "crc16", "", "", ()),
            ("crypto/crc32c_generic.ko.xz", "crc32c_generic", "", "", ("crc32c", "crypto-crc32c")),
            ("fs/overlayfs/overlay.ko.xz", "overlay", "", "", ()),
            ("drivers/gpu/drm/big.ko.xz", "big", "", "", ())):
        entries.append((m + path, "f", module(name, dep, soft, al), 0o644))
    return deb(KERNEL, "6.0.0-1", entries)


def debs():
    """{(package, version): bytes}: the builder's set and the zone VM's set"""
    out = {}
    out[("busybox-static", "1:1.0-1")] = deb("busybox-static", "1:1.0-1", [
        ("./bin", "d", None, 0o755), ("./bin/busybox", "f", b"#!/bin/sh\necho fake busybox\n", 0o755)])
    out[("base-passwd", "3.0")] = deb("base-passwd", "3.0", [
        ("./usr/share/base-passwd/passwd.master", "f", b"root:*:0:0:root:/root:/bin/sh\n", 0o644),
        ("./usr/share/base-passwd/group.master", "f", b"root:*:0:\n", 0o644)], "Essential: yes\n")
    # merged /usr, a hard link and a symlink, a setuid file, a directory with its own owner
    out[("coreutils", "9.0-1")] = deb("coreutils", "9.0-1", [
        ("./bin", "d", None, 0o755), ("./bin/true", "f", b"\x7fELF true", 0o755),
        ("./usr/bin/also-true", "h", "./bin/true", 0o755),
        ("./usr/bin/link", "l", "true", 0o777),
        ("./usr/bin/su", "f", b"\x7fELF su", 0o4755)], "Essential: yes\n")
    out[(KERNEL, "6.0.0-1")] = kernel_deb()
    out[("systemd", "257-1")] = deb("systemd", "257-1", [("./usr/lib/systemd/systemd", "f", b"\x7fELF", 0o755)])
    return out


def pool_name(pkg, version):
    v = version.split(":", 1)[-1]
    return "pool/main/%s/%s/%s_%s_arm64.deb" % (pkg[0], pkg, pkg, v)


def make(d):
    www = os.path.join(d, "www")
    os.makedirs(www, exist_ok=True)
    stanzas = []
    files = {}
    for (pkg, ver), data in sorted(debs().items()):
        fn = pool_name(pkg, ver)
        files[fn] = data
        stanzas.append("Package: %s\nVersion: %s\nArchitecture: arm64\nFilename: %s\nSize: %d\nSHA256: %s\n"
                       % (pkg, ver, fn, len(data), hashlib.sha256(data).hexdigest()))
    pk = lzma.compress("\n".join(stanzas).encode())
    rel = ("Origin: Debian\nCodename: trixie\nSHA256:\n %s %8d main/binary-arm64/Packages.xz\n"
           % (hashlib.sha256(pk).hexdigest(), len(pk))).encode()
    files["dists/trixie/main/binary-arm64/Packages.xz"] = pk
    files["dists/trixie/Release"] = rel
    for fn, data in files.items():
        p = os.path.join(www, "debian", fn)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "wb") as f:
            f.write(data)
    # the registry: an index (arm64 + amd64), the arm64 manifest, its config and two layers
    layers = [tar_bytes([("etc/gw", "f", b"gateway %d\n" % i, 0o644)], "gz") for i in (1, 2)]
    config = json.dumps({"architecture": "arm64", "os": "linux", "rootfs": {"type": "layers", "diff_ids": []}}).encode()
    blobs = {hashlib.sha256(b).hexdigest(): b for b in layers + [config]}
    man = json.dumps({"schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
                      "config": {"mediaType": "application/vnd.oci.image.config.v1+json",
                                 "digest": "sha256:" + hashlib.sha256(config).hexdigest(), "size": len(config)},
                      "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
                                  "digest": "sha256:" + hashlib.sha256(l).hexdigest(), "size": len(l)} for l in layers]}).encode()
    other = b'{"schemaVersion": 2, "other": "amd64"}'
    index = json.dumps({"schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json", "manifests": [
        {"digest": "sha256:" + hashlib.sha256(other).hexdigest(), "size": len(other),
         "platform": {"architecture": "amd64", "os": "linux"}},
        {"digest": "sha256:" + hashlib.sha256(man).hexdigest(), "size": len(man),
         "platform": {"architecture": "arm64", "os": "linux"}}]}).encode()
    for kind, items in (("manifests", [index, man, other]), ("blobs", list(blobs.values()))):
        for b in items:
            p = os.path.join(www, "v2", REPO, kind, "sha256:" + hashlib.sha256(b).hexdigest())
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "wb") as f:
                f.write(b)
    with open(os.path.join(www, "missing-from-debian"), "w") as f:
        f.write(os.path.basename(pool_name("systemd", "257-1")) + "\n")
    pins = {"suite": "trixie", "arch": "arm64", "snapshot": SNAPSHOT, "release_sha256": hashlib.sha256(rel).hexdigest(),
            "kernel": KERNEL, "builder": ["busybox-static", "base-passwd", "coreutils"], "include": ["systemd"],
            "gateway": {"ref": REF, "digest": "sha256:" + hashlib.sha256(index).hexdigest()}}
    with open(os.path.join(d, "pins.json"), "w") as f:
        json.dump(pins, f, indent=1)
    # apt-get --print-uris lines, as image/lock.sh gets them (snapshot URLs, %-escaped)
    for name, pkgs in (("builder", ["busybox-static", "base-passwd", "coreutils"]), ("zone", ["base-passwd", "coreutils", "systemd"])):
        with open(os.path.join(d, name + ".uris"), "w") as f:
            for (pkg, ver), data in sorted(debs().items()):
                if pkg in pkgs:
                    fn = pool_name(pkg, ver)
                    f.write("'http://snapshot.debian.org/archive/debian/%s/%s' %s %d MD5Sum:0\n"
                            % (SNAPSHOT, fn.replace(":", "%3a"), os.path.basename(fn), len(data)))


def server(d):
    www = os.path.join(d, "www")
    logf = os.path.join(d, "requests.log")
    with open(os.path.join(www, "missing-from-debian")) as f:
        missing = set(f.read().split())

    class H(http.server.BaseHTTPRequestHandler):
        def log_message(self, *a):
            pass

        def send(self, code, body=b"", headers=()):
            self.send_response(code)
            for k, v in headers:
                self.send_header(k, v)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def file(self, rel):
            p = os.path.normpath(os.path.join(www, rel))
            if not p.startswith(www + os.sep) or not os.path.isfile(p):
                return None
            with open(p, "rb") as f:
                return f.read()

        def do_GET(self):
            with open(logf, "a") as f:
                f.write("%s auth=%s\n" % (self.path, "yes" if self.headers.get("Authorization") else "no"))
            path = self.path.split("?", 1)[0]
            if path.startswith("/archive/debian/"):
                rest = path.split("/", 4)[4]
                data = self.file("debian/" + rest)
                if data is None:
                    return self.send(404)
                return self.send(302, headers=[("Location", "/file/" + hashlib.sha1(data).hexdigest())])
            if path.startswith("/file/"):
                for root, _, fs in os.walk(os.path.join(www, "debian")):
                    for n in fs:
                        with open(os.path.join(root, n), "rb") as f:
                            data = f.read()
                        if hashlib.sha1(data).hexdigest() == path[6:]:
                            return self.send(200, data)
                return self.send(404)
            if path.startswith("/debian/"):
                if os.path.basename(path) in missing:
                    return self.send(404)
                data = self.file(path[1:])
                return self.send(200, data) if data is not None else self.send(404)
            if path == "/token":
                return self.send(200, json.dumps({"token": TOKEN}).encode())
            if path.startswith("/v2/"):
                if self.headers.get("Authorization") != "Bearer " + TOKEN:
                    return self.send(401, b'{"errors":[{"code":"UNAUTHORIZED"}]}')
                data = self.file(path[1:])
                return self.send(200, data) if data is not None else self.send(404)
            self.send(404)

    class S(socketserver.ThreadingMixIn, http.server.HTTPServer):
        daemon_threads = True

    return S(("127.0.0.1", 0), H)


def env_for(port):
    """the environment that points image.py at this server"""
    base = "http://127.0.0.1:%d" % port
    return {"IMAGE_SNAPSHOT_URL": base + "/archive/debian",
            "IMAGE_DEB_MIRRORS": "%s/debian %s/archive/debian/{snapshot}" % (base, base),
            "IMAGE_REGISTRY": base}


if __name__ == "__main__":
    if sys.argv[1] == "make":
        make(sys.argv[2])
    elif sys.argv[1] == "serve":
        srv = server(sys.argv[2])
        with open(sys.argv[3] + ".tmp", "w") as f:
            f.write("%d\n" % srv.server_address[1])
        os.rename(sys.argv[3] + ".tmp", sys.argv[3])
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        threading.Event().wait()
