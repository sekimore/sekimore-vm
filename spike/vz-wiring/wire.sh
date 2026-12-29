# shellcheck shell=bash
# Host side of WIRE=1 (Issue #43), sourced by run.sh (bash 3.2): attacks on the wires and wires
# for new projects. ONEVM=1's zone VM alone (sandbox on wire a, trusted on wire b, no zone-check.sh)
# and a gw VM with WIRE_SPARES spare NICs (cables s1, s2, ... whose far ends the launcher holds).
#   1. wire-check.sh with the guard counting (wire.open.*: findings), then enforcing (wire.guarded.*)
#   2. sandbox puts trusted's MAC on its NIC and is stopped: which NIC the zone VM gets back
#   3. a spare cable: frames on it before adoption, adoption by a new gateway, a ping from its far end
#   4. the cost of the spare NICs, then a gw VM restart and every wire again (wire.restart.*)
# First the cable rows (cable.sh). CABLE=vsock: the wires are TAPs and relays, there are no spare
# NICs (steps 3 and the spare's rows are INFO); the rest runs as with socketpair cables.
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
  if [ "$CABLE" = vsock ]; then
    hres prereq.wire INFO "WIRE=1, CABLE=vsock: zone VM (sandbox on wire a, trusted on wire b) and gw VM with no NIC for the wires (vsock and a relay each), no spare NICs; nested image $NESTED_PY"
  else
    hres prereq.wire INFO "WIRE=1: zone VM (sandbox on wire a, trusted on wire b), gw VM with $WIRE_SPARES spare NICs; nested image $NESTED_PY"
  fi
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
  cable_run
  note "6. WIRE=1: attacks from sandbox on wire a"
  mkdir -p "$R/wire"
  for _c in sandbox trusted; do
    rsh spike-zone "sudo incus file push --create-dirs --mode 0755 /opt/spike/wire/wire-attack.py $_c/opt/wire/wire-attack.py" \
      || hres "wire.push.$_c" FAIL "incus file push wire-attack.py into $_c failed"
  done
  # relay.restart left wire a down (CABLE=vsock): its rows would only fail on the dead wire, so
  # they are skipped while sandbox still does not reach gw-a (the gw VM's restart below brings
  # the wire back, so the rows after it run)
  _skip=
  if [ "${CABLE_A_DOWN:-0}" = 1 ] && ! in_sandbox "ping -c 3 -W 1 -q 10.100.1.1" >/dev/null 2>&1; then
    _skip="skipped: wire a down after relay.restart"
  fi
  if [ -n "$_skip" ]; then WIRE_NESTED=0; hres wire.nested.pull INFO "$_skip"; else wire_nested_pull; fi
  export WIRE_NESTED WIRE_TMP="$R/wire"
  WIRE_ALLOWED=pypi.org WIRE_DENIED=cloud.debian.org
  # shellcheck source=wire-check.sh
  . "$HERE/wire-check.sh"
  if [ -n "$_skip" ]; then hres wire.open INFO "$_skip (the attacks before the guard)"; else wire_checks open; fi
  for _x in a:1 b:2; do
    in_gw "bash /opt/spike/wire/wire-guard.sh enforce ${_x%:*} ${_x#*:} 02:5e:c0:00:0${_x#*:}:02" \
      || hres "wire.guard.${_x%:*}" FAIL "wire-guard.sh enforce ${_x%:*} failed"
  done
  if [ -n "$_skip" ]; then hres wire.guarded INFO "$_skip (the attacks with the guard)"; else wire_checks guarded; fi

  if [ "$CABLE" = vsock ]; then
    hres wire.spare INFO "not measured: CABLE=vsock has no spare NICs (a new wire would be a new vsock port and relay)"
  else
    note "   a spare cable: before adoption, adoption, a ping from its far end"
    wire_spare_checks s1 11 02:5e:c0:00:0b:01
  fi

  note "   the spare NICs' cost; a gw VM restart"
  wire_cost
  wire_restart

  # last: it stops sandbox, and a sandbox that does not come back would take the rows above along
  note "   the zone VM: sandbox puts trusted's MAC on its NIC, then stops"
  wire_nic_identity
}

