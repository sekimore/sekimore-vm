#!/usr/bin/env python3
"""The tuned VM image (Issue #24): assembled once on this computer from pinned upstream parts,
cached, then booted in seconds. Runs on macOS's python3 (3.9), standard library only; downloads
go through curl (the system python's urllib has no CA certificates on some Macs).

  image.py lock --pins P --uris SET=FILE ... --out L   dev time: check apt's answer against the
                                                       pinned snapshot, write the lock (image/lock.sh)
  image.py setup --lock L --cache C --vfkit V          fetch, check, assemble, cache; prints ROW lines
  image.py setup --lock L --cache C --builder K:P      the same on Linux: K cloud-hypervisor or qemu
  image.py key --lock L                                the cache key of this lock and our components
  image.py config-disk --out F NAME=PATH ...           a per-VM config disk (a tar)
  image.py wait --file F --ok RE [--fail RE] --t0 F --timeout S [--pid P]
  image.py agent --sock S REQUEST                      one request to the guest agent (vsock 1024)
  image.py cpio-ls FILE                                list a newc archive (tests)

Trust: the lock names every input by sha256. Debian's packages were checked at lock time against
the pinned snapshot's Release (sha256 in image/pins.json) and its Packages index; the gateway's
config and layers against the pinned manifest digest. The URLs are only where to look: any
mirror that has the bytes will do, and nothing is used before its hash matches.

Cache (C): debs/ and gateway/ (inputs, by name and digest), <key>/ (one assembled image set:
Image, boot.cpio, gw.raw, app.raw, manifest.json). The key is the sha256 of the lock and of our
own components, so a new lock or a changed component makes a new image and the old one is
removed once the new one is built. With <key>/done present, setup needs no network.
"""

import argparse
import calendar
import concurrent.futures
import gzip
import hashlib
import io
import json
import lzma
import os
import re
import shutil
import socket
import stat
import subprocess
import sys
import tarfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
IMG = os.path.join(HERE, "image")
GUEST = os.path.join(HERE, "guest")
# bump when the assembly changes in a way the hashed files do not show
FORMAT = 1
# Debian's archive: the pool on deb.debian.org first (fast; old versions leave it after a point
# release), then the snapshot the lock was made from (keeps every version; slow, redirects)
SNAPSHOT_URL = os.environ.get("IMAGE_SNAPSHOT_URL", "https://snapshot.debian.org/archive/debian")
DEFAULT_MIRRORS = ["https://deb.debian.org/debian", SNAPSHOT_URL + "/{snapshot}"]
# the modules the initrds load: the root disk (virtio_blk, ext4) and, in the builder, overlay
# for docker's store. ext4 wants crc32c through a softdep, resolved by alias.
BOOT_MODULES = ["virtio_blk", "ext4"]
BUILDER_MODULES = BOOT_MODULES + ["overlay"]
# built in on arm64 (nothing to load), modules on amd64: loaded first when the kernel has them as
# modules (the PCI transport and the console on hvc0; Issue #39)
BOOT_MODULES_IF_MODULE = ["virtio_pci", "virtio_console"]



def row(step, status, detail):
    """one line of the summary table, read by image.sh"""
    sys.stdout.write("ROW %s %s %s\n" % (step, status, detail))
    sys.stdout.flush()


def log(msg):
    sys.stderr.write("%s image.py: %s\n" % (time.strftime("%H:%M:%S"), msg))
    sys.stderr.flush()


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def mib(n):
    return "%.1f MB" % (n / 1e6)


# ---- downloads -----------------------------------------------------------------------------

class FetchError(Exception):
    pass


