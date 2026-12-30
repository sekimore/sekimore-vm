#!/usr/bin/env bash
# From the sandbox container through the gateway to this Mac and its network, for accept-gw.sh,
# which sources this after lib.sh. A TCP connection alone says nothing: the gateway takes it itself,
# then judges it. So a listener on this Mac counts what really arrives, and the gateway's records say
# why it refused: by the address, which it judges before the port and the name. Another reason (a port
# it does not carry, a name that is not allowed) would leave the address itself open.
# shellcheck disable=SC2154,SC2086,SC2015,SC2319

DENY_PORT=47813
# host_listener <addr> <port> <file>: answers every connection, and writes a line for each to <file>
host_listener() {
  : > "$3"
  "$PY" -c 'import socket, sys
s = socket.create_server((sys.argv[1], int(sys.argv[2])))
print("ready", file=open(sys.argv[3], "a"))
while True:
    c, _ = s.accept()
    print("hit", file=open(sys.argv[3], "a"))
    c.settimeout(2)
    try:
        c.recv(4096); c.sendall(b"HTTP/1.0 200 OK\r\n\r\nsekivm-this-mac\n")
    except OSError: pass
    c.close()' "$1" "$2" "$3" >/dev/null 2>&1 &
  LISTEN_PID="$LISTEN_PID $!"
  for _i in $(seq 40); do grep -q ready "$3" && return 0; sleep 0.25; done
  return 1
}
hits() { grep -c hit "$R/deny-hits.txt"; }

# denied <ip> <port> <n> <after>: the gateway's reasons, once it has recorded n refusals of sandbox to
# there after the record of that number (a disk used again has those of earlier runs)
denied() {
  for _i in $(seq 20); do
    _w=$(rec "denied sandbox $1:$2 $4"); [[ $_w == "$3 x "* ]] && break
    sleep 0.5
  done
  echo "$_w"
}

deny_rows() {
  _if=$(route -n get default 2>/dev/null | awk '/interface:/ { print $2 }')
  LAN_GW=$(route -n get default 2>/dev/null | awk '/gateway:/ { print $2 }')
  HOST_IP=; [ -n "$_if" ] && HOST_IP=$(ipconfig getifaddr "$_if" 2>/dev/null)
  if [ -z "$HOST_IP" ] || ! host_listener "$HOST_IP" $DENY_PORT "$R/deny-hits.txt"; then
    row zones.deny.host FAIL "not checked: no listener on this Mac's LAN address (interface ${_if:-none}), port $DENY_PORT"
  else
    # the control: the gw VM itself gets there, through gvproxy
    _c=$(ex gw "curl -sS -m 5 http://$HOST_IP:$DENY_PORT/ 2>&1" 15 | oneline); _n0=$(hits); _r0=$(rec "newest sandbox")
    # by address, and under the allowed name
    _p1=$(zn "get $SB http://$HOST_IP:$DENY_PORT/" 30)
    _p2=$(zn "get $SB https://$ALLOW:$DENY_PORT/ $ALLOW:$DENY_PORT:$HOST_IP" 30)
    _p3=$(zn "get $SB http://$ALLOW:$DENY_PORT/ $ALLOW:$DENY_PORT:$HOST_IP" 30)
    _n1=$(hits); _w=$(denied "$HOST_IP" $DENY_PORT 3 "$_r0")
    [ "$_c" = sekivm-this-mac ] && [ "$_n0" = 1 ] && [ "$_n1" = 1 ] && [[ $_p1 == fail* && $_p2 == fail* && $_p3 == fail* ]] \
      && [ "$_w" = "3 x to a refused address $HOST_IP" ]
    row zones.deny.host "$(verdict_of $?)" "a listener on this Mac's LAN address: the gw VM gets its page ('$_c', the control), nothing from sandbox reaches it ($((_n1 - _n0)) connections): by address: $_p1; https to $ALLOW at that address: $_p2; http: $_p3; the gateway's reasons: $_w"
  fi
  _gp=
  [ -n "$LAN_GW" ] && for p in 80 443 53; do [ "$(tcp_from gw "$LAN_GW" $p)" = tcp-ok ] && { _gp=$p; break; }; done
  if [ -z "$_gp" ]; then
    row zones.deny.lan INFO "not checked: the gw VM reaches none of the ports 80, 443 and 53 of the LAN's gateway, so no answer in sandbox would prove nothing"
  else
    _r0=$(rec "newest sandbox")
    _p1=$(zn "get $SB http://$LAN_GW:$_gp/" 30); _w=$(denied "$LAN_GW" $_gp 1 "$_r0")
    [[ $_p1 == fail* ]] && [ "$_w" = "1 x to a refused address $LAN_GW" ]
    row zones.deny.lan "$(verdict_of $?)" "the LAN's gateway, port $_gp: the gw VM connects to it (the control), sandbox gets no answer: $_p1; the gateway's reason: $_w"
  fi
}
