# shellcheck shell=bash
# Signatures of git in the sandbox with a key of the host's ssh-agent, sourced by accept-gw.sh after
# approve.sh: whose functions and files it uses. The agent and its key are made here and end here; the
# daemon runs with them, and not with the agent of the person whose Mac this is. macOS only: Windows has
# one agent for all, the person's.
# shellcheck disable=SC2154,SC2319

SI_WAS_CONFIG=${SEKIMORE_VM_CONFIG:-} SI_WAS_AGENT=${SSH_AUTH_SOCK:-}
SI_SOCK=$AP_DIR/agent SI_KEY=$AP_DIR/sign-key
rm -f "$SI_SOCK" "$SI_KEY" "$SI_KEY.pub"
SIGN_PID=$(ssh-agent -s -a "$SI_SOCK" | sed -n 's/.*SSH_AGENT_PID=\([0-9]*\);.*/\1/p')
ssh-keygen -q -t ed25519 -N '' -C accept -f "$SI_KEY" && SSH_AUTH_SOCK=$SI_SOCK ssh-add -q "$SI_KEY" 2>/dev/null
rm -f "$SI_KEY"   # the agent has it
SI_FP=$(ssh-keygen -lf "$SI_KEY.pub" | cut -d' ' -f2); SI_PUB=$(cut -d' ' -f1,2 "$SI_KEY.pub")
export SSH_AUTH_SOCK=$SI_SOCK SEKIMORE_VM_CONFIG=$AP_DIR/settings.toml
printf '[git_signing]\nkey = "%s"\n' "$SI_FP" > "$SEKIMORE_VM_CONFIG"

# the lines of the host's log for signatures
si_log() { grep -c "signed sha[0-9]*:.* at [0-9]" "$VMHOME/log/daemon.log"; }
# si_rules <a line for signing, or nothing>: approved by its whole version. SI_TEXT: what was shown
si_rules() {
  printf 'name: accept\nallow_domains:\n  - %s\n%s' "$ALLOW" "$1" > "$AP_FILE"
  SI_TEXT=$(svm approve accept --file "$AP_FILE" </dev/null)
  svm approve accept --file "$AP_FILE" --id "$(ap_id "$SI_TEXT")"
}
# the bundle's files of the sandbox's tenant, as they are, into a container; its git takes them in
si_files() {
  "$SVM" exec "$1" --root -- python3 -c '
import base64, json, os, subprocess, sys
b = json.load(sys.stdin)
os.makedirs(b["folder"], exist_ok=True)
for f in b["files"]:
    p = os.path.join(b["folder"], f["path"])
    open(p, "wb").write(base64.b64decode(f["content_base64"]))
    os.chmod(p, int(f["mode"], 8))
subprocess.run(["git", "config", "--system", "include.path", b["folder"] + "/gitconfig"], check=True)
print("ok", len(b["files"]))' < "$AP_DIR/bundle.json" 2>&1
}
# si_commit <zone>: a commit as the zone's user, with no setting of its own. "exit <code>, <what
# verify-commit says of it with the key's public half>, <what git said>"
si_commit() {
  "$SVM" exec "$1" -- bash -s -- "$SI_PUB" 2>&1 <<'G' | oneline
export GIT_AUTHOR_NAME=accept GIT_AUTHOR_EMAIL=accept@example.org GIT_COMMITTER_NAME=accept GIT_COMMITTER_EMAIL=accept@example.org
d=$(mktemp -d) && cd "$d" && git init -q . 2>/dev/null || exit 1
o=$(timeout 60 git commit --allow-empty -m accept 2>&1); c=$?
echo "accept@example.org $1" > allowed
v=$(git -c gpg.ssh.allowedSignersFile="$d/allowed" verify-commit HEAD 2>&1 | head -n 1)
echo "exit $c, $v, $o"
cd / && rm -rf "${d:?}"
G
}

_r=$(svm down); _r=$(svm up); _c=$?; _rd=$(zn ready 110)
_o=$(si_rules "git_signing: true
"); _c1=$?
# the host tries again every 30 s at most when the gateway did not take its stream yet
for _i in $(seq 40); do _s=$(svm status | grep '^signing'); [ "$_s" = 'signing  on' ] && break; sleep 1; done
ex gw 'curl -sS -m 30 --unix-socket /run/sekimore-gw/api.sock http://localhost/v1/tenants/sandbox/bundle' 40 > "$AP_DIR/bundle.json"
_f=$(si_files sandbox); _f2=$(si_files trusted)
_n0=$(si_log); _g=$(si_commit sandbox); _n1=$(si_log)
[ $_c = 0 ] && [ "$_rd" = ok ] && [ $_c1 = 0 ] && ap_has "$SI_TEXT" "sandbox +git_signing .*$SI_FP" && [ "$_s" = 'signing  on' ] \
  && [[ $_g == "exit 0, Good \"git\" signature for accept@example.org with ED25519 key $SI_FP,"* ]] && [ "$_n1" = $((_n0 + 1)) ]
row sign.sandbox "$(verdict_of $?)" "a commit in sandbox with a key that only the host's agent has: $_g; the host's log had $_n0 signatures, then $_n1; status: $_s; files: $_f; approve exit $_c1: $(printf '%s\n' "$SI_TEXT" | grep git_signing)"
_g=$(si_commit trusted); _n2=$(si_log)
[[ $_g == 'exit 128, '* && $_f2 == ok* ]] && [ "$_n2" = "$_n1" ]
row sign.trusted "$(verdict_of $?)" "the same files in trusted, whose rules cannot have it: $_g; signatures in the host's log: $_n2; files: $_f2"

_o=$(si_rules ''); _c=$?; _h=$(https $SB); _g=$(si_commit sandbox); _n3=$(si_log)
[ $_c = 0 ] && ok23 "$_h" && [[ $_g == 'exit 128, '* ]] && [ "$_n3" = "$_n1" ]
row sign.no-rule "$(verdict_of $?)" "rules without git_signing, in the same container: $_g; it still reaches https://$ALLOW/: $_h; signatures in the host's log: $_n3; approve exit $_c"

# as before: the image's own rules, the containers without the files, a daemon without that agent
_r=$(svm approve accept --withdraw)
for _z in sandbox trusted; do svm exec $_z --root -- sh -c 'git config --system --unset-all include.path; rm -rf /opt/sekimore/gateway'; done
rm -f "$AP_DIR/settings.toml" "$AP_DIR/bundle.json" "$SI_KEY.pub"
if [ -n "$SI_WAS_CONFIG" ]; then SEKIMORE_VM_CONFIG=$SI_WAS_CONFIG; else unset SEKIMORE_VM_CONFIG; fi
if [ -n "$SI_WAS_AGENT" ]; then SSH_AUTH_SOCK=$SI_WAS_AGENT; else unset SSH_AUTH_SOCK; fi
_o=$(gw own-rules 60); _r=$(svm down); _r=$(svm up); _c=$?; _rd=$(zn ready 110)
kill "$SIGN_PID" 2>/dev/null; SIGN_PID=
for _i in $(seq 20); do _h=$(https $SB); ok23 "$_h" && break; sleep 1; done
[ $_c = 0 ] && [ "$_rd" = ok ] && ok23 "$_h"; row sign.back "$(verdict_of $?)" "the image's own rules and no agent again: $_h; gateway.yml $_o; containers $_rd"
