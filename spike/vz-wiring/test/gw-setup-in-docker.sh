#!/bin/bash
# Linux check of guest/gw-setup.sh without VMs: a privileged Debian container with its own
# dockerd plays the gw VM, veth pairs with the cable MACs play the cables, and three app
# containers (spike/wiring/Dockerfile.app) sit at the other ends. Then wiring-test.sh runs in
# app-a, a git clone and the throughput helpers run through gw-a, and gw-iperf.sh is checked
# (iperf3 over the cable, the ACCEPT rule removed afterwards). Needs docker with --privileged and
# the gateway image pulled on the host.
#   bash test/gw-setup-in-docker.sh [clean]
set -u
IMG=${IMG:-ghcr.io/amakata/sekimore-gw:0.3.2-beta.15}
here=$(cd "$(dirname "$0")/.." && pwd)
wiring=$(cd "$here/../wiring" && pwd)
cleanup() {
  docker rm -f spike-gwvm spike-app-a spike-app-b spike-app-c >/dev/null 2>&1
  docker volume rm spike-gwvm-docker >/dev/null 2>&1
}
cleanup; [ "${1:-}" = clean ] && exit 0
die() { echo "gw-setup-in-docker: $*" >&2; exit 1; }

ctx=$(mktemp -d); trap 'rm -rf "$ctx"' EXIT
cp "$here/guest/dev/Dockerfile" "$here/guest/dev/entry.sh" "$here/guest/dev/compose.yaml" "$ctx/"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTest test" > "$ctx/authorized_keys"
docker build -q -t spike-gwvm "$ctx" >/dev/null || die "build spike-gwvm"
docker build -q -t vmspike-app -f "$wiring/Dockerfile.app" "$wiring" >/dev/null || die "build vmspike-app"

docker run -d --name spike-gwvm --privileged -v spike-gwvm-docker:/var/lib/docker spike-gwvm >/dev/null || die "run spike-gwvm"
for _ in $(seq 60); do docker exec spike-gwvm docker info >/dev/null 2>&1 && break; sleep 1; done
docker exec spike-gwvm sh -c 'apt-get -qq update && apt-get -qq install -y --no-install-recommends iproute2 iperf3 >/dev/null' || die "iproute2 iperf3"
docker save "$IMG" | docker exec -i spike-gwvm docker load -q || die "loading $IMG"

