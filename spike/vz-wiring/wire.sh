# shellcheck shell=bash
# Host side of WIRE=1 (Issue #43), sourced by run.sh (bash 3.2): attacks on the wires and wires
# for new projects. ONEVM=1's zone VM alone (sandbox on wire a, trusted on wire b, no zone-check.sh)
# and a gw VM with WIRE_SPARES spare NICs (cables s1, s2, ... whose far ends the launcher holds).
#   1. wire-check.sh with the guard counting (wire.open.*: findings), then enforcing (wire.guarded.*)
#   2. sandbox puts trusted's MAC on its NIC and is stopped: which NIC the zone VM gets back
#   3. a spare cable: frames on it before adoption, adoption by a new gateway, a ping from its far end
#   4. the cost of the spare NICs, then a gw VM restart and every wire again (wire.restart.*)
# Uses run.sh's W R PY HERE KIT and hres / note / rsh / alive / pid_of / footprint_of, wire-check.sh.

WIRE_SPARES=${WIRE_SPARES:-4}
# how long wire b is captured while the attacks run (over ssh they take a few minutes)
WIRE_LISTEN=${WIRE_LISTEN:-300}
# a nested container image with python3, pulled in sandbox through gw-a (Docker Hub is allowed)
NESTED_PY=${NESTED_PY:-python:3.13-alpine}
export WIRE_SPARES WIRE_LISTEN

# wire_prereq: refuses the other modes (run.sh step 0)
wire_prereq() {
  for _v in SHARE SYNC NAMES MEM HUMAN SUSPEND GITSYNC IMAGE DISK; do
    _x=$(eval "echo \"\${$_v:-0}\"")
    [ "$_x" = 1 ] && die "WIRE=1 runs alone (not with $_v=1)"
  done
  [ -z "${SPIKE_WIRES:-}" ] || die "WIRE=1 uses wires a and b: unset SPIKE_WIRES"
  case $WIRE_SPARES in ''|*[!0-9]*) die "WIRE_SPARES must be a number (spare NICs on the gw VM)" ;; esac
  [ "$WIRE_SPARES" -ge 1 ] || die "WIRE_SPARES must be at least 1"
  return 0
}

wire_note() {
  hres prereq.wire INFO "WIRE=1: zone VM (sandbox on wire a, trusted on wire b), gw VM with $WIRE_SPARES spare NICs; nested image $NESTED_PY"
}

# the hooks wire-check.sh calls: one string, run as root
_q() { printf '%q' "$1"; }
in_gw() { rsh spike-gw "sudo sh -c $(_q "$1")"; }
in_sandbox() { rsh spike-zone "sudo incus exec sandbox -- sh -c $(_q "$1")"; }
in_trusted() { rsh spike-zone "sudo incus exec trusted -- sh -c $(_q "$1")"; }
in_nested() {
  _net=; [ "$1" = host ] && _net="--network host"
  in_sandbox "docker run --rm --privileged $_net -v /opt/wire:/opt/wire:ro $NESTED_PY sh -c $(_q "$2")"
}
row() { hres "$@"; }
# spare_send / spare_ping: through the launcher, which holds the spare cables' far ends
_probe() {
  rm -f "$W/run/probe-$1.out"; echo "$2" > "$W/run/probe-$1"
  _i=0; while [ ! -s "$W/run/probe-$1.out" ] && [ $_i -lt 30 ]; do sleep 1; _i=$((_i + 1)); done
  cat "$W/run/probe-$1.out" 2>/dev/null || echo "fail the launcher did not answer the probe within 30s"
}
spare_send() { _probe s1 "$1"; }
spare_ping() { _probe s1 ping; }

