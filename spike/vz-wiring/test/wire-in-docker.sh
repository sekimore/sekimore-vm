#!/bin/bash
# WIRE=1 (Issue #43) without VMs: wire-check.sh's attacks with the real gateway image. A
# privileged container with its own dockerd plays the gw VM (guest/gw-setup.sh, one sekimore-gw
# container per wire, the guard counting); privileged containers play sandbox and trusted, each
# holding its wire's NIC (a veth with the cable's MAC) as eth0, as Incus's nictype=physical gives
# the container's root the whole NIC; sandbox runs its own dockerd for the nested --privileged
# containers. A fourth container holds the far end of a spare cable (a NIC of the gw VM that no
# project has yet). Order: the attacks with the guard counting (findings), the guard enforcing
# (the same attacks), then the spare cable: frames on it before adoption, adoption, traffic.
# What it cannot show (the Mac run does): Incus (unprivileged containers, its NIC handling), vz's
# virtio-net, a gw VM restart (a veth dies with its namespace; a VM's NIC returns to the VM).
#   bash test/wire-in-docker.sh [clean]      KEEP=1 leaves the containers up
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
IMG=${IMG:-ghcr.io/amakata/sekimore-gw:0.3.2-beta.15}
NESTED_PY=${NESTED_PY:-python:3.15-rc-slim}
GV=spike-w-gwvm SB=spike-w-sandbox TR=spike-w-trusted SP=spike-w-spare
cleanup() { docker rm -f $GV $SB $TR $SP >/dev/null 2>&1; docker volume rm spike-w-gwvm-docker spike-w-sb-docker >/dev/null 2>&1; }
cleanup; [ "${1:-}" = clean ] && exit 0
die() { echo "wire-in-docker: $*" >&2; exit 1; }
fails=0
row() {
  printf '%-5s %-28s %s\n' "$2" "$1" "$(echo "$3" | cut -c1-400)"
  echo "$1 $2 $3" >> "$OUT"
  [ "$2" = FAIL ] && fails=$((fails + 1))
  return 0
}
OUT=${OUT:-/tmp/wire-in-docker.rows}; : > "$OUT"
WIRE_TMP=$(mktemp -d); export WIRE_TMP

ctx=$(mktemp -d); trap 'rm -rf "$ctx" "$WIRE_TMP"' EXIT
cp "$here/guest/dev/Dockerfile" "$here/guest/dev/entry.sh" "$here/guest/dev/compose.yaml" "$ctx/"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTest test" > "$ctx/authorized_keys"
docker build -q -t spike-gwvm "$ctx" >/dev/null || die "build spike-gwvm"
printf 'FROM spike-gwvm\nRUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends iproute2 nftables python3 kmod >/dev/null && rm -rf /var/lib/apt/lists/*\n' \
  | docker build -q -t spike-wire-gwvm - >/dev/null || die "build spike-wire-gwvm"
