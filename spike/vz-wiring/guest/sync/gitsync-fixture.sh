#!/bin/bash
# A dev workspace with many git directories (Issue #25), synthetic (no network), at any path:
#   gitsync-fixture.sh DIR [real|small]
# real (the shape of a real workspace, sizes scaled from it):
#   DIR/                  top repo: ~150 tracked files, ~116 MB .git (incompressible blobs in history)
#   DIR/libs/core         submodule, with its own submodule vendor/fmt (2 levels; data in .git/modules)
#   DIR/tools/{a,b}, DIR/services/c, DIR/.local/{d,e}, DIR/.cache/f   independent clones (ignored by top)
#   DIR/third_party/big   a large independent clone (~6,000 files, ~300 commits)
#   DIR/.work/worktrees/wNN  55 worktrees of the top repo (a .git file -> DIR/.git/worktrees/wNN)
# small: the same layout with fewer, smaller pieces (2 clones, 3 worktrees, no large blobs).
# The worktrees' .git files hold DIR as an absolute path: use the same DIR on every side.
# Prints one line: "fixture: <n> .git entries, <files> files, <MB> MB".
set -eu
D=$1
SCALE=${2:-real}
export GIT_AUTHOR_NAME=fixture GIT_AUTHOR_EMAIL=fixture@example.com GIT_COMMITTER_NAME=fixture GIT_COMMITTER_EMAIL=fixture@example.com
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
G="git -c protocol.file.allow=always -c init.defaultBranch=main -c advice.detachedHead=false"
S=$(mktemp -d)
trap 'rm -rf "$S"' EXIT
if [ "$SCALE" = real ]; then NWT=55 BIGBLOBS=29 BIGFILES=6000 BIGCOMMITS=300 CLONES="tools/a tools/b services/c .local/d .local/e .cache/f"
else NWT=3 BIGBLOBS=0 BIGFILES=300 BIGCOMMITS=20 CLONES="tools/a .local/d"; fi

# small_repo DIR NFILES NCOMMITS: text files in a few directories, a short history
small_repo() {
  $G init -q "$1"
  (cd "$1"
   for i in $(seq "$2"); do mkdir -p "src/m$((i % 10))"; echo "line $i of $(basename "$1")" > "src/m$((i % 10))/f$i.txt"; done
   echo "# $(basename "$1")" > README.md
   $G add -A && $G commit -qm "initial"
   for c in $(seq "$3"); do k=$(( (c % $2) + 1 )); echo "change $c" >> "src/m$((k % 10))/f$k.txt"; $G commit -qam "change $c"; done)
}

# the large clone's origin, through fast-import (BIGCOMMITS commits over BIGFILES files)
python3 - "$S/big" "$BIGFILES" "$BIGCOMMITS" <<'EOF'
import os, subprocess, sys
d, nf, nc = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
subprocess.run(["git", "init", "-q", "-b", "main", d], check=True)
p = subprocess.Popen(["git", "-C", d, "fast-import", "--quiet"], stdin=subprocess.PIPE)
w = p.stdin.write
def blob(text):
    b = text.encode()
    return b"data %d\n%s\n" % (len(b), b)
t = 1700000000
for c in range(nc):
    w(b"commit refs/heads/main\ncommitter fixture <fixture@example.com> %d +0000\n" % (t + c))
    w(blob("commit %d" % c))
    if c == 0:
        for i in range(nf):
            w(b"M 644 inline pkg%d/sub%d/file%d.go\n" % (i % 40, i % 7, i))
            w(blob("package p%d\n\n// file %d\nfunc F%d() int { return %d }\n" % (i % 40, i, i, i)))
    else:
        for k in range(20):
            i = (c * 37 + k * 101) % nf
            w(b"M 644 inline pkg%d/sub%d/file%d.go\n" % (i % 40, i % 7, i))
            w(blob("package p%d\n\n// file %d, change %d\nfunc F%d() int { return %d }\n" % (i % 40, i, c, i, c)))
    w(b"\n")
p.stdin.close()
sys.exit(p.wait())
EOF

# the submodules' origins: core (with fmt as its own submodule)
small_repo "$S/fmt" 20 5
small_repo "$S/core" 30 8
(cd "$S/core" && $G submodule add -q "$S/fmt" vendor/fmt && $G commit -qm "add fmt")
for c in $CLONES; do small_repo "$S/$(echo "$c" | tr / _)" 40 10; done

# the top repo
mkdir -p "$D"
$G init -q "$D"
cd "$D"
for i in $(seq 140); do mkdir -p "app/p$((i % 12))"; echo "top $i" > "app/p$((i % 12))/f$i.txt"; done
printf '%s\n' "/tools/" "/services/" "/.local/" "/.cache/" "/third_party/" "/.work/" > .gitignore
echo "# workspace" > README.md
$G add -A && $G commit -qm "initial"
# incompressible blobs in history: the ~116 MB .git of the real workspace (one file, rewritten)
i=0
while [ $i -lt "$BIGBLOBS" ]; do
  head -c 4000000 /dev/urandom > assets.bin
  $G add assets.bin && $G commit -qm "assets $i"
  i=$((i + 1))
done
for c in $(seq 30); do echo "edit $c" >> "app/p$(( (c + 1) % 12))/f$((c + 1)).txt"; $G commit -qam "edit $c"; done
$G submodule add -q "$S/core" libs/core
$G submodule update -q --init --recursive
$G commit -qm "add core"
$G gc -q
for c in $CLONES; do mkdir -p "$(dirname "$c")"; $G clone -q "$S/$(echo "$c" | tr / _)" "$c"; done
mkdir -p third_party
$G clone -q "$S/big" third_party/big
mkdir -p .work/worktrees
for i in $(seq -w 1 "$NWT"); do $G worktree add -q -b "wt-$i" ".work/worktrees/w$i" >/dev/null 2>&1; done
# each clone's origin is gone with $S: no remote left pointing at it
for r in $CLONES third_party/big; do git -C "$r" remote remove origin; done
n=$(find "$D" -maxdepth 4 -name .git | wc -l)
f=$(find "$D" -type f | wc -l)
echo "fixture: $n .git entries, $f files, $(du -sm "$D" | cut -f1) MB"
