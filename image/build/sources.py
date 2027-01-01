#!/usr/bin/env python3
"""The corresponding source of a built image set (Issue #240): what the GPL and LGPL ask of us,
as we distribute the binaries. Standard library only.

  sources.py <licences.tsv> <sekimore-gw pin.json> <out folder> [<snapshot id>]

For each source package and version in licences.tsv, its Debian source package (the .dsc and the
files it names, each checked against the .dsc's Checksums-Sha256), from snapshot.debian.org at
<snapshot id> (the build's packages came from there), deb.debian.org and its security archive, or
else snapshot.debian.org by the source's version. And the sources a package was built with
(Built-Using: a signed kernel names linux, signed GRUB grub2). The sekimore-gw tarball of the pin, checked. Writes SOURCES.md: every file
with its sha256 and where it came from. The caller adds the sekimore-vm source (git archive).
Fails when any source is not found: a set without its source is not published.
"""
import concurrent.futures
import hashlib
import json
import os
import re
import sys
import urllib.request

ARCHIVES = [
    "https://deb.debian.org/debian/pool/main",
    "https://deb.debian.org/debian-security/pool/updates/main",
]
SNAPSHOT = "https://snapshot.debian.org"
UA = {"User-Agent": "sekimore-images-sources"}


def get(url, limit=4 << 30):
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=120) as r:
        b = r.read(limit + 1)
    if len(b) > limit:
        raise ValueError("%s: too large" % url)
    return b


def pool_dir(src):
    return src[:4] if src.startswith("lib") and len(src) > 3 else src[0]


def no_epoch(v):
    return v.split(":", 1)[1] if ":" in v else v


def dsc_files(dsc):
    """(name, sha256, size) of each file a .dsc names in Checksums-Sha256."""
    out, inside = [], False
    for line in dsc.decode("utf-8", "replace").splitlines():
        if line.startswith("Checksums-Sha256:"):
            inside = True
            continue
        if inside:
            if not line.startswith(" "):
                break
            sha, size, name = line.split()
            out.append((name, sha, int(size)))
    return out


def fetch_one(src, ver, out, archives):
    name = "%s_%s.dsc" % (src, no_epoch(ver))
    bases = ["%s/%s/%s" % (a, pool_dir(src), src) for a in archives]
    for base in bases:
        try:
            dsc = get("%s/%s" % (base, name), 1 << 20)
        except Exception:  # noqa: BLE001 - try the next archive
            continue
        return save(src, ver, dsc, name, lambda f: "%s/%s" % (base, f), out)
    # snapshot.debian.org's machine-readable API: the files of this source version by hash
    info = json.loads(get("%s/mr/package/%s/%s/srcfiles?fileinfo=1" % (SNAPSHOT, src, ver), 1 << 20))
    by_name = {}
    for h, fis in info.get("fileinfo", {}).items():
        for fi in fis:
            by_name[fi["name"]] = h
    if name not in by_name:
        raise ValueError("%s %s: not in the archives nor on snapshot.debian.org" % (src, ver))
    dsc = get("%s/file/%s" % (SNAPSHOT, by_name[name]), 1 << 20)
    return save(src, ver, dsc, name, lambda f: "%s/file/%s" % (SNAPSHOT, by_name[f]), out)


def save(src, ver, dsc, name, url_of, out):
    d = os.path.join(out, "debian", src)
    os.makedirs(d, exist_ok=True)
    with open(os.path.join(d, name), "wb") as f:
        f.write(dsc)
    rows = [(name, hashlib.sha256(dsc).hexdigest(), url_of(name))]
    files = dsc_files(dsc)
    if not files:
        raise ValueError("%s: no Checksums-Sha256" % name)
    for fname, sha, size in files:
        if "/" in fname or fname.startswith("."):
            raise ValueError("%s: file name %r" % (name, fname))
        p = os.path.join(d, fname)
        if not (os.path.exists(p) and os.path.getsize(p) == size and sha256_of(p) == sha):
            b = get(url_of(fname))
            if hashlib.sha256(b).hexdigest() != sha or len(b) != size:
                raise ValueError("%s: %s is not what the .dsc says" % (name, fname))
            with open(p, "wb") as f:
                f.write(b)
        rows.append((fname, sha, url_of(fname)))
    return src, ver, rows


