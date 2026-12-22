#!/usr/bin/env bash
# Docker integration test for the image cache spike. Prints PASS / FAIL / INFO rows.
#
#   bash test/cache-in-docker.sh          # everything, then cleans up
#   HUB=0 bash test/cache-in-docker.sh    # skip the Docker Hub measurement
#   SHAPE=20mbit TC_IMAGE=<image with iproute2 tc> bash test/cache-in-docker.sh
#                                         # add a Docker Hub round with the WAN side policed
#   KEEP=1 bash test/cache-in-docker.sh   # keep the containers
#   bash test/cache-in-docker.sh clean
#
# Needs: docker (privileged containers for docker:dind), images registry:3, docker:dind,
# python:3.15-rc-slim, alpine:3.20, ghcr.io/project-zot/zot-linux-arm64:v2.1.5 (ZOT_IMAGE).
# Every object is named i40c-*. No host ports are published.
#
# Stand-ins:
#   priv.registry.test   registry:3 with token auth: public library/* and private team-a/*
#                        (alice) and team-b/* (bob) on one host. test/tokensrv.py fronts it and
#                        serves /token on the same origin, as ghcr.io does
#   pub.registry.test    registry:3 without auth (a second upstream)
#   a-only.registry.test the same registry under another name, allowed for wire a only
#   registry-1.docker.io the real Docker Hub (HUB=1)
#   --add-host           stands in for the gateway's dnsmasq answering the cache's address
set -uo pipefail

HERE=$(cd "$(dirname "$0")/.." && pwd)
ZOT_IMAGE=${ZOT_IMAGE:-ghcr.io/project-zot/zot-linux-arm64:v2.1.5}
HUB=${HUB:-1}
HUB_IMAGE=${HUB_IMAGE:-python:3.13-slim}
PY=python:3.15-rc-slim
CONTAINERS="i40c-tok i40c-up i40c-pub i40c-seed i40c-rp i40c-zot i40c-cache i40c-pa i40c-pb
  i40c-da i40c-db i40c-dc i40c-ha i40c-hb i40c-hc i40c-hd i40c-sa i40c-sb i40c-sc i40c-sd"
NETS="i40c-back i40c-wa i40c-wb"
VOLS="i40c-upvol i40c-pubvol i40c-seedvol i40c-vda i40c-vdb i40c-vdc i40c-vha i40c-vhb i40c-vhc i40c-vhd
  i40c-vsa i40c-vsb i40c-vsc i40c-vsd"

clean() {
  docker rm -f -v $CONTAINERS >/dev/null 2>&1   # -v: registry:3 and docker:dind declare volumes
  docker network rm $NETS >/dev/null 2>&1
  docker volume rm $VOLS >/dev/null 2>&1
  [ -n "${W:-}" ] && rm -rf "$W"
  true
}
if [ "${1:-}" = clean ]; then clean; exit 0; fi

W=$(mktemp -d "${TMPDIR:-/tmp}/i40c.XXXXXX")
chmod 755 "$W"
pass=0; fail=0; cpass=0; cfail=0
# Rows named cand.* grade the off-the-shelf candidates against the requirement. Their FAILs are
# findings about the candidates, counted apart; only the cache's rows decide the exit status.
row() { # row PASS|FAIL|INFO name detail
  echo "$1 $2 ${3:-}"
  case $1:$2 in
    PASS:cand.*) cpass=$((cpass+1));; FAIL:cand.*) cfail=$((cfail+1));;
    PASS:*) pass=$((pass+1));; FAIL:*) fail=$((fail+1));;
  esac
}
check() { # check name detail -- command...   (PASS when the command succeeds)
  local n=$1 d=$2; shift 3
  if "$@" >/dev/null 2>&1; then row PASS "$n" "$d"; else row FAIL "$n" "$d"; fi
}
refused() { # refused name detail -- command...   (PASS when the command fails)
  local n=$1 d=$2; shift 3
  if "$@" >/dev/null 2>&1; then row FAIL "$n" "$d"; else row PASS "$n" "$d"; fi
}
finish() {
  echo "SUMMARY pass=$pass fail=$fail (candidate rows: pass=$cpass fail=$cfail)"
  if [ "${KEEP:-0}" = 1 ]; then echo "kept: $W"; else clean; fi
  [ "$fail" = 0 ]
}
trap 'finish; exit $?' EXIT
clean_objs() { docker rm -f -v $CONTAINERS >/dev/null 2>&1; docker network rm $NETS >/dev/null 2>&1; docker volume rm $VOLS >/dev/null 2>&1; true; }
clean_objs

