# shellcheck shell=bash
# Host side of ONEVM=1 (Issue #29), sourced by run.sh (bash 3.2). Instead of the app VMs: the zone
# VM (sandbox and trusted, two unprivileged Incus containers, one wire each) and the solo VM (one
# such container on wire c: the baseline). The guests do their own checks
# (guest/onevm/zone-setup.sh, zone-check.sh); here: Remote-SSH into sandbox, the speed of each
# container against the solo one (one at a time, so they do not compete), and memory.
# Uses run.sh's W R PY HERE KIT VMS MAC_ADDR GW_IP GV_GATEWAY GV_HOST WAN LISTEN_PORT and hres / note / mkiso.

# onevm_prereq: refuses the other modes (run.sh step 0, before anything starts)
onevm_prereq() {
  for _v in SHARE SYNC NAMES MEM HUMAN SUSPEND GITSYNC IMAGE DISK; do
    _x=$(eval "echo \"\${$_v:-0}\"")
    [ "$_x" = 1 ] && die "ONEVM=1 runs alone (not with $_v=1)"
  done
  [ -z "${SPIKE_WIRES:-}" ] || die "ONEVM=1 uses wires a, b and c: unset SPIKE_WIRES"
  return 0
}

onevm_note() {
  hres prereq.onevm INFO "ONEVM=1: zone VM (sandbox on wire a, trusted on wire b: two unprivileged Incus containers) and solo VM (one container on wire c, the baseline)"
}

# onevm_seed: the zone and solo VMs' seeds (run.sh step 5)
onevm_seed() {
  _hosts="$MAC_ADDR $GW_IP"
  [ "$WAN" = gvproxy ] && _hosts="$MAC_ADDR $GV_GATEWAY $GV_HOST $GW_IP"
  _hosts=${_hosts# }
  for _vm in $APPS; do
    "$PY" "$KIT" seed --work "$W" --vm "$_vm" --pubkey "$W/ssh/id_ed25519.pub" \
      --hosts "$_hosts" --listen-port "$LISTEN_PORT" || die "$_vm seed failed"
    mkiso "$_vm"
  done
}

# onevm_run: after both VMs are done (run.sh steps 6-7)
onevm_run() {
  note "6. ONEVM=1: Remote-SSH into sandbox, speed (one container at a time)"
  # the launcher names each VM's VirtualMachine process (run/<vm>.xpc) a moment after starting it
  _i=0
  while { [ ! -f "$W/run/zone.xpc" ] || [ ! -f "$W/run/solo.xpc" ]; } && [ $_i -lt 60 ]; do sleep 1; _i=$((_i + 1)); done
  _ok=; _i=0
  while [ $_i -lt 6 ]; do
    if _o=$(ssh -F "$W/ssh/config" -o BatchMode=yes spike-dev-sandbox "hostname; docker info --format '{{.ServerVersion}}'" 2>&1); then _ok=1; break; fi
    _i=$((_i + 1)); sleep 5
  done
  if [ -n "$_ok" ]; then hres remote-ssh.sandbox PASS "ssh dev@sandbox over vsock and an Incus proxy device: $(echo "$_o" | tr '\n' ' ')"
  else hres remote-ssh.sandbox FAIL "$(echo "$_o" | tail -n 1 | cut -c1-200)"; fi

  mkdir -p "$R/onevm"
  # what nesting relaxes, from the real configuration: each container's AppArmor profile and lxc.conf
  for _c in sandbox trusted; do
    rsh spike-zone "sudo cat /var/lib/incus/security/apparmor/profiles/incus-$_c" > "$R/onevm/apparmor-$_c.txt" 2>&1
    rsh spike-zone "sudo cat /run/incus/$_c/lxc.conf" > "$R/onevm/lxc-$_c.conf" 2>&1
  done
  # trusted first: in two Mac runs the second container's git status was the slow one
  for _c in trusted sandbox solo; do
    _h=spike-zone; [ "$_c" = solo ] && _h=spike-solo
    note "   bench in $_c"
    rsh "$_h" "sudo timeout ${ONEVM_BENCH_TIMEOUT:-1800} bash /opt/spike/onevm/zone-check.sh bench $_c" > "$R/onevm/bench-$_c.txt" 2>&1
  done
  "$PY" "$HERE/onevm.py" bench --run "sandbox=$R/onevm/bench-sandbox.txt" --run "trusted=$R/onevm/bench-trusted.txt" \
    --base "solo=$R/onevm/bench-solo.txt" > "$W/run/onevm-bench.out" 2>&1 \
    || hres onevm.bench FAIL "onevm.py bench: $(tail -n 1 "$W/run/onevm-bench.out")"
  onevm_rows "$W/run/onevm-bench.out"
}

# onevm_rows <file>: its "step STATUS detail" lines as host rows
onevm_rows() {
  while read -r _s _st _d; do
    case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d" ;; esac
  done < "$1"
}

# onevm_mem: one VM with two containers against two VMs (after step 8, the same numbers)
onevm_mem() {
  note "9. ONEVM=1: memory, one zone VM against two VMs"
  _args=
  for _vm in zone solo; do
    _p=$(cat "$W/run/$_vm.xpc" 2>/dev/null)
    if [ -n "$_p" ] && alive "$_p"; then
      eval "_fp_$_vm=\$(footprint_of \"\$_p\")"
      _args="$_args --$_vm-rss $(( $(ps -o rss= -p "$_p") / 1024 ))"
    fi
    _u=$(rsh "spike-$_vm" "free -m | awk '/^Mem:/ { print \$3 }'" 2>/dev/null)
    case $_u in ''|*[!0-9]*) ;; *) _args="$_args --$_vm-used $_u" ;; esac
  done
  # shellcheck disable=SC2154,SC2086 # set by the eval above; a list of flags
  "$PY" "$HERE/onevm.py" mem --zone "${_fp_zone:-}" --solo "${_fp_solo:-}" $_args > "$W/run/onevm-mem.out" 2>&1 \
    || hres onevm.mem FAIL "onevm.py mem: $(tail -n 1 "$W/run/onevm-mem.out")"
  onevm_rows "$W/run/onevm-mem.out"
}
