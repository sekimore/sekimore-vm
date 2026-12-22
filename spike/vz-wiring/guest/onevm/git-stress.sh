#!/bin/bash
# ONEVM=1 (Issue #29): git from one side for <secs> seconds on git-fixture.sh's layout, while the
# other side does the same from the other container. Each round: a commit in one of this side's
# worktrees (odd for sandbox, even for trusted), git status in top, a commit in one nested clone
# (both sides write the same repositories there), a worktree added and removed in top (both sides
# change top's .git/worktrees), git status in the submodule.
# A git command that fails because another one holds a lock (index.lock, a ref lock) is expected
# and counted as "locked"; any other failure is "other" and its first line goes to stderr (two
# `git worktree add` at once can also fail without a lock: "failed to read .git/worktrees/<other>/
# commondir", git's own race, seen on one host too). The verdict is git-state.sh's, afterwards.
# Prints "rounds <n> ok <n> locked <n> other <n>".
#   git-stress.sh <dir> <sandbox|trusted> <secs>
set -u
d=$1; side=$2; secs=$3
export GIT_AUTHOR_NAME=$side GIT_AUTHOR_EMAIL=$side@example.com
export GIT_COMMITTER_NAME=$side GIT_COMMITTER_EMAIL=$side@example.com
nwt=$(find "$d/wt" -mindepth 1 -maxdepth 1 -type d -name 'wt-*' | wc -l)
nlib=$(find "$d/top/vendor" -mindepth 1 -maxdepth 1 -type d -name 'lib-*' | wc -l)
[ "$nwt" -ge 2 ] && [ "$nlib" -ge 1 ] || { echo "git-stress: no fixture in $d" >&2; exit 2; }
first=1; [ "$side" = trusted ] && first=2
ok=0; locked=0; other=0; rounds=0
err=$(mktemp)
# run <command...>: count the outcome
run() {
  if "$@" > /dev/null 2> "$err"; then ok=$((ok + 1)); return 0; fi
  if grep -qiE '\.lock|unable to lock|cannot lock|another git process' "$err"; then locked=$((locked + 1))
  else other=$((other + 1)); echo "git-stress $side: ${*#git -C } -> $(head -n 1 "$err")" >&2; fi
  return 1
}
end=$(( $(date +%s) + secs ))
while [ "$(date +%s)" -lt "$end" ]; do
  rounds=$((rounds + 1))
  # keep to this side's parity: worktree numbers first, first+2, ...
  n=$(( ((rounds - 1) % ((nwt + 2 - first) / 2)) * 2 + first ))
  w=$d/wt/wt-$n
  echo "$side $rounds" >> "$w/d0/f0.txt"
  run git -C "$w" commit -q -am "$side round $rounds"
  run git -C "$d/top" status --porcelain
  l=$d/top/vendor/lib-$(( (rounds - 1) % nlib + 1 ))
  echo "$side $rounds" > "$l/$side.txt"
  # the second step only after the first: else its error is only the first one's lock
  run git -C "$l" add "$side.txt" && run git -C "$l" commit -q -m "$side round $rounds" -- "$side.txt"
  run git -C "$d/top" worktree add -q --detach "$d/wt/tmp-$side-$rounds" \
    && run git -C "$d/top" worktree remove --force "$d/wt/tmp-$side-$rounds"
  run git -C "$d/top/sub" status --porcelain
done
# a removal that lost a race leaves its worktree: retry those (not counted)
for t in "$d"/wt/tmp-"$side"-*; do
  [ -e "$t" ] || continue
  for _ in 1 2 3 4 5; do git -C "$d/top" worktree remove --force "$t" 2>/dev/null && break; sleep 1; done
done
rm -f "$err"
echo "rounds $rounds ok $ok locked $locked other $other"