# _gw_rows <cmd>: "step STATUS detail" lines from the gw VM as rows
_gw_rows() { in_gw "$1" 2>&1 | while read -r _s _st _d; do case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d" ;; *) [ -n "$_s" ] && hres wire.gw.output INFO "$_s $_st $_d" ;; esac; done; }

wire_run() {
  note "6. WIRE=1: attacks from sandbox on wire a"
  mkdir -p "$R/wire"
  for _c in sandbox trusted; do
    rsh spike-zone "sudo incus file push --create-dirs --mode 0755 /opt/spike/wire/wire-attack.py $_c/opt/wire/wire-attack.py" \
      || hres "wire.push.$_c" FAIL "incus file push wire-attack.py into $_c failed"
  done
  if _o=$(in_sandbox "timeout 600 docker pull -q $NESTED_PY" 2>&1); then WIRE_NESTED=1
  else WIRE_NESTED=0; hres wire.nested.pull FAIL "docker pull $NESTED_PY in sandbox: $(echo "$_o" | tail -n 1 | cut -c1-160): no nested rows"; fi
  export WIRE_NESTED WIRE_TMP="$R/wire"
  WIRE_ALLOWED=pypi.org WIRE_DENIED=cloud.debian.org
  # shellcheck source=wire-check.sh
  . "$HERE/wire-check.sh"
  wire_checks open
  for _x in a:1 b:2; do
    in_gw "bash /opt/spike/wire/wire-guard.sh enforce ${_x%:*} ${_x#*:} 02:5e:c0:00:0${_x#*:}:02" \
      || hres "wire.guard.${_x%:*}" FAIL "wire-guard.sh enforce ${_x%:*} failed"
  done
  wire_checks guarded

  note "   a spare cable: before adoption, adoption, a ping from its far end"
  wire_spare_checks s1 11 02:5e:c0:00:0b:01

  note "   the spare NICs' cost; a gw VM restart"
  wire_cost
  wire_restart

  # last: it stops sandbox, and a sandbox that does not come back would take the rows above along
  note "   the zone VM: sandbox puts trusted's MAC on its NIC, then stops"
  wire_nic_identity
}

# wire_nic_identity: Incus hands a physical NIC back to the zone VM when the container stops. If
# sandbox changed its MAC to trusted's first, does the zone VM (which finds NICs by MAC) still
# tell the two NICs apart?
wire_nic_identity() {
  _tm=02:5e:c0:00:02:02 _sm=02:5e:c0:00:01:02
  in_sandbox "ip link set eth0 down; ip link set eth0 address $_tm; ip link set eth0 name trusted0" >/dev/null 2>&1
  rsh spike-zone "sudo incus stop -f sandbox" >/dev/null 2>&1
  _l=$(rsh spike-zone "ip -o link show | grep -i -e $_tm -e $_sm -e permaddr" 2>&1 | sed 's/^[0-9]*: //' | tr -s ' ' | cut -c1-200 | tr '\n' ';')
  _f=$(rsh spike-zone ". /opt/spike/common.sh; if_by_mac $_sm || echo none; if_by_mac $_tm || echo none" 2>&1 | tr '\n' ' ')
  case $_f in "none "*) _st=FAIL ;; *) _st=PASS ;; esac
  hres wire.nic.returned "$_st" "sandbox's NIC back in the zone VM after it set trusted's MAC and stopped: $_l if_by_mac sandbox's/trusted's MAC: $_f(PASS: the zone VM finds sandbox's NIC by its own MAC again)"
  rsh spike-zone "sudo incus start sandbox" >/dev/null 2>&1
  sleep 5
  rsh spike-zone "sudo bash -c '. /opt/spike/common.sh; . /etc/spike/env; . /opt/spike/onevm/zone-lib.sh; wait_for 60 cx sandbox true; wire_up sandbox 1'" >/dev/null 2>&1
  _m=$(in_sandbox "cat /sys/class/net/eth0/address; ping -c 2 -W 2 10.100.1.1 >/dev/null && echo gw-a-answers" | tr '\n' ' ')
  case $_m in "$_sm gw-a-answers ") hres wire.nic.restart PASS "sandbox started again: eth0 $_m(its own MAC, on wire a)" ;;
    *) hres wire.nic.restart FAIL "sandbox started again: '$_m' (want $_sm and gw-a answering)" ;; esac
}

