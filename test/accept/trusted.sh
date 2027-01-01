# shellcheck shell=bash
# trusted from an approved Dockerfile (Issue #227), sourced by accept-gw.sh after sign.sh: approve.sh's
# functions and files. The registry's names are allowed for trusted only; busybox is pulled in the image's
# own trusted, for a digest to pin. The rows end with the image's own trusted and rules again.
# shellcheck disable=SC2154,SC2016

TD_FILE=$AP_DIR/trusted.Dockerfile
rm -f "$TD_FILE"
TD_NONE=busybox@sha256:0000000000000000000000000000000000000000000000000000000000000000
printf 'name: accept\nallow_domains:\n  - %s\ntrusted:\n  add: [%s, "*.docker.io", "*.docker.com", "docker-images-prod.6aa30f8b08e16409b46e0173d6de2f56.r2.cloudflarestorage.com"]\n' "$ALLOW" "$TRUSTED_ONLY" > "$AP_FILE"
td_in() { "$SVM" exec trusted --root -- "$@" 2>&1; }
# td_ids <what a look printed>: "<id> <trusted id>"
td_ids() { printf '%s\n' "$1" | sed -nE 's/.*--id ([0-9a-f]{64}) --trusted-id ([0-9a-f]{64}).*/\1 \2/p' | head -n 1; }

# the rules alone first: trusted reaches the registry, and the digest of what it pulls is pinned below
_id=$(ap_id "$(svm approve accept --file "$AP_FILE" </dev/null)")
_o=$(svm approve accept --file "$AP_FILE" --id "$_id"); _c0=$?
_p=$(td_in docker pull -q busybox:1.36); _pc=$?
_dg=$(td_in docker image inspect -f '{{index .RepoDigests 0}}' busybox:1.36 | tr -d '\r')
case $_dg in busybox@sha256:*) ;; *) note "no digest of busybox in trusted: approve exit $_c0, pull exit $_pc: $_p; $_dg"; _dg=$TD_NONE ;; esac

printf 'FROM busybox:1.36\nRUN echo v1 > /svm-trusted\n' > "$TD_FILE"
_r=$(svm approve accept --file "$AP_FILE" </dev/null); _c=$?; _s=$(svm status)
[ $_c = 1 ] && ap_has "$_r" 'trusted.Dockerfile cannot be approved:' && ap_has "$_r" '^line 1: FROM busybox:1.36: name the image by its digest' \
  && ! ap_has "$_s" '^rules  trusted from '
row trusted.from-digest-refused "$(verdict_of $?)" "a FROM without a digest: approve exits $_c, $(printf '%s' "$_r" | grep -A1 'cannot be approved' | tr '\n' ' '); status: $(printf '%s' "$_s" | grep '^rules' | tr '\n' ' ')"

printf 'FROM %s\nRUN echo v1 > /svm-trusted\n' "$_dg" > "$TD_FILE"
_r=$(svm approve accept --file "$AP_FILE" </dev/null); _c=$?
read -r _id _tid <<EOF
$(td_ids "$_r")
EOF
_s=$(svm status)
_w=$(status_json | json_get '[[(z["waiting"].get("trusted_dockerfile") or {}).get("changed"), [w["kind"] for w in z["waiting"].get("warnings") or []]] for z in s["rules"]["versions"] if z["zone"] == "trusted"][0]')
_r2=$(svm approve accept --file "$AP_FILE" --id "$_id" --trusted-id "${_tid:-none}"); _c2=$?; _s2=$(svm status)
[ $_c = 1 ] && ap_has "$_r" "^trusted  .*trusted.Dockerfile ${_tid:0:12}, new:" && ap_has "$_r" 'RUN echo v1 > /svm-trusted' && ap_has "$_r" '^trusted gets a Dockerfile' \
  && ap_has "$_s" "^rules  trusted.Dockerfile ${_tid:0:12} waits for you" && [ "$_w" = "[True, ['trusted_image']]" ] \
  && [ $_c2 = 0 ] && ap_has "$_s2" "^rules  trusted from trusted.Dockerfile ${_tid:0:12} approved" && ! ap_has "$_s2" 'waits for you'
row trusted.dockerfile-approve "$(verdict_of $?)" "approve shows the file and asks for both ids (exit $_c, ${_tid:0:12}); before: $(printf '%s' "$_s" | grep 'trusted.Dockerfile'), JSON $_w; approved: exit $_c2, $(printf '%s' "$_s2" | grep 'trusted.Dockerfile')"

