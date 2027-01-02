#!/usr/bin/env python3
"""The corresponding source of a built image set (Issue #240): what the GPL and LGPL ask of us,
as we distribute the binaries. Standard library only.

  sources.py <licences.tsv> <sekimore-gw pin.json> <out folder> [<snapshot id>]

For each source package and version in licences.tsv, its Debian source package (the .dsc and the
files it names, each checked against the .dsc's Checksums-Sha256), from snapshot.debian.org at
<snapshot id> (the build's packages came from there), deb.debian.org and its security archive, or
else snapshot.debian.org by the source's version. Every .dsc, wherever it came from, must have the
sha1 that snapshot.debian.org's index gives for it. And the sources a package was built with
(Built-Using: a signed kernel names linux, signed GRUB grub2).

go-modules.tsv next to licences.tsv (written by qemu.sh from `go version -m` of Compose and buildx):
each module's zip from proxy.golang.org, checked against the h1 sum the program itself carries,
or for a program built from vendor/, which carries none, against the one sum.golang.org gives
(files.py gosums: the fifth column says which),
kept, with its licence files copied out to go-licences/<module>@<version>/.

The sekimore-gw tarball of the pin, checked. Writes SOURCES.md: every file with its sha256 and
where it came from. The caller adds the sekimore-vm source (git archive). Fails when any source
is not found or not checked: a set without its source is not published.
"""
import base64
import concurrent.futures
import hashlib
import io
import json
import os
import re
import shutil
import sys
import urllib.error
import urllib.request
import zipfile

ARCHIVES = [
    "https://deb.debian.org/debian/pool/main",
    "https://deb.debian.org/debian-security/pool/updates/main",
]
SNAPSHOT = "https://snapshot.debian.org"
UA = {"User-Agent": "sekimore-images-sources"}


def get(url, limit=4 << 30):
    for left in (2, 1, 0):
        try:
            req = urllib.request.Request(url, headers=UA)
            with urllib.request.urlopen(req, timeout=120) as r:
                b = r.read(limit + 1)
            break
        except urllib.error.HTTPError as e:
            if e.code == 404 or not left:
                raise
        except OSError:
            if not left:
                raise
    if len(b) > limit:
        raise ValueError("%s: too large" % url)
    return b


def dsc_sha1s(src, ver):
    """{file name: sha1} of a source version, from snapshot.debian.org's index."""
    info = json.loads(get("%s/mr/package/%s/%s/srcfiles?fileinfo=1" % (SNAPSHOT, src, ver), 1 << 20))
    by_name = {}
    for h, fis in info.get("fileinfo", {}).items():
        for fi in fis:
            by_name[fi["name"]] = h
    return by_name


def check_dsc(name, dsc, by_name):
    if name not in by_name:
        raise ValueError("%s: not in snapshot.debian.org's index: cannot check it" % name)
    if hashlib.sha1(dsc).hexdigest() != by_name[name]:
        raise ValueError("%s: not the .dsc snapshot.debian.org's index names" % name)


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
    # the check of every .dsc, and the last place to take one from
    by_name = dsc_sha1s(src, ver)
    bases = ["%s/%s/%s" % (a, pool_dir(src), src) for a in archives]
    for base in bases:
        try:
            dsc = get("%s/%s" % (base, name), 1 << 20)
        except Exception:  # noqa: BLE001 - try the next archive
            continue
        check_dsc(name, dsc, by_name)
        return save(src, ver, dsc, name, lambda f, b=base: "%s/%s" % (b, f), out)
    if name not in by_name:
        raise ValueError("%s %s: not in the archives nor on snapshot.debian.org" % (src, ver))
    dsc = get("%s/file/%s" % (SNAPSHOT, by_name[name]), 1 << 20)
    check_dsc(name, dsc, by_name)
    return save(src, ver, dsc, name, lambda f: "%s/file/%s" % (SNAPSHOT, by_name[f]), out)


GOPROXY = "https://proxy.golang.org"
LICENCE_FILE = re.compile(r"(?i)^(licen[cs]e|copying|notice|patents)([._-].*)?$")


def go_escape(path):
    """A module path as the module proxy writes it: an upper-case letter as ! and the letter."""
    return re.sub(r"[A-Z]", lambda m: "!" + m.group(0).lower(), path)


