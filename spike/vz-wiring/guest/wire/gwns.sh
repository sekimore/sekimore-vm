#!/bin/bash
# gwns.sh <wire> <command...>: run a command (as root, on the gw VM) in gw-<wire>'s network namespace
x=$1; shift
pid=$(docker inspect -f '{{.State.Pid}}' "gw-$x" 2>/dev/null)
[ -n "$pid" ] && [ "$pid" != 0 ] || { echo "gwns.sh: gw-$x is not running" >&2; exit 1; }
exec nsenter -t "$pid" -n "$@"
