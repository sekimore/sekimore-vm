#!/bin/bash
# WIRE=1 (Issue #43): what the gw VM puts in front of one gateway, on its lan0, inside gw-<wire>'s
# network namespace (from the gw VM with nsenter: the gateway container does not write it, and
# sekimore-gw only flushes its own iptables-legacy tables, never nftables).
#   wire-guard.sh count   <wire> <n> <zone mac>   the same rules, counting only (nothing dropped)
#   wire-guard.sh enforce <wire> <n> <zone mac>   drop, and lan0's IPv6 off, no RA, strict rp_filter
#   wire-guard.sh off     <wire>                  remove (lan0's sysctls are not put back)
#   wire-guard.sh counters <wire>                 "name packets" per counter
#
# The wire has one peer: the zone container that holds the NIC (Incus nictype=physical, so its
# root owns the NIC: any MAC, any frame). The gateway itself trusts nothing it learns from lan0
# but this guard makes the rest explicit: one MAC, one IPv4 address (10.100.n.2), ARP only for
# that pair, no IPv6 (no RA, no link-local way past the IPv4-only INPUT rules), no DHCP, and the
# Web UI (8080) not from the wire, on any of the gateway's own addresses.
set -eu
mode=$1; x=$2
pid=$(docker inspect -f '{{.State.Pid}}' "gw-$x")
ns() { nsenter -t "$pid" -n "$@"; }
T=sekimore_wire

case $mode in
  counters)
    ns nft list counters table netdev $T 2>/dev/null | awk '/^\tcounter /{ n=$2 } /packets/{ print n, $2 }'
    ns nft list counters table inet $T 2>/dev/null | awk '/^\tcounter /{ n=$2 } /packets/{ print n, $2 }'
    exit 0 ;;
  off)
    ns nft delete table netdev $T 2>/dev/null || :
    ns nft delete table inet $T 2>/dev/null || :
    exit 0 ;;
  count) v= ;;
  enforce) v=drop ;;
  *) echo "wire-guard.sh: unknown mode $mode" >&2; exit 2 ;;
esac
n=$3; zmac=$4
zip=10.100.$n.2

# netdev ingress: before the gateway's netns sees the frame at all (no conntrack, no ARP, no
# IPv6 stack). count: no verdict on the counting rules, so a frame is counted by every class it
# falls in and then accepted.
ns nft -f - <<EOF
table netdev $T
delete table netdev $T
table netdev $T {
  counter mac_bad {}
  counter arp_ok {}
  counter arp_bad {}
  counter dhcp {}
  counter ip_src_bad {}
  counter ip_ok {}
  counter ipv6 {}
  counter other {}
  chain in {
    type filter hook ingress device "lan0" priority -500; policy accept;
    ether saddr != $zmac counter name mac_bad $v
    ether type arp arp htype 1 arp ptype ip arp hlen 6 arp plen 4 arp saddr ether $zmac arp saddr ip $zip counter name arp_ok accept
    ether type arp counter name arp_bad $v
    ether type ip ip protocol udp udp sport { 67, 68 } counter name dhcp $v
    ether type ip ip saddr != $zip counter name ip_src_bad $v
    ether type ip counter name ip_ok accept
    ether type ip6 counter name ipv6 $v
    ether type != { ip, arp, ip6 } counter name other $v
  }
}
EOF

# inet input: the Web UI from lan0, to any of the gateway's own addresses (sekimore-gw's INPUT
# rule for 8080 has no -i). The rest of INPUT stays the gateway's. reply_elsewhere only counts
# (wire-check.sh's measure of a spoofed source: the gateway answering an address not sandbox's).
ns nft -f - <<EOF
table inet $T
delete table inet $T
table inet $T {
  counter webui {}
  counter reply_elsewhere {}
  chain input {
    type filter hook input priority -10; policy accept;
    iifname "lan0" tcp dport 8080 counter name webui $v
  }
  chain output {
    type filter hook output priority -10; policy accept;
    ip daddr != $zip icmp type echo-reply counter name reply_elsewhere
  }
}
EOF

if [ "$mode" = enforce ]; then
  # no IPv6 on the wire at all: no link-local address, no RA, no SLAAC (the gateway is IPv4-only);
  # ARP answered only for lan0's own address; replies only to sources routed back out lan0
  ns sysctl -qw net.ipv6.conf.lan0.accept_ra=0 net.ipv6.conf.lan0.disable_ipv6=1 \
    net.ipv4.conf.lan0.arp_ignore=1 net.ipv4.conf.lan0.arp_announce=2 \
    net.ipv4.conf.lan0.rp_filter=1 net.ipv4.conf.all.rp_filter=1 >/dev/null
fi