def curl(url, out, headers=()):
    """url -> out (a temporary name first). Redirects followed (snapshot.debian.org answers 302)."""
    argv = [os.environ.get("CURL", "curl"), "-fsSL", "--retry", "3", "--connect-timeout", "20", "-o", out + ".part"]
    for h in headers:
        argv += ["-H", h]
    argv.append(url)
    p = subprocess.run(argv, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    if p.returncode != 0:
        try:
            os.unlink(out + ".part")
        except OSError:
            pass
        raise FetchError("%s: curl exit %d %s" % (url, p.returncode, p.stderr.decode(errors="replace").strip()[-200:]))
    os.replace(out + ".part", out)


def fetch_checked(urls, dest, sha256, size=None, headers=()):
    """dest with that sha256: kept when already there, else the first url whose bytes match.
    Returns the bytes downloaded (0 when cached)."""
    if os.path.exists(dest) and sha256_file(dest) == sha256:
        return 0
    errors = []
    for url in urls:
        tmp = dest + ".dl"
        try:
            curl(url, tmp, headers)
        except FetchError as e:
            errors.append(str(e))
            continue
        got = sha256_file(tmp)
        n = os.path.getsize(tmp)
        if got != sha256 or (size is not None and n != size):
            os.unlink(tmp)
            errors.append("%s: sha256 %s size %d, want %s size %s" % (url, got, n, sha256, size))
            continue
        os.replace(tmp, dest)
        return n
    raise FetchError("%s: no source had the right bytes: %s" % (os.path.basename(dest), "; ".join(errors)))


def mirrors(lock):
    env = os.environ.get("IMAGE_DEB_MIRRORS")
    ms = env.split() if env else DEFAULT_MIRRORS
    return [m.format(snapshot=lock["snapshot"]).rstrip("/") for m in ms]


def registry_base(ref):
    host = ref.split("/", 1)[0]
    return os.environ.get("IMAGE_REGISTRY", "https://" + host).rstrip("/"), host, ref.split("/", 1)[1].rsplit(":", 1)[0]


def registry_token(base, host, repo, tmpdir):
    """an anonymous pull token (ghcr.io and Docker Hub style); None when the registry needs none"""
    out = os.path.join(tmpdir, "token.json")
    try:
        curl("%s/token?scope=repository:%s:pull&service=%s" % (base, repo, host), out)
    except FetchError:
        return None
    with open(out) as f:
        t = json.load(f)
    os.unlink(out)
    return t.get("token") or t.get("access_token")


# ---- deb and tar ---------------------------------------------------------------------------

def ar_members(data):
    """the members of a deb (an ar archive): {name: bytes}"""
    if data[:8] != b"!<arch>\n":
        raise ValueError("not an ar archive")
    out = {}
    i = 8
    while i + 60 <= len(data):
        hdr = data[i:i + 60]
        name = hdr[:16].decode().strip().rstrip("/")
        size = int(hdr[48:58].decode().strip())
        out[name] = data[i + 60:i + 60 + size]
        i += 60 + size + (size & 1)
    return out


def deb_tar(path, which="data"):
    """the deb's data.tar (or control.tar), opened from memory so hard links can be read back"""
    with open(path, "rb") as f:
        members = ar_members(f.read())
    for name, blob in members.items():
        if not name.startswith(which + ".tar"):
            continue
        if name.endswith(".xz"):
            blob = lzma.decompress(blob)
        elif name.endswith(".gz"):
            blob = gzip.decompress(blob)
        elif name.endswith(".zst"):
            raise ValueError("%s: %s is zstd, which python's standard library cannot read" % (path, name))
        return tarfile.open(fileobj=io.BytesIO(blob), mode="r:")
    raise ValueError("%s: no %s.tar" % (path, which))


def deb_control(path):
    tf = deb_tar(path, "control")
    for m in tf.getmembers():
        if m.name.lstrip("./") == "control":
            return parse_stanza(tf.extractfile(m).read().decode())
    raise ValueError("%s: no control file" % path)


def parse_stanza(text):
    out = {}
    key = None
    for line in text.splitlines():
        if not line.strip():
            continue
        if line[0] in " \t" and key:
            out[key] += "\n" + line
            continue
        key, _, val = line.partition(":")
        out[key] = val.strip()
    return out


def parse_packages(text):
    """a Packages index -> {(package, version): stanza}"""
    out = {}
    for chunk in re.split(r"\n\s*\n", text):
        if chunk.strip():
            st = parse_stanza(chunk)
            out[(st["Package"], st["Version"])] = st
    return out


# ---- cpio (newc), the initrd format -----------------------------------------------------------

class Cpio:
    """A newc archive the kernel unpacks as the initramfs. Every directory is written before what
    is in it (the kernel does not create parents); the first entry for a path wins. /bin, /sbin
    and /lib are links into /usr (Debian's merged /usr), and paths under them are written there."""

    MERGED = {"bin": "usr/bin", "sbin": "usr/sbin", "lib": "usr/lib", "lib64": "usr/lib64"}

    def __init__(self, f):
        self.f = f
        self.ino = 1
        self.seen = set()
        for d in ("usr", "usr/bin", "usr/sbin", "usr/lib", "usr/lib64"):
            self.dir(d)
        for link, target in self.MERGED.items():
            self.symlink(link, target)

    def norm(self, name):
        name = name.lstrip("./").rstrip("/") if name not in (".", "./") else ""
        head, _, rest = name.partition("/")
        if head in self.MERGED and rest:
            name = self.MERGED[head] + "/" + rest
        return name

    def _entry(self, name, mode, data=b"", uid=0, gid=0, mtime=0, rdev=(0, 0)):
        nb = name.encode() + b"\0"
        hdr = "070701" + "".join("%08x" % v for v in (
            self.ino, mode, uid, gid, 1, mtime, len(data), 0, 0, rdev[0], rdev[1], len(nb), 0))
        self.ino += 1
        self.f.write(hdr.encode() + nb)
        self.f.write(b"\0" * ((4 - (110 + len(nb)) % 4) % 4))
        self.f.write(data)
        self.f.write(b"\0" * ((4 - len(data) % 4) % 4))

    def _parents(self, name):
        parts = name.split("/")[:-1]
        for i in range(1, len(parts) + 1):
            p = "/".join(parts[:i])
            if p not in self.seen:
                self.dir(p)

    def _claim(self, name):
        if not name or name in self.seen:
            return False
        self._parents(name)
        self.seen.add(name)
        return True

    def dir(self, name, mode=0o755, uid=0, gid=0):
        name = self.norm(name)
        if self._claim(name):
            self._entry(name, stat.S_IFDIR | mode, uid=uid, gid=gid)

    def file(self, name, data, mode=0o644, uid=0, gid=0, mtime=0):
        name = self.norm(name)
        if self._claim(name):
            self._entry(name, stat.S_IFREG | mode, data, uid, gid, mtime)

    def symlink(self, name, target):
        name = self.norm(name)
        if self._claim(name):
            self._entry(name, stat.S_IFLNK | 0o777, target.encode())

    def node(self, name, kind, major, minor, mode=0o600):
        name = self.norm(name)
        if self._claim(name):
            self._entry(name, kind | mode, rdev=(major, minor))

    def add_tar(self, tf, skip=None):
        """every member of a tarfile; hard links become copies"""
        for m in tf.getmembers():
            if skip and skip(m.name):
                continue
            if m.isdir():
                self.dir(m.name, m.mode & 0o7777, m.uid, m.gid)
            elif m.issym():
                self.symlink(m.name, m.linkname)
            elif m.islnk():
                src = tf.getmember(m.linkname if m.linkname.startswith("./") else "./" + m.linkname.lstrip("/"))
                self.file(m.name, tf.extractfile(src).read(), src.mode & 0o7777, src.uid, src.gid, src.mtime)
            elif m.isfile():
                self.file(m.name, tf.extractfile(m).read(), m.mode & 0o7777, m.uid, m.gid, m.mtime)
            elif m.ischr() or m.isblk():
                self.node(m.name, stat.S_IFCHR if m.ischr() else stat.S_IFBLK, m.devmajor, m.devminor, m.mode & 0o7777)

    def add_tree(self, src, dest):
        """a directory of ours (components), as root, modes kept"""
        for root, dirs, files in os.walk(src):
            dirs.sort()
            rel = os.path.relpath(root, src)
            base = dest if rel == "." else dest + "/" + rel
            self.dir(base)
            for name in sorted(files):
                p = os.path.join(root, name)
                with open(p, "rb") as f:
                    self.file(base + "/" + name, f.read(), os.stat(p).st_mode & 0o777)

    def close(self):
        self._entry("TRAILER!!!", 0)
        pad = self.f.tell() % 512
        if pad:
            self.f.write(b"\0" * (512 - pad))


def cpio_list(path):
    """[(name, mode, size, target_or_None)] of a newc archive"""
    out = []
    with open(path, "rb") as f:
        data = f.read()
    i = 0
    while True:
        hdr = data[i:i + 110]
        if hdr[:6] != b"070701":
            raise ValueError("bad magic at %d" % i)
        v = [int(hdr[6 + 8 * k:14 + 8 * k], 16) for k in range(13)]
        mode, size, nsz = v[1], v[6], v[11]
        name = data[i + 110:i + 110 + nsz - 1].decode()
        i += 110 + nsz
        i += (4 - i % 4) % 4
        body = data[i:i + size]
        i += size
        i += (4 - i % 4) % 4
        if name == "TRAILER!!!":
            return out
        out.append((name, mode, size, body.decode() if stat.S_ISLNK(mode) else None))


# ---- kernel ---------------------------------------------------------------------------------

def kernel_image(data, arch="arm64"):
    """vz wants an uncompressed arm64 Image ("ARMd" at 0x38). Debian's vmlinuz is one already;
    a gzip one is unpacked; an EFI zboot one is refused. amd64 (Linux hosts, Issue #39): Debian's
    bzImage as it is (cloud-hypervisor and QEMU boot it directly)."""
    if arch == "amd64":
        if data[0x202:0x206] == b"HdrS":
            return data
        raise ValueError("not an x86 bzImage")
    if data[:2] == b"\x1f\x8b":
        data = gzip.decompress(data)
    if data[0x38:0x3C] == b"ARMd":
        return data
    if data[:2] == b"MZ" and data[4:8] == b"zimg":
        raise ValueError("EFI zboot kernel (compressed with %s): not supported" % data[24:32].rstrip(b"\0").decode())
    raise ValueError("not an arm64 Image")


def modinfo(ko):
    """{key: [values]} from a module's .modinfo strings (NUL-separated key=value)"""
    out = {}
    for m in re.finditer(rb"(?:^|\0)(name|depends|softdep|alias)=([^\0]*)", ko):
        out.setdefault(m.group(1).decode(), []).append(m.group(2).decode())
    return out


class Modules:
    """the kernel deb's modules by name, loaded (and xz-decompressed) on demand"""

    def __init__(self, kernel_tf, abi):
        self.tf = kernel_tf
        self.prefix = "./usr/lib/modules/%s/" % abi
        self.path = {}
        for m in kernel_tf.getmembers():
            if m.name.startswith(self.prefix) and m.name.endswith((".ko", ".ko.xz")):
                n = os.path.basename(m.name).split(".ko")[0].replace("-", "_")
                self.path[n] = m.name
        self.cache = {}

    def data(self, name):
        if name not in self.cache:
            raw = self.tf.extractfile(self.path[name]).read()
            self.cache[name] = lzma.decompress(raw) if self.path[name].endswith(".xz") else raw
        return self.cache[name]

    def by_alias(self, alias):
        if alias.replace("-", "_") in self.path:
            return alias.replace("-", "_")
        # crypto aliases (crc32c -> crc32c_generic): only crypto modules are searched
        for n, p in sorted(self.path.items()):
            if "/crypto/" in p and alias in modinfo(self.data(n)).get("alias", []):
                return n
        return None

    def closure(self, wanted):
        """the modules to load, each after what it depends on (softdep pre: too)"""
        order, seen = [], set()

        def visit(n, stack):
            if n in seen:
                return
            if n in stack:
                raise ValueError("module dependency loop at %s" % n)
            if n not in self.path:
                raise ValueError("no module %s in the kernel package" % n)
            info = modinfo(self.data(n))
            deps = [d for v in info.get("depends", []) for d in v.split(",") if d]
            for sd in info.get("softdep", []):
                m = re.search(r"pre:\s*([^:]*?)(?:\s+post:|$)", sd)
                for a in (m.group(1).split() if m else []):
                    r = self.by_alias(a)
                    if r:
                        deps.append(r)
            for d in deps:
                visit(d.replace("-", "_"), stack | {n})
            seen.add(n)
            order.append(n)

        for w in wanted:
            visit(w, frozenset())
        return order


# ---- lock (dev time) --------------------------------------------------------------------------

def cmd_lock(args):
    with open(args.pins) as f:
        pins = json.load(f)
    ts, suite, arch = pins["snapshot"], pins["suite"], pins["arch"]
    base = "%s/%s/dists/%s/" % (SNAPSHOT_URL, ts, suite)
    tmp = args.out + ".tmp.d"
    os.makedirs(tmp, exist_ok=True)
    rel = os.path.join(tmp, "Release")
    curl(base + "Release", rel)
    got = sha256_file(rel)
    if got != pins["release_sha256"]:
        sys.exit("Release of %s is %s, pinned %s" % (ts, got, pins["release_sha256"]))
    with open(rel) as f:
        release = f.read()
    want = re.search(r"^ ([0-9a-f]{64})\s+(\d+) main/binary-%s/Packages.xz$" % arch, release.split("SHA256:", 1)[1], re.M)
    pk = os.path.join(tmp, "Packages.xz")
    fetch_checked([base + "main/binary-%s/Packages.xz" % arch], pk, want.group(1), int(want.group(2)))
    with open(pk, "rb") as f:
        index = parse_packages(lzma.decompress(f.read()).decode())
    by_file = {st["Filename"]: st for st in index.values()}
    sets, debs = {}, {}
    for spec in args.uris:
        name, _, path = spec.partition("=")
        sets[name] = []
        with open(path) as f:
            for line in f:
                if not line.strip():
                    continue
                url = line.split()[0].strip("'")
                fn = "pool/" + url.split("/pool/", 1)[1].replace("%2b", "+").replace("%3a", ":").replace("%7e", "~")
                st = by_file.get(fn)
                if st is None:
                    sys.exit("%s is not in the snapshot's index" % fn)
                sets[name].append(st["Package"])
                debs[st["Package"]] = {"version": st["Version"], "filename": fn, "size": int(st["Size"]),
                                       "sha256": st["SHA256"]}
    kpkg = pins["kernel"]
    kst = [st for (p, _), st in index.items() if p == kpkg]
    if len(kst) != 1:
        sys.exit("kernel %s: %d versions in the index" % (kpkg, len(kst)))
    debs[kpkg] = {"version": kst[0]["Version"], "filename": kst[0]["Filename"], "size": int(kst[0]["Size"]),
                  "sha256": kst[0]["SHA256"]}
    gw = lock_gateway(pins["gateway"], tmp, arch)
    lock = {"comment": "generated by image/lock.sh from image/pins.json; do not edit",
            "suite": suite, "arch": arch, "snapshot": ts, "release_sha256": pins["release_sha256"],
            "packages_xz_sha256": want.group(1), "kernel": kpkg, "sets": {k: sorted(v) for k, v in sets.items()},
            "include": pins["include"], "debs": dict(sorted(debs.items())), "gateway": gw}
    with open(args.out, "w") as f:
        json.dump(lock, f, indent=1, sort_keys=False)
        f.write("\n")
    shutil.rmtree(tmp)
    print("wrote %s: %d packages, %s" % (args.out, len(debs),
                                        mib(sum(d["size"] for d in debs.values()) + sum(l["size"] for l in gw["layers"]))))


MANIFEST_TYPES = ", ".join([
    "application/vnd.oci.image.index.v1+json", "application/vnd.docker.distribution.manifest.list.v2+json",
    "application/vnd.oci.image.manifest.v1+json", "application/vnd.docker.distribution.manifest.v2+json"])


def lock_gateway(pin, tmp, arch="arm64"):
    """the pinned index digest -> the manifest for arch -> its config and layers, each checked"""
    base, host, repo = registry_base(pin["ref"])
    tok = registry_token(base, host, repo, tmp)
    hdr = ["Accept: " + MANIFEST_TYPES] + (["Authorization: Bearer " + tok] if tok else [])
    p = os.path.join(tmp, "index.json")
    fetch_checked(["%s/v2/%s/manifests/%s" % (base, repo, pin["digest"])], p, pin["digest"].split(":", 1)[1], headers=hdr)
    with open(p) as f:
        idx = json.load(f)
    man_digest = pin["digest"]
    if "manifests" in idx:
        arm = [m for m in idx["manifests"] if m.get("platform", {}).get("architecture") == arch
               and m.get("platform", {}).get("os") == "linux"]
        if len(arm) != 1:
            sys.exit("%s: %d linux/%s manifests" % (pin["ref"], len(arm), arch))
        man_digest = arm[0]["digest"]
        fetch_checked(["%s/v2/%s/manifests/%s" % (base, repo, man_digest)], p, man_digest.split(":", 1)[1], headers=hdr)
        with open(p) as f:
            man = json.load(f)
    else:
        man = idx
    return {"ref": pin["ref"], "digest": pin["digest"], "manifest": man_digest,
            "config": {"digest": man["config"]["digest"], "size": man["config"]["size"]},
            "layers": [{"digest": l["digest"], "size": l["size"], "mediaType": l["mediaType"]} for l in man["layers"]]}


# ---- setup ----------------------------------------------------------------------------------

def component_files():
    """our own files that go into the image: {path in the image or builder: host path}"""
    out = {}
    root = os.path.join(GUEST, "image", "root")
    for d, _, files in os.walk(root):
        for n in files:
            p = os.path.join(d, n)
            out["components/root/" + os.path.relpath(p, root)] = p
    # the gateway's start script and its helpers, as the cloud-init runs use them
    for n in ("common.sh", "gw-setup.sh", "net-download.sh"):
        out["components/root/opt/spike/" + n] = os.path.join(GUEST, n)
    out["image.py"] = os.path.abspath(__file__)
    out["build.sh"] = os.path.join(IMG, "build.sh")
    out["customize.sh"] = os.path.join(IMG, "customize.sh")
    out["init"] = os.path.join(IMG, "init")
    return dict(sorted(out.items()))


def cache_key(lock_path):
    h = hashlib.sha256()
    h.update(b"format %d\n" % FORMAT)
    # the root filesystems' sizes are made into the image
    h.update(("%s %s\n" % (os.environ.get("IMAGE_GW_ROOT_MB", "4096"), os.environ.get("IMAGE_APP_ROOT_MB", "2048"))).encode())
    with open(lock_path, "rb") as f:
        h.update(hashlib.sha256(f.read()).digest())
    for name, p in component_files().items():
        with open(p, "rb") as f:
            h.update(name.encode() + b"\0" + hashlib.sha256(f.read()).digest())
    return h.hexdigest()[:16]


def fetch_all(lock, cache):
    """every deb and gateway blob of the lock into the cache, checked. -> (files, bytes, seconds)"""
    t = time.time()
    debs_dir = os.path.join(cache, "debs")
    gw_dir = os.path.join(cache, "gateway")
    os.makedirs(debs_dir, exist_ok=True)
    os.makedirs(gw_dir, exist_ok=True)
    jobs = []
    ms = mirrors(lock)
    for name, d in lock["debs"].items():
        dest = os.path.join(debs_dir, os.path.basename(d["filename"]))
        jobs.append(([m + "/" + d["filename"] for m in ms], dest, d["sha256"], d["size"], ()))
    gw = lock["gateway"]
    base, host, repo = registry_base(gw["ref"])
    blobs = [gw["config"]] + gw["layers"]
    if not all(os.path.exists(os.path.join(gw_dir, b["digest"].split(":", 1)[1])) for b in blobs):
        tok = registry_token(base, host, repo, gw_dir)
        hdr = ("Authorization: Bearer " + tok,) if tok else ()
    else:
        hdr = ()
    for b in blobs:
        hexd = b["digest"].split(":", 1)[1]
        jobs.append((["%s/v2/%s/blobs/%s" % (base, repo, b["digest"])], os.path.join(gw_dir, hexd), hexd, b["size"], hdr))
    total = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=int(os.environ.get("IMAGE_FETCH_JOBS", "8"))) as ex:
        futs = [ex.submit(fetch_checked, *j) for j in jobs]
        errs = []
        for fu in futs:
            try:
                total += fu.result()
            except FetchError as e:
                errs.append(str(e))
    if errs:
        raise FetchError("%d of %d files: %s" % (len(errs), len(jobs), errs[0]))
    # what the cache holds but this lock does not name: an older pinned set
    keep = {os.path.basename(d["filename"]) for d in lock["debs"].values()}
    for n in os.listdir(debs_dir):
        if n not in keep:
            os.unlink(os.path.join(debs_dir, n))
    keepb = {b["digest"].split(":", 1)[1] for b in blobs}
    for n in os.listdir(gw_dir):
        if n not in keepb:
            os.unlink(os.path.join(gw_dir, n))
    return len(jobs), total, time.time() - t


