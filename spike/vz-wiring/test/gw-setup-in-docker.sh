#!/bin/bash
# Linux check of guest/gw-setup.sh without VMs: a privileged Debian container with its own
# dockerd plays the gw VM, veth pairs with the cable MACs play the cables, and two app
# containers (spike/wiring/Dockerfile.app) sit at the other ends. Then wiring-test.sh runs in
# app-a. Needs docker with --privileged and the gateway image pulled on the host.
#   bash test/gw-setup-in-docker.sh [clean]
set -u
IMG=${IMG:-ghcr.io/amakata/sekimore-gw:0.3.2-beta.15}
here=$(cd "$(dirname "$0")/.." && pwd)
wiring=$(cd "$here/../wiring" && pwd)
cleanup() {
  docker rm -f spike-gwvm spike-app-a spike-app-b >/dev/null 2>&1
  docker volume rm spike-gwvm-docker >/dev/null 2>&1
}
cleanup; [ "${1:-}" = clean ] && exit 0
die() { echo "gw-setup-in-docker: $*" >&2; exit 1; }

ctx=$(mktemp -d); trap 'rm -rf "$ctx"' EXIT
cp "$here/guest/dev/Dockerfile" "$here/guest/dev/entry.sh" "$ctx/"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTest test" > "$ctx/authorized_keys"
docker build -q -t spike-gwvm "$ctx" >/dev/null || die "build spike-gwvm"
docker build -q -t vmspike-app -f "$wiring/Dockerfile.app" "$wiring" >/dev/null || die "build vmspike-app"

docker run -d --name spike-gwvm --privileged -v spike-gwvm-docker:/var/lib/docker spike-gwvm >/dev/null || die "run spike-gwvm"
for _ in $(seq 60); do docker exec spike-gwvm docker info >/dev/null 2>&1 && break; sleep 1; done
docker exec spike-gwvm sh -c 'apt-get -qq update && apt-get -qq install -y --no-install-recommends iproute2 >/dev/null' || die "iproute2"
docker save "$IMG" | docker exec -i spike-gwvm docker load -q || die "loading $IMG"

pg=$(docker inspect -f '{{.State.Pid}}' spike-gwvm)
for x in a:1 b:2; do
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
docker exec -i spike-gwvm sh -c 'cat > /etc/spike/env' <<EOF
SPIKE_VM='gw'
GW_IMAGE='$IMG'
WAN_MAC='$wan_mac'
WIRES='a b'
ALLOW_DOMAINS='$domains'
WIRE_a_N='1'
WIRE_a_MAC='02:5e:c0:00:01:01'
WIRE_b_N='2'
WIRE_b_MAC='02:5e:c0:00:02:01'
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
  docker exec -e GW=10.100.1.1 -e OTHER_APP=10.100.2.2 -e OTHER_GW=10.100.2.1 -e HOST="$h" \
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
[ "${KEEP:-}" = 1 ] || cleanup
echo "gw-setup-in-docker: exit $rc"
exit $rc
