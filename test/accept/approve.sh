# shellcheck shell=bash
# A person's approval of a project's rules (Issue #97), sourced by accept-gw.sh: rows-rules.ps1's rows on
# macOS, and those that need a terminal. The gateway takes the image's own rules again at the end.
# shellcheck disable=SC2154,SC2016,SC2086,SC2319,SC2012

AP_DIR=$WORK/approve
mkdir -p "$AP_DIR"
AP_FILE=$AP_DIR/config.yml
# settings of its own, with the sizes the disks have
AP_WAS_CONFIG=$SEKIMORE_VM_CONFIG
export SEKIMORE_VM_CONFIG=$AP_DIR/settings.toml
cp "$HERE/small.toml" "$SEKIMORE_VM_CONFIG"

ap_has() { printf '%s\n' "$1" | grep -qE -- "$2"; }
# the whole version, as the command that is printed has it; status shows its first 12 digits
ap_id() { _i=$(printf '%s\n' "$1" | sed -nE 's/.*--id ([0-9a-f]{64})([^0-9a-f].*)?$/\1/p' | head -n 1); echo "${_i:-none}"; }
ap_force() { ap_has "$1" "^rules sandbox +accept $2 in force" && ap_has "$1" "^rules trusted +accept $2 in force"; }
# what the gateway itself has, not what the CLI says: tenant, state, allowed names, approved version
ap_tenants() {
  _j=$(ex gw 'curl -sS -m 20 --unix-socket /run/sekimore-gw/api.sock http://localhost/v1/tenants' 30)
  printf '%s' "$_j" | json_get '", ".join("%s %s %s %s" % (t["name"], t["state"], t["allow_domains"], ((t.get("applied") or {}).get("approval_id") or "none")[:12]) for t in sorted(s["tenants"], key=lambda t: t["name"]))' || echo "not known: $_j"
}
AP_CLOSED='sandbox stopped 0 none, trusted stopped 0 none'
# what each zone gets of the allowed host, the host of trusted only and the denied one, by DNS and by
# https; the wires and, right after, the gw VM itself work, or "closed" would prove nothing
ap_net() { _o=$(zn "net $ALLOW $TRUSTED_ONLY $DENIED $IP ${IP2:-$IP}" 60); echo "$_o, $(gw "direct $ALLOW" 30)"; }
# ap_want <allowed host> <trusted's own: sandbox> <the same: trusted> <denied host>
ap_want() { echo "sandbox $ALLOW $1, sandbox $TRUSTED_ONLY $2, sandbox $DENIED $4, trusted $ALLOW $1, trusted $TRUSTED_ONLY $3, trusted $DENIED $4, wires ok, gw VM ok"; }
# ap_mode <path>: its mode and owner, and "acl" when others have access by a list
ap_mode() { echo "$(stat -f '%Lp %Su' "$1" 2>&1)$(ls -lde "$1" | tail -n +2 | grep -q . && echo ' acl')"; }
ap_tty() { "$PY" "$HERE/at-tty.py" "$1" "$2" "$SVM" approve accept --file "$AP_FILE" 2>&1; }
# ap_yml [<line after the allowed host>]
ap_yml() { printf 'name: accept\nallow_domains:\n  - %s\n%strusted:\n  add: [%s]\n' "$ALLOW" "${1:-}" "$TRUSTED_ONLY" > "$AP_FILE"; }

# ap_files: what each container has of its gateway (zone.sh files), in one line
ap_files() { zn files 130 | tr '\n' ',' | sed 's/,$//; s/,/, /g'; }
# ap_fine <that>: both use their own files, and not the same certificate
ap_fine() { ap_has "$1" '^sandbox [0-9a-f]{8} [0-9]+ ok, trusted [0-9a-f]{8} [0-9]+ ok$' && [ "$(echo "$1" | cut -d' ' -f2)" != "$(echo "$1" | cut -d' ' -f6)" ]; }

