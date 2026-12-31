# shellcheck shell=bash
# Signatures of git in the sandbox with a key of the host's ssh-agent, sourced by accept-gw.sh after
# approve.sh: whose functions and files it uses. The agent and its key are made here and end here; the
# daemon runs with them, never with the agent of the person whose Mac this is (test_sign.py). macOS only:
# Windows has one agent for all, the person's.
# shellcheck disable=SC2154,SC2319

SI_WAS_CONFIG=${SEKIMORE_VM_CONFIG:-}
SI_SOCK=$AP_DIR/agent SI_KEY=$AP_DIR/sign-key
rm -f "$SI_SOCK" "$SI_KEY" "$SI_KEY.pub"
# from here on no other agent, also when this one does not start
export SSH_AUTH_SOCK=$SI_SOCK SEKIMORE_VM_CONFIG=$AP_DIR/settings.toml
SIGN_PID=$(ssh-agent -s -a "$SI_SOCK" 2>/dev/null | sed -n 's/.*SSH_AGENT_PID=\([0-9]*\);.*/\1/p')
ssh-keygen -q -t ed25519 -N '' -C accept -f "$SI_KEY" && ssh-add -q "$SI_KEY" 2>/dev/null
rm -f "$SI_KEY"   # the agent has it
SI_FP=$(ssh-keygen -lf "$SI_KEY.pub" | cut -d' ' -f2); SI_PUB=$(cut -d' ' -f1,2 "$SI_KEY.pub")
cp "$HERE/small.toml" "$SEKIMORE_VM_CONFIG"; printf '\n[git_signing]\nkey = "%s"\n' "$SI_FP" >> "$SEKIMORE_VM_CONFIG"

# the lines of the host's log for signatures
si_log() { grep -c "signed sha[0-9]*:.* at [0-9]" "$VMHOME/log/daemon.log"; }
# si_rules <a line for signing, or nothing>: approved by its whole version. SI_TEXT: what was shown
si_rules() {
  printf 'name: accept\nallow_domains:\n  - %s\n%s' "$ALLOW" "$1" > "$AP_FILE"
  SI_TEXT=$(svm approve accept --file "$AP_FILE" </dev/null)
  svm approve accept --file "$AP_FILE" --id "$(ap_id "$SI_TEXT")"
}
# si_bundle <zone>
si_bundle() { ex gw "curl -sS -m 30 --unix-socket /run/sekimore-gw/api.sock http://localhost/v1/tenants/$1/bundle" 40 > "$AP_DIR/bundle.json"; }
# si_files <zone> [file]: the files of that bundle, or the one, as they are into the zone's container;
# its git takes them in
si_files() {
  "$SVM" exec "$1" --root -- python3 -c '
import base64, json, os, subprocess, sys
b = json.load(sys.stdin)
os.makedirs(b["folder"], exist_ok=True)
files = [f for f in b["files"] if f["path"] in sys.argv[1:] or not sys.argv[1:]]
for f in files:
    p = os.path.join(b["folder"], f["path"])
    open(p, "wb").write(base64.b64decode(f["content_base64"]))
    os.chmod(p, int(f["mode"], 8))
subprocess.run(["git", "config", "--system", "include.path", b["folder"] + "/gitconfig"], check=True)
print("ok" if files else "none", len(files))' ${2:+"$2"} < "$AP_DIR/bundle.json" 2>&1
}
# si_commit <zone>: a commit as the zone's user, with no setting of its own. "exit <code>, <what
# verify-commit says of it with the key's public half>, <what git said>"
si_commit() {
  "$SVM" exec "$1" -- bash -s -- "$SI_PUB" 2>&1 <<'G' | tr '\n' ' '
export GIT_AUTHOR_NAME=accept GIT_AUTHOR_EMAIL=accept@example.org GIT_COMMITTER_NAME=accept GIT_COMMITTER_EMAIL=accept@example.org
d=$(mktemp -d) && cd "$d" && git init -q . 2>/dev/null || exit 1
o=$(timeout 60 git commit --allow-empty -m accept 2>&1); c=$?
echo "accept@example.org $1" > allowed
v=$(git -c gpg.ssh.allowedSignersFile="$d/allowed" verify-commit HEAD 2>&1 | head -n 1)
echo "exit $c, $v, $o"
cd / && rm -rf "${d:?}"
G
}