pg=$(docker inspect -f '{{.State.Pid}}' spike-gwvm)
for x in a:1 b:2 c:3; do
  n=${x#*:}; x=${x%:*}
  docker run -d --name "spike-app-$x" --network none --privileged vmspike-app sleep infinity >/dev/null
  pa=$(docker inspect -f '{{.State.Pid}}' "spike-app-$x")
  docker run --rm --privileged --pid=host --net=host vmspike-app sh -ec "
    ip link add c$x-gw address 02:5e:c0:00:0$n:01 type veth peer name c$x-app address 02:5e:c0:00:0$n:02
    ip link set c$x-gw netns $pg; ip link set c$x-app netns $pa
    nsenter -t $pa -n sh -ec 'ip link set c$x-app name eth0; ip addr add 10.100.$n.2/24 dev eth0; ip link set eth0 up; ip route add default via 10.100.$n.1'
    nsenter -t $pg -n ip link set c$x-gw up" || die "cable $x"
  docker exec "spike-app-$x" sh -c "echo nameserver 10.100.$n.1 > /etc/resolv.conf"
done

wan_mac=$(docker exec spike-gwvm cat /sys/class/net/eth0/address)
domains=$(cd "$here" && python3 -B -c 'import kit; print(" ".join(kit.ALLOW_DOMAINS))')
docker exec spike-gwvm mkdir -p /opt/spike /etc/spike
docker cp "$here/guest/common.sh" spike-gwvm:/opt/spike/common.sh
docker cp "$here/guest/gw-setup.sh" spike-gwvm:/opt/spike/gw-setup.sh
docker cp "$here/guest/gw-wire.sh" spike-gwvm:/opt/spike/gw-wire.sh
docker cp "$here/guest/gw-iperf.sh" spike-gwvm:/opt/spike/gw-iperf.sh
docker cp "$here/guest/net-download.sh" spike-gwvm:/opt/spike/net-download.sh
docker exec -i spike-gwvm sh -c 'cat > /etc/spike/env' <<EOF
SPIKE_VM='gw'
GW_IMAGE='$IMG'
WAN_MAC='$wan_mac'
WIRES='a b c'
ALLOW_DOMAINS='$domains'
WIRE_a_N='1'
WIRE_a_MAC='02:5e:c0:00:01:01'
WIRE_b_N='2'
WIRE_b_MAC='02:5e:c0:00:02:01'
WIRE_c_N='3'
WIRE_c_MAC='02:5e:c0:00:03:01'
EOF
docker exec spike-gwvm bash /opt/spike/gw-setup.sh > /dev/null 2>&1
echo "--- spike.log of the gw stand-in"
docker exec spike-gwvm cat /var/log/spike.log
docker exec spike-gwvm grep -q 'SPIKE gw.ready=' /var/log/spike.log || die "gw-setup.sh did not reach gw.ready"

gw_ip=$(docker exec spike-gwvm ip -4 -o addr show dev eth0 | awk '{ split($4, a, "/"); print a[1]; exit }')
router=$(docker exec spike-gwvm ip -4 route show default | awk '{ print $3; exit }')
docker cp "$wiring/wiring-test.sh" spike-app-a:/wiring-test.sh
rc=0
for h in "$router" "$gw_ip" 172.31.1.1; do
  echo "--- wiring-test in app-a, HOST=$h"
  docker exec -e GW=10.100.1.1 -e OTHER_APP="10.100.2.2 10.100.3.2" -e OTHER_GW="10.100.2.1 10.100.3.1" -e HOST="$h" \
    -e ALLOWED=pypi.org -e DENIED=cloud.debian.org spike-app-a sh /wiring-test.sh || rc=1
done
echo "--- through gw-a: deb.debian.org over https and http (must answer), registry-1.docker.io (401 without a token)"
code=$(docker exec spike-app-a curl -s -o /dev/null -w '%{http_code}' https://deb.debian.org/debian/dists/trixie/Release)
echo "deb.debian.org: $code"; [ "$code" = 200 ] || rc=1
# plain HTTP too: the apt sources in the debian:trixie image (dev's base) are http://
code=$(docker exec spike-app-a curl -s -o /dev/null -w '%{http_code}' http://deb.debian.org/debian/dists/trixie/InRelease)
echo "deb.debian.org (http): $code"; [ "$code" = 200 ] || rc=1
code=$(docker exec spike-app-a curl -s -o /dev/null -w '%{http_code}' https://registry-1.docker.io/v2/)
# Informational: where the docker host's DNS maps Docker Hub to a private mirror, this fails.
echo "registry-1.docker.io: $code (informational)"
echo "--- through gw-a: git clone (github.com), net-download.sh vm"
docker exec -e DEBIAN_FRONTEND=noninteractive spike-app-a sh -c \
  'apt-get -qq update && apt-get -qq install -y --no-install-recommends git iperf3 >/dev/null' \
  || { echo "apt-get install git iperf3 through gw-a failed"; rc=1; }
url=$(cd "$here" && python3 -B -c 'import kit; print(kit.CLONE_URL)')
# Informational, like registry-1.docker.io: where the docker host's DNS maps github.com to a
# private address (a relay), the gateway refuses it.
head=$(docker exec spike-app-a sh -c 'rm -rf /tmp/r && timeout 120 git clone -q --depth 1 "$1" /tmp/r && git -C /tmp/r rev-parse HEAD' sh "$url" 2>&1)
echo "git clone $url: $(echo "$head" | tail -n 1) (informational)"
docker cp "$here/guest/net-download.sh" spike-app-a:/net-download.sh
url=https://deb.debian.org/debian/dists/trixie/main/Contents-all.gz
out=$(docker exec spike-gwvm sh /opt/spike/net-download.sh vm "$url") || rc=1
echo "net-download vm (gw stand-in): $out"
out=$(docker exec spike-app-a sh /net-download.sh vm "$url") || rc=1
echo "net-download vm (app-a via gw-a): $out"
echo "--- gw-iperf.sh: iperf3 app-a <-> gw-a over the cable"
# without the rule: a listening server in gw-a's netns must still be unreachable (the gateway's
# INPUT drops it), else the rule would prove nothing
docker exec -d spike-gwvm sh -c 'nsenter -t "$(docker inspect -f "{{.State.Pid}}" gw-a)" -n timeout 15 iperf3 -s -1 -B 10.100.1.1'
sleep 1
if docker exec spike-app-a timeout 10 iperf3 -c 10.100.1.1 -t 1 --connect-timeout 2000 >/dev/null 2>&1; then
  echo "iperf3 reached gw-a without the rule"; rc=1
else
  echo "without the rule: iperf3 to gw-a blocked"
fi
sleep 15   # the rule-less server times out and frees 5201
docker exec spike-gwvm bash /opt/spike/gw-iperf.sh start a || rc=1
docker exec spike-gwvm docker exec gw-a iptables -S INPUT | head -n 3
for rev in "" -R; do
  docker exec spike-app-a timeout 40 iperf3 -c 10.100.1.1 -t 3 -f m --connect-timeout 5000 $rev | grep -E 'sender|receiver' || rc=1
done
docker exec spike-gwvm bash /opt/spike/gw-iperf.sh stop a || rc=1
if docker exec spike-gwvm docker exec gw-a iptables -S INPUT | grep -q spike-iperf; then echo "rule left in gw-a"; rc=1; fi
if docker exec spike-app-a timeout 10 iperf3 -c 10.100.1.1 -t 1 --connect-timeout 2000 >/dev/null 2>&1; then
  echo "iperf3 still reaches gw-a after stop"; rc=1
fi
[ "${KEEP:-}" = 1 ] || cleanup
echo "gw-setup-in-docker: exit $rc"
exit $rc
