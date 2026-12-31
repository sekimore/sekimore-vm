#!/usr/bin/env bash
# A person's first day with the zones, as one script (macOS): make the images, start, approve rules, put
# tools and code in, build, take a commit out, stop, start again, withdraw. The commands are those a person
# types, each a row with how long it took. What needs a person (a sign-in, an editor) is not here.
#
#   bash test/walk/walk.sh [--work DIR]
#
# Each command runs with the environment a new terminal has after the exports below. Its folder goes at the end, or with
# --work only the disks in it. It is not the folder of accept-gw.sh, nor one with a person's zone.
# shellcheck disable=SC2034,SC2154,SC2086,SC2016
HERE=$(cd "$(dirname "$0")/../accept" && pwd)
WALK=$(cd "$(dirname "$0")" && pwd)
WORK=$HOME/.sekimore-vm-walk RESULTS=$HERE/results SELF=walk.sh TITLE="A first day with the zones, macOS"
OWN=1; [ "${1:-}" != --work ] || { WORK=$2; OWN=0; }
DISKS=$WORK/vm-gw VMS="gw zone" SVM=
# shellcheck source=SCRIPTDIR/../accept/lib.sh
. "$HERE/lib.sh"
verdict_of() { if [ "$1" = 0 ]; then echo PASS; else echo FAIL; fi; }
at_finish() { [ "$DOWN_FAILED" = 1 ] || rm -rf "${DISKS:?}"; [ "$DOWN_FAILED$OWN" != 01 ] || rm -rf "${WORK:?}"; }

assert_host
N=0
# step <name> <pattern the output must have, or ""> <command as a person types it> [exit code]
step() {
  N=$((N + 1)); _t0=$(date +%s)
  bash -c "$3" </dev/null > "$R/step-$N.log" 2>&1; _c=$?
  _s=$(( $(date +%s) - _t0 ))
  _ok=1; echo "$_c" | grep -qxE "${4:-0}" || _ok=0
  [ -z "$2" ] || grep -qE -- "$2" "$R/step-$N.log" || _ok=0
  # not $? in the arguments: it would be that of the printf before it
  _v=$(verdict_of $((1 - _ok)))
  row "walk.$(printf %02d $N).$1" "$_v" "${_s}s, exit $_c: $ $3 => $(tail -n 14 "$R/step-$N.log" | tr -d '\r' | cut -c1-200)"
  [ $_ok = 1 ]
}
# a step that must fail does: a wrong exit code, a missing text, both; and two that are right
_rows=$ROWS ROWS=$R/control; : > "$ROWS"
{ step code '' 'exit 128'; step text there 'echo here'; step both there 'exit 1'
  step right there 'echo there'; step expected there 'echo there; exit 6' '6|28'; } > /dev/null
_got=$(cut -d' ' -f2 "$ROWS" | tr '\n' ' '); ROWS=$_rows N=0
[ "$_got" = "FAIL FAIL FAIL PASS PASS " ] || die "the steps do not notice a failure: $_got"
row walk.control PASS "a step with a wrong exit code or without its text is a FAIL"
# the same on a terminal, with y typed at the question
yes_step() { step "$1" "$2" "$PY $HERE/at-tty.py '' 'y\\n' $3"; }

export VM=$REPO W=$WORK KIT=$WALK
export SEKIMORE_VM_HOME=$W/home SEKIMORE_VM_DISKS=$W/vm-gw SEKIMORE_VM_VFKIT=$W/bin/vfkit-pinned
export PATH=$VM/target/release:$PATH
[ ! -e "$HOME/.config/sekimore-vm/config.toml" ] || die "this user has settings of their own (~/.config/sekimore-vm/config.toml): not touched"
# as in a person's new terminal: lib.sh names a file that is not there, and `up` refuses one
unset SEKIMORE_VM_CONFIG

# lookup <name>: the first name lookup in each container right after a command returned, as a program
# there does it. trusted first: it was the late one (Issue #138). The time is the lookup's own
lookup() {
  for _z in trusted sandbox; do
    step "$1.$_z" '^[0-9]+\.[0-9.]+ .*[0-9]+ ms$' "sekimore-vm exec $_z -- bash -c 's=\$(date +%s%N); a=\$(getent ahostsv4 $2 | head -n 1); echo \$a \$(( (\$(date +%s%N) - s) / 1000000 )) ms'"
  done
}