si_rows() {
  _r=$(svm down); _r=$(svm up); _c=$?; _rd=$(zn ready 110)
  si_rules "git_signing: true
" >/dev/null; _c1=$?
  # the host tries again every 30 s at most when the gateway did not take its stream yet
  for _i in $(seq 40); do _s=$(svm status | grep '^signing'); [ "$_s" = 'signing  on' ] && break; sleep 1; done
  si_bundle sandbox
  _f=$(si_files sandbox); _f2=$(si_files trusted)
  _n0=$(si_log); _g=$(si_commit sandbox); _n1=$(si_log)
  [ $_c = 0 ] && [ "$_rd" = ok ] && [ $_c1 = 0 ] && [[ $SI_TEXT == *sandbox*git_signing*"$SI_FP"* ]] && [ "$_s" = 'signing  on' ] \
    && [[ $_g == "exit 0, Good \"git\" signature for accept@example.org with ED25519 key $SI_FP,"* ]] && [ "$_n1" = $((_n0 + 1)) ]
  row sign.sandbox "$(verdict_of $?)" "a commit in sandbox with a key that only the host's agent has: $_g; the host's log had $_n0 signatures, then $_n1; status: $_s; files: $_f; approve exit $_c1: $(printf '%s\n' "$SI_TEXT" | grep git_signing)"
  # those files name sandbox's gateway; then with its own, which says that this zone has none
  _g=$(si_commit trusted); si_bundle trusted; _f3=$(si_files trusted services.json); _g2=$(si_commit trusted); _n2=$(si_log)
  [[ $_g == 'exit 128, '* && $_f2 == ok* ]] && [[ $_g2 == 'exit 128, '*'git_signing is not in its approved rules'* && $_f3 == 'ok 1' ]] && [ "$_n2" = "$_n1" ]
  row sign.trusted "$(verdict_of $?)" "the same files in trusted, whose rules cannot have it: $_g; and at its own gateway: $_g2; signatures in the host's log: $_n2; files: $_f2, $_f3"

  si_rules '' >/dev/null; _c=$?; _h=$(https $SB); _g=$(si_commit sandbox); _n3=$(si_log)
  [ $_c = 0 ] && ok23 "$_h" && [[ $_g == 'exit 128, '* ]] && [ "$_n3" = "$_n1" ]
  row sign.no-rule "$(verdict_of $?)" "rules without git_signing, in the same container: $_g; it still reaches https://$ALLOW/: $_h; signatures in the host's log: $_n3; approve exit $_c"
}
# this agent with this one key, or no row is of any worth
SI_HAS=$(ssh-add -L 2>/dev/null | cut -d' ' -f1,2)
if [ -n "$SIGN_PID" ] && [ -n "$SI_PUB" ] && [ "$SI_HAS" = "$SI_PUB" ]; then si_rows
else for _k in sandbox trusted no-rule; do row "sign.$_k" FAIL "not checked: the throwaway ssh-agent did not start or has not its one key"; done; fi

# as before: the image's own rules, the containers without the files, a daemon without that agent
_r=$(svm approve accept --withdraw)
for _z in sandbox trusted; do svm exec $_z --root -- sh -c 'git config --system --unset-all include.path; rm -rf /opt/sekimore/gateway'; done
rm -f "$AP_DIR/settings.toml" "$AP_DIR/bundle.json" "$SI_KEY.pub"
if [ -n "$SI_WAS_CONFIG" ]; then SEKIMORE_VM_CONFIG=$SI_WAS_CONFIG; else unset SEKIMORE_VM_CONFIG; fi
unset SSH_AUTH_SOCK
_o=$(gw own-rules 60); _r=$(svm down); _r=$(svm up); _c=$?; _rd=$(zn ready 110)
[ -z "$SIGN_PID" ] || kill "$SIGN_PID" 2>/dev/null; SIGN_PID=
for _i in $(seq 20); do _h=$(https $SB); ok23 "$_h" && break; sleep 1; done
[ $_c = 0 ] && [ "$_rd" = ok ] && ok23 "$_h"; row sign.back "$(verdict_of $?)" "the image's own rules and no agent again: $_h; gateway.yml $_o; containers $_rd"
