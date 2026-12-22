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
# WIRE_GUARD: nftables' netdev ingress and inet tables in each gateway's namespace
[ "${WIRE_GUARD:-off}" != off ] && MODULES="$MODULES nf_tables"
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
  # WIRE_GUARD (WIRE=1, Issue #43): nft for guest/wire/wire-guard.sh
  # shellcheck disable=SC2046 # one package or none
  apt_install docker.io docker-cli iperf3 $([ "${WIRE_GUARD:-off}" != off ] && echo nftables) || fail apt "apt-get install docker.io iperf3 failed"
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

# shellcheck source=SCRIPTDIR/gw-wire.sh
. /opt/spike/gw-wire.sh

# WIRE=1 (Issue #43): ssh over vsock after a restart of this VM (cloud-init does not run again;
# the socat above is a transient unit). Enabled only: the transient one has the port now.
if [ -n "${WIRE_SPARES:-}" ] && [ -d /run/systemd/system ]; then
  cat > /etc/systemd/system/spike-vsock-22b.service <<'U'
[Unit]
Description=ssh over vsock 22 (WIRE=1, survives a restart)
[Service]
ExecStartPre=-/sbin/modprobe vmw_vsock_virtio_transport
ExecStart=/usr/bin/socat VSOCK-LISTEN:22,fork,reuseaddr TCP:127.0.0.1:22
Restart=always
RestartSec=1
StartLimitIntervalSec=0
[Install]
WantedBy=multi-user.target
U
  if ! { systemctl daemon-reload && systemctl enable -q spike-vsock-22b.service; }; then
    res vsock.persist FAIL "spike-vsock-22b.service not enabled: no ssh after a restart"
  fi
fi

# WIRE=1 (Issue #43): the spare NICs (cables with no project yet) stay down in this namespace,
# with no IPv6 and no address, until guest/wire/wire-adopt.sh moves one into a new gateway
for mac in ${WIRE_SPARES:-}; do
  ifname=$(if_by_mac "$mac") || { res "spare.$mac" FAIL "no NIC with MAC $mac"; continue; }
  sysctl -qw "net.ipv6.conf.$ifname.disable_ipv6=1" "net.ipv6.conf.$ifname.accept_ra=0" >/dev/null 2>&1
  ip link set dev "$ifname" down
done
[ -n "${WIRE_SPARES:-}" ] && res spares INFO "$(echo "$WIRE_SPARES" | wc -w | tr -d ' ') spare NICs, down, IPv6 off; $(find /sys/class/net -mindepth 1 -maxdepth 1 ! -name lo | wc -l | tr -d ' ') NICs in the VM (with the WAN and the wires); guard on the wires: ${WIRE_GUARD:-off}"

for x in $WIRES; do
  nv=WIRE_${x}_N; mv=WIRE_${x}_MAC
  n=${!nv}; mac=${!mv}
  gw_wire_add "$x" "$n" "$mac" || fail "wire.$x" "$GW_WIRE_ERR"
  pid=$(gw_pid "$x")
  res "wire.$x" PASS "$GW_WIRE_IF ($mac) is lan0 10.100.$n.1/24 in gw-$x, $(nsenter -t "$pid" -n ip -o link show lan0 | grep -o 'mtu [0-9]*')"
done

res time.containers INFO "gateway containers started at $(up)s since boot"

for x in $WIRES; do
  t=$(up)
  if wait_for 180 gw_seeded "$x"; then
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
