#!/bin/bash
# ONEVM=1 (Issue #29): disk-bound work in one directory, as the dev user in a container. Prints
# "bench.<key> <seconds>" (the median of the timed runs) or "bench.<key> none <why>".
#   create      BENCH_FILES small files written, then `git add -A` and a commit (one run)
#   git-status  `git status` in a repository of BENCH_FILES files (warm: the median of 15)
#   wt-add      `git worktree add` of that repository (the median of 3)
#   npm-ci      `npm ci --offline` from the cache after one `npm install` (the median of 3;
#               the first install, over the network, is npm-install, one run)
#   build       `tsc -p .` of BENCH_TS generated TypeScript files (the median of 3)
#   bench.sh <dir>
set -u
d=$1
FILES=${BENCH_FILES:-20000}
TS=${BENCH_TS:-400}
# a realistic node_modules (several hundred packages); typescript (5, the JavaScript compiler; 7
# is a native one) builds
DEPS=${BENCH_NPM_DEPS-typescript@5 eslint express lodash react react-dom @types/node @types/react webpack}
export GIT_AUTHOR_NAME=bench GIT_AUTHOR_EMAIL=bench@example.com
export GIT_COMMITTER_NAME=bench GIT_COMMITTER_EMAIL=bench@example.com
now() { date +%s.%N; }
# timed <command...>: runs it, prints the seconds it took; 1 when it failed
timed() {
  _t=$(now)
  "$@" > "$d/.last.log" 2>&1 || return 1
  awk -v a="$_t" -v b="$(now)" 'BEGIN { printf "%.3f", b - a }'
}
median() { printf '%s\n' "$@" | sort -n | awk '{ a[NR] = $1 } END { if (NR) print a[int((NR + 1) / 2)] }'; }
last_err() { tail -n 1 "$d/.last.log" 2>/dev/null | cut -c1-120; }
# times <key> <n> <prepare> <command...>: <prepare> (a function, untimed, given the run number),
# then the command, n times. "{}" in the command becomes the run number.
times() {
  _k=$1; _n=$2; _prep=$3; shift 3
  _v=
  for _i in $(seq "$_n"); do
    "$_prep" "$_i" || { echo "bench.$_k none preparing failed: $(last_err)"; return 1; }
    _a=()
    for _w in "$@"; do _a+=("${_w//\{\}/$_i}"); done
    _s=$(timed "${_a[@]}") || { echo "bench.$_k none failed: $(last_err)"; return 1; }
    _v="$_v $_s"
  done
  # shellcheck disable=SC2086 # a list of numbers
  echo "bench.$_k $(median $_v)"
  echo "bench.$_k.runs$_v"
}
nothing() { :; }
no_modules() { rm -rf node_modules; }
no_dist() { rm -rf dist; }

rm -rf "$d"
mkdir -p "$d/repo" || exit 1
r=$d/repo
git init -q "$r"
t=$(now)
i=0
while [ "$i" -lt "$FILES" ]; do
  s=$r/d$((i % 200))
  [ -d "$s" ] || mkdir "$s"
  printf 'bench file %d\n' "$i" > "$s/f$i.txt"
  i=$((i + 1))
done
if ! { git -C "$r" add -A && git -C "$r" commit -q -m bench; }; then echo "bench.create none git add or commit failed"; exit 1; fi
echo "bench.create $(awk -v a="$t" -v b="$(now)" 'BEGIN { printf "%.3f", b - a }')"
git -C "$r" status > /dev/null
times git-status 15 nothing git -C "$r" status --porcelain
times wt-add 3 nothing git -C "$r" worktree add -q -b "b{}" "$d/wt{}"

mkdir -p "$d/app/src"
cd "$d/app" || exit 1
printf '{ "name": "bench-app", "version": "1.0.0", "private": true }\n' > package.json
# shellcheck disable=SC2086 # a list of packages
if [ -z "$DEPS" ]; then
  echo "bench.npm-install none no packages (BENCH_NPM_DEPS is empty)"
elif s=$(timed npm install --no-audit --no-fund --loglevel=error $DEPS); then
  echo "bench.npm-install $s"
else
  echo "bench.npm-install none failed: $(last_err)"
fi
if [ -f package-lock.json ]; then
  times npm-ci 3 no_modules npm ci --offline --no-audit --no-fund --loglevel=error
else
  echo "bench.npm-ci none no package-lock.json"
fi
i=0
while [ "$i" -lt "$TS" ]; do
  printf 'export interface Item%d { id: number; name: string; tags: string[] }\nexport function make%d(n: number): Item%d[] {\n  return Array.from({ length: n }, (_, k) => ({ id: k, name: "item" + k, tags: [String(k %% 7)] }));\n}\n' \
    "$i" "$i" "$i" > "src/m$i.ts"
  i=$((i + 1))
done
printf '{ "compilerOptions": { "target": "es2020", "module": "commonjs", "strict": true, "rootDir": "src", "outDir": "dist", "declaration": true }, "include": ["src"] }\n' > tsconfig.json
if [ -x node_modules/.bin/tsc ]; then
  times build 3 no_dist node_modules/.bin/tsc -p .
else
  echo "bench.build none no typescript in node_modules"
fi