AP_YES=$(ap_want yes no yes no)
AP_NONE=$(ap_want closed closed closed closed)
ap_yml
_r=$(svm approve accept --file "$AP_FILE" </dev/null); _c=$?
ID=$(ap_id "$_r"); SHORT=$(printf %.12s "$ID"); _n=$(ap_net)
[ $_c = 1 ] && ap_has "$_r" 'both zones +allow_domains +[^ ]+ +\(line 3\)' && ap_has "$_r" 'trusted +trusted\.add' && ap_has "$_r" 'not supported yet' \
  && ap_has "$_r" 'now +sandbox open by the image' && ap_has "$_r" '^opens [0-9]+ \(wildcards 0\)' && [ "$ID" != none ] && [ "$_n" = "$AP_YES" ]
row rules.look "$(verdict_of $?)" "without a terminal: exit $_c, the changes and the version ($ID) are shown, the zones still get what the image's own rules give: $_n; $_r"

_r=$(svm approve accept --file "$AP_FILE" --id "$SHORT"); _c=$?; _t=$(ap_tenants)
[ $_c = 1 ] && ap_has "$_r" 'not the one given' && ! ap_has "$_t" "$SHORT"
row rules.whole-version "$(verdict_of $?)" "the 12 digits shown approve nothing: exit $_c, $_r; the gateway: $_t"

# --- the question, on a terminal
_r=$(ap_tty '' 'n\n'); _c=$?; _t=$(ap_tenants)
_r2=$(ap_tty '' '\n'); _c2=$?; _t2=$(ap_tenants)
[ $_c = 1 ] && [ $_c2 = 1 ] && ap_has "$_r" '^approve\? \[y/N\] ' && ap_has "$_r" 'not approved, nothing changed' && ap_has "$_r2" 'not approved, nothing changed' \
  && ! ap_has "$_t$_t2" "$SHORT"
row rules.tty.no "$(verdict_of $?)" "on a terminal, n and Enter alone approve nothing: exit $_c and $_c2; the gateway: $_t2; the screen: $_r"
_r=$(ap_tty 'y\n' 'n\n'); _c=$?; _t=$(ap_tenants)
[ $_c = 1 ] && ap_has "$_r" 'not approved, nothing changed' && ! ap_has "$_t" "$SHORT"
row rules.tty.typed-ahead "$(verdict_of $?)" "y and Enter typed before the question do not answer it, the n after it does: exit $_c; the gateway: $_t; the screen: $_r"
_t0=$(date +%s)
_r=$(ap_tty '' 'y\n'); _c=$?; _s=$(( $(date +%s) - _t0 ))
_n=$(ap_net); _r2=$(svm status)
[ $_c = 0 ] && ap_force "$_r2" "$SHORT" && [ "$_n" = "$AP_YES" ]
row rules.tty.yes "$(verdict_of $?)" "y after the question: in force, ${_s}s in all: $_n; exit $_c"

# --- withdrawn, and approved again by the whole version
_r=$(svm approve accept --withdraw); _c=$?; _t=$(ap_tenants)
_r2=$(svm approve accept --file "$AP_FILE" --id "$ID"); _c2=$?; _n=$(ap_net)
[ $_c = 0 ] && [ "$_t" = "$AP_CLOSED" ] && [ $_c2 = 0 ] && ap_force "$_r2" "$SHORT" && [ "$_n" = "$AP_YES" ]
row rules.approve "$(verdict_of $?)" "withdrawn (exit $_c: $_t), then approved by the id: exit $_c2, $_n"
AP_F=$(ap_files); ap_fine "$AP_F"
row files.approve "$(verdict_of $?)" "after an approval each container uses the files of its own gateway (certificate, init): $AP_F"

