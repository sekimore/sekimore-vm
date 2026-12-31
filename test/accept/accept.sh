#!/usr/bin/env bash
# sekimore-vm acceptance, slice 1b (Issue #59): up / status / down on macOS (Apple silicon), no
# admin rights. The rows are accept.ps1's (slice 1, Windows), named alike.
#
#   bash test/accept/accept.sh [--reprovision] [--work DIR] [--results DIR]
#
# Builds sekimore-vm (cargo; the cable relays run inside its daemon) and spike/win-cable's
# sekivm-cable (Go: the guests' forwarder and control agent for linux/arm64; for this Mac only the
# kit's helper for the seed and the summary), prepares the two disks the spike's way (cloud-init
# seed, one provisioning boot), then runs sekimore-vm up / status / down and checks the rows.
# Writes test/accept/results/<timestamp>/summary.md. See README.md.
#
# Environment:
#   VFKIT=<path>        the vfkit to start; default: the build pinned in third_party/vfkit/pin.json,
#                       downloaded. While none is pinned it is required; the daemon gets its sha256
#                       as SEKIMORE_VM_VFKIT_SHA256 and vfkit.pin is INFO
#   GVPROXY=<path>      a gvproxy matching third_party/gvproxy/pin.json; default: downloaded
#   SEKIMORE_VM=<path>  a built sekimore-vm instead of cargo build
#   GO=<path>           a go; default: go on PATH, else downloaded into the work folder
#
# macOS bash 3.2 and BSD tools. Needs python3 (status JSON, the control channel: ctl.py).
# Guest commands are single-quoted on purpose (they expand in the guest); lists of pids and words
# are split on purpose.
# shellcheck disable=SC2016,SC2086,SC2012,SC2015,SC2010,SC2116,SC2329,SC2034
set -u

REPROVISION=0
WORK=${WORK:-$HOME/.sekimore-vm-accept}
HERE=$(cd "$(dirname "$0")" && pwd)
RESULTS=$HERE/results
while [ $# -gt 0 ]; do
  case $1 in
    --reprovision) REPROVISION=1 ;;
    --work) WORK=$2; shift ;;
    --results) RESULTS=$2; shift ;;
    *) echo "usage: accept.sh [--reprovision] [--work DIR] [--results DIR]" >&2; exit 2 ;;
  esac
  shift
done

SELF=accept.sh
TITLE="sekimore-vm slice 1b: up / status / down on macOS (Issue #59)"
DISK_GB=8
PROVISION_TIMEOUT=${PROVISION_TIMEOUT:-1500}
SCAN_TO=${SCAN_TO:-2048}
VMS="gw zone"
WIRES="a b"
DISKS=$WORK/vm
vm_wires() {
  case $1 in
    gw) echo a:1024:02:5e:c0:00:01:01:10.100.1.1/24,b:1026:02:5e:c0:00:02:01:10.100.2.1/24 ;;
    zone) echo a:1024:02:5e:c0:00:01:02:10.100.1.2/24,b:1026:02:5e:c0:00:02:02:10.100.2.2/24 ;;
  esac
}
vm_ip() { # vm wire
  case $1.$2 in gw.a) echo 10.100.1.1 ;; gw.b) echo 10.100.2.1 ;; zone.a) echo 10.100.1.2 ;; zone.b) echo 10.100.2.2 ;; esac
}

# shellcheck source=SCRIPTDIR/lib.sh
. "$HERE/lib.sh"
# shellcheck source=SCRIPTDIR/console.sh
. "$HERE/console.sh"

assert_host
init_kit

# --- disks: the spike's seed method (copy, cloud-init seed, one provisioning boot) ---------------
TODO=
for vm in $VMS; do
  d=$DISKS/$vm
  mkdir -p "$d"
  _was=1500; [ -f "$d/wire-mtu.txt" ] && _was=$(cat "$d/wire-mtu.txt")
  if [ "$REPROVISION" = 1 ] || [ "$_was" != "$WIRE_MTU" ] || [ ! -f "$d/provisioned.ok" ] || [ ! -f "$d/disk.raw" ]; then
    rm -f "$d/provisioned.ok" "$d/disk.raw" "$d/efi-vars" "$d/seed.iso" "$d/sizes.json"
    echo "$WIRE_MTU" > "$d/wire-mtu.txt"
    [ "$vm" != zone ] || printf '{"new": true, "disk_mib": %s}' $((DISK_GB * 1024)) > "$d/sizes.json"
    new_disk "$vm" "$DISK_GB" "$(vm_wires "$vm")"
    TODO="$TODO $vm"
  else
    row "$vm.provision" INFO "reused the provisioned disk; --reprovision to redo"
  fi
