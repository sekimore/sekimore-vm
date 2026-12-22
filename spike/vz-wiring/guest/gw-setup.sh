#!/bin/bash
# Runs once on the gw VM (cloud-init runcmd). One sekimore-gw gateway container per wire, as in
# spike/wiring/harness.sh; the wire is this VM's NIC for that cable, moved into the gateway's
# network namespace as lan0. Prints "SPIKE gw.ready=<uptime>" when every gateway has seeded its
# allow list, "SPIKE gw.failed ..." otherwise.
# Env (/etc/spike/env): SPIKE_VM GW_IMAGE WAN_MAC WIRES WIRE_<x>_N WIRE_<x>_MAC ALLOW_DOMAINS
#   WIRE_<x>_EXTRA (optional: more domains for that wire only; HUMAN=1's person's rules)
# SPIKE_TUNED=1 (IMAGE=1, Issue #24; set by the tuned image's sekimore-role.service): docker and
# the gateway image are in the image already and vsock 22 is the image's own unit, so no apt, no
# pull, no socat here; the WAN checks and the memory rows come after "ready".
# shellcheck source=SCRIPTDIR/common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env

ready=
finish() {
  if [ -z "$ready" ]; then say "gw.failed at=$(up)"; fi
}
trap finish EXIT
fail() { res "$1" FAIL "$2"; exit 1; }

TUNED=${SPIKE_TUNED:-0}
[ "$TUNED" = 1 ] || say "gw.boot uptime=$(up)"   # tuned: sekimore-config said it, earlier

# vsock 22 -> sshd: the Mac's way in (run.sh's spike-gw). gvproxy's network is not routable from
# the Mac, and this works even when the WAN does not. socat is in the stock image.
modprobe vmw_vsock_virtio_transport 2>/dev/null
if [ "$TUNED" = 1 ]; then
  :
elif systemd-run --unit=spike-vsock-22 -p Restart=always socat VSOCK-LISTEN:22,fork,reuseaddr TCP:127.0.0.1:22 >/dev/null 2>&1 \
   && wait_for 10 systemctl is-active -q spike-vsock-22; then
  res vsock.listen PASS "socat on vsock 22"
else
  res vsock.listen FAIL "socat VSOCK-LISTEN did not start: ssh spike-gw will not work"
fi

# The gateway runs iptables-legacy, ipset and NFLOG in its own netns and never loads modules.
MODULES="x_tables ip_tables iptable_filter iptable_nat iptable_mangle iptable_raw
nf_conntrack nf_nat xt_state xt_conntrack xt_tcpudp xt_comment xt_multiport xt_addrtype
xt_MASQUERADE xt_nat xt_set xt_NFLOG xt_LOG nf_log_syslog ipt_REJECT
ip_set ip_set_hash_ip ip_set_hash_net nfnetlink nfnetlink_log
ip6_tables ip6table_filter ip6table_nat br_netfilter bridge veth overlay"
missing=
for m in $MODULES; do modprobe "$m" 2>/dev/null || missing="$missing $m"; done
# shellcheck disable=SC2086 # one module per line
printf '%s\n' $MODULES > /etc/modules-load.d/spike.conf
if [ -z "$missing" ]; then res modules PASS "all loaded"; else res modules FAIL "not loaded:$missing"; fi

wan_if=$(if_by_mac "$WAN_MAC") || fail wan.nic "no NIC with MAC $WAN_MAC"
wan_ip=$(ip -4 -o addr show dev "$wan_if" | awk '{ split($4, a, "/"); print a[1]; exit }')
wan_router=$(ip -4 route show default dev "$wan_if" | awk '{ print $3; exit }')
[ -n "$wan_ip" ] || fail wan.dhcp "no IPv4 address on $wan_if"
say "gw.wan_ip=$wan_ip"
say "gw.wan_router=$wan_router"
# systemd-resolved's upstream servers (the WAN's DNS), else resolv.conf itself
rconf=/run/systemd/resolve/resolv.conf; [ -f "$rconf" ] || rconf=/etc/resolv.conf
res wan.dhcp PASS "$wan_if $wan_ip via $wan_router, mtu $(cat "/sys/class/net/$wan_if/mtu"), dns $(awk '/^nameserver/ { printf "%s ", $2 }' "$rconf")"
# Name lookup and https apart, before apt: under a host VPN a failure here says which one broke
wan_checks() {
  if a=$(timeout 15 getent ahostsv4 deb.debian.org); then res wan.dns PASS "deb.debian.org -> $(echo "$a" | awk '{ print $1; exit }')"
  else res wan.dns FAIL "deb.debian.org did not resolve"; fi
  c=$(timeout 30 curl -sS -o /dev/null -w '%{http_code} in %{time_total}s' https://deb.debian.org/debian/ 2>&1 | tail -n 1)
  case $c in 200*) res wan.https PASS "https://deb.debian.org/debian/ $c" ;; *) res wan.https FAIL "https://deb.debian.org/debian/: $c" ;; esac
}
[ "$TUNED" = 1 ] || wan_checks