# --- connections that are open when the rules change: one per zone, trusted's own host, and from the gw
# VM itself to the same two hosts, which nobody closes
zone_now() { ex zone 'date +%s.%N' 10; }
# ap_cut <what keep printed> <the zone VM's clock before the change>: seconds until it was cut, "open" when it was answered since, or why not
ap_cut() {
  case $1 in
    'open '*' cut '*) awk -v l="$1" -v t="$2" 'BEGIN { n = split(l, w, " "); for (i = 1; i < n; i++) if (w[i] == "cut") { d = w[i + 1] - t; if (d < 0) print "cut before"; else printf "%.1f\n", d; exit } }' ;;
    'open '*' at '*) awk -v l="$1" -v t="$2" 'BEGIN { n = split(l, w, " "); print (w[n] > t + 0) ? "open" : "no answer since" }' ;;
    *) echo "never open: $1" ;;
  esac
}
# ap_soon <seconds, or a word> <seconds the command took>: within 2 s of its end
ap_soon() { case $1 in [0-9]*) awk -v c="$1" -v d="$2" 'BEGIN { exit !(c <= d + 2) }' ;; *) return 1 ;; esac; }
gw "keep a $ALLOW" >/dev/null; gw "keep o $TRUSTED_ONLY" >/dev/null; AP_GW=$(gw service); zn "keep $SB s $ALLOW $IP" >/dev/null; zn "keep $TR t $ALLOW $IP" >/dev/null; zn "keep $TR own $TRUSTED_ONLY ${IP2:-$IP}" >/dev/null
sleep 5
printf 'name: accept\nallow_domains:\n  - %s\n' "$ALLOW" > "$AP_FILE"
_i2=$(ap_id "$(svm approve accept --file "$AP_FILE" </dev/null)")
_t0=$(zone_now); _r=$(svm approve accept --file "$AP_FILE" --id "$_i2"); _c=$?; _t1=$(zone_now)
_d1=$(awk "BEGIN { printf \"%.1f\", $_t1 - $_t0 }"); sleep 5
_w=$(zn "kept $TR own"); _k1=$(ap_cut "$_w" "$_t0"); _g=$(ap_cut "$(gw "kept o")" 0); _v=$(gw service)
 _k2=$(ap_cut "$(zn "kept $SB s")" "$_t0"); _k3=$(ap_cut "$(zn "kept $TR t")" "$_t0")
[ $_c = 0 ] && ap_soon "$_k1" "$_d1" && [ "$_k2" = open ] && [ "$_k3" = open ] && [ "$_g" = open ] && [ "$_v" = "$AP_GW" ]
row rules.open.taken-away "$(verdict_of $?)" "an approval takes $TRUSTED_ONLY away while trusted has a connection to it: cut after ${_k1}s (approve took ${_d1}s, exit $_c); those to $ALLOW, still allowed: sandbox $_k2, trusted $_k3; the gw VM's own to $TRUSTED_ONLY: $_g; the gateway ran on: $AP_GW, $_v; the one that was cut: $_w"
_t0=$(zone_now); _r=$(svm approve accept --withdraw); _c=$?; _t1=$(zone_now)
_d1=$(awk "BEGIN { printf \"%.1f\", $_t1 - $_t0 }"); sleep 5
_s1=$(zn "kept $SB s"); _k2=$(ap_cut "$_s1" "$_t0"); _k3=$(ap_cut "$(zn "kept $TR t")" "$_t0"); _g=$(ap_cut "$(gw "kept a")" 0); _v=$(gw service); _t=$(ap_tenants)
[ $_c = 0 ] && ap_soon "$_k2" "$_d1" && ap_soon "$_k3" "$_d1" && [ "$_g" = open ] && [ "$_v" = "$AP_GW" ] && [ "$_t" = "$AP_CLOSED" ]
row rules.open.withdraw "$(verdict_of $?)" "a withdrawal while both zones have a connection to $ALLOW: sandbox cut after ${_k2}s, trusted after ${_k3}s (withdraw took ${_d1}s, exit $_c); the gw VM's own to the same host: $_g; the gateway ran on: $AP_GW, $_v, $_t; sandbox's: $_s1"
gw 'unkeep a' >/dev/null; gw 'unkeep o' >/dev/null; for _x in "$SB s" "$TR t" "$TR own"; do zn "unkeep $_x" >/dev/null; done
ap_yml; _r=$(svm approve accept --file "$AP_FILE" --id "$ID") || note "approve again: $_r"