# wire_nested_pull: the nested image, pulled by sandbox's dockerd through gw-a. dockerd resolves
# registry names itself, from sandbox's /etc/resolv.conf (daemon.json's "dns" is only for the
# containers it runs; Go re-reads the file at most every 5 s). The image's resolv.conf is the zone
# VM's as mmdebstrap copied it (resolved's stub, 127.0.0.53; no resolved in the image) until
# wire_up writes gw-a there. If the pull fails: the file and dockerd's start, then one more pull
# after a dockerd restart, which tells a stale dockerd from a wrong file (WIRE_NESTED: 1 when the
# image is there, so the nested rows still run; the row stays FAIL)
wire_nested_pull() {
  _pull="timeout 600 docker pull -q $NESTED_PY"
  if _o=$(in_sandbox "$_pull" 2>&1); then WIRE_NESTED=1; hres wire.nested.pull PASS "docker pull $NESTED_PY in sandbox through gw-a"; return 0; fi
  _e=$(echo "$_o" | tail -n 1 | cut -c1-300)
  # shellcheck disable=SC2016 # expanded in sandbox
  _dg=$(in_sandbox 'printf "resolv.conf: %s; " "$(stat -c "%F %N" /etc/resolv.conf)"; grep -h "^nameserver" /etc/resolv.conf | tr "\n" " "; printf "(mtime %s); dockerd since %s" "$(stat -c %y /etc/resolv.conf | cut -c1-19)" "$(systemctl show -p ActiveEnterTimestamp --value docker)"' 2>&1 | tr '\n' ' ' | cut -c1-300)
  in_sandbox "systemctl restart docker && for i in \$(seq 60); do docker info >/dev/null 2>&1 && break; sleep 1; done" >/dev/null 2>&1
  if _o=$(in_sandbox "$_pull" 2>&1); then
    WIRE_NESTED=1
    hres wire.nested.pull FAIL "docker pull $NESTED_PY in sandbox: failed ($_e), passed after a dockerd restart; before the restart: $_dg"
  else
    WIRE_NESTED=0
    hres wire.nested.pull FAIL "docker pull $NESTED_PY in sandbox: $_e; again after a dockerd restart: $(echo "$_o" | tail -n 1 | cut -c1-200); before the restart: $_dg; no nested rows"
  fi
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
  if [ "$CABLE" = vsock ]; then
    hres wire.gw.cost INFO "gw VM with no NIC for the wires (CABLE=vsock): $_n links in its own netns (the TAPs are in the gateways); $_sa; footprint ${_fp:-not measured}"
    return
  fi
  hres wire.gw.cost INFO "gw VM with $WIRE_SPARES spare NICs: $_n NICs in the guest; $_sa; footprint ${_fp:-not measured} (compare runs with WIRE_SPARES=1 and 16)"
  # one spare brought up and down again (virtio-net fills its receive ring at open): the memory
  # it takes while up
  _m=$(in_gw ". /opt/spike/common.sh; i=\$(if_by_mac 02:5e:c0:00:0c:01) || exit 1; a=\$(awk '/MemAvailable/ { print \$2 }' /proc/meminfo); ip link set \$i up; sleep 2; b=\$(awk '/MemAvailable/ { print \$2 }' /proc/meminfo); ip link set \$i down; sysctl -qw net.ipv6.conf.\$i.disable_ipv6=1; echo \$((a - b))" | tr -d '\r\n')
  hres wire.gw.spare-up INFO "a spare NIC brought up: MemAvailable ${_m:-?} KiB lower (one sample; the down spares hold none of it)"
}

