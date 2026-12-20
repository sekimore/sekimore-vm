#!/bin/bash
# Emulates sekimore-vm's wiring with containers: one gateway per wire, each app wired to its own gateway by a veth.
set -u
IMG=${IMG:-ghcr.io/amakata/sekimore-gw:0.3.2-beta.15}
APP=vmspike-app
here=$(cd "$(dirname "$0")" && pwd)
cleanup() {
  docker rm -f vmspike-gw-a vmspike-gw-b vmspike-app-a vmspike-app-b >/dev/null 2>&1
  docker volume rm vmspike-gwdata-a vmspike-gwdata-b vmspike-conf-a vmspike-conf-b >/dev/null 2>&1
  docker network rm vmspike-wan >/dev/null 2>&1
}
cleanup; [ "${1:-}" = clean ] && exit 0
docker build -q -t "$APP" -f "$here/Dockerfile.app" "$here" >/dev/null || { echo "app image build failed"; exit 1; }
docker network create vmspike-wan >/dev/null

conf() { cat <<YML
name: spike-$1
allow_domains:
  - pypi.org
  - .pythonhosted.org
block_domains: []
allow_ips: []
network:
  host_enforcement: false
  lan_subnets:
    - "10.100.$2.0/24"
database_path: "/data/security_gateway.db"
YML
}

for x in a:1 b:2; do
  n=${x#*:}; x=${x%:*}
  conf "$x" "$n" | docker run --rm -i -v "vmspike-conf-$x:/c" --entrypoint sh "$IMG" -c 'cat > /c/config.yml'
  sha=$(conf "$x" "$n" | sha256sum | cut -d' ' -f1)
  conf "$x" "$n" | docker run --rm -i -v "vmspike-gwdata-$x:/data" --entrypoint sekimore-relay "$IMG" \
    config-approvals add --version 1 --sha256 "$sha" --mac "$(printf "0%.0s" $(seq 64))" --by spike --project "spike-$x" >/dev/null || { echo "approve $x failed"; exit 1; }
  docker run -d --name "vmspike-gw-$x" --network vmspike-wan \
    --cap-add NET_ADMIN --cap-add NET_RAW --sysctl net.ipv4.ip_forward=1 \
    -v "vmspike-gwdata-$x:/data" -v "vmspike-conf-$x:/etc/sekimore:ro" \
    --entrypoint sh "$IMG" -c 'until ip link show lan0 >/dev/null 2>&1; do sleep 0.2; done; exec /app/entrypoint.sh' >/dev/null
  docker run -d --name "vmspike-app-$x" --network none --privileged "$APP" sleep infinity >/dev/null
  pg=$(docker inspect -f '{{.State.Pid}}' "vmspike-gw-$x"); pa=$(docker inspect -f '{{.State.Pid}}' "vmspike-app-$x")
  docker run --rm --privileged --pid=host --net=host $APP sh -ec "
    ip link add w$x-app type veth peer name w$x-gw
    ip link set w$x-app netns $pa; ip link set w$x-gw netns $pg
    nsenter -t $pa -n sh -ec 'ip link set w$x-app name eth0; ip addr add 10.100.$n.2/24 dev eth0; ip link set eth0 up; ip route add default via 10.100.$n.1'
    nsenter -t $pg -n sh -ec 'ip link set w$x-gw name lan0; ip addr add 10.100.$n.1/24 dev lan0; ip link set lan0 up'"
  docker exec "vmspike-app-$x" sh -c "echo nameserver 10.100.$n.1 > /etc/resolv.conf"
done

for x in a:1 b:2; do n=${x#*:}; x=${x%:*}
  for _ in $(seq 60); do docker logs "vmspike-gw-$x" 2>&1 | grep -q 'Allow list seeded' && break; sleep 1; done
done
host=$(docker network inspect -f '{{(index .IPAM.Config 0).Gateway}}' vmspike-wan)
docker cp "$here/wiring-test.sh" vmspike-app-a:/wiring-test.sh
docker exec -e GW=10.100.1.1 -e OTHER_APP=10.100.2.2 -e OTHER_GW=10.100.2.1 -e "HOST=$host" \
  -e ALLOWED=pypi.org -e DENIED=cloud.debian.org vmspike-app-a sh /wiring-test.sh
rc=$?
echo "wiring-test exit=$rc"
[ "${KEEP:-}" = 1 ] || cleanup
exit $rc
