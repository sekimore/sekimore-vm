#!/bin/bash
# Linux check of the cable without Windows or VMs: three containers share a volume of unix
# sockets, which stand in for OpenVMM's vsock sockets.
#   - "gw" and "zone" (--network none, a TAP device each): the guests. Each runs
#     "sekivm-cable serve -hybrid" on /s/<vm>.sock (in place of OpenVMM's <base>, answering the
#     CONNECT handshake itself) and the forwarder "fwd" to /s/<vm>.sock_1024.
#   - "relay": the host. sekivm-cable relay on /s/gw.sock_1024 and /s/zone.sock_1024, and
#     test/chop between the zone's forwarder and the relay, which splits the stream at random
#     offsets (a vsock stream need not keep writes whole), and test/chop -half-open in front of
#     the gw's forwarder, which passes on the relay's close only when the forwarder writes (as
#     vfkit does on macOS).
# Then "sekivm-cable measure" runs the same checks as on Windows (ping, rtt, iperf3 TCP and UDP
# both ways, every byte of a 256 MiB transfer both ways, no other link, no route out), followed by
# restarts: the zone's forwarder, then the relay; the cable must come back each time. Finally an
# MTU 9000 run (INFO) and AF_VSOCK over the loopback transport (CID 1) when the kernel has it.
# Needs docker; pulls golang and debian:trixie and installs iproute2/iperf3 from Debian.
#   bash test/cable-in-docker.sh [clean]
# shellcheck disable=SC2016,SC2329,SC2034 # the checks are eval'd strings
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
P=spike-wincable
cleanup() {
  docker rm -f $P-gw $P-zone $P-relay >/dev/null 2>&1
  docker volume rm $P-sock >/dev/null 2>&1
}
cleanup; [ "${1:-}" = clean ] && exit 0
die() { echo "cable-in-docker: $*" >&2; exit 1; }
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }

case $(uname -m) in x86_64) A=amd64 ;; aarch64|arm64) A=arm64 ;; *) die "arch $(uname -m)" ;; esac
bash "$here/test/go.sh" build -trimpath -o "bin/sekivm-cable-linux-$A" . || die "go build"
GOOS=linux GOARCH=$A bash "$here/test/go.sh" build -trimpath -o "bin/chop-linux-$A" ./test/chop || die "go build chop"

