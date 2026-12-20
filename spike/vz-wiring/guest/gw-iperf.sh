#!/bin/bash
# On the gw VM, for run.sh's cable measurement (ssh spike-gw sudo bash /opt/spike/gw-iperf.sh ...):
#   gw-iperf.sh start <wire>   an iperf3 server on lan0 in gw-<wire>'s netns (gone after 120s at
#                              the latest), and a temporary ACCEPT for tcp 5201 from that wire's
#                              app only, inserted first in the gateway's INPUT chain
#   gw-iperf.sh stop <wire>    stop the server and delete the rule; run.sh always calls it
# The rule is added with the gateway container's own iptables, so it lands in the same ruleset
# (backend) as the gateway's rules. Prints one line; exit 0 on success.
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env
x=${2:-}
nv=WIRE_${x}_N
n=${!nv:-}
[ -n "$n" ] || { echo "unknown wire '$x'"; exit 2; }
app=10.100.$n.2
gw=10.100.$n.1
pidfile=/run/spike-iperf-$x.pid
spec=(-i lan0 -s "$app" -d "$gw" -p tcp --dport 5201 -m comment --comment spike-iperf -j ACCEPT)
ipt() { docker exec "gw-$x" iptables "$@"; }

stop() {
  if [ -f "$pidfile" ]; then kill "$(cat "$pidfile")" 2>/dev/null; rm -f "$pidfile"; fi
  i=0
  while ipt -C INPUT "${spec[@]}" 2>/dev/null && [ $i -lt 5 ]; do ipt -D INPUT "${spec[@]}"; i=$((i + 1)); done
  if ipt -C INPUT "${spec[@]}" 2>/dev/null; then echo "the spike-iperf rule is still in gw-$x"; return 1; fi
  return 0
}

case ${1:-} in
  start)
    stop >/dev/null
    pid=$(docker inspect -f '{{.State.Pid}}' "gw-$x") || { echo "no gw-$x"; exit 1; }
    ipt -I INPUT 1 "${spec[@]}" || { echo "iptables -I failed in gw-$x"; exit 1; }
    setsid nsenter -t "$pid" -n setpriv --reuid=nobody --regid=nogroup --clear-groups timeout 120 iperf3 -s -B "$gw" > "/var/log/spike-iperf-$x.log" 2>&1 < /dev/null &
    echo $! > "$pidfile"
    for _ in $(seq 20); do
      if nsenter -t "$pid" -n ss -Hltn "sport = :5201" | grep -q .; then
        echo "iperf3 server on $gw:5201 in gw-$x; tcp 5201 from $app accepted until stop"
        exit 0
      fi
      sleep 0.5
    done
    stop >/dev/null
    echo "iperf3 server did not listen in gw-$x: $(tail -n 1 "/var/log/spike-iperf-$x.log")"
    exit 1 ;;
  stop)
    stop && echo "stopped; the spike-iperf rule is gone from gw-$x" ;;
  *)
    echo "usage: $0 start|stop <wire>"; exit 2 ;;
esac
