#!/bin/bash
# The zone side of accept-gw.ps1's and accept-gw.sh's rows, run as root in the zone VM over the
# control channel. One line of output per call. Wire a is eth0 in the sandbox container and wire
# b eth0 in trusted (image/zone/provision.sh): a probe runs in the container whose address or
# gateway it names (10.100.1.x: sandbox, 10.100.2.x: trusted).
#   zone.sh push                        this script, probe.py and wire-attack.py into both containers
#   zone.sh setup                       each container's eth0 and routes
#   zone.sh dns <server> <name>         probe.py's DNS query: ok rcode=<n> answers=<ip,...>
#   zone.sh https <src> <name> <ip>     curl https://<name>/ to <ip>: "ok <code>" or "fail <why>"
#   zone.sh httpsk <src> <name> <ip>    the same without checking the certificate: only the gateway
#                                       can make it fail (a deny row's control)
#   zone.sh nosni <src> <ip>            curl https://<ip>/ (no SNI): the same
#   zone.sh watch <src> <name> <ip>     in the container, in the background (a transient unit):
#                                       /run/sekivm-reach gets "down <epoch>" at the first failure
#                                       of that https request, then "up <epoch>" when it passes again
#   zone.sh reach <src>                 what the watch wrote
set -u
here=$(cd "$(dirname "$0")" && pwd)
IN=/opt/sekivm/accept
ct() { case $1 in 10.100.1.*) echo sandbox ;; 10.100.2.*) echo trusted ;; *) echo "zone.sh: no container for $1" >&2; exit 2 ;; esac; }
case ${1:-} in
  push)
    r=
    for c in sandbox trusted; do
      for f in zone.sh probe.py wire-attack.py; do
        incus file push --create-dirs --mode 0755 "$here/$f" "$c$IN/$f" >/dev/null 2>&1 || r="$r $c:$f"
      done
    done
    if [ -z "$r" ]; then echo ok; else echo "fail:$r"; fi
    ;;
  setup)
    for c in sandbox trusted; do
      printf '%s: %s; %s ' "$c" "$(incus exec "$c" -- ip -4 -o addr show dev eth0 2>&1 | awk '{ print $4 }')" "$(incus exec "$c" -- ip -4 route 2>&1 | tr '\n' ';')"
    done
    echo
    ;;
  dns)
    incus exec "$(ct "$2")" -- python3 "$IN/probe.py" dns "$2" "$3" --timeout 3
    ;;
  https|httpsk|nosni)
    url=https://$3/
    case $1 in
      https) extra=(--resolve "$3:443:$4") ;;
      httpsk) extra=(-k --resolve "$3:443:$4") ;;
      *) extra=(-k) ;;
    esac
    o=$(incus exec "$(ct "$2")" -- curl -sS -o /dev/null -m 10 "${extra[@]}" -w '%{http_code}' "$url" 2>&1); rc=$?
    if [ "$rc" = 0 ]; then echo "ok $o"; else echo "fail curl exit $rc: $(echo "$o" | tr '\n' ' ' | cut -c1-160)"; fi
    ;;
  watch)
    c=$(ct "$2")
    incus exec "$c" -- sh -c 'rm -f /run/sekivm-reach; systemctl stop sekivm-reach.service >/dev/null 2>&1; systemctl reset-failed sekivm-reach.service >/dev/null 2>&1'
    incus exec "$c" -- systemd-run --quiet --collect --unit=sekivm-reach bash "$IN/zone.sh" watch-loop "$3" "$4" && echo watching
    ;;
  watch-loop)
    # in the container
    name=$2 ip=$3
    ok() { curl -s -o /dev/null --connect-timeout 0.3 -m 3 --resolve "$name:443:$ip" "https://$name/"; }
    end=$(( $(date +%s) + 300 ))
    while ok; do [ "$(date +%s)" -gt "$end" ] && exit 1; sleep 0.1; done
    echo "down $(date +%s.%N)" > /run/sekivm-reach
    until ok; do [ "$(date +%s)" -gt "$end" ] && exit 1; sleep 0.1; done
    echo "up $(date +%s.%N)" >> /run/sekivm-reach
    ;;
  reach)
    incus exec "$(ct "$2")" -- cat /run/sekivm-reach 2>/dev/null
    ;;
  *)
    echo "usage: zone.sh push|setup|dns|https|httpsk|nosni|watch|reach ..." >&2; exit 2 ;;
esac