ctx=$(mktemp -d); trap 'rm -rf "$ctx"' EXIT
cat > "$ctx/Dockerfile" <<'EOF'
FROM debian:trixie
RUN apt-get -qq update && DEBIAN_FRONTEND=noninteractive apt-get -qq install -y --no-install-recommends \
      iproute2 iperf3 iputils-ping procps >/dev/null && rm -rf /var/lib/apt/lists/*
EOF
cp "$here/bin/sekivm-cable-linux-$A" "$ctx/sekivm-cable"
cp "$here/bin/chop-linux-$A" "$ctx/chop"
printf 'COPY sekivm-cable chop /usr/local/bin/\nRUN mkdir -p /var/lib/sekivm /run/sekivm && echo "ok test image" > /var/lib/sekivm/provisioned\n' >> "$ctx/Dockerfile"
docker build --network host -q -t $P "$ctx" >/dev/null || die "docker build"

docker volume create $P-sock >/dev/null
docker run -d --name $P-relay -v $P-sock:/s $P sleep infinity >/dev/null || die "run relay"
start_relay() {
  docker exec -d $P-relay sh -c 'exec sekivm-cable relay -a /s/gw.sock_1024 -b /s/zone.sock_1024 -stats /s/relay.json 2>>/s/relay.log'
}
start_relay
docker exec -d $P-relay sh -c 'exec chop /s/zone-chop.sock /s/zone.sock_1024 2>>/s/chop.log'
docker exec -d $P-relay sh -c 'exec chop -half-open /s/gw-vfkit.sock /s/gw.sock_1024 2>>/s/chop-gw.log'
start_fwd() { # <vm> <target> <addr> <mac>
  docker exec -d $P-"$1" sh -c "exec sekivm-cable fwd -connect unix:$2 -dev cable0 -mac $4 -addr $3 -mtu 1500 -state /run/sekivm/fwd.state 2>>/s/fwd-$1.log"
}
for v in gw zone; do
  docker run -d --name $P-$v --hostname $v --network none --cap-add NET_ADMIN --device /dev/net/tun \
    -v $P-sock:/s $P sleep infinity >/dev/null || die "run $v"
  docker exec -d $P-$v sh -c "exec sekivm-cable serve -listen unix:/s/$v.sock -hybrid 2>>/s/serve-$v.log"
done
start_fwd gw /s/gw-vfkit.sock 10.9.0.1/24 02:5e:c0:00:09:01
start_fwd zone /s/zone-chop.sock 10.9.0.2/24 02:5e:c0:00:09:02
sleep 2
relay_pid() { docker exec $P-relay pgrep -f 'sekivm-cable relay' | head -n 1; }

measure() { # <rows file in /s> [extra flags]
  f=$1; shift
  docker exec $P-relay sekivm-cable measure -gw-sock /s/gw.sock -zone-sock /s/zone.sock \
    -relay-stats /s/relay.json -out "/s/$f" -dur 5 -wait 30 -scan-to 0 \
    -probes "docker-host=172.17.0.1:22,public=1.1.1.1:443" -pids "relay=$(relay_pid)" "$@"
}
echo "== measure (MTU 1500, the zone's stream chopped)"
measure rows.txt -idle 5; rc=$?
rows=$(docker exec $P-relay cat /s/rows.txt)
check "measure exits 0 (no FAIL row)" '[ $rc = 0 ]'
for s in gw.ctl zone.ctl gw.links zone.links gw.cable.fwd zone.cable.fwd relay.link cable.ping.zone-gw cable.ping.gw-zone \
         cable.tcp.zone-gw.1 cable.tcp.gw-zone.1 cable.tcp.zone-gw.4 cable.tcp.gw-zone.4 cable.udp.zone-gw.100M cable.udp.gw-zone.100M \
         cable.integrity.zone-gw cable.integrity.gw-zone gw.deny.docker-host zone.deny.public relay.bad-frames; do
  check "row $s PASS" 'echo "$rows" | grep -q "^$s PASS "'
done
check "relay cpu sampled" 'echo "$rows" | grep "^cable.tcp.zone-gw.1 " | grep -q "cpu relay [0-9]*%"'
check "idle cpu sampled, with the cable's idle frames" 'echo "$rows" | grep "^idle.cpu INFO 5s" | grep -q "relay [0-9]*%.*frames over the cable meanwhile"'
check "rtt measured" 'echo "$rows" | grep -q "^cable.rtt.zone-gw INFO .*p99"'

ping_ok() { docker exec $P-zone ping -c 1 -W 1 10.9.0.1 >/dev/null 2>&1; }
wait_ping() { for _ in $(seq 30); do ping_ok && return 0; sleep 0.5; done; return 1; }

echo "== restart the zone's forwarder"
docker exec $P-zone pkill -f 'sekivm-cable fwd'
sleep 1
check "no ping while the zone's forwarder is down" '! ping_ok'
start_fwd zone /s/zone-chop.sock 10.9.0.2/24 02:5e:c0:00:09:02
check "ping again after the forwarder restarts" 'wait_ping'
check "relay counted a second zone connect" 'sleep 1.2; docker exec $P-relay cat /s/relay.json | grep -q "\"connects\":\[1,2\]"'

echo "== restart the relay"
zone_connects() { docker exec $P-zone sed -n 's/.* connects=\([0-9]*\) .*/\1/p' /run/sekivm/fwd.state; }
docker exec $P-relay pkill -f 'sekivm-cable relay'
sleep 1
check "no ping while the relay is down" '! ping_ok'
# chop accepts the zone's connect and closes it when the relay is gone, as vfkit does on macOS:
# the forwarder must back off, not redial at once
c0=$(zone_connects); sleep 4; c1=$(zone_connects)
echo "INFO  the zone's forwarder connected $((c1 - c0)) times in 4 s with nothing behind chop"
check "the zone's forwarder backs off when its stream is closed at once (at most 8 connects in 4 s)" '[ $((c1 - c0)) -le 8 ]'
docker exec $P-relay rm -f /s/relay.json   # the old relay's counters: gw_back reads the new one's
start_relay
# the gw's wire is quiet (only the zone pinged meanwhile) and its proxy is half-open: its own
# keepalive must find the dead stream, not a ping and not the idle timeout
gw_back() { for _ in $(seq 40); do docker exec $P-relay cat /s/relay.json 2>/dev/null | grep -q '"a_connected":true' && return 0; sleep 0.1; done; return 1; }
check "the quiet gw's forwarder is on the new relay within 4 s, before any ping (keepalive, no idle timeout)" \
  'gw_back && docker exec $P-gw grep -q " timeouts=0 " /run/sekivm/fwd.state'
echo "INFO  new relay: $(docker exec $P-relay sh -c 'grep -o "\"[ab]_connected_ms\":[0-9]*" /s/relay.json' | tr '\n' ' ')(ms after it started)"
check "both forwarders redial; ping again" 'wait_ping'
measure rows2.txt -idle 0 -udp-rates 100M -xfer-bytes 67108864 >/dev/null; rc=$?
check "measure after the restarts: no FAIL row" '[ $rc = 0 ]'

echo "== MTU 9000 (INFO)"
for v in gw zone; do docker exec $P-$v ip link set cable0 mtu 9000; done
docker exec $P-gw sh -c 'iperf3 -s -1 > /dev/null 2>&1 &'; sleep 0.5
mtu9k=$(docker exec $P-zone iperf3 -c 10.9.0.1 -t 5 | grep receiver | grep -o '[0-9.]* [MG]bits/sec')
echo "INFO  MTU 9000 zone->gw: ${mtu9k:-not measured}"
check "MTU 9000 carries TCP" '[ -n "$mtu9k" ]'

echo "== AF_VSOCK loopback (CID 1)"
if docker run --rm --privileged $P sh -ec '
     (sekivm-cable serve -listen vsock:1099 >/dev/null 2>&1 &) ; sleep 0.5
     sekivm-cable vsockscan -cid 1 -from 1098 -to 1100 -skip 0 2>&1 | grep -q "open=\[1099\]"' 2>/dev/null; then
  echo "ok    AF_VSOCK dial/listen over the loopback transport (vsockscan finds the serve port)"
else
  echo "INFO  AF_VSOCK loopback not available in this kernel/container: the vsock code is checked on Windows only"
fi

echo
echo "$rows" | awk '{printf "%-5s %-28s ", $2, $1; $1=$2=""; print substr($0,3)}'
echo
if [ $fails = 0 ]; then echo "cable-in-docker: all checks passed"; cleanup; exit 0; fi
echo "cable-in-docker: $fails failed (containers kept; logs in volume $P-sock: docker exec $P-relay sh -c 'tail /s/*.log')"
exit 1