_a=$VMHOME/approvals; _m1=$(ap_mode "$_a"); _m2=$(ap_mode "$_a/key"); _me=$(id -un)
[ "$_m1" = "700 $_me" ] && [ "$_m2" = "600 $_me" ]
row rules.key-mode "$(verdict_of $?)" "approvals/ and the key in it are this user's only: $_m1, key $_m2"
chmod 644 "$_a/key"; _r=$(svm up); _c=$?; chmod 600 "$_a/key"
[ $_c = 1 ] && ap_has "$_r" 'others may know the key'
row rules.key-readable "$(verdict_of $?)" "a key that others can read is refused: up exits $_c, $_r"

ap_yml "$(printf '  - %s' "$DENIED")
"
_r=$(svm status); _n=$(ap_net)
ap_force "$_r" "$SHORT" && ap_has "$_r" 'waits for you: sekimore-vm approve accept' && [ "$_n" = "$AP_YES" ]
row rules.request "$(verdict_of $?)" "the project's file now asks for $DENIED, nobody approved it: $_n; status: $_r"

# a wire may need some seconds to be connected again. Until then nothing gets through, and nothing more than allowed
_r=$(svm restart gw); _c=$?; _t0=$(date +%s); _more=no; _n1=
_o=$(zn "first $ALLOW $TRUSTED_ONLY $DENIED $IP ${IP2:-$IP}" 60); _f=${_o%% | *}; _n="${_o#* | }, $(gw "direct $ALLOW" 30)"
[ $_c = 0 ] && [[ $_f == 'sandbox ok query 1, '*', trusted ok query 1, '* ]]
row rules.restart-gw.first "$(verdict_of $?)" "restart gw returns once both zones can use their network: the first DNS query of each is answered: $_f; exit $_c; in the gw VM, seconds after its boot: $(ex gw "journalctl -b -o short-monotonic --no-pager -u sekimore-gw -u sekivm-fwd@a -u sekivm-fwd@b | grep -E 'Started|connected' | cut -c1-150 | tail -n 8" 20)"
for _i in $(seq 10); do
  [ "$_i" = 1 ] || _n=$(ap_net)
  [ "$_n" = "$AP_YES" ] && break
  _n1=${_n1:-$_n}
  ap_has "$_n" "(sandbox ($TRUSTED_ONLY|$DENIED)|trusted $DENIED) (yes|odd)" && _more="$_n"
  [ $(( $(date +%s) - _t0 )) -lt 15 ] || break
done
[ $_c = 0 ] && ap_force "$_r" "$SHORT" && [ "$_n" = "$AP_YES" ] && [ "$_more" = no ]
row rules.restart-gw "$(verdict_of $?)" "after restart gw the approved version is in force again, nobody asked: exit $_c, $(( $(date +%s) - _t0 ))s after it returned: $_n; more than allowed before: $_more${_n1:+; the first look: $_n1}"

# the gateway makes new certificates at each start; the containers run on
_f=$(ap_files); ap_fine "$_f" && [ "$(echo "$_f" | cut -d' ' -f3,7)" = "$(echo "$AP_F" | cut -d' ' -f3,7)" ] \
  && [ "$(echo "$_f" | cut -d' ' -f2)" != "$(echo "$AP_F" | cut -d' ' -f2)" ] && [ "$(echo "$_f" | cut -d' ' -f6)" != "$(echo "$AP_F" | cut -d' ' -f6)" ]
row files.restart-gw "$(verdict_of $?)" "after restart gw the containers, which ran on, trust the new certificates and not the old ones: $AP_F; then $_f"