done
if [ -n "$TODO" ]; then
  note "provisioning boot:$TODO (up to ${PROVISION_TIMEOUT}s)"
  for vm in $TODO; do
    rm -f "$PROV/$vm.sock" "$DISKS/$vm/com1-provision.log"
    wan_start "$vm"
    notes "vfkit ($vm, provision): \`vfkit $(prov_args "$vm")\`"
    # shellcheck disable=SC2046 # the arguments have no spaces (the work folder is checked)
    "$VFKIT" $(prov_args "$vm") > "$DISKS/$vm/vfkit-provision.log" 2>&1 < /dev/null &
    eval "PROV_$vm=$!"
    PROV_PIDS="$PROV_PIDS $!"
  done
  t0=$(date +%s)
  pending=$TODO
  while [ -n "$pending" ] && [ $(( $(date +%s) - t0 )) -lt "$PROVISION_TIMEOUT" ]; do
    sleep 10
    for vm in $pending; do
      eval "_p=\$PROV_$vm"
      if ! kill -0 "$_p" 2>/dev/null; then
        row "$vm.provision" FAIL "vfkit exited; $(tail_of "$DISKS/$vm/vfkit-provision.log") $(tail_of "$DISKS/$vm/com1-provision.log")"
        pending=$(echo "$pending" | tr ' ' '\n' | grep -vx "$vm" | tr '\n' ' '); continue
      fi
      net_check "$vm" || { prov_log "$vm" >/dev/null; die "provisioning failed; see the row above"; }
      _g=$(prov_ex "$vm" 'cat /var/lib/sekivm/provisioned 2>/dev/null' 10)
      case $_g in
        ok*|FAIL*)
          _s=$(( $(date +%s) - t0 ))
          case $_g in
            ok*) row "$vm.provision" PASS "${_s}s: $_g"; echo "$_g" > "$DISKS/$vm/provisioned.ok" ;;
            *) row "$vm.provision" FAIL "${_s}s: $_g; $(prov_log "$vm")" ;;
          esac
          prov_ex "$vm" 'systemctl poweroff' 10 >/dev/null
          pending=$(echo "$pending" | tr ' ' '\n' | grep -vx "$vm" | tr '\n' ' ') ;;
      esac
    done
    pending=$(echo $pending)
  done
  for vm in $pending; do row "$vm.provision" FAIL "not done in ${PROVISION_TIMEOUT}s; $(prov_log "$vm")"; done
  for vm in $TODO; do
    eval "_p=\$PROV_$vm"
    wait_gone 90 "$_p" >/dev/null || { kill "$_p" 2>/dev/null; sleep 6; kill -9 "$_p" 2>/dev/null; }
    cp "$DISKS/$vm/com1-provision.log" "$R/$vm-com1-provision.log" 2>/dev/null
  done
  PROV_PIDS=
  wan_stop
  rm -f "$PROV"/*
fi
_n=0; for vm in $VMS; do [ -f "$DISKS/$vm/provisioned.ok" ] && _n=$((_n + 1)); done
[ "$_n" = 2 ] || die "provisioning failed; see the rows above"

# --- the pin: a copy of vfkit with one byte more must be refused before anything starts ---------
MOD=$WORK/bin/vfkit-modified
rm -f "$MOD"
# Homebrew installs vfkit read-only (0555) and cp keeps the mode: make the copy writable first
cp "$VFKIT" "$MOD" && chmod 755 "$MOD" && echo x >> "$MOD" || die "could not make a modified copy of vfkit at $MOD"
MOD_SHA=$(sha256 "$MOD")
[ "$MOD_SHA" != "$VF_SHA" ] || die "the modified copy of vfkit has the same sha256"
"$SVM" down >/dev/null 2>&1
SEKIMORE_VM_VFKIT=$MOD
# once a build is pinned, naming the modified one's sha256 must not let it in
[ -z "$VF_WANT" ] || export SEKIMORE_VM_VFKIT_SHA256=$MOD_SHA
_r=$(svm up); _c=$?
[ -z "$VF_WANT" ] || unset SEKIMORE_VM_VFKIT_SHA256
_left=$(pgrep -f -- "$MOD" | tr '\n' ' ')
if [ "$_c" != 0 ] && echo "$_r" | grep -q 'not the pinned' && [ -z "$_left" ]; then
  row vfkit.pin.mismatch PASS "up refused a modified vfkit: $_r"
else
  row vfkit.pin.mismatch FAIL "exit $_c, vfkit-modified (sha256 $MOD_SHA) started: ${_left:-none}: $_r; daemon: $(tail_of "$VMHOME/log/daemon.log" 4)"
fi
"$SVM" down >/dev/null 2>&1
SEKIMORE_VM_VFKIT=$VFKIT

# --- up -----------------------------------------------------------------------------------------
t0=$(date +%s)
_r=$(svm up); _c=$?
UP_SECS=$(( $(date +%s) - t0 ))
notes "sekimore-vm up (${UP_SECS} s, exit $_c):"
notes '```'
notes "$_r"
notes '```'
ST=$(status_json)
UP=0
for vm in $VMS; do
  _state=$(echo "$ST" | json_get "[v for v in s['vms'] if v['name'] == '$vm'][0]['state']")
  _pid=$(echo "$ST" | json_get "[v for v in s['vms'] if v['name'] == '$vm'][0].get('pid')")
  _ctl=$(echo "$ST" | json_get "[v for v in s['vms'] if v['name'] == '$vm'][0]['ctl']")
  _err=$(echo "$ST" | json_get "[v for v in s['vms'] if v['name'] == '$vm'][0].get('error')")
  _dpid=$(echo "$ST" | json_get "s['daemon']['pid']")
  if [ "$_state" = running ] && [ -n "$_pid" ]; then
    # as this user; its parent the guard, whose parent the daemon; the binary the checked copy
    _u=$(ps -o user= -p "$_pid" | tr -d ' ')
    _gp=$(ps -o ppid= -p "$_pid" | tr -d ' ')
    _gcmd=$(ps -o command= -p "$_gp")
    _gpp=$(ps -o ppid= -p "$_gp" | tr -d ' ')
    _cmd=$(ps -o command= -p "$_pid")
    [ "$_u" = "$ME" ] || OTHER_USER="$OTHER_USER vfkit:$_u"
    case "$_gcmd" in *" __guard "*) _isg=yes ;; *) _isg=no ;; esac
    case "$_cmd" in "$VMHOME/exe/vfkit "*) _copy=yes ;; *) _copy=no ;; esac
    _d="vfkit pid $_pid user $_u; parent $_gp guard: $_isg; its parent $_gpp, the daemon $_dpid; runs the checked copy exe/vfkit: $_copy"
    if [ "$_u" = "$ME" ] && [ $_isg = yes ] && [ "$_gpp" = "$_dpid" ] && [ $_copy = yes ]; then
      row "$vm.start" PASS "$_d"
    else
      row "$vm.start" FAIL "$_d"
    fi
  else
    row "$vm.start" FAIL "${_state:-no status} $_err; up: $_r; $(tail_of "$VMHOME/log/$vm-vfkit.err") $(tail_of "$VMHOME/log/daemon.log")"
  fi
  if [ "$_ctl" = True ]; then
    row "$vm.ctl" PASS "control channel over vsock (vfkit's socket for port 1025); up took ${UP_SECS}s; $(ex "$vm" 'uname -rm' 10)"
    UP=$((UP + 1))
  else
    row "$vm.ctl" FAIL "no control channel; serial: $(con_tail "$vm")"
  fi
done
[ "$UP" = 2 ] || die "the VMs did not both come up"
# what runs is a copy made while hashing, in a folder of this user only: VFKIT changing after the
# check does not change what starts
_ce=$(stat -f '%Lp %Su' "$VMHOME/exe/vfkit" 2>&1); _cs=$(sha256 "$VMHOME/exe/vfkit" 2>/dev/null)
_ge=$(stat -f '%Lp %Su' "$VMHOME/exe/gvproxy" 2>&1)
_xe=$(stat -f '%Lp %Su' "$VMHOME/exe" 2>&1)
if [ "$_cs" = "$VF_SHA" ] && [ "$_ce" = "500 $ME" ] && [ "$_ge" = "500 $ME" ] && [ "$_xe" = "700 $ME" ]; then
  row vfkit.exec PASS "vfkit and gvproxy run from copies made while hashing: exe/ 700, exe/vfkit and exe/gvproxy 500, this user's; exe/vfkit sha256 is VFKIT's"
else
  row vfkit.exec FAIL "exe/ ($_xe), exe/vfkit ($_ce, sha256 ${_cs:-none}, want $VF_SHA), exe/gvproxy ($_ge)"
fi
_ow=
for p in $(ours); do _u=$(ps -o user= -p "$p" 2>/dev/null | tr -d ' '); [ -n "$_u" ] && [ "$_u" != "$ME" ] && _ow="$_ow $p:$_u"; done
OTHER_USER="$OTHER_USER$_ow"
# the locks are held by vfkit and gvproxy themselves (inherited from the guard), not only by the
# guards: a guard that is killed leaves them held
_lk=; _lok=yes
for vm in $VMS; do
  _p=$(pgrep -f "^$VMHOME/exe/vfkit .*$DISKS/$vm/disk.raw" | head -n 1)
  _h=$(lsof -nP -p "${_p:-0}" 2>/dev/null | grep -c "$DISKS/$vm/disk.raw.lock")
  _lk="$_lk $vm vfkit ${_p:-none}: $_h;"; [ "${_h:-0}" -ge 1 ] || _lok=no
done
_p=$(pgrep -f "^$VMHOME/exe/gvproxy " | head -n 1)
_h=$(lsof -nP -p "${_p:-0}" 2>/dev/null | grep -c "$VMHOME/net/gw-gvproxy.lock")
_lk="$_lk gvproxy ${_p:-none}: $_h"; [ "${_h:-0}" -ge 1 ] || _lok=no
if [ $_lok = yes ]; then row vmm.locks PASS "each vfkit holds its disk's lock, gvproxy its NAT's (lsof, open lock files):$_lk"
else row vmm.locks FAIL "a lock not held by the process itself (lsof, open lock files):$_lk"; fi
row host.users INFO "daemon, guards, vfkit, gvproxy: $(ours | wc -w | tr -d ' ') processes, as another user than $ME: ${_ow:-none}"
row status.cli INFO "$(svm status | tr '\n' ';')"
row up.time INFO "up took ${UP_SECS}s (disks provisioned before; both control channels answered)"

# --- the wires ----------------------------------------------------------------------------------
for vm in $VMS; do
  for w in $WIRES; do
    _s=
    for _i in $(seq 60); do
      _s=$(ex "$vm" "cat /run/sekivm/fwd-$w.state 2>&1" 10)
      case $_s in connected*) break ;; esac
      sleep 1
    done
    case $_s in connected*) _res=PASS ;; *) _res=FAIL ;; esac
    row "$vm.cable.$w" $_res "wire $w: $(echo "$_s" | head -n 1)"
  done
done
ST=$(status_json)
[ -n "$ST" ] || die "sekimore-vm status failed"
for w in $WIRES; do
  _l=$(echo "$ST" | json_get "[x for x in s['wires'] if x['name'] == '$w'][0]")
  _ok=$(echo "$ST" | json_get "all([x for x in s['wires'] if x['name'] == '$w'][0][k] for k in ('relay', 'gw', 'zone'))")
  _port=$(echo "$ST" | json_get "[x for x in s['wires'] if x['name'] == '$w'][0]['port']")
  if [ "$_ok" = True ]; then row "relay.$w.link" PASS "wire $w (vsock $_port): both VMs connected to its relay (vfkit dials the relay's socket)"
  else row "relay.$w.link" FAIL "wire $w: $_l"; fi
done
_mg=$(ex gw 'echo $(cat /sys/class/net/wire-a/mtu) $(cat /sys/class/net/wire-b/mtu)' 10)
_mz=$(ex zone 'echo $(cat /sys/class/net/wire-a/mtu) $(cat /sys/class/net/wire-b/mtu)' 10)
if [ "$_mg" = "$WIRE_MTU $WIRE_MTU" ] && [ "$_mz" = "$WIRE_MTU $WIRE_MTU" ]; then _res=PASS; else _res=FAIL; fi
row cable.mtu $_res "wire-a and wire-b MTU, want $WIRE_MTU: gw $_mg, zone $_mz"
for vm in $VMS; do
  _l=$(ex "$vm" 'cd /sys/class/net && for d in *; do if [ -e $d/device ]; then echo nic:$d; else echo $d; fi; done' 10 | tr '\n' ' ')
  if [ "$vm" = gw ]; then
    row gw.links INFO "$_l(the gw VM keeps its WAN NIC, on gvproxy)"
  else
    case " $_l" in *" nic:"*) _res=FAIL ;; *) _res=PASS ;; esac
    case " $_l " in *" wire-a "*) ;; *) _res=FAIL ;; esac
    case " $_l " in *" wire-b "*) ;; *) _res=FAIL ;; esac
    if [ $_res = PASS ]; then row zone.links PASS "no NIC, wire-a and wire-b present: $_l"; else row zone.links FAIL "$_l"; fi
  fi
  row "$vm.routes" INFO "$(ex "$vm" "ip -4 route | tr '\n' ';'" 10)"
done
# the gw VM's WAN through gvproxy: DHCP gave it gvproxy's address, and gvproxy's gateway answers
row gw.wan INFO "$(ex gw "ip -4 -o addr show | awk '{ print \$2, \$4 }' | tr '\n' ';'; ping -c 1 -W 2 192.168.127.1 >/dev/null 2>&1 && echo gateway-ok || echo gateway-no" 15)"
# gvproxy's own API on its gateway address: the guest gets no forwarder list (it needs the token)
_o=$(ex gw "timeout 5 bash -c 'exec 3<>/dev/tcp/192.168.127.1/80 && printf \"GET /services/forwarder/all HTTP/1.0\\r\\nHost: 192.168.127.1\\r\\n\\r\\n\" >&3 && head -n 1 <&3' 2>&1 || echo no-connect" 15 | tr -d '\r')
case $_o in
  *" 401"*|*" 403"*) row gvproxy.api PASS "gw -> http://192.168.127.1/services/forwarder/all: $_o" ;;
  *) row gvproxy.api FAIL "gw -> http://192.168.127.1/services/forwarder/all: ${_o:-no answer}" ;;
esac
# the host's loopback is not behind gvproxy's host address: a listener on this Mac's 127.0.0.1
LPORT=47811
if listen 127.0.0.1 $LPORT; then
  _o=$(tcp_from gw 192.168.127.254 $LPORT)
  case $_o in
    tcp-no) row gvproxy.host-loopback PASS "a listener on this Mac's 127.0.0.1:$LPORT answers here, not from gw at 192.168.127.254:$LPORT" ;;
    *) row gvproxy.host-loopback FAIL "gw reached this Mac's loopback at 192.168.127.254:$LPORT: $_o" ;;
  esac
else
  row gvproxy.host-loopback FAIL "not checked: no listener on 127.0.0.1:$LPORT"
fi
# vfkit and gvproxy (and the daemon, the guards) listen on no TCP port
_pids=$(ours | tr -s ' ' ',' | sed 's/,$//')
if [ -n "$_pids" ]; then
  _l=$(lsof -nP -a -iTCP -sTCP:LISTEN -p "$_pids" 2>/dev/null | tail -n +2 | awk '{ print $1, $2, $9 }' | tr '\n' ';')
  if [ -z "$_l" ]; then row host.tcp-listen PASS "no TCP listener in the daemon, guards, vfkit, gvproxy (lsof, pids $_pids)"
  else row host.tcp-listen FAIL "TCP listeners: $_l"; fi
else
  row host.tcp-listen FAIL "not checked: no processes found"
fi
for w in $WIRES; do
  for pair in "zone gw" "gw zone"; do
    set -- $pair
    _o=$(ex "$1" "ping -c 5 -W 2 $(vm_ip "$2" "$w")" 30); _c=$?
    _sum=$(echo "$_o" | grep -E 'packet loss|rtt' | tr '\n' ';')
    if [ "$_c" = 0 ]; then _res=PASS; else _res=FAIL; fi
    row "cable.ping.$1-$2.$w" $_res "exit $_c: $_sum"
  done
  ex gw 'pkill -x iperf3; sleep 0.2; iperf3 -s -D -I /run/sekivm-iperf3.pid' 15 >/dev/null
  sleep 0.5
  for t in "zone-gw:" "gw-zone:-R"; do
    _j=$(ex zone "iperf3 -c $(vm_ip gw "$w") -t 5 -J ${t#*:}" 30); _c=$?
    _mbps=$(echo "$_j" | json_get "round(s['end']['sum_received']['bits_per_second'] / 1e6)")
    if [ "$_c" = 0 ] && [ -n "$_mbps" ]; then row "cable.tcp.${t%%:*}.$w" PASS "$_mbps Mbit/s (iperf3, 1 stream, 5 s)"
    else row "cable.tcp.${t%%:*}.$w" FAIL "exit $_c: $(echo "$_j" | head -n 1)"; fi
  done
  ex gw 'kill $(cat /run/sekivm-iperf3.pid) 2>/dev/null' 10 >/dev/null
done

# --- the zone VM leaves only through the wires ---------------------------------------------------
# Each destination is checked from the gw VM first (it must be reachable there, through gvproxy),
# and each probe in the zone VM also connects to iperf3 on the gw VM's wire address: a probe that
# cannot connect anywhere proves nothing.
_if=$(route -n get default 2>/dev/null | awk '/interface:/ { print $2 }')
LAN_GW=$(route -n get default 2>/dev/null | awk '/gateway:/ { print $2 }')
HOST_IP=; [ -n "$_if" ] && HOST_IP=$(ipconfig getifaddr "$_if" 2>/dev/null)
PROBES="public:1.1.1.1:443"
HPORT=47812
if [ -z "$HOST_IP" ]; then
  row zone.deny.host-lan FAIL "not checked: no address on the default route's interface (${_if:-none})"
elif listen "$HOST_IP" $HPORT; then
  PROBES="$PROBES host-lan:$HOST_IP:$HPORT"
else
  row zone.deny.host-lan FAIL "not checked: no listener on this Mac's LAN address, port $HPORT"
fi
if [ -z "$LAN_GW" ]; then
  row zone.deny.lan-gateway FAIL "not checked: no default gateway"
else
  # the first port the gw VM reaches on the LAN gateway
  _gp=
  for p in 80 443 53; do [ "$(tcp_from gw "$LAN_GW" $p)" = tcp-ok ] && { _gp=$p; break; }; done
  if [ -n "$_gp" ]; then PROBES="$PROBES lan-gateway:$LAN_GW:$_gp"
  else row zone.deny.lan-gateway INFO "SKIP: the gw VM reaches no port of the LAN gateway (80, 443, 53), so the zone VM's denial would prove nothing"; fi
fi
ex gw 'pkill -x iperf3; sleep 0.2; iperf3 -s -D -I /run/sekivm-iperf3.pid' 15 >/dev/null
sleep 0.5
for pr in $PROBES; do
  _n=${pr%%:*}; _rest=${pr#*:}; _a=${_rest%%:*}; _p=${_rest#*:}
  _ctl=$(tcp_from gw "$_a" "$_p")
  if [ "$_ctl" != tcp-ok ]; then
    row "zone.deny.$_n" FAIL "not checked: the gw VM does not reach $_n tcp/$_p either ($_ctl)"
    continue
  fi
  for w in $WIRES; do
    _via=$(vm_ip gw "$w")
    _o=$(ex zone "ip route replace default via $_via dev wire-$w && echo route-added; timeout 4 bash -c 'exec 3<>/dev/tcp/$_via/5201' 2>/dev/null && echo probe-ok; ping -c 1 -W 2 $_a >/dev/null 2>&1 && echo ping-ok; timeout 4 bash -c 'exec 3<>/dev/tcp/$_a/$_p' 2>/dev/null && echo tcp-ok; ip route del default via $_via dev wire-$w; echo done" 20 | tr '\n' ' ')
    case $_o in
      *route-added*probe-ok*done*) case $_o in
          *ping-ok*|*tcp-ok*) row "zone.deny.$_n.$w" FAIL "$_n reached over wire $w ($_o)" ;;
          *) row "zone.deny.$_n.$w" PASS "gw reaches $_n tcp/$_p; the zone VM, with a default route into wire $w (its probe reaches gw:5201): no ping, no tcp/$_p" ;;
        esac ;;
      *) row "zone.deny.$_n.$w" FAIL "not checked (the probe must reach gw $_via:5201 first): $_o" ;;
    esac
  done
done
ex gw 'kill $(cat /run/sekivm-iperf3.pid) 2>/dev/null' 10 >/dev/null
for vm in $VMS; do
  _o=$(ex "$vm" "sekivm-cable vsockscan -cid 2 -from 1 -to $SCAN_TO -skip 1024,1026 2>&1" 420); _c=$?
  if [ "$_c" = 0 ]; then row "$vm.vsock.scan" PASS "host vsock ports 1-$SCAN_TO but the wires' 1024 and 1026: none accepts (vfkit exposes only the listed ports); $(echo "$_o" | head -n 1)"
  else row "$vm.vsock.scan" FAIL "exit $_c: $(echo "$_o" | head -n 1)"; fi
done
_bad=
for dir in . api run net log exe "$DISKS"; do
  case $dir in /*) _p=$dir ;; *) _p=$VMHOME/$dir ;; esac
  _m=$(stat -f '%Lp %Su' "$_p" 2>&1)
  [ "$_m" = "700 $ME" ] || _bad="$_bad $dir ($_m)"
done
# the disks and EFI variable stores are behind the 700 disks' folder: no other user opens them
for vm in $VMS; do
  for f in "$DISKS/$vm/disk.raw" "$DISKS/$vm/efi-vars"; do [ -f "$f" ] || _bad="$_bad $f (missing)"; done
done
_files=$(run_files)
_stray=$(for f in $_files; do echo "$f"; done | grep -Ev '^(gw|zone)(\.sock(_[0-9]+)?|-vfkit\.sock)$' | tr '\n' ' ')
_net=$(ls -A "$VMHOME/net" 2>/dev/null | grep -Ev '^(gw-wan\.sock|gw-gvproxy\.(json|token|lock)|vfkit-[0-9a-f]+-[0-9a-f]+\.sock)$' | tr '\n' ' ')
if [ -z "$_bad" ] && [ -z "$_stray" ] && [ -z "$_net" ]; then
  row host.run-dir PASS "the home, api/, run/, net/, log/, exe/ and the disks' folder are mode 700, owned by this user; so no other user opens a disk or EFI variable store; run/ holds only $_files"
else
  row host.run-dir FAIL "not 700 or not ours:${_bad:- none}; not ours in run/: ${_stray:-none}; in net/: ${_net:-none}"
fi
ST=$(status_json)
[ -n "$ST" ] || die "sekimore-vm status failed"
_bf=$(echo "$ST" | json_get "sum(w['bad'][0] + w['bad'][1] for w in s['wires'])")
if [ "$_bf" = 0 ]; then _res=PASS; else _res=FAIL; fi
row relay.bad-frames $_res "malformed frames on both wires: ${_bf:-?}"
row relay.counters INFO "$(echo "$ST" | json_get "'; '.join('wire %s: gw>zone %d zone>gw %d frames, dropped %d %d' % (w['name'], w['frames'][0], w['frames'][1], w['dropped'][0], w['dropped'][1]) for w in s['wires'])")"

# --- a console written without end --------------------------------------------------------------
console_rows

# --- down.clean: nothing left after down, disks kept, a second up works -------------------------
# the daemon by its pid too: its path may be spelled differently from $SVM
BEFORE=$( { ours; status_json | json_get "s['daemon']['pid']"; } | tr ' ' '\n' | grep . | sort -un | tr '\n' ' ')
_nb=$(echo $BEFORE | wc -w | tr -d ' ')
_dp=$(status_json | json_get "s['daemon']['pid']"); _vz=$(vz_pids "$DISKS")
# shellcheck disable=SC2086 # the pids
{ _r=$(svm down); _c=$?; _now=$(left_now "$_dp" $BEFORE $_vz); }
down_left_row "$_now" "$_vz"
# shellcheck disable=SC2086 # the pids
_left=$(wait_gone 30 $BEFORE)
_files=$(run_files)
_api=no; [ -e "$VMHOME/api/api.sock" ] && _api=yes
_nets=$(ls -A "$VMHOME/net" 2>/dev/null | grep '\.sock$' | tr '\n' ' ')
_kept=yes; for vm in $VMS; do [ -f "$DISKS/$vm/disk.raw" ] || _kept=no; done
_detail="down exit $_c; $_nb processes before (daemon, guards, vfkit, gvproxy), left: ${_left:-none}; run/: ${_files:-empty}; net/ sockets: ${_nets:-none}; api socket left: $_api; disks kept: $_kept"
# the daemon, two vfkit, gvproxy and their guards at least: fewer means the process match is broken
_clean=no
[ "$_nb" -ge 7 ] && [ "$_c" = 0 ] && [ -z "$_left" ] && [ -z "$_files" ] && [ -z "$_nets" ] && [ $_api = no ] && [ $_kept = yes ] && _clean=yes
_r2=$(svm up); _c2=$?
_again=$(status_json | json_get "len([v for v in s['vms'] if v['state'] == 'running' and v['ctl']]) == 2")
if [ $_clean = yes ] && [ "$_c2" = 0 ] && [ "$_again" = True ]; then
  row down.clean PASS "$_detail; second up: both running, ctl ok"
else
  row down.clean FAIL "$_detail; second up: exit $_c2 $_r2"
fi

# --- daemon.crash: SIGKILL to the daemon alone takes vfkit and gvproxy with it; up rebuilds ------
DPID=$(status_json | json_get "s['daemon']['pid']")
if [ -n "$DPID" ]; then
  KIDS=$(ours | tr ' ' '\n' | grep . | grep -vx "$DPID" | tr '\n' ' ')
  _nk=$(echo $KIDS | wc -w | tr -d ' ')
  kill -9 "$DPID"
  # shellcheck disable=SC2086 # the pids
  _left=$(wait_gone 30 $KIDS)
  _r3=$(svm up); _c3=$?
  _back=$(status_json | json_get "len([v for v in s['vms'] if v['state'] == 'running' and v['ctl']]) == 2")
  _d="SIGKILL to the daemon only (pid $DPID); $_nk processes (guards, vfkit, gvproxy) gone: $([ -z "$_left" ] && echo yes || echo "no, left $_left"); next up: $([ "$_back" = True ] && echo 'both running, ctl ok' || echo "exit $_c3 $_r3")"
  if [ -z "$_left" ] && [ "$_nk" -ge 6 ] && [ "$_back" = True ]; then row daemon.crash PASS "$_d"; else row daemon.crash FAIL "$_d"; fi
else
  row daemon.crash FAIL "no daemon in status after the second up"
fi

# --- disk.lock: SIGKILL to the daemon and up at once: the old vfkit is still ending (its guard
# gives it 8 s), and the new one must wait for it, never two on one disk ---------------------------
DPID=$(status_json | json_get "s['daemon']['pid']")
if [ -n "$DPID" ]; then
  OLD=$(ours | tr ' ' '\n' | grep . | grep -vx "$DPID" | tr '\n' ' ')
  : > "$R/vfkit-count"; rm -f "$R/.stop"
  # count each disk's vfkit (the command line starts with the copy; the guards' do not)
  ( while [ ! -e "$R/.stop" ]; do
      for vm in $VMS; do echo "$vm $(pgrep -f "^$VMHOME/exe/vfkit .*$DISKS/$vm/disk.raw" | wc -l | tr -d ' ')"; done >> "$R/vfkit-count"
      sleep 0.1
    done ) &
  _sampler=$!
  sleep 0.5
  kill -9 "$DPID"
  # the race is there only while the old vfkit still runs
  _alive=$(pgrep -f "^$VMHOME/exe/vfkit " | wc -l | tr -d ' ')
  t0=$(date +%s)
  _r4=$(svm up); _c4=$?
  _t4=$(( $(date +%s) - t0 ))
  touch "$R/.stop"; wait "$_sampler" 2>/dev/null
  _max=$(awk '$2 > m { m = $2 } END { print m + 0 }' "$R/vfkit-count")
  _n=$(wc -l < "$R/vfkit-count" | tr -d ' ')
  _back=$(status_json | json_get "len([v for v in s['vms'] if v['state'] == 'running' and v['ctl']]) == 2")
  # shellcheck disable=SC2086 # the pids
  _left=$(wait_gone 1 $OLD)
  _fs=
  for vm in $VMS; do
    _fs="$_fs $vm: $(ex "$vm" "findmnt -no OPTIONS / | cut -d, -f1; dmesg | grep -ciE 'EXT4-fs (error|warning)|I/O error'; touch /var/tmp/sekivm-lock && sync && echo write-ok" 20 | tr '\n' ' ')"
  done
  _ok=yes
  [ "$_alive" -ge 1 ] && [ "$_max" -le 1 ] && [ "$_n" -ge 4 ] && [ "$_c4" = 0 ] && [ "$_back" = True ] && [ -z "$_left" ] || _ok=no
  for vm in $VMS; do case $_fs in *"$vm: rw 0 write-ok"*) ;; *) _ok=no ;; esac; done
  _d="SIGKILL to the daemon (pid $DPID), up at once (old vfkit still running then: $_alive): exit $_c4 in ${_t4}s; most vfkit on one disk at any of $_n samples: $_max; old processes left: ${_left:-none}; both running: $_back; root fs, disk errors in dmesg, a write:$_fs"
  if [ $_ok = yes ]; then row disk.lock PASS "$_d"; else row disk.lock FAIL "$_d; up: $_r4"; fi
else
  row disk.lock FAIL "no daemon in status"
fi

# --- vms.*: named zone VMs are recorded, listed and deleted; the running ones are not touched ----
vms_rows() {
  svm destroy accept-a --yes >/dev/null # left by a run that stopped half-way
  _l=$("$SVM" ls --json 2>&1); _c=$?
  _first=$(echo "$_l" | json_get "'%s %s %s' % (s['vms'][0]['name'], s['vms'][0]['default'], s['vms'][0]['state'])")
  if [ "$_c" = 0 ] && [ "$_first" = "zone True running" ]; then row vms.ls PASS "ls: $_first"; else row vms.ls FAIL "ls exit $_c: ${_first:-$_l}"; fi
  _r1=$(svm create accept-a --memory 4G --cpus 1); _c1=$?
  _seen=$("$SVM" ls --json 2>/dev/null | json_get "[(v['state'], v.get('memory_mib'), v.get('cpus'), v['disk_made']) for v in s['vms'] if v['name'] == 'accept-a']")
  _r2=$(svm create accept-a); _c2=$?
  _r3=$(svm create gw); _c3=$?
  _r4=$(svm create Bad_Name); _c4=$?
  _d="create: exit $_c1 $_r1; listed: $_seen; again: exit $_c2 $_r2; gw: exit $_c3; Bad_Name: exit $_c4"
  if [ "$_c1" = 0 ] && [ "$_seen" = "[('stopped', 4096, 1, False)]" ] && [ "$_c2" = 1 ] && [ "$_c3" = 1 ] && [ "$_c4" = 1 ]; then
    row vms.create PASS "$_d"; else row vms.create FAIL "$_d"; fi
  _r1=$(svm destroy accept-a < /dev/null); _c1=$?
  _r2=$(svm destroy accept-a --yes); _c2=$?
  _gone=$("$SVM" ls --json 2>/dev/null | json_get "'accept-a' not in [v['name'] for v in s['vms']]")
  _r3=$(svm destroy accept-a --yes); _c3=$?
  _r4=$(svm destroy zone --yes); _c4=$?
  _d="without a terminal: exit $_c1; --yes: exit $_c2 $_r2; gone from ls: $_gone; again: exit $_c3 $_r3; zone: exit $_c4 $_r4"
  if [ "$_c1" = 1 ] && [ "$_c2" = 0 ] && [ "$_gone" = True ] && [ "$_c3" = 1 ] && [ "$_c4" = 1 ]; then
    row vms.destroy PASS "$_d"; else row vms.destroy FAIL "$_d"; fi
  _st=$(status_json | json_get "'%d %d' % (len([v for v in s['vms'] if v['state'] == 'running' and v['ctl']]), len([w for w in s['wires'] if w['relay'] and w['gw'] and w['zone']]))")
  _kept=no; [ -f "$DISKS/zone/disk.raw" ] && _kept=yes
  if [ "$_st" = "2 2" ] && [ $_kept = yes ]; then row vms.default-kept PASS "both VMs running with ctl, both wires linked, the zone disk kept"
  else row vms.default-kept FAIL "running with ctl, wires linked: ${_st:-?}; zone disk kept: $_kept"; fi
}
vms_rows

_r=$(svm down) || row down FAIL "$_r"
# derived: admin.elevated passed (not root) and every process checked (each VM's vfkit, and all
# of the daemon's) ran as this user
if grep -q '^admin.elevated PASS' "$ROWS" && [ -z "$OTHER_USER" ]; then
  row admin.none PASS "admin.elevated passed, and the daemon, guards, vfkit (both VMs) and gvproxy ran as $ME, never as root"
else
  row admin.none FAIL "admin.elevated: $(grep '^admin.elevated' "$ROWS" | cut -d' ' -f2); as another user:${OTHER_USER:- none}"
fi
finish 0