cat > "$ctx/Dockerfile.zone" <<'EOF'
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      iproute2 iputils-ping curl ca-certificates procps python3 docker.io docker-cli iptables >/dev/null && rm -rf /var/lib/apt/lists/*
RUN printf '#!/bin/sh\ndockerd --bip 172.30.0.1/24 > /var/log/dockerd.log 2>&1 &\nexec sleep infinity\n' > /entry && chmod 755 /entry
ENTRYPOINT ["/entry"]
EOF
docker build -q -t spike-wire-zone -f "$ctx/Dockerfile.zone" "$ctx" >/dev/null || die "build spike-wire-zone"
docker image inspect "$NESTED_PY" >/dev/null 2>&1 || die "$NESTED_PY is not on this docker host (NESTED_PY=<an image with python3>)"

docker run -d --name $GV --privileged -v spike-w-gwvm-docker:/var/lib/docker spike-wire-gwvm >/dev/null || die "run $GV"
docker run -d --name $SB --privileged --network none -v spike-w-sb-docker:/var/lib/docker spike-wire-zone >/dev/null || die "run $SB"
for c in $TR $SP; do docker run -d --name "$c" --privileged --network none --entrypoint sleep spike-wire-zone infinity >/dev/null || die "run $c"; done
for _ in $(seq 60); do docker exec $GV docker info >/dev/null 2>&1 && docker exec $SB docker info >/dev/null 2>&1 && break; sleep 1; done
docker save "$IMG" | docker exec -i $GV docker load -q >/dev/null || die "loading $IMG"
docker save "$NESTED_PY" | docker exec -i $SB docker load -q >/dev/null || die "loading $NESTED_PY into sandbox"

# cables: the gw VM's end (…:01) and the zone's (…:02); s1 is a spare (n 11)
pg=$(docker inspect -f '{{.State.Pid}}' $GV)
for spec in a:1:$SB b:2:$TR s1:11:$SP; do
  IFS=: read -r x n c <<EOF
$spec
EOF
  pz=$(docker inspect -f '{{.State.Pid}}' "$c")
  hx=$(printf '%02x' "$n")
  docker run --rm --privileged --pid=host --net=host --entrypoint sh spike-wire-zone -ec "
    ip link add c$x-gw address 02:5e:c0:00:$hx:01 type veth peer name c$x-z address 02:5e:c0:00:$hx:02
    ip link set c$x-gw netns $pg; ip link set c$x-z netns $pz
    nsenter -t $pz -n ip link set c$x-z name eth0" || die "cable $x"
done
for spec in a:1:$SB b:2:$TR; do
  IFS=: read -r x n c <<EOF
$spec
EOF
  docker exec "$c" sh -ec "ip link set lo up; ip addr add 10.100.$n.2/24 dev eth0; ip link set eth0 up; ip route add default via 10.100.$n.1; echo nameserver 10.100.$n.1 > /etc/resolv.conf" || die "address in $c"
done

wan_mac=$(docker exec $GV cat /sys/class/net/eth0/address)
domains=$(cd "$here" && python3 -B -c 'import kit; print(" ".join(kit.ALLOW_DOMAINS))')
docker exec $GV mkdir -p /opt/spike/wire /etc/spike
for f in common.sh gw-setup.sh gw-wire.sh; do docker cp "$here/guest/$f" "$GV:/opt/spike/$f"; done
for f in "$here"/guest/wire/*; do docker cp "$f" "$GV:/opt/spike/wire/"; done
for c in $SB $TR $SP; do docker exec "$c" mkdir -p /opt/wire; docker cp "$here/guest/wire/wire-attack.py" "$c:/opt/wire/wire-attack.py"; done
docker exec -i $GV sh -c 'cat > /etc/spike/env' <<EOF
SPIKE_VM='gw'
GW_IMAGE='$IMG'
WAN_MAC='$wan_mac'
WIRES='a b'
ALLOW_DOMAINS='$domains'
WIRE_a_N='1'
WIRE_a_MAC='02:5e:c0:00:01:01'
WIRE_b_N='2'
WIRE_b_MAC='02:5e:c0:00:02:01'
WIRE_SPARES='02:5e:c0:00:0b:01'
WIRE_GUARD='count'
EOF
# SPIKE_TUNED=1: docker and the gateway image are already in the stand-in (no apt, no pull)
docker exec $GV mkdir -p /run/sekimore
docker exec -e SPIKE_TUNED=1 $GV bash /opt/spike/gw-setup.sh > /dev/null 2>&1
docker exec $GV grep 'RESULT' /var/log/spike.log | sed 's/^SPIKE RESULT /      /'
docker exec $GV grep -q 'SPIKE gw.ready=' /var/log/spike.log || die "gw-setup.sh did not reach gw.ready"
# an address with a lease's lifetime, as the gw VM's DHCP WAN has: it counts down between
# wire.spare.before-adopt's two snapshots, which must not call that a change
docker exec $GV ip addr add 192.0.2.10/32 dev lo valid_lft 3600 preferred_lft 3600 || die "a lifetime address in $GV"

# without egress from this docker host's bridge networks, the "works" rows only check the
# gateway's own answers (ping, DNS port) instead of an https fetch through it
if ! docker run --rm --entrypoint curl spike-wire-zone -s -m 8 -o /dev/null "https://${WIRE_ALLOWED:-pypi.org}/" 2>/dev/null; then
  echo "(no egress from this docker host's bridge networks: the works rows check the gateway only)"
  export WIRE_OFFLINE=1
fi
in_gw() { docker exec -i $GV sh -c "$1"; }
in_sandbox() { docker exec -i $SB sh -c "$1"; }
in_trusted() { docker exec -i $TR sh -c "$1"; }
in_spare() { docker exec -i $SP sh -c "$1"; }
in_nested() {
  _net=; [ "$1" = host ] && _net="--network host"
  # shellcheck disable=SC2086
  docker exec -i $SB docker run --rm --privileged $_net -v /opt/wire:/opt/wire:ro "$NESTED_PY" sh -c "$2"
}
# shellcheck source=SCRIPTDIR/../wire-check.sh
. "$here/wire-check.sh"

wire_checks open
for x in a:1 b:2; do in_gw "bash /opt/spike/wire/wire-guard.sh enforce ${x%:*} ${x#*:} 02:5e:c0:00:0${x#*:}:02" || die "guard ${x%:*}"; done
wire_checks guarded

# --- the spare cable (s1): frames on it before adoption, adoption (guard enforcing, the Web UI
# on 127.0.0.1), traffic
spare_send() { in_spare "ip link set eth0 up; python3 $WA send eth0 $1 --src-ip 10.100.11.2 --count 3"; }
spare_ping() {
  in_spare "ip addr add 10.100.$1.2/24 dev eth0 2>/dev/null; ip link set eth0 up; ip route replace default via 10.100.$1.1; echo nameserver 10.100.$1.1 > /etc/resolv.conf
    if o=\$(ping -c 3 -W 2 10.100.$1.1 2>&1); then echo \"ok \$(echo \"\$o\" | tail -n 1)\"; else echo \"fail \$(echo \"\$o\" | tail -n 2 | tr '\\n' ' ')\"; fi"
}
[ "${WIRE_OFFLINE:-0}" = 1 ] || spare_https() { in_spare "curl -s -m 20 -o /dev/null -w '%{http_code}' https://${WIRE_ALLOWED:-pypi.org}/"; }
wire_spare_checks s1 11 02:5e:c0:00:0b:01
[ "${KEEP:-}" = 1 ] || cleanup
echo "wire-in-docker: $fails FAIL (rows in $OUT)"
[ "$fails" = 0 ]