def gateway_archive(lock, cache, out):
    """the gateway image as a docker-archive tar (manifest.json + blobs) that docker load reads"""
    gw = lock["gateway"]
    gw_dir = os.path.join(cache, "gateway")
    cfg = gw["config"]["digest"].split(":", 1)[1]
    layers = [l["digest"].split(":", 1)[1] for l in gw["layers"]]
    manifest = [{"Config": "blobs/sha256/" + cfg, "RepoTags": [gw["ref"]],
                 "Layers": ["blobs/sha256/" + l for l in layers]}]
    with tarfile.open(out, "w", format=tarfile.USTAR_FORMAT) as tf:
        def add(name, data=None, path=None):
            ti = tarfile.TarInfo(name)
            ti.mtime = 0
            ti.mode = 0o644
            if path:
                ti.size = os.path.getsize(path)
                with open(path, "rb") as f:
                    tf.addfile(ti, f)
            else:
                ti.size = len(data)
                tf.addfile(ti, io.BytesIO(data))
        add("manifest.json", json.dumps(manifest).encode())
        for h in [cfg] + layers:
            add("blobs/sha256/" + h, path=os.path.join(gw_dir, h))


def deb_path(lock, cache, pkg):
    return os.path.join(cache, "debs", os.path.basename(lock["debs"][pkg]["filename"]))


