#!/bin/bash
# Record logs in containers (Issue #40). Stand-ins:
#   i40r-recordd   the gw VM's record store; reads the gateway's files read-only
#   i40r-gw-a      a real sekimore-gw gateway for zone 1's sandbox wire
#   i40r-host      the host: one Unix socket per zone VM (vz's per-VM vsock socket), relay.py
#   i40r-z1root    zone 1's VM root: the shipper with a journal and an Incus feed; sees only its socket
#   i40r-z2root    zone 2's VM root, the same
#   i40r-z1sbx     zone 1's sandbox container: on the wire, no socket, AF_VSOCK denied by seccomp
# Prints PASS/FAIL/INFO rows and exits 1 on any FAIL.  bash test/records-in-docker.sh [clean]
# KEEP=1 leaves the containers up.
# shellcheck disable=SC2016 # the checks are eval'd strings
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
IMG=${IMG:-ghcr.io/amakata/sekimore-gw:0.3.2-beta.15}
APP=i40r-app
C="i40r-recordd i40r-gw-a i40r-host i40r-z1root i40r-z2root i40r-z1sbx"
V="i40r-store i40r-sock-gw i40r-sock-z1 i40r-sock-z2 i40r-gwdata i40r-squidlog i40r-ulog i40r-conf"
# shellcheck disable=SC2086 # word lists
cleanup() { docker rm -f $C >/dev/null 2>&1; docker volume rm $V >/dev/null 2>&1; }
cleanup; [ "${1:-}" = clean ] && exit 0
fails=0
row()  { printf '%-5s %-28s %s\n' "$1" "$2" "$3"; [ "$1" = FAIL ] && fails=$((fails + 1)); }
check() { if eval "$2"; then row PASS "$1" "${3:-}"; else row FAIL "$1" "${3:-}"; fi; }
die() { echo "records-in-docker: $*" >&2; cleanup; exit 1; }