_o=$(svm down); _c0=$?; _r=$(svm up); _c=$?; _f=$(ap_files); _rd=$(zn ready 110)
for _i in $(seq 30); do _n=$(ap_net); [ "$_n" = "$AP_YES" ] && break; sleep 1; done
[ $_c0 = 0 ] && [ $_c = 0 ] && [ "$_rd" = ok ] && ap_force "$_r" "$SHORT" && [ "$_n" = "$AP_YES" ]
row rules.down-up "$(verdict_of $?)" "the same after down and up: exit $_c0 and $_c, containers $_rd, $_n"
ap_fine "$_f"; row files.down-up "$(verdict_of $?)" "as soon as up returned: $_f"

ex gw 'systemctl kill -s KILL sekimore-gw; sleep 3; systemctl start sekimore-gw' 40 >/dev/null
_r=$(svm status); _n=$(ap_net); _r2=$(svm up); _c=$?; _n2=$(ap_net)
ap_has "$_r" "closed; accept $SHORT is approved, not in force: run up" && [ "$_n" = "$AP_NONE" ] && [ $_c = 0 ] && ap_force "$_r2" "$SHORT" && [ "$_n2" = "$AP_YES" ]
row rules.gateway-crash "$(verdict_of $?)" "after the gateway was killed the zones are closed and status says so: $_n; after up: $_n2"

# an entry of the person's ceiling is gone while the gateway runs on with the rules of then
ap_yml
printf '\n[ceiling]\ndeny_domains = ["%s"]\n' "$DENIED" >> "$SEKIMORE_VM_CONFIG"
_r=$(svm approve accept --id "$ID"); _c=$?
cp "$HERE/small.toml" "$SEKIMORE_VM_CONFIG"
_r=$(svm up); _c1=$?; _t=$(ap_tenants); _s=$(svm status)
_r2=$(svm approve accept --id "$ID"); _c2=$?; _n=$(ap_net)
[ $_c = 0 ] && [ $_c1 = 1 ] && ap_has "$_r" 'closed both zones' && [ "$_t" = "$AP_CLOSED" ] && ap_has "$_s" 'not in force: sekimore-vm approve accept' \
  && [ $_c2 = 0 ] && ap_has "$_r2" "opens the approved version $SHORT again" && [ "$_n" = "$AP_YES" ]
row rules.ceiling-gone "$(verdict_of $?)" "the ceiling is gone: up exits $_c1, $_t; status: $_s; approved again: exit $_c2, $_n"

# the gateway cannot be asked while its socket has another name; its rules stay in force
ex gw 'mv /run/sekimore-gw/api.sock /run/sekimore-gw/api.sock.away' >/dev/null
_r=$(svm approve accept --withdraw); _c=$?
ex gw 'mv /run/sekimore-gw/api.sock.away /run/sekimore-gw/api.sock' >/dev/null
_n=$(ap_net); _s=$(svm status); _o=$(svm up); _c2=$?; _t=$(ap_tenants); _n2=$(ap_net)
[ $_c = 1 ] && ap_has "$_r" 'but not closed' && [ "$_n" = "$AP_YES" ] && ap_has "$_s" "sandbox +accept $SHORT is still in force, and not approved" \
  && [ $_c2 = 0 ] && [ "$_t" = "$AP_CLOSED" ] && [ "$_n2" = "$AP_NONE" ]
row rules.withdraw-failed "$(verdict_of $?)" "a withdrawal that does not reach the gateway: exit $_c, $_r; status: $_s; up closes: exit $_c2, $_t, $_n2"