def add_modules(cp, mods, names):
    order = mods.closure(names)
    for n in order:
        cp.file("sekimore/modules/%s.ko" % n, mods.data(n), 0o644)
    cp.file("sekimore/modules.order", ("\n".join(order) + "\n").encode())
    return order


def busybox(lock, cache):
    tf = deb_tar(deb_path(lock, cache, "busybox-static"))
    for m in tf.getmembers():
        if m.name in ("./bin/busybox", "./usr/bin/busybox"):
            return tf.extractfile(m).read()
    raise ValueError("busybox-static has no busybox")


def base_cpio(cp, lock, cache, mods, modules):
    with open(os.path.join(IMG, "init"), "rb") as f:
        cp.file("init", f.read(), 0o755)
    cp.file("sekimore/busybox", busybox(lock, cache), 0o755)
    for d in ("dev", "proc", "sys", "run", "tmp", "newroot"):
        cp.dir(d)
    # the kernel opens /dev/console for init's stdio before anything is mounted
    cp.node("dev/console", stat.S_IFCHR, 5, 1)
    cp.node("dev/null", stat.S_IFCHR, 1, 3, 0o666)
    return add_modules(cp, mods, modules)


def build_initrds(lock, cache, out_dir):
    kpkg = lock["kernel"]
    abi = kpkg[len("linux-image-"):]
    ktf = deb_tar(deb_path(lock, cache, kpkg))
    arch = lock.get("arch", "arm64")
    img = kernel_image(ktf.extractfile("./boot/vmlinuz-" + abi).read(), arch)
    with open(os.path.join(out_dir, "Image"), "wb") as f:
        f.write(img)
    mods = Modules(ktf, abi)
    with open(os.path.join(out_dir, "boot.cpio"), "wb") as f:
        cp = Cpio(f)
        first = [m for m in BOOT_MODULES_IF_MODULE if m in mods.path]
        boot_order = base_cpio(cp, lock, cache, mods, first + BOOT_MODULES)
        cp.close()
    # the builder: Debian's userland unpacked (no maintainer scripts run), the inputs under /in
    with open(os.path.join(out_dir, "builder.cpio"), "wb") as f:
        cp = Cpio(f)
        base_cpio(cp, lock, cache, mods, first + BUILDER_MODULES)
        builder_userland(cp, lock, cache)
        cp.dir("in")
        for pkg in lock["sets"]["zone"]:
            with open(deb_path(lock, cache, pkg), "rb") as d:
                cp.file("in/repo/" + os.path.basename(lock["debs"][pkg]["filename"]), d.read())
        with open(deb_path(lock, cache, kpkg), "rb") as d:
            cp.file("in/kernel.deb", d.read())
        ga = os.path.join(out_dir, "gateway.tar")
        gateway_archive(lock, cache, ga)
        with open(ga, "rb") as d:
            cp.file("in/gateway.tar", d.read())
        os.unlink(ga)
        for name, p in component_files().items():
            with open(p, "rb") as d:
                cp.file("in/" + name, d.read(), os.stat(p).st_mode & 0o777)
        cp.file("in/build.env", build_env(lock, abi).encode())
        cp.close()
    return img, boot_order