# 1. the images
step images '' 'cd $VM && bash test/accept/accept-gw.sh --images-only --work $W' || finish 1
# its results are a part of this run's, and not the newest run
_d=$(ls -d "$RESULTS"/*/ | tail -n 1); _d=${_d%/}; [ "$_d" = "$R" ] || mv "$_d" "$R/images"
SVM=$REPO/target/release/sekimore-vm TOOL=$WORK/bin/sekivm-cable
SEKIMORE_VM_GVPROXY=$(ls -t $W/bin/gvproxy-v* 2>/dev/null | head -n 1); export SEKIMORE_VM_GVPROXY

# 2. start
step up "zone  running.*ctl ok" 'sekimore-vm up' || finish 1
lookup up.lookup github.com
step status.sizes "sandbox" 'sekimore-vm status -v'
step first.open "200" "sekimore-vm exec sandbox -- curl -sS -m 20 -o /dev/null -w '%{http_code}\n' https://github.com/"

# 3. the rules while tools are installed
yes_step approve.setup "rules sandbox +demo .* in force" 'sekimore-vm approve demo --file $KIT/rules.setup.yml'

# 4. the tools
step tools '^all there$' 'sekimore-vm exec sandbox --root -- bash -s < $KIT/setup.sh'

# 5. the code, and what its build takes from github.com, which closes after this
step code.in '' "cd \$VM && git branch -f zone-base HEAD && git bundle create - zone-base | sekimore-vm exec sandbox -- sh -c 'cat > /work/ws.bundle && git clone -b zone-base /work/ws.bundle /work/workspace'"
step fetch '' 'sekimore-vm exec sandbox -- bash -lc "cd /work/workspace && cargo fetch --locked"'

# 6. the rules for work: github.com closes
yes_step approve.work "closes:" 'sekimore-vm approve demo --file $KIT/rules.yml'
step open "200" "sekimore-vm exec sandbox -- curl -sS -m 10 -o /dev/null -w '%{http_code}\n' https://pypi.org/"
step closed "Could not resolve host" 'sekimore-vm exec sandbox -- curl -sS -m 10 https://github.com/' 6
step trusted "200" "sekimore-vm exec trusted -- curl -sS -m 20 -o /dev/null -w '%{http_code}\n' https://github.com/"

# 7. build, docker
step build "test result: ok" 'sekimore-vm exec sandbox -- bash -lc "set -o pipefail; cd /work/workspace && cargo test --locked -p sekimore-vm-api -p sekimore-vm-approve 2>&1 | tail -n 30"'
step python "ok" 'sekimore-vm exec sandbox -- bash -lc "uv run --no-project --with pyyaml python3 -c \"import yaml; print(\\\"ok\\\", yaml.__version__)\""'
step docker "Hello from Docker" 'sekimore-vm exec sandbox -- docker run --rm hello-world'

# 8. Claude Code is there, and what it needs answers; the sign-in is a person's
for _h in api.anthropic.com claude.ai platform.claude.com downloads.claude.ai; do
  step "claude.host.$_h" '^[1-5][0-9][0-9]$' "sekimore-vm exec sandbox -- curl -sS -m 20 -o /dev/null -w '%{http_code}\n' https://$_h/"
done
step login.shell "^/work/workspace$" 'echo "cd /work/workspace; id -un; pwd" | sekimore-vm exec sandbox -- zsh -l'
step claude.there "[0-9]+\.[0-9]+" 'sekimore-vm exec sandbox -- bash -lc "claude --version"'

step shell.claude "^[0-9.]+ \(Claude Code\)" "$PY \$KIT/in-shell.py 'claude --version' 'exit' -- sekimore-vm shell sandbox"

# 9. ssh, as an editor uses it; a file of the run stands in for ~/.ssh/config, which is not touched
step ssh.config "Include" ': > $W/ssh-of-walk && sekimore-vm ssh-config --sandbox --file $W/ssh-of-walk | tee $W/ssh-said && grep "^  Include " $W/ssh-said > $W/ssh-of-walk'
step ssh.check "sekimore-vm.sandbox: ok" 'sekimore-vm ssh-config --check --file $W/ssh-of-walk'
step ssh "^[0-9.]+ \(Claude Code\)" 'ssh -F $W/ssh-of-walk sekimore-vm.sandbox "id -un; cd /work/workspace && claude --version"'

# 10. a commit out
step commit '' 'sekimore-vm exec sandbox -- bash -lc "cd /work/workspace && git switch -q -c try && echo walk > walk.txt && git add walk.txt && git -c user.name=walk -c user.email=walk@example.com commit -q -m walk"'
step code.out "walk.txt" 'cd $VM && sekimore-vm exec sandbox -- git -C /work/workspace bundle create - zone-base..try > /tmp/try.bundle && git fetch /tmp/try.bundle try:zone/try && git log -p zone-base..zone/try'

# stop, start again without a question, everything still there
step down '' 'sekimore-vm down'
step up.again "rules sandbox +demo .* in force" 'sekimore-vm up'
lookup up.again.lookup pypi.org

# a larger disk, by the line a person writes; here in a file of the run, not in ~/.config
step still.there "walk" 'sekimore-vm exec sandbox -- bash -lc "cat /work/workspace/walk.txt && rustc --version && claude --version"'
step down.grow '' 'sekimore-vm down'
step grow.setting 'disk = "200G"' 'printf "[vm]\ndisk = \"200G\"\n" > $W/config.toml && cat $W/config.toml'
export SEKIMORE_VM_CONFIG=$W/config.toml
step up.grow "zone  running.*disk 200 GiB" 'sekimore-vm up'
step grow.inside "/work$" 'sekimore-vm exec sandbox -- df -h / /work'
step restart.gw "rules sandbox +demo .* in force" 'sekimore-vm restart gw'
lookup restart.gw.lookup pypi.org
step grow.still.there "walk" 'sekimore-vm exec sandbox -- bash -lc "cat /work/workspace/walk.txt && rustc --version && claude --version"'
step still.closed "Could not resolve host" 'sekimore-vm exec sandbox -- curl -sS -m 10 https://github.com/' 6
step refused "github.com" "python3 \$VM/test/accept/ctl.py \$W/home/run/gw.sock 30 'sekimore-gw records tenant/sandbox/first | grep refused'"
step ssh.remove '' 'sekimore-vm ssh-config --remove && rm -f $W/ssh-of-walk $W/ssh-said'
step withdraw "both zones are closed" 'sekimore-vm approve demo --withdraw'
step all.closed '' 'sekimore-vm exec sandbox -- curl -sS -m 10 https://pypi.org/' '6|28'
step down.last '' 'sekimore-vm down'
(cd "$REPO" && git branch -q -D zone-base zone/try); rm -f "/tmp/try.bundle"; rm -rf "${WORK:?}/home/approvals"
finish 0