# hosts at private addresses: nothing is there. What the real gateway makes of the entries, not a connection
printf 'name: accept\nallow_domains: [%s]\nallow_private: [{host: inside.example, range: 10.254.7.0/24}]\ntrusted: {add: [{host: only.example, range: 10.254.8.9, ports: [22]}]}\n' "$ALLOW" > "$AP_FILE"
_r=$(svm approve accept --file "$AP_FILE" </dev/null); _i=$(ap_id "$_r")
_r2=$(svm approve accept --file "$AP_FILE" --id "$_i"); _c=$?; _s=$(svm status)
_g=$(ex gw 'curl -sS -m 20 --unix-socket /run/sekimore-gw/api.sock http://localhost/v1/tenants' 30 | json_get '"; ".join("%s: %s" % (t["name"], ", ".join(t["allow_private"])) for t in sorted(s["tenants"], key=lambda t: t["name"]))')
ap_has "$_r" '^opens in your own network, and can do harm:$' && ap_has "$_r" '^  both zones +allow_private +inside\.example in 10\.254\.7\.0/24: the AI in sandbox, and trusted, reach ' \
  && ap_has "$_r" '^  trusted +trusted\.add +only\.example in 10\.254\.8\.9/32 on port 22' && ap_has "$_r" '^opens [0-9]+ .*; 2 in your own network can do harm$' \
  && [ $_c = 0 ] && ap_force "$_s" "$(printf %.12s "$_i")" && ap_has "$_s" '^rules sandbox +reaches inside\.example in 10\.254\.7\.0/24, a private address$' \
  && ap_has "$_s" '^rules trusted +reaches only\.example in 10\.254\.8\.9/32 on port 22, a private address$' && ! ap_has "$_s" '^rules sandbox .*only\.example' \
  && ap_has "$_g" '^sandbox: inside\.example in 10\.254\.7\.0/24; trusted: .*only\.example'
row rules.private "$(verdict_of $?)" "one host at a private address for both zones, one for trusted: $_r; approved: exit $_c; status: $_s; the gateway: $_g"

# an upstream proxy, with the rules just approved. It runs in the gw VM itself and wants no password, so
# nothing gets into this user's keychain
_o=$(gw 'proxy on')
printf '\n[proxy]\nurl = "http://10.253.0.1:3128"\n' >> "$SEKIMORE_VM_CONFIG"
_r=$(svm up); _c=$?; _n=$(ap_net); _p=$(gw 'proxy seen'); _s=$(svm status); _k=$(svm proxy check); _c2=$?
[ "$_o" = on ] && [ $_c = 0 ] && [ "$_n" = "$(ap_want yes no no no)" ] && ap_has "$_p" "^ *([2-9]|[1-9][0-9]+) CONNECT ${ALLOW//./\\.}:443\$" \
  && ap_has "$_s" '^proxy +http://10\.253\.0\.1:3128 +it looks the names up itself' && [ $_c2 = 0 ]
row proxy.on "$(verdict_of $?)" "[proxy] in the settings, then up (exit $_c): $_n; the proxy was asked for: $_p; proxy check: exit $_c2, $_k; status: $_s"
_o=$(gw 'proxy off'); _n=$(ap_net); _s=$(svm status); _k=$(svm proxy check); _c=$?
! ap_has "$_n" "(sandbox|trusted) $ALLOW yes" && ap_has "$_n" 'wires ok, gw VM ok' && ap_has "$_s" '^proxy .*no connection to the upstream proxy' && [ $_c != 0 ]
row proxy.away "$(verdict_of $?)" "the proxy is gone: $_n; proxy check: exit $_c, $_k; status: $_s"
cp "$HERE/small.toml" "$SEKIMORE_VM_CONFIG"
_r=$(svm up); _c=$?; _n=$(ap_net); _s=$(svm status)
[ $_c = 0 ] && [ "$_n" = "$(ap_want yes no no no)" ] && ! ap_has "$_s" '^proxy '
row proxy.none "$(verdict_of $?)" "without [proxy] again, then up (exit $_c): $_n; status: $_s"