def builder_userland(cp, lock, cache):
    for pkg in lock["sets"]["builder"]:
        cp.add_tar(deb_tar(deb_path(lock, cache, pkg)))
    # what maintainer scripts would have made: users and groups, awk, sh, an empty dpkg database
    bp = deb_tar(deb_path(lock, cache, "base-passwd"))
    for src, dst in (("passwd.master", "etc/passwd"), ("group.master", "etc/group")):
        cp.file(dst, bp.extractfile("./usr/share/base-passwd/" + src).read())
    cp.symlink("usr/bin/awk", "mawk")
    cp.symlink("usr/bin/sh", "dash")
    cp.file("var/lib/dpkg/status", b"")
    cp.file("var/lib/dpkg/available", b"")
    cp.dir("var/lib/dpkg/info")
    cp.dir("var/lib/dpkg/updates")
    cp.file("etc/machine-id", b"")


def shq(v):
    return "'" + str(v).replace("'", "'\\''") + "'"


def build_env(lock, abi):
    # every timestamp the build writes is the snapshot's (reproducible-builds' SOURCE_DATE_EPOCH)
    epoch = calendar.timegm(time.strptime(lock["snapshot"], "%Y%m%dT%H%M%SZ"))
    pairs = [("SUITE", lock["suite"]), ("ARCH", lock.get("arch", "arm64")), ("KERNEL_ABI", abi), ("GW_REF", lock["gateway"]["ref"]),
             ("ZONE_INCLUDE", ",".join(lock["include"])), ("SOURCE_DATE_EPOCH", epoch),
             ("GW_ROOT_MB", os.environ.get("IMAGE_GW_ROOT_MB", "4096")),
             ("APP_ROOT_MB", os.environ.get("IMAGE_APP_ROOT_MB", "2048"))]
    return "".join("%s=%s\n" % (k, shq(v)) for k, v in pairs)


