#!/bin/bash
# The zone side of accept-gw.ps1's rows, run as root in the zone VM over the control channel.
# One line of output per call. The zone VM stands in for the containers here: wire a (sandbox)
# and wire b (trusted) are both in its namespace, so a probe picks its wire by its source
# address (main table: default via wire a; from 10.100.2.2: default via wire b).
#   zone.sh setup                       the routes above; prints them
#   zone.sh dns <server> <name>         probe.py's DNS query: ok rcode=<n> answers=<ip,...>
#   zone.sh https <src> <name> <ip>     curl https://<name>/ to <ip> from <src>: "ok <code>" or "fail <why>"
#   zone.sh httpsk <src> <name> <ip>    the same without checking the certificate: only the gateway
#                                       can make it fail (a deny row's control)
#   zone.sh nosni <src> <ip>            curl https://<ip>/ (no SNI): the same
#   zone.sh watch <src> <name> <ip>     in the background (a transient unit): /run/sekivm-reach gets
#                                       "down <uptime>" at the first failure of that https request,
#                                       then "up <uptime>" when it passes again
set -u
here=$(cd "$(dirname "$0")" && pwd)
case ${1:-} in
  setup)
    ip route replace default via 10.100.1.1 dev wire-a
    ip route replace default via 10.100.2.1 dev wire-b table 102
    ip rule show | grep -q 'from 10.100.2.2 lookup 102' || ip rule add from 10.100.2.2 lookup 102 pref 1000
    echo "$(ip -4 route | tr '\n' ';') table 102: $(ip -4 route show table 102 | tr '\n' ';') rules: $(ip rule show | grep -c lookup)"
    ;;
  dns)
    python3 "$here/probe.py" dns "$2" "$3" --timeout 3
    ;;
  https|httpsk|nosni)
    url=https://$3/
    case $1 in
      https) extra=(--resolve "$3:443:$4") ;;
      httpsk) extra=(-k --resolve "$3:443:$4") ;;
      *) extra=(-k) ;;
    esac
    o=$(curl -sS -o /dev/null -m 10 --interface "$2" "${extra[@]}" -w '%{http_code}' "$url" 2>&1); rc=$?
    if [ "$rc" = 0 ]; then echo "ok $o"; else echo "fail curl exit $rc: $(echo "$o" | tr '\n' ' ' | cut -c1-160)"; fi
    ;;
  watch)
    rm -f /run/sekivm-reach
    systemctl stop sekivm-reach.service >/dev/null 2>&1; systemctl reset-failed sekivm-reach.service >/dev/null 2>&1
    systemd-run --quiet --collect --unit=sekivm-reach bash "$here/zone.sh" watch-loop "$2" "$3" "$4" && echo watching
    ;;
  watch-loop)
    src=$2 name=$3 ip=$4
    now() { cut -d' ' -f1 /proc/uptime; }
    ok() { curl -s -o /dev/null --connect-timeout 0.3 -m 3 --interface "$src" --resolve "$name:443:$ip" "https://$name/"; }
    end=$(( $(date +%s) + 300 ))
    while ok; do [ "$(date +%s)" -gt "$end" ] && exit 1; sleep 0.1; done
    echo "down $(now)" > /run/sekivm-reach
    until ok; do [ "$(date +%s)" -gt "$end" ] && exit 1; sleep 0.1; done
    echo "up $(now)" >> /run/sekivm-reach
    ;;
  *)
    echo "usage: zone.sh setup|dns|https|httpsk|nosni|watch|watch-loop ..." >&2; exit 2 ;;
esac