def h1(z):
    """The h1 sum (golang.org/x/mod/sumdb/dirhash Hash1) of a module zip."""
    lines = []
    for n in sorted(z.namelist()):
        if n.endswith("/"):
            continue
        lines.append("%s  %s\n" % (hashlib.sha256(z.read(n)).hexdigest(), n))
    return "h1:" + base64.b64encode(hashlib.sha256("".join(lines).encode()).digest()).decode()


def module_path(mod):
    """A module path as Go allows it (golang.org/x/mod/module.CheckPath, the part that matters
    here): a domain with a dot first, segments of letters, digits and -._~, none empty, . or ..,
    none starting or ending with a dot. It becomes a path under the out folder."""
    segs = mod.split("/")
    if not re.fullmatch(r"[a-z0-9.-]+", segs[0]) or "." not in segs[0] or segs[0].startswith(("-", ".")):
        return False
    return all(re.fullmatch(r"[A-Za-z0-9_~.-]+", s) and not s.startswith(".") and not s.endswith(".") for s in segs)


def go_modules(tsv):
    """(module, version, h1) of go-modules.tsv, and for each program where its sums came from (program,
    sum.golang.org, or both). Rows: program, module, version, sum, where the sum is from."""
    want, origin = set(), {}
    with open(tsv) as f:
        for line in f:
            r = line.rstrip("\n").split("\t")
            if len(r) != 5:
                sys.exit("sources.py: %s: not a row: %r" % (tsv, line))
            prog, mod, ver, s, frm = r
            if not module_path(mod) or not re.fullmatch(r"v[0-9A-Za-z.+-]+", ver) or not re.fullmatch(r"h1:[A-Za-z0-9+/]{43}=", s) \
                    or frm not in ("program", "sum.golang.org") or not re.fullmatch(r"[a-z0-9-]+", prog):
                sys.exit("sources.py: %s: %r: not a program, module, version, h1 sum and its origin" % (tsv, line))
            want.add((mod, ver, s))
            origin.setdefault(prog, set()).add(frm)
    return want, origin


def go_note(origin):
    """What SOURCES.md says of each program's modules: how their zips were checked."""
    out = []
    for prog, frm in sorted(origin.items()):
        if frm == {"program"}:
            out.append("%s: each module's zip checked against the h1 sum the program carries" % prog)
        elif frm == {"sum.golang.org"}:
            out.append("%s: built from vendor/, so the program carries no sums; each module's zip checked against the h1 sum sum.golang.org gives (`go mod download`, which checks it against the checksum database)" % prog)
        else:
            out.append("%s: each module's zip checked against the h1 sum the program carries, or where it carries none (a module from vendor/), against the one sum.golang.org gives" % prog)
    return out