ip_on() { docker inspect -f "{{(index .NetworkSettings.Networks \"$2\").IPAddress}}" "$1"; }
subnet() { docker network inspect -f '{{(index .IPAM.Config 0).Subnet}}' "$1"; }
wait_dind() { for _ in $(seq 60); do docker exec "$1" docker info >/dev/null 2>&1 && return 0; sleep 1; done; return 1; }
dk() { local c=$1; shift; docker exec "$c" docker "$@"; }
reg() { docker exec "$@"; }   # reg probe python3 /spike/test/regclient.py ...

# ------------------------------------------------------------------ stand-in upstreams
docker network create i40c-back >/dev/null
docker network create i40c-wa >/dev/null
docker network create i40c-wb >/dev/null
mkdir -p "$W/tok" "$W/ca"
python3 "$HERE/test/tokensrv.py" init "$W/tok"
python3 "$HERE/cache.py" make-ca "$W/ca"
python3 "$HERE/cache.py" issue "$W/ca" priv.registry.test "$W/tok"
# The candidates reach the token service directly, so they trust the test CA in their system store.
cat /etc/ssl/certs/ca-certificates.crt "$W/ca/ca.crt" >"$W/bundle.crt"
chmod 644 "$W"/tok/* "$W"/ca/* "$W/bundle.crt"

cat >"$W/reg-open.yml" <<'EOF'
version: 0.1
log: {level: warn}
storage: {filesystem: {rootdirectory: /var/lib/registry}, delete: {enabled: true}}
http: {addr: ":5000"}
EOF
cat >"$W/reg-token.yml" <<'EOF'
version: 0.1
log: {level: warn}
storage: {filesystem: {rootdirectory: /var/lib/registry}, delete: {enabled: true}}
http: {addr: ":5000"}
auth:
  token:
    realm: https://priv.registry.test/token
    service: priv.registry.test
    issuer: i40c-token
    rootcertbundle: /tok/token.crt
EOF

docker run -d --name i40c-tok --network i40c-back --network-alias priv.registry.test \
  -v "$HERE:/spike:ro" -v "$W/tok:/tok:ro" $PY python3 /spike/test/tokensrv.py serve /tok 8000 i40c-token \
  i40c-up:5000 443 /tok/priv.registry.test.crt /tok/priv.registry.test.key >/dev/null
# Seed phase: the private registry starts without auth so the seeder can push.
docker run -d --name i40c-up --network i40c-back -v i40c-upvol:/var/lib/registry \
  -v "$W/reg-open.yml:/etc/distribution/config.yml:ro" registry:3 >/dev/null
docker run -d --name i40c-pub --network i40c-back -v i40c-pubvol:/var/lib/registry \
  -v "$W/reg-open.yml:/etc/distribution/config.yml:ro" registry:3 >/dev/null
docker run -d --privileged --name i40c-seed --network i40c-back -e DOCKER_TLS_CERTDIR= \
  -v i40c-seedvol:/var/lib/docker docker:dind \
  --insecure-registry i40c-up:5000 --insecure-registry i40c-pub:5000 >/dev/null
wait_dind i40c-seed || { row FAIL setup "seeder dind did not start"; exit 1; }
docker save --platform linux/arm64 alpine:3.20 | docker exec -i i40c-seed docker load -q >/dev/null
commit() { # commit TARGET CONTENT
  dk i40c-seed rm -f mk >/dev/null 2>&1
  dk i40c-seed run --name mk alpine:3.20 sh -c "echo '$2' > /content; head -c 200000 /dev/urandom > /noise" >/dev/null &&
  dk i40c-seed commit mk "$1" >/dev/null && dk i40c-seed push -q "$1" >/dev/null
}
dk i40c-seed tag alpine:3.20 i40c-up:5000/library/alpine:3.20
dk i40c-seed push -q i40c-up:5000/library/alpine:3.20 >/dev/null
commit i40c-up:5000/team-a/secret:1 "team-a secret $RANDOM"
commit i40c-up:5000/team-b/other:1 "team-b other $RANDOM"
commit i40c-pub:5000/public/app:1 "app v1"
docker rm -f i40c-up >/dev/null
docker run -d --name i40c-up --network i40c-back -v i40c-upvol:/var/lib/registry \
  -v "$W/tok:/tok:ro" -v "$W/reg-token.yml:/etc/distribution/config.yml:ro" registry:3 >/dev/null
sleep 2

# A probe on each wire (python + regclient), used for raw registry requests.
for p in a b; do
  docker run -d --name i40c-p$p --network i40c-w$p -v "$HERE:/spike:ro" -v "$W/ca:/ca:ro" $PY sleep infinity >/dev/null
done
docker network connect i40c-back i40c-pa

# ------------------------------------------------------------------ 1. candidates
echo "== candidates"
# Probe a candidate over plain HTTP on the back network.
cand() { docker exec i40c-pa python3 /spike/test/regclient.py --plain --ca /ca/ca.crt --cache "$1" --port "${CP:-5000}" "${@:2}"; }

# (a) distribution registry:3 as a pull-through proxy with alice's credentials to the upstream.
cat >"$W/reg-proxy.yml" <<'EOF'
version: 0.1
log: {level: warn}
storage: {filesystem: {rootdirectory: /var/lib/registry}}
http: {addr: ":5000"}
proxy:
  remoteurl: https://priv.registry.test
  username: alice
  password: alice-pw
EOF
docker run -d --name i40c-rp --network i40c-back -v "$W/reg-proxy.yml:/etc/distribution/config.yml:ro" \
  -v "$W/bundle.crt:/etc/ssl/certs/ca-certificates.crt:ro" registry:3 >/dev/null
# (b) zot with the sync extension, onDemand, two upstreams, alice's credentials for the private one.
cat >"$W/zot.json" <<'EOF'
{"distSpecVersion": "1.1.0",
 "storage": {"rootDirectory": "/var/lib/registry"},
 "http": {"address": "0.0.0.0", "port": "5000"},
 "log": {"level": "warn"},
 "extensions": {"sync": {"enable": true, "credentialsFile": "/etc/zot/creds.json",
   "registries": [
     {"urls": ["https://priv.registry.test"], "onDemand": true, "tlsVerify": true, "content": [{"prefix": "**"}]},
     {"urls": ["http://i40c-pub:5000"], "onDemand": true, "tlsVerify": false, "content": [{"prefix": "**"}]}]}}}
EOF
echo '{"priv.registry.test": {"username": "alice", "password": "alice-pw"}}' >"$W/zot-creds.json"
chmod 644 "$W"/*.json "$W"/*.yml
docker run -d --name i40c-zot --network i40c-back -v "$W/zot.json:/etc/zot/config.json:ro" \
  -v "$W/zot-creds.json:/etc/zot/creds.json:ro" -v "$W/bundle.crt:/etc/ssl/certs/ca-certificates.crt:ro" "$ZOT_IMAGE" >/dev/null
sleep 3

# Precondition: the upstream really is private.
out=$(CP=8000 cand i40c-tok pull priv.registry.test team-a/secret 1)
a=$(CP=8000 cand i40c-tok --user alice --pw alice-pw pull priv.registry.test team-a/secret 1)
[ "${a%% *}" = 200 ] && row PASS cand.upstream-alice "alice pulls from the upstream itself: $a" || row FAIL cand.upstream-alice "$a"
[ "${out%% *}" = 401 ] && row PASS cand.upstream-private "anonymous pull from the upstream itself: $out" \
  || row FAIL cand.upstream-private "anonymous pull from the upstream itself: $out"

for c in rp zot; do
  name=$([ $c = rp ] && echo registry3-proxy || echo zot-sync)
  a=$(cand i40c-$c --user alice --pw alice-pw pull i40c-$c:5000 team-a/secret 1)
  [ "${a%% *}" = 200 ] && row PASS "cand.$name.a-pulls" "A (alice) pulls the private image: $a" \
    || row FAIL "cand.$name.a-pulls" "A (alice) pulls the private image: $a"
  b=$(cand i40c-$c pull i40c-$c:5000 team-a/secret 1)
  if [ "${b%% *}" = 200 ]; then
    row FAIL "cand.$name.b-no-creds" "B without credentials is served A's private image: $b"
  else
    row PASS "cand.$name.b-no-creds" "B without credentials refused: $b"
  fi
  b=$(cand i40c-$c --user bob --pw bob-pw pull i40c-$c:5000 team-a/secret 1)
  if [ "${b%% *}" = 200 ]; then
    row FAIL "cand.$name.b-other-creds" "B as bob is served A's private image: $b"
  else
    row PASS "cand.$name.b-other-creds" "B as bob refused: $b"
  fi
done
z=$(cand i40c-zot pull i40c-zot:5000 public/app 1)
row INFO cand.zot-sync.multi-upstream "public/app from the second upstream through the same zot: $z (one merged namespace; which upstream wins on a name collision: not tested)"
r=$(cand i40c-rp pull i40c-rp:5000 public/app 1)
row INFO cand.registry3-proxy.multi-upstream "public/app (only on the second upstream): $r (proxy.remoteurl is a single URL per instance)"
row INFO cand.both "both hold one set of upstream credentials and serve whoever reaches them; per-requester authorization would need a layer in front"

# ------------------------------------------------------------------ 2. the cache
echo "== cache"
docker run -d --name i40c-cache --network i40c-back -v "$HERE:/spike:ro" -v "$W/ca:/ca:ro" \
  --tmpfs /var/cache/images $PY sleep infinity >/dev/null
docker network connect i40c-wa i40c-cache
docker network connect i40c-wb i40c-cache
CA_IP=$(ip_on i40c-cache i40c-wa); CB_IP=$(ip_on i40c-cache i40c-wb)
SA=$(subnet i40c-wa); SB=$(subnet i40c-wb)
start_cache() { # start_cache STORE AUTH_TTL   (restarts it; the log is appended to)
  cat >"$W/cache.json" <<EOF
{"listen": "0.0.0.0:443", "store": "$1", "cap_bytes": 2147483648, "ca_dir": "/ca", "auth_ttl": $2,
 "wires": [
  {"name": "a", "net": "$SA", "hosts": ["priv.registry.test", "pub.registry.test",
    "a-only.registry.test", "registry-1.docker.io", "auth.docker.io"]},
  {"name": "b", "net": "$SB", "hosts": ["priv.registry.test", "pub.registry.test",
    "registry-1.docker.io", "auth.docker.io"]}],
 "upstreams": {"priv.registry.test": "http://i40c-tok:8000",
   "pub.registry.test": "http://i40c-pub:5000", "a-only.registry.test": "http://i40c-pub:5000"}}
EOF
  chmod 644 "$W/cache.json"
  docker exec i40c-cache sh -c '[ -f /run/cache.pid ] && kill $(cat /run/cache.pid) 2>/dev/null; sleep 0.5' || true
  docker cp "$W/cache.json" i40c-cache:/cache.json >/dev/null
  docker exec -d i40c-cache sh -c 'echo $$ >/run/cache.pid; exec python3 /spike/cache.py serve /cache.json 2>>/var/log/cache.log'
  sleep 2
}
start_cache /var/cache/images 0
clog() { docker exec i40c-cache cat /var/log/cache.log; }
nlog() { clog | wc -l; }
# count events since line N matching all given substrings
since() { local n=$1; shift; local s; s=$(clog | tail -n +$((n+1))); for f in "$@"; do s=$(printf '%s\n' "$s" | grep -F -- "$f"); done; printf '%s\n' "$s" | grep -c . ; }

HOSTS="priv.registry.test pub.registry.test a-only.registry.test"
# Docker Hub: Docker 29 (containerd image store) looks in certs.d/docker.io, not registry-1.docker.io.
for h in $HOSTS pub2.registry.test docker.io; do mkdir -p "$W/certs.d/$h"; cp "$W/ca/ca.crt" "$W/certs.d/$h/ca.crt"; done
# hosts.toml probe: pub2 (not steered, does not resolve) mirrored to pub.registry.test, which is.
cat >"$W/certs.d/pub2.registry.test/hosts.toml" <<'EOF'
server = "https://pub2.registry.test"
[host."https://pub.registry.test"]
  capabilities = ["pull", "resolve"]
  ca = "/etc/docker/certs.d/pub.registry.test/ca.crt"
EOF
mkdir -p "$W/containerd-certs.d/pub3.registry.test"
sed 's/pub2/pub3/' "$W/certs.d/pub2.registry.test/hosts.toml" >"$W/containerd-certs.d/pub3.registry.test/hosts.toml"
chmod -R a+rX "$W/certs.d" "$W/containerd-certs.d"

addhosts() { local ip=$1 o=""; for h in $HOSTS registry-1.docker.io; do o="$o --add-host $h:$ip"; done; echo "$o"; }
dind() { # dind NAME WIRE VOLUME CACHE_IP MODE(certsd|system|both|direct)
  local extra=""
  local certsd="-v $W/certs.d:/etc/docker/certs.d:ro -v $W/containerd-certs.d:/etc/containerd/certs.d:ro"
  case $5 in
    certsd) extra="$certsd $(addhosts "$4")";;
    system) extra="-v $W/ca/ca.crt:/cache-ca.crt:ro $(addhosts "$4") --entrypoint sh";;
    both) extra="$certsd -v $W/ca/ca.crt:/cache-ca.crt:ro $(addhosts "$4") --entrypoint sh";;
  esac
  if [ "$5" = system ] || [ "$5" = both ]; then
    docker run -d --privileged --name "$1" --network "$2" -e DOCKER_TLS_CERTDIR= -v "$3:/var/lib/docker" $extra docker:dind \
      -c 'cat /cache-ca.crt >> /etc/ssl/certs/ca-certificates.crt && exec dockerd-entrypoint.sh' >/dev/null
  else
    docker run -d --privileged --name "$1" --network "$2" -e DOCKER_TLS_CERTDIR= -v "$3:/var/lib/docker" $extra docker:dind >/dev/null
  fi
  wait_dind "$1"
}

# --- raw requests from the probes (wire a = i40c-pa, wire b = i40c-pb)
rc() { local p=$1 ip=$2; shift 2; docker exec "i40c-p$p" python3 /spike/test/regclient.py --cache "$ip" --ca /ca/ca.crt "$@"; }
out=$(rc a "$CA_IP" --user alice --pw alice-pw pull priv.registry.test team-a/secret 1)
[ "${out%% *}" = 200 ] && row PASS probe.a-pulls-private "$out" || row FAIL probe.a-pulls-private "$out"
SECRET=$(rc a "$CA_IP" --user alice --pw alice-pw layers priv.registry.test team-a/secret 1 | awk '{print $NF}')
n=$(since 0 '"cache": "miss"' "$SECRET" '"stored": true')
[ "$n" -ge 1 ] && row PASS store.has-private-layer "${SECRET:0:19}… stored after A's pull" || row FAIL store.has-private-layer "not stored"
n0=$(nlog); out=$(rc a "$CA_IP" --user alice --pw alice-pw get priv.registry.test "/v2/team-a/secret/blobs/$SECRET")
[ "${out%% *}" = 200 ] && [ "$(since "$n0" '"cache": "hit"' "$SECRET")" = 1 ] && row PASS probe.a-second-get-is-hit "$out" || row FAIL probe.a-second-get-is-hit "$out"
out=$(rc b "$CB_IP" get priv.registry.test "/v2/team-a/secret/blobs/$SECRET")
[ "${out%% *}" != 200 ] && row PASS probe.b-anon-private-blob-refused "status ${out%% *}" || row FAIL probe.b-anon-private-blob-refused "$out"
out=$(rc b "$CB_IP" --user bob --pw bob-pw get priv.registry.test "/v2/team-a/secret/blobs/$SECRET")
[ "${out%% *}" != 200 ] && row PASS probe.b-bob-private-blob-refused "status ${out%% *}" || row FAIL probe.b-bob-private-blob-refused "$out"
out=$(rc b "$CB_IP" get priv.registry.test "/v2/library/alpine/blobs/$SECRET")
[ "${out%% *}" != 200 ] && row PASS probe.b-private-digest-under-public-repo "status ${out%% *}" || row FAIL probe.b-private-digest-under-public-repo "$out"
for path in "/v2//team-a/secret/blobs/$SECRET" "/v2/./team-a/secret/blobs/$SECRET"; do
  out=$(rc b "$CB_IP" get priv.registry.test "$path")
  [ "${out%% *}" = 400 ] && row PASS probe.b-non-canonical-path "$path: 400" || row FAIL probe.b-non-canonical-path "$path: $out"
done
# What the stand-in upstream itself does with such a path, anonymously (for the record).
up=$(docker exec i40c-pa python3 -c "
import http.client; c=http.client.HTTPConnection('i40c-up',5000); c.request('HEAD','/v2//team-a/secret/blobs/$SECRET'); r=c.getresponse(); print(r.status, r.getheader('Location') or '')")
row INFO upstream.non-canonical-path "registry:3 answers an anonymous HEAD /v2//team-a/…: $up"
out=$(rc b "$CB_IP" get a-only.registry.test /v2/)
[ "${out%% *}" = 403 ] && row PASS probe.b-disallowed-registry "a-only.registry.test from wire b: ${out%% *}" || row FAIL probe.b-disallowed-registry "$out"
out2=$(docker exec i40c-pb python3 -c "
import sys; sys.path.insert(0,'/spike/test'); from regclient import Client
c=Client('$CB_IP',443,'/ca/ca.crt'); print(c.raw('priv.registry.test','GET','/token?service=priv.registry.test&scope=repository:library/alpine:pull')[0])")
[ "$out2" = 200 ] && row PASS probe.token-passthrough "priv.registry.test/token via the cache: $out2" || row FAIL probe.token-passthrough "$out2"

# --- docker engines (DinD) on the wires
echo "== dind"
dind i40c-da i40c-wa i40c-vda "$CA_IP" certsd || row FAIL setup "dind a"
dind i40c-db i40c-wb i40c-vdb "$CB_IP" both || row FAIL setup "dind b"   # BuildKit's token fetch needs the system store
dind i40c-dc i40c-wb i40c-vdc "$CB_IP" system || row FAIL setup "dind c"
row INFO dind.version "$(dk i40c-da version -f '{{.Server.Version}}') storage=$(dk i40c-da info -f '{{.Driver}}')"

check dind.a-login "alice to priv.registry.test (token endpoint through the cache)" -- \
  dk i40c-da login -u alice -p alice-pw priv.registry.test
check dind.a-pull-private "docker pull priv.registry.test/team-a/secret:1" -- dk i40c-da pull -q priv.registry.test/team-a/secret:1
n0=$(nlog)
refused dind.b-pull-private-no-creds "B without login" -- dk i40c-db pull -q priv.registry.test/team-a/secret:1
n=$(since "$n0" '"wire": "b"' 'team-a/secret' '"status": 401')
[ "$n" -ge 1 ] && row PASS dind.b-refused-by-upstream "the 401 came from upstream through the cache ($n)" || row FAIL dind.b-refused-by-upstream "no 401 for wire b in the cache log"
dk i40c-db login -u bob -p bob-pw priv.registry.test >/dev/null 2>&1
refused dind.b-pull-private-other-creds "B logged in as bob" -- dk i40c-db pull -q priv.registry.test/team-a/secret:1
check dind.a-pull-public "priv.registry.test/library/alpine:3.20 (public repo, same registry)" -- dk i40c-da pull -q priv.registry.test/library/alpine:3.20
check dind.a-pull-pub "pub.registry.test/public/app:1 (second upstream)" -- dk i40c-da pull -q pub.registry.test/public/app:1
n0=$(nlog)
check dind.b-pull-public "B pulls the same public images" -- sh -c "docker exec i40c-db docker pull -q priv.registry.test/library/alpine:3.20 && docker exec i40c-db docker pull -q pub.registry.test/public/app:1"
m=$(since "$n0" '"wire": "b"' '"cache": "miss"'); h=$(since "$n0" '"wire": "b"' '"cache": "hit"')
[ "$m" = 0 ] && [ "$h" -ge 1 ] && row PASS dind.b-public-from-cache "upstream blob GETs=$m hits=$h" || row FAIL dind.b-public-from-cache "upstream blob GETs=$m hits=$h"
refused dind.b-disallowed-registry "a-only.registry.test from wire b" -- dk i40c-db pull -q a-only.registry.test/public/app:1
check dind.a-allowed-registry "a-only.registry.test from wire a" -- dk i40c-da pull -q a-only.registry.test/public/app:1

printf 'FROM priv.registry.test/team-a/secret:1\nRUN cat /content\n' >"$W/Dockerfile.a"
printf 'FROM pub.registry.test/public/app:1\nRUN cat /content\n' >"$W/Dockerfile.b"
dk i40c-da rmi -f priv.registry.test/team-a/secret:1 >/dev/null 2>&1
if out=$(docker exec -i i40c-da docker build -q --pull -t a1 - <"$W/Dockerfile.a" 2>&1); then
  row INFO dind.a-build-private-certsd-only "docker build FROM the private image with the CA only in certs.d: worked"
else
  row INFO dind.a-build-private-certsd-only "docker build FROM the private image with the CA only in certs.d: $(printf '%s' "$out" | grep -o 'failed to fetch oauth token.*' | head -1 | cut -c1-140)"
fi
check dind.b-build-from-pub "docker build, FROM pub.registry.test/public/app:1 (certs.d, anonymous)" -- \
  sh -c "docker exec -i i40c-db docker build -q --pull -t b1 - < $W/Dockerfile.b"
# Engine c: wire b, the cache CA only in the system store.
check dind.c-system-store "CA only in the system store (no certs.d): docker pull pub.registry.test" -- dk i40c-dc pull -q pub.registry.test/public/app:1
check dind.c-build-system-store "docker build FROM pub.registry.test, CA only in the system store" -- \
  sh -c "docker exec -i i40c-dc docker build -q --pull -t c1 - < $W/Dockerfile.b"
dk i40c-dc login -u alice -p alice-pw priv.registry.test >/dev/null 2>&1
check dind.c-build-from-private-as-alice "docker build FROM A's private image, logged in as alice (from wire b)" -- \
  sh -c "docker exec -i i40c-dc docker build -q --pull -t c2 - < $W/Dockerfile.a"
dk i40c-dc logout priv.registry.test >/dev/null 2>&1
dk i40c-dc login -u bob -p bob-pw priv.registry.test >/dev/null 2>&1
if docker exec -i i40c-dc docker build -q --pull -t c3 - <"$W/Dockerfile.a" >/dev/null 2>&1; then
  row INFO dind.c-buildkit-token-reuse "same engine, alice logged out, bob logged in: the build still resolved A's image (no new token was requested for the repo: BuildKit reused alice's; engine-local)"
else
  row INFO dind.c-buildkit-token-reuse "same engine, alice logged out, bob logged in: refused"
fi
# B's own engine (logged in as bob; certs.d + system store).
dk i40c-db rmi -f priv.registry.test/team-a/secret:1 >/dev/null 2>&1
# refused_by_upstream NAME DETAIL CMD: the command fails AND the cache relayed an upstream 401 for
# wire b and team-a/secret meanwhile (so the refusal is authorization, not TLS or DNS).
refused_by_upstream() {
  local n=$1 d=$2 n0 k; shift 2
  n0=$(nlog)
  if "$@" >/dev/null 2>&1; then row FAIL "$n" "$d: served"; return; fi
  k=$(since "$n0" '"wire": "b"' 'team-a/secret' '"status": 401')
  [ "$k" -ge 1 ] && row PASS "$n" "$d: refused, upstream 401 x$k" || row FAIL "$n" "$d: failed, but no upstream 401 (wrong reason)"
}
refused_by_upstream dind.b-build-from-private-as-bob "docker build FROM A's private image in B's engine (bob)" \
  sh -c "docker exec -i i40c-db docker build -q --pull -t b2 - < $W/Dockerfile.a"
dk i40c-db logout priv.registry.test >/dev/null 2>&1
refused_by_upstream dind.b-build-from-private-anonymous "the same, logged out" \
  sh -c "docker exec -i i40c-db docker build -q --pull -t b3 - < $W/Dockerfile.a"

# tag moved upstream
commit i40c-pub:5000/public/app:1 "app v2"
dk i40c-da pull -q pub.registry.test/public/app:1 >/dev/null 2>&1
v=$(dk i40c-da run --rm pub.registry.test/public/app:1 cat /content 2>&1)
[ "$v" = "app v2" ] && row PASS dind.tag-moved "after the tag moved upstream: $v" || row FAIL dind.tag-moved "got: $v"

# hosts.toml (containerd image store): is a mirror for a non-Hub registry honored?
n0=$(nlog)
if dk i40c-da pull -q pub2.registry.test/public/app:1 >/dev/null 2>&1; then
  row INFO dind.hosts-toml.docker-certs-d "pull pub2 via /etc/docker/certs.d/pub2.registry.test/hosts.toml mirror: worked ($(since "$n0" 'ns=pub2') cache requests with ns=)"
else
  row INFO dind.hosts-toml.docker-certs-d "pull pub2 via /etc/docker/certs.d/pub2.registry.test/hosts.toml mirror: not honored ($(since "$n0" 'pub.registry.test') requests reached the cache)"
fi
n0=$(nlog)
if dk i40c-da pull -q pub3.registry.test/public/app:1 >/dev/null 2>&1; then
  row INFO dind.hosts-toml.containerd-certs-d "pull pub3 via /etc/containerd/certs.d/pub3.registry.test/hosts.toml: worked"
else
  row INFO dind.hosts-toml.containerd-certs-d "pull pub3 via /etc/containerd/certs.d/pub3.registry.test/hosts.toml: not honored ($(since "$n0" 'pub.registry.test') requests reached the cache)"
fi
rng=$(clog | grep -c '"range"'); row INFO cache.range-requests "blob requests with a Range header so far: $rng"

# ------------------------------------------------------------------ 3. Docker Hub: cold vs warm
# One round: fresh engines d (direct), a (cold, wire a), b (warm, wire b), c (warm, auth_ttl=60,
# wire b) and a fresh store. With SHAPE (e.g. 20mbit) and TC_IMAGE (any image with iproute2's tc),
# the WAN side is policed: the cache's back interface and the direct engine's interface.
hub_round() { # hub_round PREFIX LABEL STORE SHAPE
  local p=$1 label=$2 store=$3 shape=$4 td tc tw tw2 n0 n1 n2 m h bytes size mbps
  echo "== docker hub $label ($HUB_IMAGE)"
  start_cache "$store" 0
  dind "i40c-${p}d" i40c-wa "i40c-v${p}d" "" direct || row FAIL setup "dind ${p}d"
  dind "i40c-${p}a" i40c-wa "i40c-v${p}a" "$CA_IP" certsd || row FAIL setup "dind ${p}a"
  dind "i40c-${p}b" i40c-wb "i40c-v${p}b" "$CB_IP" certsd || row FAIL setup "dind ${p}b"
  dind "i40c-${p}c" i40c-wb "i40c-v${p}c" "$CB_IP" certsd || row FAIL setup "dind ${p}c"
  if [ -n "$shape" ]; then
    police i40c-cache "$(docker inspect -f '{{(index .NetworkSettings.Networks "i40c-back").IPAddress}}' i40c-cache)" "$shape"
    police "i40c-${p}d" "$(ip_on "i40c-${p}d" i40c-wa)" "$shape"
  fi
  td=$(t dk "i40c-${p}d" pull -q "$HUB_IMAGE") && row INFO "hub$label.direct" "fresh engine, no cache: $td s" || row FAIL "hub$label.direct" "pull failed"
  n0=$(nlog)
  tc=$(t dk "i40c-${p}a" pull -q "$HUB_IMAGE") && hubrow "hub$label.cold" "fresh engine, empty cache (wire a)" "$n0" a "$tc" || row FAIL "hub$label.cold" "pull failed"
  bytes=$(clog | tail -n +$((n0+1)) | grep '"host": "registry-1.docker.io"' | grep '"cache": "miss"' | python3 -c "import sys,json; print(sum(json.loads(l).get('size',0) for l in sys.stdin))")
  n1=$(nlog)
  tw=$(t dk "i40c-${p}b" pull -q "$HUB_IMAGE") && hubrow "hub$label.warm" "fresh engine, warm cache, per-blob HEAD (wire b)" "$n1" b "$tw" || row FAIL "hub$label.warm" "pull failed"
  m=$(since "$n1" '"wire": "b"' 'registry-1.docker.io' '"cache": "miss"'); h=$(since "$n1" '"wire": "b"' 'registry-1.docker.io' '"cache": "hit"')
  [ "$m" = 0 ] && [ "$h" -ge 1 ] && row PASS "hub$label.warm-from-cache" "upstream blob GETs=$m hits=$h" || row FAIL "hub$label.warm-from-cache" "upstream blob GETs=$m hits=$h"
  start_cache "$store" 60     # same store, authorization remembered for 60 s
  n2=$(nlog)
  tw2=$(t dk "i40c-${p}c" pull -q "$HUB_IMAGE") && hubrow "hub$label.warm-ttl" "fresh engine, warm cache, auth_ttl=60 (wire b)" "$n2" b "$tw2" || row FAIL "hub$label.warm-ttl" "pull failed"
  size=$(dk "i40c-${p}b" image inspect -f '{{.Size}}' "$HUB_IMAGE")
  mbps=$(python3 -c "print(round($bytes*8/1e6/max(float('$td'),0.1),1))")
  row INFO "hub$label.size" "compressed blobs $((bytes/1000000)) MB, unpacked image $((size/1000000)) MB; direct pull = $mbps Mbit/s effective (incl. unpack)"
  if [ -n "$shape" ]; then unpolice i40c-cache; fi
}
t() { local s e; s=$(date +%s.%N); "$@" >/dev/null 2>&1 || return 1; e=$(date +%s.%N); python3 -c "print(round($e-$s,1))"; }
hubrow() { # hubrow NAME DETAIL N0 WIRE SECONDS
  local m h
  m=$(since "$3" "\"wire\": \"$4\"" 'registry-1.docker.io' '"cache": "miss"')
  h=$(since "$3" "\"wire\": \"$4\"" 'registry-1.docker.io' '"cache": "hit"')
  row INFO "$1" "$2: $5 s (upstream blob GETs=$m, hits=$h)"
}
tcx() { docker run --rm --network "container:$1" --cap-add NET_ADMIN --entrypoint sh "$TC_IMAGE" -c "$2"; }
police() { # police CONTAINER IP RATE: drop ingress above RATE on the interface holding IP
  tcx "$1" "IF=\$(ip -o -4 addr | awk '\$4 ~ /^$2\\// {print \$2}'); tc qdisc add dev \$IF handle ffff: ingress && tc filter add dev \$IF parent ffff: protocol ip u32 match u32 0 0 police rate $3 burst 256k drop flowid :1 && echo \$IF" >/dev/null
}
unpolice() { tcx "$1" "for i in \$(ls /sys/class/net); do tc qdisc del dev \$i ingress 2>/dev/null; done; true"; }

if [ "$HUB" = 1 ]; then
  hub_round h "" /var/cache/hub ""
  if [ -n "${SHAPE:-}" ] && [ -n "${TC_IMAGE:-}" ]; then
    hub_round s "-$SHAPE" /var/cache/hub-shaped "$SHAPE"
  fi
fi