if [ "$TUNED" != 1 ]; then
  t=$(up)
  # iperf3: the server end of run.sh's cable measurement (gw-iperf.sh)
  apt_install docker.io docker-cli iperf3 || fail apt "apt-get install docker.io iperf3 failed"
  res apt PASS "docker.io iperf3 installed in $(since "$t")s"
fi
wait_for 120 docker info || fail dockerd "dockerd did not answer"
res time.dockerd INFO "dockerd ready at $(up)s since boot"

t=$(up)
if [ "$TUNED" = 1 ]; then
  docker image inspect "$GW_IMAGE" >/dev/null 2>&1 || fail pull "$GW_IMAGE is not in the image's docker store"
  res image PASS "$GW_IMAGE already in docker's store (no pull)"
else
  timeout 600 docker pull -q "$GW_IMAGE" >/dev/null || fail pull "docker pull $GW_IMAGE failed"
  res pull PASS "$GW_IMAGE in $(since "$t")s"
fi

# conf <wire> <n>: the gateway config for one wire (same shape as spike/wiring/harness.sh)
conf() {
  echo "name: spike-$1"
  echo "allow_domains:"
  ev=WIRE_${1}_EXTRA
  for d in $ALLOW_DOMAINS ${!ev:-}; do echo "  - $d"; done
  cat <<YML
block_domains: []
allow_ips: []
network:
  host_enforcement: false
  lan_subnets:
    - "10.100.$2.0/24"
database_path: "/data/security_gateway.db"
YML
}

zeros=$(printf '0%.0s' $(seq 64))
for x in $WIRES; do
  nv=WIRE_${x}_N; mv=WIRE_${x}_MAC
  n=${!nv}; mac=${!mv}
  docker network create --subnet "172.31.$n.0/24" "wan-$x" >/dev/null || fail "wire.$x" "docker network create wan-$x"
  conf "$x" "$n" | docker run --rm -i -v "spike-conf-$x:/c" --entrypoint sh "$GW_IMAGE" -c 'cat > /c/config.yml' \
    || fail "wire.$x" "writing config.yml"
  sha=$(conf "$x" "$n" | sha256sum | cut -d' ' -f1)
  conf "$x" "$n" | docker run --rm -i -v "spike-gwdata-$x:/data" --entrypoint sekimore-relay "$GW_IMAGE" \
    config-approvals add --version 1 --sha256 "$sha" --mac "$zeros" --by spike --project "spike-$x" >/dev/null \
    || fail "wire.$x" "config-approvals add"
  docker run -d --name "gw-$x" --network "wan-$x" \
    --cap-add NET_ADMIN --cap-add NET_RAW --sysctl net.ipv4.ip_forward=1 \
    -v "spike-gwdata-$x:/data" -v "spike-conf-$x:/etc/sekimore:ro" \
    --entrypoint sh "$GW_IMAGE" -c 'until ip link show lan0 >/dev/null 2>&1; do sleep 0.2; done; exec /app/entrypoint.sh' >/dev/null \
    || fail "wire.$x" "docker run gw-$x"
  ifname=$(if_by_mac "$mac") || fail "wire.$x" "no NIC with MAC $mac (cable $x)"
  pid=$(docker inspect -f '{{.State.Pid}}' "gw-$x")
  ip link set dev "$ifname" netns "$pid" || fail "wire.$x" "moving $ifname into gw-$x"
  nsenter -t "$pid" -n sh -ec "ip link set $ifname name lan0; ip addr add 10.100.$n.1/24 dev lan0; ip link set lan0 up" \
    || fail "wire.$x" "configuring lan0 in gw-$x"
  res "wire.$x" PASS "$ifname ($mac) is lan0 10.100.$n.1/24 in gw-$x, $(nsenter -t "$pid" -n ip -o link show lan0 | grep -o 'mtu [0-9]*')"
done

res time.containers INFO "gateway containers started at $(up)s since boot"

seeded() { docker logs "gw-$1" 2>&1 | grep -q 'Allow list seeded'; }
for x in $WIRES; do
  t=$(up)
  if wait_for 180 seeded "$x"; then
    res "seeded.$x" PASS "gw-$x: Allow list seeded after $(since "$t")s"
  else
    docker logs --tail 30 "gw-$x" 2>&1 | sed 's/^/SPIKE log.gw-'"$x"' /' > /dev/hvc0
    fail "seeded.$x" "gw-$x did not log 'Allow list seeded'"
  fi
done

mem_rows() {
  while read -r name usage; do
    res "mem.$name" INFO "$usage"
  done <<EOF
$(docker stats --no-stream --format '{{.Name}} {{.MemUsage}}')
EOF
  res mem.vm INFO "$(free -m | awk '/^Mem:/ { print "used " $3 " MiB, buff/cache " $6 " MiB, available " $7 " MiB of " $2 }')"
}
[ "$TUNED" = 1 ] || mem_rows

ready=1
if [ "$TUNED" = 1 ]; then
  up > /run/sekimore/ready
  say "gw.ready=$(up)"
  wan_checks
  mem_rows
else
  say "gw.ready=$(up)"
fi