# a secret for a forge that nobody signed in to: the gateway asks the host over its stream, the host says
# what to type, git in the zone shows it, and nothing goes to the forge. No token is anywhere here
printf 'name: accept\nallow_domains: [%s, github.com, api.github.com]\nsecrets: {github: {to: [github.com, api.github.com], as: forge, zone: both}}\nforges: [{host: github.com, repos: [{name: sekimore/sekimore-vm}, {name: sekimore/sekimore-gw}]}]\n' "$ALLOW" > "$AP_FILE"
# --all before the approval: afterwards nothing differs, and nothing is listed
_r=$(svm approve accept --file "$AP_FILE" </dev/null); _a=$(svm approve accept --file "$AP_FILE" --all </dev/null)
_r2=$(svm approve accept --file "$AP_FILE" --id "$(ap_id "$_r")"); _c=$?; _s=$(svm status)
ap_has "$_r" '^opens on a forge, and can do harm:' && ap_has "$_r" 'the credential goes to github\.com and api\.github\.com' \
  && ap_has "$_r" '^  github\.com, 2 repositories, 2 rules:' && ap_has "$_r" '^    sekimore/sekimore-gw, sekimore/sekimore-vm$' \
  && ap_has "$_r" '^each rule for a forge by itself: --all$' && ap_has "$_r" '^opens [0-9]+ .*; [0-9]+ on a forge can do harm$'
_c1=$?
[ $_c1 = 0 ] && ap_has "$_a" '^  github\.com sekimore/sekimore-gw git-fetch  \(' && ap_has "$_a" '^  github\.com sekimore/sekimore-vm git-fetch  \('
row rules.forge "$(verdict_of $?)" "rules for two repositories of a forge: $_r"
for _i in 1 2 3 4 5 6; do
  _g=$(ex zone 'incus exec sandbox -- timeout 30 git ls-remote https://github.com/sekimore/sekimore-vm.git; echo "exit $?"' 60)
  _l=$(ex gw "journalctl -b --no-pager -o cat -u sekimore-gw | grep 'secret tenant=sandbox name=github' | tail -n 1" 20)
  ap_has "$_l" 'on the host, run sekimore-vm login github' && break
  sleep 5
done
[ $_c = 0 ] && ap_has "$_s" '^secret github +github\.com +sandbox, trusted +not signed in: sekimore-vm login github' \
  && ap_has "$_g" 'sekimore-gw: .*on the host, run sekimore-vm login github' && ap_has "$_g" '^exit 128' && ap_has "$_l" 'on the host, run sekimore-vm login github'
row secrets.not-signed-in "$(verdict_of $?)" "rules with a forge and a secret nobody signed in for: approve exits $_c; status: $_s; git in sandbox: $_g; the gateway's log, attempt $_i: $_l"

# over 200 KB: many commands of the control channel. The last line counts, so all of it got there
"$PY" -c 'import sys; print("allow_domains:\n  - %s\n%s  - %s" % (sys.argv[1], ("# " + "x" * 97 + "\n") * 2100, sys.argv[2]))' "$ALLOW" "$DENIED" > "$AP_FILE"
_r=$(svm approve accept --file "$AP_FILE" </dev/null); ID=$(ap_id "$_r"); SHORT=$(printf %.12s "$ID")
_r2=$(svm approve accept --file "$AP_FILE" --id "$ID"); _c=$?; _n=$(ap_net)
ap_has "$_r" '\(line 2103\)' && [ $_c = 0 ] && ap_force "$_r2" "$SHORT" && [ "$_n" = "$(ap_want yes no no yes)" ]
row rules.large "$(verdict_of $?)" "a file of $(wc -c < "$AP_FILE" | tr -d ' ') bytes in force: exit $_c, $_n; $_r2"

_r=$(svm approve accept --withdraw); _c=$?; _s=$(svm status); _t=$(ap_tenants); _n=$(ap_net)
[ $_c = 0 ] && ap_has "$_r" 'both zones are closed' && ap_has "$_s" '^rules  nothing approved$' && [ "$_t" = "$AP_CLOSED" ] && [ "$_n" = "$AP_NONE" ]
row rules.withdraw "$(verdict_of $?)" "withdrawn: $_r; the gateway: $_t; status: $_s; $_n"
_f=$(ap_files); [ "$_f" = 'sandbox none, trusted none' ]
row files.withdraw "$(verdict_of $?)" "after a withdrawal the containers have none and trust no gateway: $_f"