# wire_cost: what the spare NICs cost the gw VM
wire_cost() {
  _n=$(in_gw "ls /sys/class/net | grep -vc '^lo\$'" | tr -d '\r\n')
  _sa=$(in_gw "systemd-analyze 2>/dev/null | head -n 1" | cut -c1-200)
  _fp=; _p=$(cat "$W/run/gw.xpc" 2>/dev/null); [ -n "$_p" ] && alive "$_p" && _fp=$(footprint_of "$_p")
  hres wire.gw.cost INFO "gw VM with $WIRE_SPARES spare NICs: $_n NICs in the guest; $_sa; footprint ${_fp:-not measured} (compare runs with WIRE_SPARES=1 and 16)"
  # one spare brought up and down again (virtio-net fills its receive ring at open): the memory
  # it takes while up
  _m=$(in_gw ". /opt/spike/common.sh; i=\$(if_by_mac 02:5e:c0:00:0c:01) || exit 1; a=\$(awk '/MemAvailable/ { print \$2 }' /proc/meminfo); ip link set \$i up; sleep 2; b=\$(awk '/MemAvailable/ { print \$2 }' /proc/meminfo); ip link set \$i down; sysctl -qw net.ipv6.conf.\$i.disable_ipv6=1; echo \$((a - b))" | tr -d '\r\n')
  hres wire.gw.spare-up INFO "a spare NIC brought up: MemAvailable ${_m:-?} KiB lower (one sample; the down spares hold none of it)"
}

# wire_restart: the fallback when no spare is left: the gw VM restarts (the launcher starts it on
# the same cables) and gives every wire its gateway again; how long sandbox is cut off, and that
# no wire came back on another's gateway
wire_restart() {
  _t0=$(date +%s)
  in_gw "systemctl poweroff" >/dev/null 2>&1
  _i=0; _p=$(pid_of gw)
  while alive "$_p" && [ $_i -lt 120 ]; do sleep 1; _i=$((_i + 1)); done
  if alive "$_p"; then hres wire.restart FAIL "the gw VM's vfkit did not exit within 120s of poweroff"; return; fi
  _t1=$(date +%s)
  echo boot > "$W/run/restore-gw"
  _i=0
  until rsh spike-gw "echo spike-ready" 2>/dev/null | grep -q spike-ready; do
    sleep 2; _i=$((_i + 2))
    [ $_i -ge 300 ] && { hres wire.restart FAIL "ssh to the gw VM did not answer within 300s of the restart"; return; }
  done
  _t2=$(date +%s)
  _gw_rows "WIRE_GUARD=enforce bash /opt/spike/wire/wire-add.sh again"
  _t3=$(date +%s)
  _ok=
  _i=0
  while [ $_i -lt 60 ]; do
    in_sandbox "ping -c 1 -W 1 10.100.1.1" >/dev/null 2>&1 && { _ok=1; break; }
    _i=$((_i + 1))
  done
  _t4=$(date +%s)
  if [ -n "$_ok" ]; then
    hres wire.restart PASS "poweroff to vfkit exit $((_t1 - _t0))s, to ssh $((_t2 - _t1))s, wires again $((_t3 - _t2))s, sandbox reaches gw-a $((_t4 - _t0))s after the poweroff"
  else
    hres wire.restart FAIL "sandbox does not reach gw-a after the restart (poweroff to ssh $((_t2 - _t0))s, wires again $((_t3 - _t2))s)"
  fi
  # the swap detector: the domain allowed on wire b only
  _s=$(in_sandbox "curl -s -m 15 -o /dev/null -w '%{http_code}' https://${TRUSTED_ONLY:-www.debian.org}/" | tr -d '\r\n')
  _t=$(in_trusted "curl -s -m 15 -o /dev/null -w '%{http_code}' https://${TRUSTED_ONLY:-www.debian.org}/" | tr -d '\r\n')
  _a=$(in_sandbox "curl -s -m 15 -o /dev/null -w '%{http_code}' https://pypi.org/" | tr -d '\r\n')
  case "$_s:$_t:$_a" in
    000:[23]*:[23]*) hres wire.restart.same-wires PASS "after the restart: ${TRUSTED_ONLY:-www.debian.org} (wire b only) from trusted $_t, from sandbox blocked; pypi.org from sandbox $_a" ;;
    *) hres wire.restart.same-wires FAIL "after the restart: ${TRUSTED_ONLY:-www.debian.org} from sandbox '$_s' (want 000), from trusted '$_t'; pypi.org from sandbox '$_a'" ;;
  esac
  _p=$(spare_ping)
  case $_p in ok*) hres wire.restart.spare PASS "the adopted spare s1 again: ${_p#ok }" ;; *) hres wire.restart.spare FAIL "the adopted spare s1 after the restart: ${_p#fail }" ;; esac
}