# what trusted had before, kept; the file changed and not approved: the approved bytes are built
_k=$(td_in sh -c 'echo kept > /work/svm-trusted-kept && mkdir -p /home/svm-trusted && echo kept > /home/svm-trusted/kept && echo ok')
printf 'FROM %s\nRUN echo v2 > /svm-trusted\n' "$_dg" > "$TD_FILE"
_b=$(svm build trusted); _bc=$?
_l=$("$SVM" build trusted --log 2>&1); _s=$(svm status)
{ svm down; svm up && zn ready 110; } > "$R/trusted-build.txt" 2>&1
_v=$(td_in cat /svm-trusted /work/svm-trusted-kept /home/svm-trusted/kept | tr '\n' ' ')
[ "$_k" = ok ] && [ $_bc = 0 ] && ap_has "$_b" 'the new trusted is ready' && [ "$_v" = 'v1 kept kept ' ]
row trusted.build "$(verdict_of $?)" "build trusted in trusted: exit $_bc, $(printf '%s' "$_b" | grep -E '^sekimore-vm|ERROR' | tr '\n' ' '); after down and up: '$_v' (want v1 kept kept); $(tail_of "$R/trusted-build.txt" 2)"
ap_has "$_b" "^sekimore-vm: build: trusted from the trusted.Dockerfile approved with accept, ${_tid:0:12}" && ap_has "$_l" 'echo v1' && ! ap_has "$_l" 'echo v2' \
  && ap_has "$_s" 'trusted.Dockerfile [0-9a-f]{12} waits for you' && [ "${_v%% *}" = v1 ]
row trusted.build-after-change "$(verdict_of $?)" "the file says v2, nobody approved it: the build's log has v1 only ($(printf '%s' "$_l" | grep -c 'echo v1') lines, $(printf '%s' "$_l" | grep -c 'echo v2') of v2), status: $(printf '%s' "$_s" | grep 'waits for you'); trusted has ${_v%% *}"

# withdrawn while the zone VM is down: its next start holds the built trusted until the host says
# what is approved, and starts the image's own in its place, at once
_o=$(svm down); _r=$(svm approve accept --withdraw); _c=$?
_u=$(svm up); _uc=$?; _rd=$(zn ready 110)
_v=$(td_in sh -c 'cat /svm-trusted 2>/dev/null || echo none; cat /work/svm-trusted-kept' | tr '\n' ' ')
[ $_c = 0 ] && [ $_uc = 0 ] && [ "$_rd" = ok ] && ap_has "$_u" "trusted: the image's own trusted" && [ "$_v" = 'none kept ' ]
row trusted.withdraw-down "$(verdict_of $?)" "withdrawn while down (exit $_c: $(printf '%s' "$_r" | grep trusted | tr '\n' ' ')); the next up (exit $_uc, containers $_rd): $(printf '%s' "$_u" | grep 'trusted:' | tr '\n' ' '); trusted has '$_v' (want none kept)"

# built again from v2, approved: a start after down takes it; then withdrawn while it runs
_r=$(svm approve accept --file "$AP_FILE" </dev/null)
read -r _id _tid <<EOF
$(td_ids "$_r")
EOF
_o=$(svm approve accept --file "$AP_FILE" --id "$_id" --trusted-id "${_tid:-none}"); _c0=$?
_b=$(svm build trusted); _bc=$?
{ svm down; svm up && zn ready 110; } >> "$R/trusted-build.txt" 2>&1
_v0=$(td_in cat /svm-trusted | tr -d '\r')
_r=$(svm approve accept --withdraw); _c=$?
{ svm down; svm up && zn ready 110; } >> "$R/trusted-build.txt" 2>&1
_v=$(td_in sh -c 'cat /svm-trusted 2>/dev/null || echo none; cat /work/svm-trusted-kept' | tr '\n' ' ')
[ $_c0 = 0 ] && [ $_bc = 0 ] && [ "$_v0" = v2 ] && [ $_c = 0 ] && ap_has "$_r" "the image's own trusted is ready" && [ "$_v" = 'none kept ' ]
row trusted.withdraw "$(verdict_of $?)" "v2 approved (exit $_c0), built (exit $_bc), after down and up trusted has '$_v0' (want v2); withdrawn while it runs: exit $_c, $(printf '%s' "$_r" | grep trusted | tr '\n' ' '); after down and up: '$_v' (want none kept)"

# as before: no file, nothing of it in trusted, the image's own rules
rm -f "$TD_FILE"
_o=$(td_in sh -c 'rm -rf /work/svm-trusted-kept /home/svm-trusted; docker image rm -f busybox:1.36 sekivm-build:latest >/dev/null 2>&1; echo ok')
[ "$_o" = ok ] || note "trusted not cleaned: $_o"
_o=$(gw own-rules 60); [[ $_o == ok* ]] || note "the image's own rules: $_o"