# sandbox's own command for certificates does nothing and says that all is well: no success before the
# trust itself is right, also for the next command
_b=$(zn ca-breaks 30); _r=$(svm approve accept --file "$AP_FILE" --id "$ID"); _c=$?; _m=$(zn ca-mends 30); _r2=$(svm up); _c2=$?; _f=$(ap_files)
_b2=$(zn ca-breaks 30); _r3=$(svm approve accept --withdraw); _c3=$?; _r4=$(svm up); _c4=$?; _m2=$(zn ca-mends 30); _o=$(svm up); _c5=$?; _f2=$(ap_files)
[ "$_b$_m$_b2$_m2" = okokokok ] && [ $_c = 1 ] && ap_has "$_r" 'sandbox: .*certificate is not in' && [ $_c2 = 0 ] && ap_fine "$_f" \
  && [ $_c3 = 1 ] && ap_has "$_r3" 'sandbox: .*certificate of before is still in' && [ $_c4 = 1 ] && ap_has "$_r4" 'certificate of before is still in' && [ $_c5 = 0 ] && [ "$_f2" = 'sandbox none, trusted none' ]
row files.trust-is-seen "$(verdict_of $?)" "sandbox's update-ca-certificates does nothing: approved, exit $_c: $_r; mended, up: exit $_c2, $_f; again so, withdrawn: exit $_c3: $_r3; up: exit $_c4; mended, up: exit $_c5, $_f2"

# withdrawn while nothing runs: the container still trusts the certificate from before, on its own disk
_o=$(svm approve accept --file "$AP_FILE" --id "$ID"); _c0=$?; _f0=$(ap_files)
_o=$(svm down); _r=$(svm approve accept --withdraw); _c=$?; _r2=$(svm up); _c2=$?; _f=$(ap_files)
[ $_c0 = 0 ] && ap_fine "$_f0" && [ $_c = 0 ] && [ $_c2 = 0 ] && [ "$_f" = 'sandbox none, trusted none' ]
row files.withdraw-down "$(verdict_of $?)" "approved (exit $_c0: $_f0), down, withdrawn (exit $_c: $_r), up (exit $_c2$([ $_c2 = 0 ] || echo ": $_r2")): $_f"

# closed zones are what the person chose: a start is no failure then, and an approval alone opens them
_o=$(svm down); _c0=$?; _r=$(svm up); _c=$?; _r2=$(svm restart gw); _c2=$?; _n=$(ap_net)
_r3=$(svm approve accept --file "$AP_FILE" --id "$ID"); _c3=$?
for _i in $(seq 20); do _n2=$(ap_net); [ "$_n2" = "$(ap_want yes no no yes)" ] && break; sleep 1; done
[ $_c0 = 0 ] && [ $_c = 0 ] && ap_has "$_r" '^rules  nothing approved$' && [ $_c2 = 0 ] && [ "${_n%, wires *}" = "${AP_NONE%, wires *}" ] && [[ $_n == *', gw VM ok' ]] && [ $_c3 = 0 ] && [ "$_n2" = "$(ap_want yes no no yes)" ]
row rules.withdraw.start "$(verdict_of $?)" "down and up with nothing approved: exit $_c0 and $_c, $_r; restart gw: exit $_c2, $_r2; $_n; then approved, without another up: exit $_c3, $_n2"
_r=$(svm approve accept --withdraw) || note "withdraw again: $_r"

_o=$(gw own-rules 60)
# settings.toml stays until the end of the run: the daemon that runs now was started with it
SEKIMORE_VM_CONFIG=$AP_WAS_CONFIG
for _i in $(seq 20); do _h=$(https $SB); ok23 "$_h" && break; sleep 1; done
ok23 "$_h"; row rules.back "$(verdict_of $?)" "the image's own rules again: sandbox reaches https://$ALLOW/: $_h; gateway.yml $_o"
