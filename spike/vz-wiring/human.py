#!/usr/bin/env python3
"""The host side of Issue #9: the human VM's environment from the agent's reviewed definition.

  human.py fetch   --exec CMD --path P --into DIR       copy the definition out of the agent VM
  human.py approve --store S --def DIR [--auto yes|no]   rules, LLM advice, the person's y/N
  human.py build   --store S --hash H --exec CMD --out F build an approved copy in the build VM
  human.py deploy  --image F --exec CMD --tag T          load and run it in the human VM
  human.py hash DIR | status --store S

CMD is a command prefix that runs one shell script in a VM, the script as its last argument:
"ssh -F cfg spike-app-c sudo sh -c" (an ssh prefix gets the script quoted) or
"docker exec -i box sh -c". Runs on the Mac's python3 (3.9), standard library only.

The store (a host directory the VMs cannot reach):
  approved/<sha256>/   the copy taken at approval: the bytes the person saw, and the only thing built
  approvals.jsonl      one line per approval: hash, time, by (person | auto-test), rule counts
  images.jsonl         one line per build: definition hash, image tar sha256, build VM
"""

import argparse
import difflib
import hashlib
import io
import json
import os
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import defcheck  # noqa: E402

MAX_TAR = 4 << 20       # what fetch reads from the agent VM
MAX_FILES = defcheck.MAX_FILES
MAX_BYTES = defcheck.MAX_BYTES
SUMMARY_TIMEOUT = 120
SUMMARY_MAX = 64 << 10
DEFAULT_SUMMARY = os.path.join(HERE, "human-summary-stub.sh")
NAME_RE = re.compile(r"[A-Za-z0-9._+@-]+")


class Refused(Exception):
    pass


# ---- a definition as bytes -------------------------------------------------------------------

def read_tree(root):
    """{relative path: (bytes, executable)} of the regular files under root. Anything that is not
    a regular file or a directory, and any name outside NAME_RE, is refused."""
    tree = {}
    total = 0

    def walk(rel):
        nonlocal total
        full = os.path.join(root, rel) if rel else root
        for name in sorted(os.listdir(full)):
            if not NAME_RE.fullmatch(name) or name in (".", ".."):
                raise Refused("name not allowed: %r" % name)
            r = rel + "/" + name if rel else name
            p = os.path.join(root, r)
            st = os.lstat(p)
            if stat.S_ISDIR(st.st_mode):
                walk(r)
            elif stat.S_ISREG(st.st_mode):
                fd = os.open(p, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
                with os.fdopen(fd, "rb") as f:
                    data = f.read(MAX_BYTES + 1)
                total += len(data)
                if total > MAX_BYTES or len(tree) >= MAX_FILES:
                    raise Refused("the definition is larger than %d bytes or %d files" % (MAX_BYTES, MAX_FILES))
                tree[r] = (data, bool(st.st_mode & 0o111))
            else:
                raise Refused("not a regular file or directory: %s" % r)
    walk("")
    return tree


def manifest(tree):
    """One line per file, sorted: sha256, x or -, path. Its sha256 is the definition's hash."""
    return "".join("%s %s %s\n" % (hashlib.sha256(d).hexdigest(), "x" if x else "-", p)
                   for p, (d, x) in sorted(tree.items())).encode()


def tree_hash(tree):
    return hashlib.sha256(manifest(tree)).hexdigest()


def write_tree(tree, dest):
    """dest must not exist. Files are created exclusively, never through a link."""
    os.mkdir(dest, 0o700)
    for p, (data, x) in sorted(tree.items()):
        parts = p.split("/")
        d = dest
        for c in parts[:-1]:
            d = os.path.join(d, c)
            if not os.path.isdir(d):
                os.mkdir(d, 0o755)
        fd = os.open(os.path.join(dest, p), os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0),
                     0o755 if x else 0o644)
        with os.fdopen(fd, "wb") as f:
            f.write(data)


