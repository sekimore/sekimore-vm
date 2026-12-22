#!/bin/bash
# ONEVM=1 (Issue #29): a realistic git layout in the shared folder, made offline (file:// only):
#   <dir>/top                 the project: FIX_FILES files in 50 directories, a submodule "sub"
#   <dir>/top/vendor/lib-<i>  FIX_NESTED nested clones (ignored by top), each its own repository
#   <dir>/wt/wt-<i>           FIX_WORKTREES worktrees of top, one branch each
#   <dir>/src/*               the origins of the submodule and the nested clones
# Prints "repos <n> worktrees <n> files <n> in <s>s". Runs as the dev user in a container.
#   git-fixture.sh <dir>
set -eu
d=$1
FILES=${FIX_FILES:-3000}
NESTED=${FIX_NESTED:-4}
WORKTREES=${FIX_WORKTREES:-12}
export GIT_AUTHOR_NAME=spike GIT_AUTHOR_EMAIL=spike@example.com
export GIT_COMMITTER_NAME=spike GIT_COMMITTER_EMAIL=spike@example.com
g() { git -c init.defaultBranch=main -c protocol.file.allow=always "$@"; }
t0=$(date +%s)
rm -rf "$d"
mkdir -p "$d/src"

# mkrepo <path> <files>: a repository with that many small files in 50 directories, one commit
mkrepo() {
  local k=0 sub
  g init -q "$1"
  while [ "$k" -lt "$2" ]; do
    sub=$1/d$((k % 50))
    [ -d "$sub" ] || mkdir "$sub"
    printf 'file %d of %s\nline two\n' "$k" "$1" > "$sub/f$k.txt"
    k=$((k + 1))
  done
  g -C "$1" add -A
  g -C "$1" commit -q -m "fixture $(basename "$1")"
}

mkrepo "$d/src/sub" 200
i=1
while [ "$i" -le "$NESTED" ]; do mkrepo "$d/src/lib-$i" 300; i=$((i + 1)); done
mkrepo "$d/top" "$FILES"
printf 'vendor/\n' > "$d/top/.gitignore"
g -C "$d/top" submodule add -q "file://$d/src/sub" sub
g -C "$d/top" add .gitignore
g -C "$d/top" commit -q -m "submodule and ignore vendor"
mkdir -p "$d/top/vendor" "$d/wt"
i=1
while [ "$i" -le "$NESTED" ]; do g clone -q "file://$d/src/lib-$i" "$d/top/vendor/lib-$i"; i=$((i + 1)); done
i=1
while [ "$i" -le "$WORKTREES" ]; do g -C "$d/top" worktree add -q -b "wt-$i" "$d/wt/wt-$i"; i=$((i + 1)); done
echo "repos $((NESTED + 2)) worktrees $WORKTREES files $((FILES + 200 + 300 * NESTED)) in $(( $(date +%s) - t0 ))s"