def builder_argv(builder, out_dir, cpus, mem, serial):
    """the builder VM's command line. builder: a vfkit path (the Mac), or on Linux
    "cloud-hypervisor:<path>" or "qemu:<path>" (spike/linux-host, Issue #39; QEMU uses KVM when
    /dev/kvm is usable, else TCG)"""
    kernel, initrd = os.path.join(out_dir, "Image"), os.path.join(out_dir, "builder.cpio")
    cmdline = "console=hvc0 quiet sekimore.build=1"
    outs = [(os.path.join(out_dir, n + ".raw"), "sekimore-out-" + n) for n in ("gw", "app")]
    kind, _, path = builder.partition(":")
    if kind == "cloud-hypervisor" and path:
        return [path, "--cpus", "boot=%d" % cpus, "--memory", "size=%dM" % mem, "--kernel", kernel,
                "--initramfs", initrd, "--cmdline", cmdline,
                "--disk"] + ["path=%s,serial=%s,image_type=raw" % o for o in outs] + \
            ["--console", "file=" + serial, "--serial", "off", "--rng", "src=/dev/urandom"]
    if kind == "qemu" and path:
        kvm = os.access("/dev/kvm", os.R_OK | os.W_OK)
        argv = [path, "-M", "virt" if "aarch64" in path else "q35", "-accel", "kvm" if kvm else "tcg,thread=multi",
                "-cpu", "host" if kvm else "max", "-smp", str(cpus), "-m", "%dM" % mem, "-nodefaults",
                "-display", "none", "-monitor", "none", "-serial", "null", "-nic", "none",
                "-kernel", kernel, "-initrd", initrd, "-append", cmdline,
                "-device", "virtio-serial-pci", "-chardev", "file,id=c0,path=" + serial,
                "-device", "virtconsole,chardev=c0", "-device", "virtio-rng-pci"]
        for i, (f, sid) in enumerate(outs):
            argv += ["-drive", "if=none,id=d%d,file=%s,format=raw" % (i, f),
                     "-device", "virtio-blk-pci,drive=d%d,serial=%s" % (i, sid)]
        return argv
    return [builder, "--cpus", str(cpus), "--memory", str(mem),
            "--bootloader", "linux,kernel=%s,initrd=%s,cmdline=%s" % (kernel, initrd, cmdline)] + \
        sum((["--device", "virtio-blk,path=%s,deviceId=%s" % o] for o in outs), []) + \
        ["--device", "virtio-serial,logFilePath=%s" % serial, "--device", "virtio-rng"]