def sha256_of(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def built_using(field):
    """(source, version) of each entry of a Built-Using field: `linux (= 6.12.43-1), grub2 (= 2.12-9)`."""
    out = []
    for part in filter(None, (p.strip() for p in field.split(","))):
        m = re.fullmatch(r"(\S+) \(= (\S+)\)", part)
        if not m:
            sys.exit("sources.py: %r: not a Built-Using entry" % part)
        out.append((m.group(1), m.group(2)))
    return out


def main(argv):
    if len(argv) not in (4, 5):
        sys.exit(__doc__)
    tsv, gw_pin, out = argv[1:4]
    archives = list(ARCHIVES)
    if len(argv) == 5:
        snap = argv[4]
        if not re.fullmatch(r"[0-9]{8}T[0-9]{6}Z", snap):
            sys.exit("sources.py: %r: not a snapshot id" % snap)
        archives = ["%s/archive/debian/%s/pool/main" % (SNAPSHOT, snap),
                    "%s/archive/debian-security/%s/pool/updates/main" % (SNAPSHOT, snap)] + archives
    want = set()
    with open(tsv) as f:
        next(f)
        for line in f:
            place, pkg, ver, src, sver, lic, built = line.rstrip("\n").split("\t")
            if src.startswith("github.com/") or src in ("sekimore-vm", "sekimore-gw"):
                continue
            pairs = [(src, sver)] + built_using(built)
            for s, v in pairs:
                if not re.fullmatch(r"[a-z0-9][a-z0-9.+-]+", s) or not re.fullmatch(r"[0-9A-Za-z.+~:-]+", v):
                    sys.exit("sources.py: %r %r: not a Debian source name and version" % (s, v))
                want.add((s, v))
    os.makedirs(out, exist_ok=True)
    done, failed = [], []
    with concurrent.futures.ThreadPoolExecutor(8) as ex:
        futs = {ex.submit(fetch_one, s, v, out, archives): (s, v) for s, v in sorted(want)}
        for fu in concurrent.futures.as_completed(futs):
            try:
                done.append(fu.result())
            except Exception as e:  # noqa: BLE001 - every failure is listed
                failed.append("%s %s: %s" % (*futs[fu], e))
    if failed:
        sys.exit("sources.py: %d sources not found:\n%s" % (len(failed), "\n".join(sorted(failed))))
    # the sekimore-gw source the gw image built its package from
    p = json.load(open(gw_pin))
    b = get(p["tarball_url"], 256 << 20)
    if hashlib.sha256(b).hexdigest() != p["tarball_sha256"]:
        sys.exit("sources.py: the sekimore-gw tarball is not the pinned one")
    os.makedirs(os.path.join(out, "sekimore-gw"), exist_ok=True)
    gw_name = "sekimore-gw-%s.tar.gz" % p["commit"]
    with open(os.path.join(out, "sekimore-gw", gw_name), "wb") as f:
        f.write(b)
    with open(os.path.join(out, "SOURCES.md"), "w") as f:
        f.write("# Corresponding source\n\n")
        f.write("The source of every package in licences.tsv, as the images were built.\n\n")
        f.write("- `debian/<source>/`: the Debian source package of each version (`dpkg-source -x <file>.dsc`).\n")
        f.write("- `sekimore-gw/%s`: sekimore-gw at %s, built into a package in the gw VM.\n" % (gw_name, p["commit"]))
        f.write("- `sekimore-vm.tar.gz`: sekimore-vm at the commit the images were made from: the image scripts, the guest agent, sekivm-cable, and `image/zone/layer.sh`, which is what was done to the programs of the app layer (a new loader and library path, written by patchelf).\n")
        f.write("- Docker Compose and buildx (Apache-2.0): the tags named in licences.tsv, at github.com/docker/compose and github.com/docker/buildx.\n\n")
        f.write("| Source | Version | File | sha256 | From |\n|---|---|---|---|---|\n")
        for src, ver, rows in sorted(done):
            for name, sha, url in rows:
                f.write("| %s | %s | %s | %s | %s |\n" % (src, ver, name, sha, url))
        f.write("| sekimore-gw | %s | %s | %s | %s |\n" % (p["commit"], gw_name, p["tarball_sha256"], p["tarball_url"]))
    print("sources.py: %d source packages" % len(done))


if __name__ == "__main__":
    main(sys.argv)