def fetch_module(mod, ver, want_h1, out):
    url = "%s/%s/@v/%s.zip" % (GOPROXY, go_escape(mod), ver)
    b = get(url, 1 << 30)
    z = zipfile.ZipFile(io.BytesIO(b))
    got = h1(z)
    if got != want_h1:
        raise ValueError("%s@%s: %s, not the program's %s" % (mod, ver, got, want_h1))
    name = "%s@%s.zip" % (go_escape(mod), ver)
    d = os.path.join(out, "go-modules")
    os.makedirs(os.path.dirname(os.path.join(d, name)), exist_ok=True)
    with open(os.path.join(d, name), "wb") as f:
        f.write(b)
    prefix = "%s@%s/" % (mod, ver)
    lic = []
    for n in z.namelist():
        rest = n[len(prefix):] if n.startswith(prefix) else ""
        # the module's own licence files, at its root
        if "/" not in rest and LICENCE_FILE.match(rest):
            to = os.path.join(out, "go-licences", "%s@%s" % (go_escape(mod), ver), rest)
            os.makedirs(os.path.dirname(to), exist_ok=True)
            with open(to, "wb") as f:
                f.write(z.read(n))
            lic.append(rest)
    if not lic:
        raise ValueError("%s@%s: no licence file at the root of the module" % (mod, ver))
    return mod, ver, name, hashlib.sha256(b).hexdigest(), url, lic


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
    # the Go modules' rows: their sources come from the module proxy, below
    gm = os.path.join(os.path.dirname(os.path.abspath(tsv)), "go-modules.tsv")
    go_want, go_origin = go_modules(gm) if os.path.exists(gm) else (set(), {})
    go_rows = {(m, v) for m, v, _ in go_want}
    with open(tsv) as f:
        next(f)
        for line in f:
            place, pkg, ver, src, sver, lic, built = line.rstrip("\n").split("\t")
            if src.startswith("github.com/") or src in ("sekimore-vm", "sekimore-gw") or (src, sver) in go_rows:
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
    # the Go modules of Compose and buildx, each checked against the sum the program carries
    mods, failed = [], []
    if os.path.exists(gm):
        with concurrent.futures.ThreadPoolExecutor(8) as ex:
            futs = {ex.submit(fetch_module, m, v, h, out): (m, v) for m, v, h in sorted(go_want)}
            for fu in concurrent.futures.as_completed(futs):
                try:
                    mods.append(fu.result())
                except Exception as e:  # noqa: BLE001 - every failure is listed
                    failed.append("%s@%s: %s" % (*futs[fu], e))
    if failed:
        sys.exit("sources.py: %d Go modules not found or not checked:\n%s" % (len(failed), "\n".join(sorted(failed))))
    # the sekimore-gw source the gw image built its package from
    p = json.load(open(gw_pin))
    b = get(p["tarball_url"], 256 << 20)
    if hashlib.sha256(b).hexdigest() != p["tarball_sha256"]:
        sys.exit("sources.py: the sekimore-gw tarball is not the pinned one")
    os.makedirs(os.path.join(out, "sekimore-gw"), exist_ok=True)
    gw_name = "sekimore-gw-%s.tar.gz" % p["commit"]
    with open(os.path.join(out, "sekimore-gw", gw_name), "wb") as f:
        f.write(b)
    # the arm64 package, cross-built (gw-cross.sh): what built it
    cross = os.path.join(os.path.dirname(os.path.abspath(tsv)), "gw-cross.txt")
    if os.path.exists(cross):
        shutil.copyfile(cross, os.path.join(out, "sekimore-gw", "gw-cross.txt"))
    with open(os.path.join(out, "SOURCES.md"), "w") as f:
        f.write("# Corresponding source\n\n")
        f.write("The source of every package in licences.tsv, as the images were built.\n\n")
        f.write("- `debian/<source>/`: the Debian source package of each version (`dpkg-source -x <file>.dsc`).\n")
        if os.path.exists(cross):
            f.write("- `sekimore-gw/%s`: sekimore-gw at %s, cross-built into an arm64 package on amd64 (image/build/gw-cross.sh: `sekimore-gw/gw-cross.txt` names the toolchain; its packages are the `gw-build` rows of licences.tsv), installed in the gw VM.\n" % (gw_name, p["commit"]))
        else:
            f.write("- `sekimore-gw/%s`: sekimore-gw at %s, built into a package in the gw VM.\n" % (gw_name, p["commit"]))
        f.write("- `sekimore-vm.tar.gz`: sekimore-vm at the commit the images were made from: the image scripts, the guest agent, sekivm-cable, and `image/zone/layer.sh`, which is what was done to the programs of the app layer (a new loader and library path, written by patchelf).\n")
        f.write("- Docker Compose and buildx (Apache-2.0): the tags named in licences.tsv, at github.com/docker/compose and github.com/docker/buildx.\n")
        f.write("- `go-modules/`: the Go modules those two programs are built from (`go version -m`), as proxy.golang.org serves them; `go-licences/<module>@<version>/`: each module's licence files.\n")
        for n in go_note(go_origin):
            f.write("  - %s.\n" % n)
        f.write("\n")
        f.write("| Source | Version | File | sha256 | From |\n|---|---|---|---|---|\n")
        for src, ver, rows in sorted(done):
            for name, sha, url in rows:
                f.write("| %s | %s | %s | %s | %s |\n" % (src, ver, name, sha, url))
        f.write("| sekimore-gw | %s | %s | %s | %s |\n" % (p["commit"], gw_name, p["tarball_sha256"], p["tarball_url"]))
        for mod, ver, name, sha, url, lic in sorted(mods):
            f.write("| %s (Go module; licence: %s) | %s | go-modules/%s | %s | %s |\n" % (mod, ", ".join(sorted(lic)), ver, name, sha, url))
    print("sources.py: %d source packages, %d Go modules" % (len(done), len(mods)))


if __name__ == "__main__":
    main(sys.argv)