def run_builder(builder, out_dir, timeout, cpus, mem):
    """the builder VM: kernel + builder.cpio, the two output disks; it powers itself off"""
    serial = os.path.join(out_dir, "build-serial.log")
    open(serial, "wb").close()
    argv = builder_argv(builder, out_dir, cpus, mem, serial)
    with open(os.path.join(out_dir, "build.cmd"), "w") as f:
        f.write(" ".join(argv) + "\n")
    with open(os.path.join(out_dir, "build-vfkit.log"), "wb") as out:
        p = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT)
    end = time.time() + timeout
    while p.poll() is None and time.time() < end:
        with open(serial, "rb") as f:
            if b"SEKIMORE build exit=" in f.read():
                break
        time.sleep(0.5)
    # it powers off after the exit line; give it a moment, then stop it
    try:
        p.wait(timeout=30)
    except subprocess.TimeoutExpired:
        p.terminate()
        try:
            p.wait(timeout=10)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
    with open(serial, "rb") as f:
        text = f.read().decode(errors="replace").replace("\r", "")
    m = re.search(r"SEKIMORE build exit=(\d+)", text)
    return (int(m.group(1)) if m else None), text


def is_ext4(path):
    """the ext4 superblock's magic (0xEF53 at byte 1080): the builder wrote a filesystem"""
    with open(path, "rb") as f:
        f.seek(1080)
        return f.read(2) == b"\x53\xef"


CACHE_MARK = ".sekimore-image-cache"


def claim_cache(cache):
    """the cache directory is ours to prune: made here, or marked by an earlier setup"""
    if os.path.isdir(cache) and os.listdir(cache) and not os.path.exists(os.path.join(cache, CACHE_MARK)):
        raise SystemExit("%s exists and is not an image cache (no %s): set IMAGE_CACHE" % (cache, CACHE_MARK))
    os.makedirs(cache, exist_ok=True)
    open(os.path.join(cache, CACHE_MARK), "a").close()


def disk_usage(path):
    """bytes the file takes on disk (sparse files: less than their size)"""
    return os.stat(path).st_blocks * 512


def cmd_setup(args):
    with open(args.lock) as f:
        lock = json.load(f)
    key = cache_key(args.lock)
    cache = os.path.abspath(args.cache)
    out = os.path.join(cache, key)
    done = os.path.join(out, "done")
    t0 = time.time()
    if os.path.exists(done):
        with open(os.path.join(out, "manifest.json")) as f:
            man = json.load(f)
        row("image.setup", "PASS", "cached %s: no download, no build (%.1fs)" % (key, time.time() - t0))
        print_paths(out)
        return 0
    claim_cache(cache)
    need = sum(d["size"] for d in lock["debs"].values()) + lock["gateway"]["config"]["size"] + \
        sum(l["size"] for l in lock["gateway"]["layers"])
    row("image.setup.inputs", "INFO", "%d Debian packages (snapshot %s) + the gateway image %s: %s to download at most"
        % (len(lock["debs"]), lock["snapshot"], lock["gateway"]["ref"], mib(need)))
    try:
        n, got, secs = fetch_all(lock, cache)
    except FetchError as e:
        row("image.download", "FAIL", "%s (setup needs the network once; with the cache filled it needs none)" % e)
        return 1
    row("image.download", "PASS", "%d files checked by sha256: %s downloaded in %.0fs, %s were in the cache"
        % (n, mib(got), secs, mib(need - got)))
    if os.path.exists(out):
        shutil.rmtree(out)
    os.makedirs(out)
    t = time.time()
    try:
        img, order = build_initrds(lock, cache, out)
    except (ValueError, KeyError) as e:
        row("image.initrd", "FAIL", str(e))
        return 1
    row("image.initrd", "PASS", "kernel Image %s, boot initrd %s (modules %s), builder initrd %s, in %.0fs"
        % (mib(len(img)), mib(os.path.getsize(os.path.join(out, "boot.cpio"))), " ".join(order),
           mib(os.path.getsize(os.path.join(out, "builder.cpio"))), time.time() - t))
    for name, env in (("gw.raw", "IMAGE_GW_ROOT_MB"), ("app.raw", "IMAGE_APP_ROOT_MB")):
        with open(os.path.join(out, name), "wb") as f:
            f.truncate(int(os.environ.get(env, "4096" if name == "gw.raw" else "2048")) << 20)
    t = time.time()
    rc, text = run_builder(args.builder or args.vfkit, out, args.timeout, args.cpus, args.mem)
    for line in text.splitlines():
        if line.startswith("SEKIMORE ROW "):
            sys.stdout.write(line[len("SEKIMORE "):] + "\n")
    if rc != 0:
        tail = [l for l in text.splitlines() if l.strip()][-3:]
        row("image.build", "FAIL", "builder VM %s after %.0fs: %s (build-serial.log)"
            % ("exit %s" % rc if rc is not None else "gave no result", time.time() - t, " / ".join(tail)[-300:]))
        return 1
    bad = [n for n in ("gw.raw", "app.raw") if not is_ext4(os.path.join(out, n))]
    if bad:
        row("image.build", "FAIL", "builder VM exit 0 but no ext4 filesystem on %s" % " ".join(bad))
        return 1
    os.unlink(os.path.join(out, "builder.cpio"))
    sizes = {n: (os.path.getsize(os.path.join(out, n)), disk_usage(os.path.join(out, n)))
             for n in ("Image", "boot.cpio", "gw.raw", "app.raw")}
    row("image.build", "PASS", "builder VM %.0fs; gw.raw %s on disk, app.raw %s on disk"
        % (time.time() - t, mib(sizes["gw.raw"][1]), mib(sizes["app.raw"][1])))
    man = {"key": key, "lock_sha256": sha256_file(args.lock), "snapshot": lock["snapshot"],
           "gateway": lock["gateway"]["digest"], "files": {n: {"size": s, "on_disk": u} for n, (s, u) in sizes.items()}}
    with open(os.path.join(out, "manifest.json"), "w") as f:
        json.dump(man, f, indent=1)
    open(done, "w").close()
    # the older image sets (an earlier lock or components): gone once this one is complete
    for n in os.listdir(cache):
        p = os.path.join(cache, n)
        if n != key and re.fullmatch(r"[0-9a-f]{16}", n) and os.path.isdir(p):
            shutil.rmtree(p)
            row("image.cache.pruned", "INFO", "removed the older image set %s" % n)
    total = sum(disk_usage(os.path.join(dp, f)) for dp, _, fs in os.walk(cache) for f in fs)
    row("image.setup", "PASS", "assembled %s in %.0fs; the cache takes %s on disk" % (key, time.time() - t0, mib(total)))
    print_paths(out)
    return 0