ctx=$(mktemp -d); trap 'rm -rf "$ctx"' EXIT
cp "$here"/*.py "$here/test/fake-journalctl.py" "$ctx/"
cat > "$ctx/Dockerfile" <<'EOF'
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends python3 curl ca-certificates dnsutils iproute2 \
 && rm -rf /var/lib/apt/lists/*
COPY *.py /r/
EOF
docker build -q -t "$APP" "$ctx" >/dev/null || die "image build failed"
# seccomp for the sandbox: everything allowed except socket(AF_VSOCK=40), as the zone VM's Incus profile does
cat > "$ctx/no-vsock.json" <<'EOF'
{"defaultAction": "SCMP_ACT_ALLOW",
 "syscalls": [{"names": ["socket"], "action": "SCMP_ACT_ERRNO", "errnoRet": 1,
               "args": [{"index": 0, "value": 40, "op": "SCMP_CMP_EQ"}]}]}
EOF

# ---- the gateway for zone 1's sandbox wire (as spike/wiring/harness.sh) ----
conf() { cat <<'YML'
name: i40-shop
allow_domains:
  - pypi.org
  - .pythonhosted.org
block_domains: []
allow_ips: []
network:
  host_enforcement: false
  lan_subnets:
    - "10.140.1.0/24"
proxy:
  enabled: true
  port: 3128
database_path: "/data/security_gateway.db"
YML
}
conf | docker run --rm -i -v i40r-conf:/c --entrypoint sh "$IMG" -c 'cat > /c/config.yml'
sha=$(conf | sha256sum | cut -d' ' -f1)
conf | docker run --rm -i -v i40r-gwdata:/data --entrypoint sekimore-relay "$IMG" \
  config-approvals add --version 1 --sha256 "$sha" --mac "$(printf "0%.0s" $(seq 64))" --by spike --project i40-shop >/dev/null \
  || die "approve failed"
docker run -d --name i40r-gw-a --cap-add NET_ADMIN --cap-add NET_RAW --sysctl net.ipv4.ip_forward=1 \
  -v i40r-gwdata:/data -v i40r-conf:/etc/sekimore:ro -v i40r-squidlog:/var/log/squid -v i40r-ulog:/var/log/ulog \
  --entrypoint sh "$IMG" -c 'until ip link show lan0 >/dev/null 2>&1; do sleep 0.2; done; exec /app/entrypoint.sh' >/dev/null
docker run -d --name i40r-z1sbx --network none --cap-add NET_ADMIN --security-opt seccomp="$ctx/no-vsock.json" "$APP" sleep infinity >/dev/null
pg=$(docker inspect -f '{{.State.Pid}}' i40r-gw-a); pa=$(docker inspect -f '{{.State.Pid}}' i40r-z1sbx)
docker run --rm --privileged --pid=host --net=host "$APP" sh -ec "
  ip link add i40a-sbx type veth peer name i40a-gw
  ip link set i40a-sbx netns $pa; ip link set i40a-gw netns $pg
  nsenter -t $pa -n sh -ec 'ip link set i40a-sbx name eth0; ip addr add 10.140.1.2/24 dev eth0; ip link set eth0 up; ip route add default via 10.140.1.1'
  nsenter -t $pg -n sh -ec 'ip link set i40a-gw name lan0; ip addr add 10.140.1.1/24 dev lan0; ip link set lan0 up'" || die "wire failed"
docker exec i40r-z1sbx sh -c 'echo nameserver 10.140.1.1 > /etc/resolv.conf'

# ---- the record store, the host, the zone VM roots ----
docker run -d --name i40r-recordd --network none -v i40r-store:/store -v i40r-sock-gw:/run/gw \
  -v i40r-gwdata:/gw/data:ro -v i40r-squidlog:/gw/squid:ro -v i40r-ulog:/gw/ulog:ro "$APP" \
  python3 /r/recordd.py serve --root /store --sock /run/gw/records.sock --segment 65536 --stream-cap 262144 \
    --tail z1:shop:net.sandbox.audit:/gw/data/relay/audit.jsonl \
    --tail z1:shop:net.sandbox.squid:/gw/squid/access.log \
    --tail z1:shop:net.sandbox.firewall:/gw/ulog/firewall.log >/dev/null
docker run -d --name i40r-host --network none -v i40r-sock-gw:/run/gw -v i40r-sock-z1:/run/z1 -v i40r-sock-z2:/run/z2 "$APP" \
  sh -c 'until [ -S /run/gw/records.sock ]; do sleep 0.1; done; exec python3 /r/relay.py --gw /run/gw/records.sock \
    --zone z1:shop:/run/z1/records.sock --zone z2:blog:/run/z2/records.sock' >/dev/null
for z in z1 z2; do
  docker run -d --name "i40r-${z}root" --network none -v "i40r-sock-$z:/run/vsock" "$APP" sh -c '
    touch /tmp/journal.json /tmp/incus.json
    exec python3 /r/shipper.py --sock /run/vsock/records.sock --state /var/lib/shipper \
      --input "journal=python3 /r/fake-journalctl.py /tmp/journal.json -f" --input "incus=tail -n +1 -F /tmp/incus.json"' >/dev/null
done
# journal lines in journald's JSON shape (from memory; the machine run checks the real one)
journal() { # zone from to message
  docker exec "i40r-$1root" python3 -c '
import json, sys, time
z, a, b, msg = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
with open("/tmp/journal.json", "a") as f:
    for i in range(a, b + 1):
        f.write(json.dumps({"__CURSOR": "s=1;i=%x" % i, "__REALTIME_TIMESTAMP": str(int(time.time() * 1e6)),
                            "_BOOT_ID": "b1", "SYSLOG_IDENTIFIER": "incusd", "PRIORITY": "6", "MESSAGE": "%s %d" % (msg, i)}) + "\n")
' "$1" "$2" "$3" "$4"
}
incus_event() { # zone action instance
  docker exec "i40r-$1root" sh -c "printf '%s\n' '{\"type\":\"lifecycle\",\"timestamp\":\"2026-12-22T10:00:00Z\",\"metadata\":{\"action\":\"$2\",\"source\":\"/1.0/instances/$3\"},\"project\":\"default\"}' >> /tmp/incus.json"
}
rd() { docker exec i40r-host python3 /r/records.py --gw /run/gw/records.sock "$@"; }
count() { rd "$1" --only "$2" 2>/dev/null | grep -vc '^--'; }
waitfor() { for _ in $(seq "${3:-100}"); do [ "$(count "$1" "$2")" -ge "$4" ] && return 0; sleep 0.2; done; return 1; }

journal z1 1 100 "zone1 line"
journal z2 1 30 "zone2 line"
incus_event z1 instance-started sandbox
incus_event z1 instance-started trusted
check records.z1.journal 'waitfor shop vm 100 100' "100 journal records from zone 1's VM root"
check records.z1.incus 'waitfor shop incus 100 2' "2 Incus lifecycle records"
check records.z2.journal 'waitfor blog vm 100 30' "zone 2's records are its own"
check records.separate '[ "$(rd blog | grep -c zone1)" = 0 ] && [ "$(rd shop | grep -c zone2)" = 0 ]'

# ---- the sandbox container ----
out=$(docker exec i40r-z1sbx python3 -c 'import socket
try:
    socket.socket(40, socket.SOCK_STREAM); print("opened")
except OSError as e: print(e.errno)' 2>&1)
check sandbox.vsock.denied '[ "$out" = 1 ]' "socket(AF_VSOCK) -> errno $out (EPERM by seccomp)"
check sandbox.no.record.socket '! docker exec i40r-z1sbx sh -c "find / -xdev -name \"records.sock\" 2>/dev/null | grep -q ."' "no record socket inside"
docker exec i40r-z1sbx sh -c 'for d in pypi.org cloud.debian.org; do timeout 8 curl -sS -o /dev/null https://$d/; timeout 8 curl -sS -o /dev/null -x http://10.140.1.1:3128 https://$d/; done; timeout 5 curl -sS -o /dev/null -k https://1.1.1.1/' >/dev/null 2>&1
sleep 2
for s in squid firewall audit; do
  n=$(docker exec i40r-recordd sh -c "cat /store/zones/z1/net.sandbox.$s/*.jsonl 2>/dev/null | wc -l")
  if [ "$s" = squid ]; then check "records.gw.$s" '[ "$n" -ge 1 ]' "$n lines from the gateway's access.log"
  else row INFO "records.gw.$s" "$n lines"; fi
done
row INFO reader.sample "$(rd shop --only sandbox -n 1)"

# ---- a zone VM root that tries to forge, rewrite or delete ----
docker exec i40r-z1root python3 -c '
import json, socket, time
s = socket.socket(socket.AF_UNIX); s.connect("/run/vsock/records.sock"); f = s.makefile("rb")
def send(o):
    s.sendall((json.dumps(o) + "\n").encode()); return json.loads(f.readline())
r = []
r.append(send({"hello": {"zone": "z2", "project": "blog"}}))
r.append(send({"op": "delete", "zone": "z2"}))
r.append(send({"stream": "net.trusted.audit", "epoch": "x", "seq": 1, "ts": time.time(), "data": {"event": "forged"}}))
r.append(send({"stream": "journal", "epoch": "x", "seq": 1, "ts": time.time(), "zone": "z2", "data": {"MESSAGE": "forged for zone2"}}))
print(json.dumps(r))' > "$ctx/forge.json" 2>&1
check forge.refused 'python3 -c "import json,sys; r=json.load(open(sys.argv[1])); sys.exit(0 if all(\"error\" in x for x in r[:3]) and \"ack\" in r[3] else 1)" "$ctx/forge.json"' "hello, delete, net.* refused; the last stored under zone 1"
check forge.zone2.untouched '[ "$(rd blog | grep -c forged)" = 0 ] && [ "$(count blog vm)" = 30 ]'
check forge.lands.in.zone1 '[ "$(rd shop | grep -c "forged for zone2")" = 1 ]' "a zone VM root can write its own records, nothing else"

# ---- the store restarts; the shipper restarts; nothing lost or repeated ----
docker restart i40r-recordd >/dev/null
journal z1 101 150 "zone1 line"
docker restart i40r-z1root >/dev/null; sleep 1
journal z1 151 200 "zone1 line"
check restart.delivered 'waitfor shop vm 150 201' "200 journal + 1 forged record after both restarts"
check restart.no.gap '! rd shop | grep -q "missing"'
check restart.no.dup '[ "$(rd shop --only vm | grep -c "zone1 line")" = 200 ]'

# ---- destroy: the records stay and are listed ----
docker exec i40r-host python3 -c '
import json, socket
s = socket.socket(socket.AF_UNIX); s.connect("/run/gw/records.sock")
s.sendall((json.dumps({"op": "destroyed", "zone": "z1"}) + "\n").encode()); print(s.recv(100).decode().strip())' >/dev/null
docker rm -f i40r-z1root i40r-z1sbx >/dev/null
check destroyed.kept '[ "$(count shop vm)" = 201 ] && rd shop --instances | grep -q destroyed' "$(rd shop --instances)"

echo "records-in-docker: $fails FAIL"
[ "${KEEP:-}" = 1 ] || cleanup
[ "$fails" = 0 ]