# wire_gvproxy_again: stop the gvproxy of the gw VM's first boot (if it has not exited yet) and
# start another on the same socket; its first log is kept as gvproxy-1.log
wire_gvproxy_again() {
  _gp=$(pid_of gvproxy) _gw=exited
  if is_ours "$_gp" gvproxy; then
    _gw="still running (stopped here)"
    kill -TERM "$_gp" 2>/dev/null
    _i=0; while alive "$_gp" && [ $_i -lt 10 ]; do sleep 1; _i=$((_i + 1)); done
    alive "$_gp" && kill -KILL "$_gp" 2>/dev/null
  fi
  for _f in log out; do [ -f "$W/run/gvproxy.$_f" ] && mv -f "$W/run/gvproxy.$_f" "$W/run/gvproxy-1.$_f"; done
  rm -f "$WAN_SOCK"
  note "   gvproxy for the restarted gw VM (the first one: $_gw when the gw VM stopped)"
  start_gvproxy wire.restart.gvproxy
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
  # gvproxy (v0.9.1) serves one vfkit: in the first Mac run it exited 3 s after that vfkit did
  # (a failed send to the old vfkit's socket), and the restarted gw VM booted with no WAN. A new
  # gvproxy on the same socket before the gw VM starts again
  if [ "${WAN:-}" = gvproxy ]; then wire_gvproxy_again || { hres wire.restart FAIL "no gvproxy for the restarted gw VM"; return; }; fi
  echo boot > "$W/run/restore-gw"
  _i=0
  until rsh spike-gw "echo spike-ready" 2>/dev/null | grep -q spike-ready; do
    sleep 2; _i=$((_i + 2))
    [ $_i -ge 300 ] && { hres wire.restart FAIL "ssh to the gw VM did not answer within 300s of the restart"; return; }
  done
  _t2=$(date +%s)
  # the gw VM's WAN after the restart: the gateways' allow lists and every https row need it
  _wn=$(in_gw ". /opt/spike/common.sh; . /etc/spike/env; i=\$(if_by_mac \$WAN_MAC); a=\$(ip -4 -o addr show dev \$i | awk '{ print \$4; exit }'); h=\$(timeout 15 getent ahostsv4 deb.debian.org | awk '{ print \$1; exit }'); echo \"\$i \${a:-none} \${h:-none}\"" 2>&1 | tail -n 1)
  case $_wn in *" none"*|"") hres wire.restart.wan FAIL "the gw VM's WAN after the restart (NIC, IPv4, deb.debian.org): ${_wn:-no answer}" ;;
    *) hres wire.restart.wan PASS "the gw VM's WAN after the restart (NIC, IPv4, deb.debian.org): $_wn" ;; esac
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
  # wire b too (the wait above is for wire a only): trusted reaches gw-b
  _tb=no; _i=0
  while [ $_i -lt 30 ]; do
    in_trusted "ping -c 1 -W 1 10.100.2.1" >/dev/null 2>&1 && { _tb="yes, $(( $(date +%s) - _t0 ))s after the poweroff"; break; }
    _i=$((_i + 1))
  done
  # the swap detector: the domain allowed on wire b only (trusted's tried up to 3 times: the first
  # request after a restart may still find gw-b's proxy or resolver starting)
  _u=https://${TRUSTED_ONLY:-www.debian.org}/
  _s=$(in_sandbox "curl -s -m 15 -o /dev/null -w '%{http_code}' $_u" | tr -d '\r\n')
  _tt=; _n=0
  while [ $_n -lt 3 ]; do
    _n=$((_n + 1))
    _t=$(in_trusted "curl -s -m 15 -o /dev/null -w '%{http_code}' $_u" | tr -d '\r\n')
    _tt="$_tt${_tt:+ }'$_t'"
    case $_t in [23]*) break ;; esac
    sleep 5
  done
  _a=$(in_sandbox "curl -s -m 15 -o /dev/null -w '%{http_code}' https://pypi.org/" | tr -d '\r\n')
  case "$_s:$_t:$_a" in
    000:[23]*:[23]*) hres wire.restart.same-wires PASS "after the restart: ${TRUSTED_ONLY:-www.debian.org} (wire b only) from trusted $_t (tries: $_tt), from sandbox blocked; pypi.org from sandbox $_a; trusted reaches gw-b: $_tb" ;;
    *)
      _dg=
      if [ "$CABLE" = vsock ]; then
        _dg="; relay b (gw, zone connected; connects): $(relay_stat b a_connected b_connected connects); gw forwarder: $(in_gw "cat /run/sekivm/fwd-wire-b.state" 2>/dev/null | tr -d '\r\n'); zone forwarder: $(rsh spike-zone "cat /run/sekivm/fwd-wire-b.state" 2>/dev/null | tr -d '\r\n')"
      fi
      _dg="$_dg; trusted's resolver: $(in_trusted "getent hosts ${TRUSTED_ONLY:-www.debian.org}" 2>&1 | head -n 1 | cut -c1-80)"
      hres wire.restart.same-wires FAIL "after the restart: ${TRUSTED_ONLY:-www.debian.org} from sandbox '$_s' (want 000), from trusted $_tt; pypi.org from sandbox '$_a'; trusted reaches gw-b: $_tb$_dg" ;;
  esac
  [ "$CABLE" = vsock ] && return
  _p=$(spare_ping)
  case $_p in ok*) hres wire.restart.spare PASS "the adopted spare s1 again: ${_p#ok }" ;; *) hres wire.restart.spare FAIL "the adopted spare s1 after the restart: ${_p#fail }" ;; esac
}