def tar_bytes(tree):
    """A deterministic tar of the tree: the build context sent to the build VM."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.USTAR_FORMAT) as t:
        dirs = set()
        for p in sorted(tree):
            parts = p.split("/")
            for i in range(1, len(parts)):
                d = "/".join(parts[:i])
                if d not in dirs:
                    dirs.add(d)
                    ti = tarfile.TarInfo(d)
                    ti.type, ti.mode, ti.mtime = tarfile.DIRTYPE, 0o755, 0
                    t.addfile(ti)
            data, x = tree[p]
            ti = tarfile.TarInfo(p)
            ti.size, ti.mode, ti.mtime = len(data), 0o755 if x else 0o644, 0
            t.addfile(ti, io.BytesIO(data))
    return buf.getvalue()


def parse_tar(data):
    """A tar from the agent VM (hostile) -> tree. Nothing is extracted: members are read into
    memory and checked one by one. Only regular files and directories, relative names in
    NAME_RE components, no duplicates (also not by case), size and count limits."""
    if len(data) > MAX_TAR:
        raise Refused("the definition is larger than %d bytes" % MAX_TAR)
    tree = {}
    seen = set()
    total = 0
    try:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as t:
            for m in t:
                name = m.name
                while name.startswith("./"):
                    name = name[2:]
                name = name.rstrip("/")
                if name in ("", "."):
                    if not m.isdir():
                        raise Refused("a top-level member that is not a directory")
                    continue
                parts = name.split("/")
                if name.startswith("/") or any(not NAME_RE.fullmatch(c) or c in (".", "..") for c in parts):
                    raise Refused("name not allowed: %r" % m.name)
                if name.lower() in seen:
                    raise Refused("a name appears twice (or twice up to case): %r" % name)
                seen.add(name.lower())
                if m.isdir():
                    continue
                if not m.isreg():
                    raise Refused("not a regular file or directory: %r" % name)
                total += m.size
                if total > MAX_BYTES or len(tree) >= MAX_FILES:
                    raise Refused("the definition is larger than %d bytes or %d files" % (MAX_BYTES, MAX_FILES))
                f = t.extractfile(m)
                d = f.read() if f else b""
                if len(d) != m.size:
                    raise Refused("short member: %r" % name)
                tree[name] = (d, bool(m.mode & 0o111))
    except (tarfile.TarError, EOFError) as e:
        raise Refused("not a valid tar: %s" % e)
    for p in tree:  # a file may not also be a directory
        parts = p.split("/")
        for i in range(1, len(parts)):
            if "/".join(parts[:i]) in tree:
                raise Refused("%s is both a file and a directory" % "/".join(parts[:i]))
    return tree


# ---- running a script in a VM ----------------------------------------------------------------

def vm_argv(prefix, script):
    argv = shlex.split(prefix)
    if os.path.basename(argv[0]) == "ssh":
        return argv + [shlex.quote(script)]
    return argv + [script]


def run_in(prefix, script, stdin=b"", timeout=600, stdout_path=None, stderr_path=None, limit=MAX_TAR):
    """-> (rc, stdout bytes (b"" when written to stdout_path), the tail of stderr)"""
    argv = vm_argv(prefix, script)
    with tempfile.TemporaryDirectory() as tmp:
        errp = stderr_path or os.path.join(tmp, "err")
        outp = stdout_path or os.path.join(tmp, "out")
        with open(errp, "ab") as errf, open(outp, "wb") as outf:
            p = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=outf, stderr=errf)
            try:
                p.communicate(stdin, timeout=timeout)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
                return 124, b"", "timed out after %ds" % timeout
        with open(errp, "rb") as f:
            err = f.read()[-4000:].decode("utf-8", "replace")
        data = b""
        if not stdout_path:
            if os.path.getsize(outp) > limit:
                return 1, b"", "more than %d bytes of output" % limit
            with open(outp, "rb") as f:
                data = f.read()
        return p.returncode, data, err


def fetch(prefix, path, dest):
    """The definition at path in a VM -> a new private directory dest on the host."""
    rc, data, err = run_in(prefix, "tar -C %s -cf - ." % shlex.quote(path), timeout=120)
    if rc != 0:
        raise Refused("tar in the agent VM failed (rc %d): %s" % (rc, err.strip()[-200:]))
    tree = parse_tar(data)
    write_tree(tree, dest)
    return tree


# ---- what the person sees --------------------------------------------------------------------

def sanitize(text):
    """Agent-written text for a terminal: control characters and invisible or bidirectional
    Unicode become visible escapes, so nothing can move the cursor or hide a line."""
    def esc(m):
        c = m.group(0)
        return "\\x%02x" % ord(c) if ord(c) < 0x100 else "<U+%04X>" % ord(c)
    return re.sub(r"[\x00-\x08\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069\u200b-\u200f\u061c\u2060\ufeff]", esc, text)


def diff_trees(old, new):
    out = []
    for p in sorted(set(old) | set(new)):
        a = old.get(p, (b"", False))
        b = new.get(p, (b"", False))
        if a == b:
            continue
        at = a[0].decode("utf-8", "replace").splitlines(True)
        bt = b[0].decode("utf-8", "replace").splitlines(True)
        out.extend(difflib.unified_diff(at, bt, "a/" + p if p in old else "/dev/null", "b/" + p if p in new else "/dev/null"))
        if a[1] != b[1]:
            out.append("mode %s: %s -> %s\n" % (p, "x" if a[1] else "-", "x" if b[1] else "-"))
    return "".join(x if x.endswith("\n") else x + "\n" for x in out)


def summarize(diff, cmd):
    """The LLM step: an advisory summary of the diff. cmd gets the diff on stdin and prints JSON
    {"summary": str, "flags": [str]} (or plain text). It is given no tools and nothing but the
    diff; its answer is advice for the person, never a gate."""
    if not cmd:
        return "no summary command", []
    try:
        with tempfile.TemporaryDirectory() as cwd:
            p = subprocess.run(shlex.split(cmd), input=diff.encode(), stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL, timeout=SUMMARY_TIMEOUT, cwd=cwd,
                               env={"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "LANG": "C.UTF-8"})
    except (OSError, subprocess.TimeoutExpired) as e:
        return "summary unavailable: %s" % e, []
    out = p.stdout[:SUMMARY_MAX].decode("utf-8", "replace")
    if p.returncode != 0:
        return "summary unavailable: rc %d" % p.returncode, []
    try:
        d = json.loads(out)
        flags = d.get("flags", [])
        return str(d.get("summary", "")), [str(f) for f in flags] if isinstance(flags, list) else [str(flags)]
    except (ValueError, AttributeError):
        return out.strip(), []


# ---- the store -------------------------------------------------------------------------------

def approvals(store):
    p = os.path.join(store, "approvals.jsonl")
    if not os.path.exists(p):
        return []
    with open(p) as f:
        return [json.loads(x) for x in f if x.strip()]


def append_jsonl(store, name, rec):
    with open(os.path.join(store, name), "a") as f:
        f.write(json.dumps(rec, sort_keys=True) + "\n")
        f.flush()
        os.fsync(f.fileno())


def current(store):
    """(hash, tree) of the last approved definition, or (None, {})."""
    a = approvals(store)
    if not a:
        return None, {}
    h = a[-1]["hash"]
    return h, verified_tree(store, h)


def verified_tree(store, h):
    """The stored copy for h, read again and hashed again: refused unless h was approved and the
    copy still hashes to h."""
    if not re.fullmatch(r"[0-9a-f]{64}", h or ""):
        raise Refused("not a definition hash: %r" % h)
    if h not in [a["hash"] for a in approvals(store)]:
        raise Refused("definition %s is not approved" % h[:12])
    tree = read_tree(os.path.join(store, "approved", h))
    got = tree_hash(tree)
    if got != h:
        raise Refused("the stored copy of %s changed after approval (now %s)" % (h[:12], got[:12]))
    return tree


def ask(prompt, answer, out):
    if answer in ("yes", "no"):
        out.write("%s %s\n" % (prompt, "y" if answer == "yes" else "N"))
        return answer == "yes"
    if not sys.stdin.isatty():
        out.write("%s N (no terminal to ask on)\n" % prompt)
        return False
    out.write(prompt + " ")
    out.flush()
    try:
        return sys.stdin.readline().strip().lower() in ("y", "yes")
    except (OSError, KeyboardInterrupt):
        return False


def approve(store, defdir, rules, summary_cmd, answer="ask", out=sys.stdout, before_store=None):
    """-> (status, hash, hits, (summary, flags)): status approved | refused | declined | same.

    The definition is read once into memory. The rules run on a private copy of those bytes,
    the person sees those bytes, and those bytes become approved/<hash>/ (written from memory,
    not copied from defdir again). answer: ask (the terminal; N without one), or yes / no for a
    test. "yes" never overrides a REFUSE hit."""
    os.makedirs(os.path.join(store, "approved"), exist_ok=True)
    tree = read_tree(defdir)
    h = tree_hash(tree)
    old_h, old = current(store)
    work = tempfile.mkdtemp(prefix="incoming-", dir=store)
    os.rmdir(work)
    write_tree(tree, work)
    try:
        hits = defcheck.check_dir(work, rules)
        diff = diff_trees(old, tree)
        summary, flags = summarize(diff, summary_cmd)
        w = out.write
        w("=" * 72 + "\n")
        w("Environment definition %s (%d files)\n" % (h, len(tree)))
        w("Last approved: %s\n" % (old_h or "none"))
        w("-" * 72 + "\nChanges (written by the agent):\n")
        w(sanitize(diff) or "(no change)\n")
        w("-" * 72 + "\nRules:\n")
        for p, ln, lv, r, why in hits.items:
            w("  %s:%d: %s %s: %s\n" % (sanitize(p), ln, lv, r, sanitize(why)))
        if not hits.items:
            w("  no hits\n")
        w("-" * 72 + "\nSummary (advice from a model that read the agent's text; not a check):\n")
        w("  " + sanitize(summary).replace("\n", "\n  ") + "\n")
        for f in flags:
            w("  flag: %s\n" % sanitize(f))
        w("=" * 72 + "\n")
        nref = sum(1 for x in hits.items if x[2] == defcheck.REFUSE)
        nwarn = len(hits.items) - nref
        if h == old_h:
            w("Already approved.\n")
            return "same", h, hits, (summary, flags)
        if nref:
            w("Refused by %d rule hit(s): this definition cannot be approved.\n" % nref)
            return "refused", h, hits, (summary, flags)
        if answer == "yes":
            w("*** TEST ONLY: approved without asking (HUMAN_AUTO_APPROVE=1) ***\n")
        if not ask("Approve this definition (sha256 %s)? [y/N]" % h[:16], answer, out):
            return "declined", h, hits, (summary, flags)
        if before_store:
            before_store()  # tests: something changes defdir while the person reads
        dest = os.path.join(store, "approved", h)
        if os.path.exists(dest):
            shutil.rmtree(dest)
        os.rename(work, dest)
        work = None
        if tree_hash(read_tree(dest)) != h:
            raise Refused("the stored copy does not hash to %s" % h)
        append_jsonl(store, "approvals.jsonl", {"hash": h, "at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
                                                "by": "auto-test" if answer == "yes" else "person",
                                                "refuse": nref, "warn": nwarn})
        w("Approved %s.\n" % h)
        return "approved", h, hits, (summary, flags)
    finally:
        if work and os.path.isdir(work):
            shutil.rmtree(work)


# ---- build and deploy ------------------------------------------------------------------------

def image_tag(h):
    return "human-env:%s" % h[:12]


def build_script(tag, pull):
    return """set -eu
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
mkdir "$d/ctx"
tar -x -C "$d/ctx" -f -
docker build --no-cache %s--rm --force-rm -t %s "$d/ctx" >&2
docker save -o "$d/image.tar" %s
docker rmi %s >/dev/null 2>&1 || true
gzip -1 -c "$d/image.tar"
""" % ("--pull " if pull else "", shlex.quote(tag), shlex.quote(tag), shlex.quote(tag))


def build(store, h, prefix, out_path, log_path, pull=True, timeout=1800, where=""):
    """Build the approved copy of h in the build VM. -> sha256 of the image tar (gzip)."""
    tree = verified_tree(store, h)
    ctx = tar_bytes(tree)
    tag = image_tag(h)
    rc, _, err = run_in(prefix, build_script(tag, pull), stdin=ctx, timeout=timeout,
                        stdout_path=out_path, stderr_path=log_path)
    if rc != 0:
        raise Refused("the build failed (rc %d): %s" % (rc, err.strip().splitlines()[-1][-200:] if err.strip() else ""))
    with open(out_path, "rb") as f:
        sha = hashlib.sha256(f.read()).hexdigest()
    if sha == hashlib.sha256(b"").hexdigest():
        raise Refused("the build produced no image")
    append_jsonl(store, "images.jsonl", {"hash": h, "image_sha256": sha, "tag": tag, "built_in": where,
                                         "at": time.strftime("%Y-%m-%dT%H:%M:%S%z")})
    return sha


def deploy(image_path, prefix, tag, run_args="", timeout=900, sha=None):
    """Load the image into the human VM and (re)start it as the container human-env. -> its image id.
    sha: the image tar's sha256 recorded at build time; the file is refused if it differs."""
    script = """set -eu
docker load >&2
docker rm -f human-env >/dev/null 2>&1 || true
docker run -d --name human-env --restart no %s %s >/dev/null
docker inspect -f '{{.Image}}' human-env
""" % (run_args, shlex.quote(tag))
    with open(image_path, "rb") as f:
        data = f.read()
    if sha and hashlib.sha256(data).hexdigest() != sha:
        raise Refused("the image file changed after the build (want %s)" % sha[:12])
    rc, out, err = run_in(prefix, script, stdin=data, timeout=timeout, limit=4096)
    if rc != 0:
        raise Refused("deploy failed (rc %d): %s" % (rc, err.strip()[-200:]))
    return out.decode().strip()