def print_paths(out):
    for n in ("Image", "boot.cpio", "gw.raw", "app.raw"):
        print("PATH %s %s" % (n, os.path.join(out, n)))


# ---- per-VM config disk, waiting, the guest agent -------------------------------------------

def write_config_disk(out, files):
    """a tar of [(name, path)], padded to 1 MiB (a disk image vz accepts), the same bytes for the
    same files"""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.USTAR_FORMAT) as tf:
        for name, path in files:
            with open(path, "rb") as f:
                data = f.read()
            ti = tarfile.TarInfo(name)
            ti.size = len(data)
            ti.mode = 0o600 if "key" in name else 0o644
            ti.mtime = 0
            tf.addfile(ti, io.BytesIO(data))
    data = buf.getvalue()
    data += b"\0" * ((1 << 20) - len(data) % (1 << 20))
    with open(out, "wb") as f:
        f.write(data)


def cmd_config_disk(args):
    write_config_disk(args.out, [tuple(s.split("=", 1)) for s in args.files])


def cmd_wait(args):
    """poll a serial log every 50 ms; print the seconds since the time in --t0 (the vfkit start)
    and the guest's own number after the pattern. Exit 0 found, 1 failed or timed out, 2 VM gone."""
    ok = re.compile(args.ok.encode())
    fail = re.compile(args.fail.encode()) if args.fail else None
    end = time.time() + args.timeout
    while time.time() < end:
        try:
            with open(args.file, "rb") as f:
                text = f.read()
        except OSError:
            text = b""
        m = ok.search(text)
        if m:
            now = time.time()
            with open(args.t0) as f:
                t0 = float(f.read().strip())
            print("%.2f %s" % (now - t0, (m.group(1) if m.groups() else b"").decode()))
            return 0
        if fail and fail.search(text):
            return 1
        if args.pid:
            try:
                os.kill(args.pid, 0)
            except OSError:
                return 2
        time.sleep(0.05)
    return 1


def cmd_agent(args):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(args.timeout)
    try:
        s.connect(args.sock)
        s.sendall((args.request + "\n").encode())
        buf = b""
        while b"\n" not in buf:
            b = s.recv(256)
            if not b:
                break
            buf += b
    except OSError as e:
        print("no answer: %s" % e)
        return 1
    print(buf.decode(errors="replace").strip())
    return 0 if buf.endswith(b"\n") else 1


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd")
    p = sub.add_parser("lock")
    p.add_argument("--pins", required=True)
    p.add_argument("--uris", action="append", required=True)
    p.add_argument("--out", required=True)
    p = sub.add_parser("setup")
    p.add_argument("--lock", required=True)
    p.add_argument("--cache", required=True)
    g = p.add_mutually_exclusive_group(required=True)
    g.add_argument("--vfkit")
    g.add_argument("--builder", help="cloud-hypervisor:<path> or qemu:<path> (Linux)")
    p.add_argument("--timeout", type=int, default=int(os.environ.get("IMAGE_BUILD_TIMEOUT", "1800")))
    p.add_argument("--cpus", type=int, default=int(os.environ.get("IMAGE_BUILD_CPUS", "4")))
    p.add_argument("--mem", type=int, default=int(os.environ.get("IMAGE_BUILD_MEM", "4096")))
    p = sub.add_parser("key")
    p.add_argument("--lock", required=True)
    p = sub.add_parser("config-disk")
    p.add_argument("--out", required=True)
    p.add_argument("files", nargs="+")
    p = sub.add_parser("wait")
    p.add_argument("--file", required=True)
    p.add_argument("--ok", required=True)
    p.add_argument("--fail", default="")
    p.add_argument("--t0", required=True)
    p.add_argument("--timeout", type=float, required=True)
    p.add_argument("--pid", type=int, default=0)
    p = sub.add_parser("agent")
    p.add_argument("--sock", required=True)
    p.add_argument("--timeout", type=float, default=5)
    p.add_argument("request")
    p = sub.add_parser("cpio-ls")
    p.add_argument("file")
    args = ap.parse_args()
    if args.cmd == "lock":
        return cmd_lock(args)
    if args.cmd == "setup":
        return cmd_setup(args)
    if args.cmd == "key":
        print(cache_key(args.lock))
        return 0
    if args.cmd == "config-disk":
        return cmd_config_disk(args)
    if args.cmd == "wait":
        return cmd_wait(args)
    if args.cmd == "agent":
        return cmd_agent(args)
    if args.cmd == "cpio-ls":
        for name, mode, size, target in cpio_list(args.file):
            print("%06o %9d %s%s" % (mode, size, name, " -> " + target if target else ""))
        return 0
    ap.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main() or 0)
