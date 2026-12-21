#!/bin/bash
# ONEVM=1 (Issue #29): the state of git-fixture.sh's layout as this container sees it.
#   git-state.sh <dir> status   one line: "<sha256 of the listing> <repos+worktrees> <dirty lines>"
#                               (HEAD and `git status --porcelain` of top, its submodule, every
#                               nested clone and worktree, and top's worktree list); with
#                               STATE_LIST=1 the listing itself
#   git-state.sh <dir> fsck     one line: "repos <n> errors <n>" (git fsck --full of top, which
#                               holds every worktree's objects, the submodule and the nested
#                               clones); the error lines go to stderr
set -u
d=$1
repos() {
  echo "$d/top"
  echo "$d/top/sub"
  find "$d/top/vendor" -mindepth 1 -maxdepth 1 -type d -name 'lib-*' | sort
}
case $2 in
  status)
    out=$(
      for r in $(repos) $(find "$d/wt" -mindepth 1 -maxdepth 1 -type d | sort); do
        echo "== ${r#"$d"/} $(git -C "$r" rev-parse HEAD 2>&1)"
        git -C "$r" status --porcelain=v1 -uall 2>&1
      done
      echo "== worktrees"
      git -C "$d/top" worktree list --porcelain 2>&1 | grep -E '^(worktree|HEAD|branch|detached|locked|prunable)'
    )
    [ "${STATE_LIST:-0}" = 1 ] && printf '%s\n' "$out"
    printf '%s %s %s\n' "$(printf '%s\n' "$out" | sha256sum | cut -c1-16)" \
      "$(( $(printf '%s\n' "$out" | grep -c '^== ') - 1 ))" "$(printf '%s\n' "$out" | grep -vc '^==\|^worktree\|^HEAD\|^branch\|^detached\|^locked\|^prunable')"
    ;;
  fsck)
    n=0; e=0
    for r in $(repos); do
      n=$((n + 1))
      if ! o=$(git -C "$r" fsck --full --no-progress 2>&1); then e=$((e + 1)); fi
      b=$(printf '%s\n' "$o" | grep -ciE '^(error|fatal)|corrupt|missing')
      e=$((e + b))
      [ "$b" = 0 ] || printf '%s\n' "$o" | grep -iE '^(error|fatal)|corrupt|missing' | sed "s|^|fsck ${r#"$d"/}: |" >&2
    done
    echo "repos $n errors $e"
    ;;
  *) echo "usage: git-state.sh <dir> status|fsck" >&2; exit 2 ;;
esac
