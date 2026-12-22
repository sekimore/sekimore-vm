# shellcheck shell=bash disable=SC2034 # GW_WIRE_ERR and GW_WIRE_IF are read by the callers
# One wire on the gw VM: its sekimore-gw gateway container and the cable NIC moved into it as
# lan0. Sourced by gw-setup.sh (every wire at first boot) and by guest/wire/ (WIRE=1, Issue #43:
# a spare NIC adopted for a new project, and every wire again after the gw VM restarts).
# Needs common.sh and /etc/spike/env (GW_IMAGE ALLOW_DOMAINS WIRE_<x>_EXTRA).
#   WIRE_GUARD    off (default), count or enforce: guest/wire/wire-guard.sh on lan0 before it is up
#   WIRE_WEBUI    unset (the gateway's default, 0.0.0.0:8080) or an address for SEKIMORE_WEB_HOST
#                 (127.0.0.1: the Web UI only inside gw-x)

# gw_conf <wire> <n>: the gateway config for one wire (same shape as spike/wiring/harness.sh)
gw_conf() {
  echo "name: spike-$1"
  echo "allow_domains:"
  _ev=WIRE_${1}_EXTRA
  for _d in $ALLOW_DOMAINS ${!_ev:-}; do echo "  - $_d"; done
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

# gw_pid <wire>: the pid of gw-<wire>'s init (its network namespace)
gw_pid() { docker inspect -f '{{.State.Pid}}' "gw-$1" 2>/dev/null; }

# gw_wire_add <wire> <n> <nic mac>: create gw-<wire> (or start it again: after a gw VM restart
# the container is there, stopped, and the NIC is back in the VM's namespace), move the NIC with
# that MAC into it as lan0 10.100.n.1/24, guard it (WIRE_GUARD) and bring it up. On failure:
# returns 1 with the reason in GW_WIRE_ERR. GW_WIRE_IF: the NIC's name in the VM.
gw_wire_add() {
  _x=$1; _n=$2; _mac=$3; GW_WIRE_IF=; GW_WIRE_ERR=
  if docker inspect "gw-$_x" >/dev/null 2>&1; then
    docker start "gw-$_x" >/dev/null || { GW_WIRE_ERR="docker start gw-$_x"; return 1; }
  else
    docker network create --subnet "172.31.$_n.0/24" "wan-$_x" >/dev/null || { GW_WIRE_ERR="docker network create wan-$_x"; return 1; }
    gw_conf "$_x" "$_n" | docker run --rm -i -v "spike-conf-$_x:/c" --entrypoint sh "$GW_IMAGE" -c 'cat > /c/config.yml' \
      || { GW_WIRE_ERR="writing config.yml"; return 1; }
    _sha=$(gw_conf "$_x" "$_n" | sha256sum | cut -d' ' -f1)
    gw_conf "$_x" "$_n" | docker run --rm -i -v "spike-gwdata-$_x:/data" --entrypoint sekimore-relay "$GW_IMAGE" \
      config-approvals add --version 1 --sha256 "$_sha" --mac "$(printf '0%.0s' $(seq 64))" --by spike --project "spike-$_x" >/dev/null \
      || { GW_WIRE_ERR="config-approvals add"; return 1; }
    _web=
    [ -n "${WIRE_WEBUI:-}" ] && _web="-e SEKIMORE_WEB_HOST=$WIRE_WEBUI"
    # shellcheck disable=SC2086 # _web is one option or none
    docker run -d --name "gw-$_x" --network "wan-$_x" $_web \
      --cap-add NET_ADMIN --cap-add NET_RAW --sysctl net.ipv4.ip_forward=1 \
      -v "spike-gwdata-$_x:/data" -v "spike-conf-$_x:/etc/sekimore:ro" \
      --entrypoint sh "$GW_IMAGE" -c 'until ip link show lan0 >/dev/null 2>&1; do sleep 0.2; done; exec /app/entrypoint.sh' >/dev/null \
      || { GW_WIRE_ERR="docker run gw-$_x"; return 1; }
  fi
  GW_WIRE_IF=$(if_by_mac "$_mac") || { GW_WIRE_ERR="no NIC with MAC $_mac"; return 1; }
  _pid=$(gw_pid "$_x")
  ip link set dev "$GW_WIRE_IF" down 2>/dev/null
  ip link set dev "$GW_WIRE_IF" netns "$_pid" || { GW_WIRE_ERR="moving $GW_WIRE_IF into gw-$_x"; return 1; }
  nsenter -t "$_pid" -n ip link set "$GW_WIRE_IF" name lan0 || { GW_WIRE_ERR="renaming $GW_WIRE_IF to lan0 in gw-$_x"; return 1; }
  if [ "${WIRE_GUARD:-off}" != off ]; then
    _gerr=$(bash /opt/spike/wire/wire-guard.sh "${WIRE_GUARD}" "$_x" "$_n" "${_mac%:*}:02" 2>&1) \
      || { GW_WIRE_ERR="wire-guard.sh ${WIRE_GUARD} $_x: $(echo "$_gerr" | tail -n 1 | cut -c1-160)"; return 1; }
  fi
  nsenter -t "$_pid" -n sh -ec "ip addr add 10.100.$_n.1/24 dev lan0; ip link set lan0 up" \
    || { GW_WIRE_ERR="configuring lan0 in gw-$_x"; return 1; }
  return 0
}

# gw_seeded <wire>: the gateway has seeded its allow list (since its last start)
gw_seeded() { docker logs --since "$(docker inspect -f '{{.State.StartedAt}}' "gw-$1")" "gw-$1" 2>&1 | grep -q 'Allow list seeded'; }
