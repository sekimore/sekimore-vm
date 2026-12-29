#!/bin/bash
# WIRE=1 (Issue #43), on the gw VM: give a wire its gateway while the gw VM runs, and say how long
# it took. Prints "step STATUS detail" lines.
#   wire-add.sh adopt <wire> <n> <nic mac>   a spare NIC for a new project: a new gw-<wire>
#   wire-add.sh again                         after the gw VM restarted: every wire it had, again
#                                             (the containers are there, stopped; the NICs are back
#                                             in the VM's namespace)
# Wires given a gateway are listed in /var/lib/spike-wires ("wire n mac" per line).
# shellcheck source=SCRIPTDIR/../common.sh
. /opt/spike/common.sh
# WIRE_GUARD / WIRE_WEBUI given to this script win over the env file's (gw-setup.sh's choice)
_guard=${WIRE_GUARD:-}; _webui=${WIRE_WEBUI:-}
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env
[ -n "$_guard" ] && WIRE_GUARD=$_guard
[ -n "$_webui" ] && WIRE_WEBUI=$_webui
# shellcheck source=SCRIPTDIR/../gw-wire.sh
. /opt/spike/gw-wire.sh
L=/var/lib/spike-wires
out() { echo "$*"; }

one() {
  _x=$1; _n=$2; _m=$3; _t=$(up)
  if ! gw_wire_add "$_x" "$_n" "$_m"; then out "wire.add.$_x FAIL $GW_WIRE_ERR"; return 1; fi
  _t1=$(up)
  if wait_for 180 gw_seeded "$_x"; then
    # "seeded" is also "seeded with failures" (no upstream DNS: e.g. the gw VM without its WAN)
    _sd=$(docker logs --since "$(docker inspect -f '{{.State.StartedAt}}' "gw-$_x")" "gw-$_x" 2>&1 | grep 'Allow list seeded' | tail -n 1 | grep -o 'applied=[0-9]* failed=[0-9]*')
    out "wire.add.$_x PASS gw-$_x: lan0 $GW_WIRE_IF ($_m) moved in $(awk -v a="$_t" -v b="$_t1" 'BEGIN { printf "%.1f", b - a }')s, allow list seeded $(since "$_t")s after the start${_sd:+ ($_sd)} (guard ${WIRE_GUARD:-off})"
  else
    out "wire.add.$_x FAIL gw-$_x did not log 'Allow list seeded' within 180s"; return 1
  fi
}

# the list starts with the wires gw-setup.sh gave a gateway at first boot
[ -s "$L" ] || for x in $WIRES; do nv=WIRE_${x}_N; mv=WIRE_${x}_MAC; echo "$x ${!nv} ${!mv}" >> "$L"; done

case ${1:-} in
  adopt)
    one "$2" "$3" "$4" || exit 1
    grep -q "^$2 " "$L" 2>/dev/null || echo "$2 $3 $4" >> "$L" ;;
  again)
    t=$(up); rc=0
    while read -r x n m <&3; do one "$x" "$n" "$m" < /dev/null || rc=1; done 3< "$L"
    out "wire.again INFO $(wc -l < "$L" | tr -d ' ') gateways back in $(since "$t")s (kernel up $t s before this started; dockerd $(systemctl show -p ActiveEnterTimestampMonotonic --value docker 2>/dev/null | awk '{ printf "%.1f", $1 / 1e6 }')s after boot)"
    exit $rc ;;
  *) echo "usage: wire-add.sh adopt <wire> <n> <mac> | again" >&2; exit 2 ;;
esac