# ---- CLI -------------------------------------------------------------------------------------

def main():
    ap = argparse.ArgumentParser(description="Issue #9: the human VM's environment from a reviewed definition")
    sub = ap.add_subparsers(dest="cmd")
    f = sub.add_parser("fetch")
    f.add_argument("--exec", required=True)
    f.add_argument("--path", required=True)
    f.add_argument("--into", required=True)
    a = sub.add_parser("approve")
    a.add_argument("--store", required=True)
    a.add_argument("--def", dest="defdir", required=True)
    a.add_argument("--rules", default=defcheck.DEFAULT_RULES)
    a.add_argument("--summary-cmd", default=os.environ.get("HUMAN_SUMMARY_CMD", DEFAULT_SUMMARY))
    a.add_argument("--auto", choices=("yes", "no"), help="TEST ONLY: answer without asking")
    b = sub.add_parser("build")
    b.add_argument("--store", required=True)
    b.add_argument("--hash", required=True)
    b.add_argument("--exec", required=True)
    b.add_argument("--out", required=True)
    b.add_argument("--log", required=True)
    b.add_argument("--no-pull", action="store_true")
    d = sub.add_parser("deploy")
    d.add_argument("--image", required=True)
    d.add_argument("--exec", required=True)
    d.add_argument("--tag", required=True)
    d.add_argument("--run-args", default="")
    d.add_argument("--sha256", help="the image tar's sha256 from images.jsonl")
    hh = sub.add_parser("hash")
    hh.add_argument("dir")
    s = sub.add_parser("status")
    s.add_argument("--store", required=True)
    o = ap.parse_args()
    try:
        if o.cmd == "fetch":
            tree = fetch(o.exec, o.path, o.into)
            print("%s %d files" % (tree_hash(tree), len(tree)))
        elif o.cmd == "approve":
            st, h, _, _ = approve(o.store, o.defdir, defcheck.load_rules(o.rules), o.summary_cmd, o.auto or "ask")
            print("%s %s" % (st, h))
            return 0 if st in ("approved", "same") else 1
        elif o.cmd == "build":
            print(build(o.store, o.hash, o.exec, o.out, o.log, pull=not o.no_pull))
        elif o.cmd == "deploy":
            print(deploy(o.image, o.exec, o.tag, o.run_args, o.sha256))
        elif o.cmd == "hash":
            print(tree_hash(read_tree(o.dir)))
        elif o.cmd == "status":
            for r in approvals(o.store):
                print(json.dumps(r, sort_keys=True))
        else:
            ap.print_help()
            return 2
    except Refused as e:
        print("refused: %s" % e, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
