#!/bin/bash
# The gw VM side of accept-gw.ps1's rows, run as root in the gw VM over the control channel.
# One line of output per call (key=value where a row reads several things).
#   gw.sh ctr <tenant> <counter>   packets of one guard counter in gwt-<tenant>
#   gw.sh ctrs <tenant>            every guard counter: name=packets ...
#   gw.sh neigh|ip4|ip6|sysctls <tenant>   what a guard row compares before and after an attack
#   gw.sh listeners <tenant>       the service's TCP/UDP listeners there and in the root namespace
#   gw.sh wires                    the root namespace's links; lan0 in each tenant; forwarder states
#   gw.sh image                    what the image holds: the package, no Docker, DNS upstream
#   gw.sh systemd                  the unit as systemd runs it: state, restarts, seccomp, tenants
#   gw.sh restart|reload           systemctl restart / reload, then what the service logged since
#   gw.sh direct <name>            the gw VM itself, past the gateway: "gw VM ok" when it resolves the
#                                  name and gets https from it
#   gw.sh keep <tag> <name>, kept|unkeep <tag>   probe.py keep from the gw VM itself, in the background;
#                                  what it printed
#   gw.sh service                  the service's PID and restarts: the same when it ran on
#   gw.sh proxy on|off|seen        an upstream proxy (probe.py) in the gw VM itself, at an address on lo:
#                                  what it was asked for, each once with the number of times
#   gw.sh own-rules                the image's own gateway.yml again, after `approve` wrote its own
set -u
one() { tr '\t\n' '  ' | sed 's/  */ /g; s/ $//'; }
ns() { echo "gwt-$1"; }
case ${1:-} in
  ctr)
    ip netns exec "$(ns "$2")" nft list counters 2>/dev/null |
      awk -v n="$3" '/counter /{ c=$2 } /packets/{ if (c == n) { print $2; f=1; exit } } END { if (!f) print 0 }'
    ;;
  ctrs)
    ip netns exec "$(ns "$2")" nft list counters 2>/dev/null | awk '/counter /{ c=$2 } /packets/{ printf "%s=%s ", c, $2 }'; echo
    ;;
  neigh) ip -n "$(ns "$2")" neigh show dev lan0 | one; echo ;;
  ip4) { ip -n "$(ns "$2")" -4 -o addr show dev lan0; ip -n "$(ns "$2")" -4 route; } | one; echo ;;
  ip6) { ip -n "$(ns "$2")" -6 route 2>&1; ip -n "$(ns "$2")" -6 -o addr show dev lan0 2>&1; } | one; echo ;;
  sysctls)
    # shellcheck disable=SC2016 # expanded by the inner sh
    ip netns exec "$(ns "$2")" sh -c 'for k in ipv6/conf/lan0/disable_ipv6 ipv6/conf/lan0/accept_ra ipv4/ip_forward ipv4/conf/lan0/rp_filter ipv4/conf/lan0/arp_ignore ipv4/conf/lan0/arp_announce; do printf "%s=%s " $k $(cat /proc/sys/net/$k); done'
    echo
    ;;
  listeners)
    socks() { "$@" ss -Hltunp 2>/dev/null | grep 'sekimore-gw' | awk '{ print $1, $5 }' | sort | paste -sd, -; }
    echo "root=[$(socks)] tenant=[$(socks ip netns exec "$(ns "$2")")] api_root=$(ss -Hxlp 2>/dev/null | grep -c 'api.sock') api_tenant=$(ip netns exec "$(ns "$2")" ss -Hxlp 2>/dev/null | grep -c 'api.sock') api_mode=$(stat -c '%a %U:%G' /run/sekimore-gw/api.sock 2>&1)"
    ;;
  wires)
    printf 'root=[%s]' "$(ip -o link show | awk -F': ' '{ print $2 }' | cut -d@ -f1 | paste -sd' ' -)"
    for d in /run/netns/gwt-*; do
      [ -e "$d" ] || continue
      n=${d##*/}
      printf ' %s=[%s]' "$n" "$(ip -n "$n" -br link show lan0 2>&1 | one)"
    done
    for f in /run/sekivm/fwd-*.state; do [ -f "$f" ] && printf ' %s=%s' "${f##*/}" "$(head -c 60 "$f" | one)"; done
    echo
    ;;
  image)
    docker=$(for c in docker dockerd containerd podman; do command -v "$c"; done | paste -sd' ' -)
    echo "image=[$(cat /var/lib/sekivm/gw-image 2>&1)] package=$(dpkg-query -W -f '${Version}' sekimore-gw 2>&1) toolchain=[$(for c in cargo rustc gcc cc; do command -v "$c"; done | paste -sd' ' -)] containers=[${docker:-none}] resolv=[$(grep '^nameserver' /etc/resolv.conf | one)] kernel=$(uname -r)"
    ;;
  systemd)
    pid=$(systemctl show -P MainPID sekimore-gw)
    st=/proc/$pid/status
    filt=$(systemctl show -P SystemCallFilter sekimore-gw | wc -w)
    sys=$(grep -E '^(Seccomp|Seccomp_filters|NoNewPrivs|CapBnd):' "$st" 2>/dev/null | one)
    ready=$(journalctl -b -u sekimore-gw -o cat --no-pager | grep -o 'ready mode=.* secs=[0-9.]*' | sed 's/mode=[^ ]* //' | tail -n 1)
    eperm=$(journalctl -b -u sekimore-gw -o cat --no-pager | grep -ciE 'operation not permitted|bad system call|SIGSYS')
    echo "active=$(systemctl is-active sekimore-gw) nrestarts=$(systemctl show -P NRestarts sekimore-gw) syscallfilter_entries=$filt $sys ready=[$ready] eperm_lines=$eperm status=[$(sekimore-gw status 2>&1 | one)] tenants=[$(sekimore-gw tenants 2>&1 | paste -sd';' -)]"
    ;;
  restart|reload)
    since=$(date '+%Y-%m-%d %H:%M:%S')
    sleep 1
    systemctl "$1" sekimore-gw 2>&1 | one
    # restart returns at READY (Type=notify); reload only sends SIGHUP: wait for its log line
    want='ready mode='; [ "$1" = reload ] && want='reloaded tenants'
    for _ in $(seq 100); do
      journalctl -u sekimore-gw --since "$since" -o cat --no-pager | grep -q "$want" && break
      sleep 0.1
    done
    lines=$(journalctl -u sekimore-gw --since "$since" -o cat --no-pager | grep -E 'tenant .* up|ready mode=|reloaded|refused|failed' | sed 's/ready mode=[^ ]* /ready /' | one)
    echo "active=$(systemctl is-active sekimore-gw) nrestarts=$(systemctl show -P NRestarts sekimore-gw) log=[$lines]"
    ;;
  direct)
    o=$(curl -sS -o /dev/null --connect-timeout 4 -m 10 "https://$2/" 2>&1) && echo 'gw VM ok' || echo "gw VM: $(echo "$o" | one | cut -c1-120)"
    ;;
  keep)
    rm -f "/run/sekivm-keep-$2"
    systemd-run --quiet --collect --unit="sekivm-keep-$2" -p "StandardOutput=file:/run/sekivm-keep-$2" python3 "$(dirname "$0")/probe.py" keep "$3" 443 --sni "$3" 2>&1 && echo keeping
    ;;
  kept) one < "/run/sekivm-keep-$2" 2>&1; echo ;;
  unkeep) systemctl stop "sekivm-keep-$2" >/dev/null 2>&1; echo ok ;;
  service) echo "pid $(systemctl show -P MainPID sekimore-gw) restarts $(systemctl show -P NRestarts sekimore-gw)" ;;
  proxy)
    case ${2:-} in
      on)
        ip addr replace 10.253.0.1/32 dev lo && rm -f /run/sekivm-accept-proxy
        systemd-run --quiet --collect --unit=sekivm-accept-proxy -p StandardOutput=file:/run/sekivm-accept-proxy python3 "$(dirname "$0")/probe.py" proxy 10.253.0.1 3128 2>&1
        for _ in $(seq 50); do ss -Hltn 'src 10.253.0.1:3128' | grep -q . && { echo on; break; }; sleep 0.1; done
        ;;
      off) systemctl stop sekivm-accept-proxy >/dev/null 2>&1; echo off ;;
      seen) sort /run/sekivm-accept-proxy 2>&1 | uniq -c | one; echo ;;
    esac
    ;;
  own-rules)
    # the copy it was provisioned from; nothing else writes there
    if cmp -s /opt/sekivm/image/gateway.yml /etc/sekimore-gw/gateway.yml; then echo 'ok, as it was'
    else install -m 0644 /opt/sekivm/image/gateway.yml /etc/sekimore-gw/gateway.yml && systemctl restart sekimore-gw && echo 'ok, put back'; fi
    ;;
  *)
    echo "usage: gw.sh direct|keep|kept|unkeep|service|proxy|own-rules|ctr|ctrs|neigh|ip4|ip6|sysctls|listeners|wires|image|systemd|restart|reload ..." >&2; exit 2 ;;
esac
