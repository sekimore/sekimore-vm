#!/bin/bash
# sekimore-vm spike (Issues #3, #7): a sekimore-gw gateway VM and three DinD app VMs under vz
# (vfkit), wired by socketpair cables; Remote-SSH to the dev container over vsock; git clone and
# docker compose in dev; throughput per hop. See README.md.
#
#   ./run.sh         run the spike, write results/<timestamp>/summary.md (next to this script)
#   SHARE=1 ./run.sh also mount app-a's work folder over NFS as this user (Issue #4, share.sh)
#   SYNC=1 ./run.sh  instead sync app-a's work folder with a folder on the Mac (Issue #14, sync.sh)
#   NAMES=1 ./run.sh also open the VMs' services from the Mac by name (Issue #5, names.sh)
#   GITSYNC=1 ./run.sh  instead: git in a folder synced between the sandbox VM (app-a) and the trusted
#                    VM (app-b) through the Mac, .git synced plain and git-aware, and the shared-folder
#                    candidates (Issue #25, gitsync.sh)
#   HUMAN=1 ./run.sh also build the human VM's environment from the agent's reviewed definition (Issue #9, human.sh)
#   WAN=vznat ./run.sh  the gw VM's WAN through vz NAT instead of gvproxy (Issue #12)
#   MEM=1 ./run.sh   also measure what macOS gets back from idle app VMs: balloon, drop_caches,
#                    less memory + zram (Issue #8, mem.sh)
#   ONEVM=1 ./run.sh instead of the app VMs: both zones as two unprivileged containers in one zone
#                    VM, and a solo VM with one container as the baseline (Issue #29, onevm.sh)
#   SUSPEND=1 ./run.sh  one zone VM with the folder sync, suspended to a file and resumed twice
#                    (Issue #26, suspend.sh); alone, not with the modes above
#   IMAGE=1 ./run.sh instead boot the tuned image, assembled once and cached: boot-to-ready, the
#                    guest agent, idle memory, then a second boot from the cache (Issue #24, image.sh)
#   DISK=1 ./run.sh  ONEVM=1's zone VM alone: TRIM back to the Mac, online grow, log caps, a zone
#                    filled to its quota (Issue #34, disk.sh); alone, not with the modes above
#   WIRE=1 ./run.sh  ONEVM=1's zone VM alone and a gw VM with spare NICs: spoofing on a wire, the
#                    gateway's Web UI from sandbox, a spare adopted, a gw VM restart (Issue #43,
#                    wire.sh); alone
#   CABLE=vsock ./run.sh  WIRE=1 with the wires over vsock and a relay per wire on the Mac instead of
#                    socketpair NICs, measured against them (Issues #43, #59, cable.sh)
#   ./run.sh clean   unmount, stop the VMs and delete the work dir (results/ stays)
#
# macOS bash 3.2. Only vfkit is installed (brew); gvproxy, when not found, is downloaded into
# $SPIKE_WORK/bin; everything else but results/ stays under $SPIKE_WORK too.
set -o pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
W=${SPIKE_WORK:-$HOME/sekimore-vm-spike}
# each run's results, in the checkout (ignored by git); the work dir keeps images, disks, state
RESULTS=${SPIKE_RESULTS:-$HERE/results}
GW_IMAGE=${GW_IMAGE:-ghcr.io/amakata/sekimore-gw:0.3.2-beta.15}
IMAGE_URL=${IMAGE_URL:-https://cloud.debian.org/images/cloud/trixie/latest}
IMAGE_TAR=debian-13-genericcloud-arm64.tar.xz
DISK_GB=${DISK_GB:-20}
BOOT_TIMEOUT=${BOOT_TIMEOUT:-300}
# above the guest scripts' own worst cases (sum of their timeouts: gw ~2700s, app ~3700s)
GW_TIMEOUT=${GW_TIMEOUT:-3000}
APP_TIMEOUT=${APP_TIMEOUT:-4200}
# CABLE=vsock (Issues #43, #59): WIRE=1 with the wires over vsock (cable.sh); the default is
# socketpair NICs
CABLE=${CABLE:-socketpair}
case $CABLE in
  socketpair) ;;
  vsock) WIRE=1 ;;
  *) echo "run.sh: CABLE must be socketpair or vsock: $CABLE" >&2; exit 1 ;;
esac
export CABLE
# DISK=1 (Issue #34) runs alone; it uses ONEVM=1's zone VM (not its checks), without the solo VM
DISK=${DISK:-0}
if [ "$DISK" = 1 ]; then
  for _m in SHARE SYNC NAMES MEM HUMAN ONEVM SUSPEND GITSYNC IMAGE WIRE; do
    eval "_v=\${$_m:-0}"
    [ "$_v" = 1 ] && { echo "run.sh: DISK=1 runs alone (not with $_m=1)" >&2; exit 1; }
  done
  [ -z "${SPIKE_WIRES:-}" ] || { echo "run.sh: DISK=1 uses wires a and b: unset SPIKE_WIRES" >&2; exit 1; }
  ONEVM=1
fi
export DISK
# WIRE=1 (Issue #43) runs alone; it uses ONEVM=1's zone VM (not its checks), without the solo VM
WIRE=${WIRE:-0}
if [ "$WIRE" = 1 ]; then
  for _m in SHARE SYNC NAMES MEM HUMAN ONEVM SUSPEND GITSYNC IMAGE DISK; do
    eval "_v=\${$_m:-0}"
    [ "$_v" = 1 ] && { echo "run.sh: WIRE=1 runs alone (not with $_m=1)" >&2; exit 1; }
  done
  ONEVM=1
fi
export WIRE
# SUSPEND=1 (Issue #26) runs alone; it uses SYNC=1's guest setup (not its checks) on one wire
SUSPEND=${SUSPEND:-0}
if [ "$SUSPEND" = 1 ]; then
  for _m in SHARE SYNC NAMES MEM HUMAN ONEVM GITSYNC IMAGE DISK WIRE; do
    eval "_v=\${$_m:-0}"
    [ "$_v" = 1 ] && { echo "run.sh: SUSPEND=1 runs alone (not with $_m=1)" >&2; exit 1; }
  done
  SYNC=1
  SPIKE_WIRES=a
  # a small repository in the work folder: the clone is not what this mode measures
  SYNC_REPO_URL=${SYNC_REPO_URL:-https://github.com/octocat/Hello-World.git}
  export SPIKE_WIRES SYNC_REPO_URL
fi
# SHARE=1 adds share/share-setup.sh's own worst case (~6400s) to app-a's
[ "${SHARE:-0}" = 1 ] && APP_TIMEOUT=${APP_TIMEOUT_SHARE:-10800}
# SYNC=1 adds sync/sync-setup.sh's own worst case (~1900s)
[ "${SYNC:-0}" = 1 ] && APP_TIMEOUT=${APP_TIMEOUT_SYNC:-6400}
# GITSYNC=1 adds gitsync-setup.sh's own worst case (apt, the fixture: ~2400s)
[ "${GITSYNC:-0}" = 1 ] && APP_TIMEOUT=${APP_TIMEOUT_GITSYNC:-6800}
# ONEVM=1: the zone VM's Incus setup, image build and checks (guest/onevm/zone-setup.sh)
[ "${ONEVM:-0}" = 1 ] && APP_TIMEOUT=${APP_TIMEOUT_ONEVM:-5400}
# NAMES=1 adds names/names-setup.sh's own worst case (~700s)
[ "${NAMES:-0}" = 1 ] && APP_TIMEOUT=$((APP_TIMEOUT + 900))
LISTEN_PORT=18080
# a large file on an allowed domain for the throughput rows (~38 MB; changes only at point releases)
NET_URL=${NET_URL:-https://deb.debian.org/debian/dists/trixie/main/Contents-all.gz}
export GW_CPUS=${GW_CPUS:-2} GW_MEM=${GW_MEM:-2048} APP_CPUS=${APP_CPUS:-2} APP_MEM=${APP_MEM:-3072}
MARK=.sekimore-vm-spike
PY=${PYTHON:-python3}
KIT=$HERE/kit.py
export SHARE=${SHARE:-0} SYNC=${SYNC:-0} NAMES=${NAMES:-0} MEM=${MEM:-0} HUMAN=${HUMAN:-0} GITSYNC=${GITSYNC:-0} ONEVM=${ONEVM:-0} SUSPEND IMAGE=${IMAGE:-0}
# ONEVM=1: the zone VM's and the solo VM's memory (MiB, also read by kit.py)
export ZONE_MEM=${ZONE_MEM:-4096} SOLO_MEM=${SOLO_MEM:-4096}
# MEM=1: app-c's memory (less memory + zram), also read by kit.py
export MEM_SMALL_MEM=${MEM_SMALL_MEM:-1536}
# The gw VM's WAN (Issue #12): gvproxy, a user-space NAT whose flows leave from a process on the
# Mac and so follow the Mac's routes (a VPN's too), or vznat, vz's built-in NAT.
WAN=${WAN:-gvproxy}
# gvisor-tap-vsock release; gvproxy-darwin is a universal binary. sha256 from the release's sha256sums.
GVPROXY_VERSION=v0.9.1
GVPROXY_SHA256=${GVPROXY_SHA256:-25d14c07b1aa04a99ceca014be7fb723be045a8884320b59e5b14dbe58e1eff3}
GVPROXY_URL=https://github.com/containers/gvisor-tap-vsock/releases/download/$GVPROXY_VERSION/gvproxy-darwin
MAC_LO_PORT=18081
# shellcheck source=share.sh
. "$HERE/share.sh"
# shellcheck source=sync.sh
. "$HERE/sync.sh"
# shellcheck source=gitsync.sh
. "$HERE/gitsync.sh"
# shellcheck source=gitshare.sh
[ -f "$HERE/gitshare.sh" ] && . "$HERE/gitshare.sh"
# shellcheck source=names.sh
. "$HERE/names.sh"
# shellcheck source=mem.sh
. "$HERE/mem.sh"
# shellcheck source=human.sh
. "$HERE/human.sh"
# shellcheck source=image.sh
. "$HERE/image.sh"
# shellcheck source=onevm.sh
. "$HERE/onevm.sh"
# shellcheck source=suspend.sh
. "$HERE/suspend.sh"
# shellcheck source=disk.sh
. "$HERE/disk.sh"
# shellcheck source=wire.sh
. "$HERE/wire.sh"
# shellcheck source=cable.sh
. "$HERE/cable.sh"
# the topology from kit.py: VMS "gw app-a app-b ...", WIRES "a:1 b:2 ..." (wire:N), APPS without gw
VMS=$("$PY" "$KIT" vms 2>/dev/null) || VMS="gw app-a app-b app-c"
WIRES=$("$PY" "$KIT" wires 2>/dev/null) || WIRES="a:1 b:2 c:3"
APPS=${VMS#gw }

die() { echo "run.sh: $*" >&2; exit 1; }
note() { echo "== $*"; }

# hres <step> <PASS|FAIL|INFO> <detail...>: a host-side row of the summary
hres() {
  _s=$1; _r=$2; shift 2
  echo "$_s $_r $*" >> "$R/host-results.txt"
  printf '%-5s %-28s %s\n' "$_r" "$_s" "$*"
}

alive() { [ -n "$1" ] && kill -0 "$1" 2>/dev/null; }
pid_of() { [ -f "$W/run/$1.pid" ] && cat "$W/run/$1.pid"; }
# is_ours <pid> <pattern>: the pid is alive and its command line matches (guards against reuse)
is_ours() { alive "$1" && ps -o command= -p "$1" 2>/dev/null | grep -q "$2"; }

stop_vms() {
  [ -d "$W/run" ] || return 0
  for l in listener listener-lo; do
    lsp=$(pid_of $l)
    if is_ours "$lsp" "kit.py listen"; then kill -TERM "$lsp" 2>/dev/null; fi
  done
  lp=$(pid_of launcher)
  if is_ours "$lp" kit.py; then
    kill -TERM "$lp" 2>/dev/null
    i=0; while alive "$lp" && [ $i -lt 40 ]; do sleep 1; i=$((i + 1)); done
  fi
  # every VM name of every mode: a run of another mode may have left its VMs
  for vm in gw app-a app-b app-c zone solo; do
    p=$(pid_of "$vm")
    if is_ours "$p" vfkit; then
      kill -TERM "$p" 2>/dev/null; sleep 5
      if alive "$p"; then kill -KILL "$p" 2>/dev/null; fi
    fi
  done
  # gvproxy after the vfkits (the gw VM's WAN). A Ctrl-C in the terminal reaches it directly.
  # No pid file (stopped between its start and the pid file): find it by its config's path.
  p=$(pid_of gvproxy)
  [ -n "$p" ] || p=$(pgrep -f -- "-config $W/run/gvproxy.json" | head -n 1)
  if is_ours "$p" gvproxy; then
    kill -TERM "$p" 2>/dev/null
    i=0; while alive "$p" && [ $i -lt 10 ]; do sleep 1; i=$((i + 1)); done
    if alive "$p"; then kill -KILL "$p" 2>/dev/null; fi
  fi
  # CABLE=vsock: the relays, after the vfkits
  cable_stop
  rm -f "$W/run/launcher.pid"
}

clean() {
  share_cleanup
  suspend_cleanup
  disk_cleanup
  sync_cleanup
  gitsync_cleanup
  names_cleanup
  mem_cleanup
  stop_vms
  if [ -d "$W" ]; then
    [ -f "$W/$MARK" ] || die "$W has no $MARK file; not deleting it"
    ! share_mounted || die "something under $W is still mounted (mount | grep '$W'); not deleting it"
    sync_wipe   # the vm-to-host folder is read-only
    gitsync_wipe
    rm -rf "$W"
    echo "removed $W"
  fi
}

case "${1:-}" in
  "") ;;
  clean) clean; exit 0 ;;
  *) echo "usage: $0 [clean]" >&2; exit 2 ;;
esac

[ "$WIRE" = 1 ] && wire_prereq
[ "$ONEVM" = 1 ] && [ "$DISK" != 1 ] && [ "$WIRE" != 1 ] && onevm_prereq
case $W in
  /*) ;;
  *) die "SPIKE_WORK must be an absolute path: $W" ;;
esac
case $RESULTS in
  /*) ;;
  *) die "SPIKE_RESULTS must be an absolute path: $RESULTS" ;;
esac
case $WAN in
  gvproxy) WAN_WHAT="gvproxy (user-space NAT)" ;;
  vznat) WAN_WHAT="vz NAT" ;;
  *) die "WAN must be gvproxy or vznat: $WAN" ;;
esac
case $W in
  *,*) die "SPIKE_WORK must not contain a comma (vfkit splits its options on commas): $W" ;;
esac
if [ -d "$W" ] && [ ! -f "$W/$MARK" ] && [ -n "$(ls -A "$W" 2>/dev/null)" ]; then
  die "$W exists and is not a spike work dir; set SPIKE_WORK"
fi
if ! mkdir -p "$W" || ! touch "$W/$MARK"; then die "cannot create $W"; fi
if is_ours "$(pid_of launcher)" kit.py; then die "a run is already going on; ./run.sh clean stops it"; fi

TS=$(date +%Y%m%d-%H%M%S)
R=$RESULTS/$TS
mkdir -p "$R" || die "cannot create $R"
# tee ignores Ctrl-C so that finish() can still print and write the summary
exec > >(trap '' INT; exec tee -a "$R/run.log") 2>&1
T0=$(date +%s)
elapsed() { echo $(( $(date +%s) - T0 )); }

# ---- results ---------------------------------------------------------------------------------

collect() {
  for vm in $VMS; do
    [ -f "$W/vm/$vm/serial.log" ] && cp "$W/vm/$vm/serial.log" "$R/serial-$vm.log"
    [ -f "$W/run/$vm.vfkit.log" ] && cp "$W/run/$vm.vfkit.log" "$R/vfkit-$vm.log"
    [ -f "$W/run/$vm.cmd" ] && cp "$W/run/$vm.cmd" "$R/vfkit-$vm.cmd"
  done
  [ -f "$W/run/launcher.log" ] && cp "$W/run/launcher.log" "$R/launcher.log"
  for f in gvproxy.log gvproxy.out gvproxy.json gvproxy-1.log gvproxy-1.out; do
    [ -f "$W/run/$f" ] && cp "$W/run/$f" "$R/$f"
  done
  for f in "$W"/run/relay-*.log "$W"/run/relay-*.json "$W/bin/cable-build.log"; do
    [ -f "$f" ] && cp "$f" "$R/"
  done
  return 0
}

# rows: "step STATUS detail" lines -> markdown rows ("|" in a detail would break the table)
rows() {
  awk '{ st = $1; r = $2; $1 = ""; $2 = ""; d = substr($0, 3); gsub(/\|/, "/", d);
         printf "| %s | %s | %s |\n", st, r, d }'
}

# guest_rows <vm>: its "SPIKE RESULT" lines, once each, in order. Prefer the guest's own
# /var/log/spike.log (fetched over ssh): on the serial console lines can interleave.
guest_rows() {
  [ "$IMAGE" = 1 ] && return 0   # image.sh turned them into rows per boot
  f=$R/spike-$1.log
  [ -s "$f" ] || f=$W/vm/$1/serial.log
  [ -f "$f" ] || return 0
  tr -d '\r' < "$f" | grep -a 'SPIKE RESULT ' | sed 's/.*SPIKE RESULT //' | awk '!seen[$0]++' | rows
}

# fetch_spike_logs: each VM's /var/log/spike.log into $R (skipped once fetched, or without ssh config)
fetch_spike_logs() {
  [ -f "$W/ssh/config" ] || return 0
  [ "$IMAGE" = 1 ] && return 0
  for vm in $VMS; do
    [ -s "$R/spike-$vm.log" ] && continue
    ssh -F "$W/ssh/config" -o BatchMode=yes "spike-$vm" "sudo cat /var/log/spike.log" > "$R/spike-$vm.log" 2>/dev/null \
      || rm -f "$R/spike-$vm.log"
  done
  # ONEVM=1: a container that did not start: Incus's log of it and its seccomp profile
  [ "$ONEVM" = 1 ] || return 0
  for vm in $APPS; do
    ssh -F "$W/ssh/config" -o BatchMode=yes "spike-$vm" "sudo sh -c 'cat /var/log/spike-start-*.log'" > "$R/spike-start-$vm.log" 2>/dev/null
    [ -s "$R/spike-start-$vm.log" ] || rm -f "$R/spike-start-$vm.log"
  done
}

# mask: summary.md goes into a public issue. Under gvproxy the Mac's listener address is that of
# its default route (a LAN's or a VPN's): <mac-addr>. The home directory: ~.
mask() {
  _a=; [ "$WAN" = gvproxy ] && _a=${MAC_ADDR:-}
  awk -v a="$_a" -v h="$HOME" '
    function sub_all(s, x, y,   i, o) {
      o = ""
      while (x != "" && (i = index(s, x)) > 0) { o = o substr(s, 1, i - 1) y; s = substr(s, i + length(x)) }
      return o s
    }
    { print sub_all(sub_all($0, h "/", "~/"), a, "<mac-addr>") }'
}

summary() {
  collect
  fetch_spike_logs
  {
    if [ "$DISK" = 1 ]; then echo "# sekimore-vm spike: disk growth in a zone VM (Issue #34)"
    elif [ "$WIRE" = 1 ] && [ "$CABLE" = vsock ]; then echo "# sekimore-vm spike: the wires over vsock and a relay, attacks on a wire (Issues #43, #59)"
    elif [ "$WIRE" = 1 ]; then echo "# sekimore-vm spike: attacks on a wire, wires for new projects (Issue #43)"
    elif [ "$SUSPEND" = 1 ]; then echo "# sekimore-vm spike: suspend and resume a zone VM (Issues #3, #7, #26)"
    elif [ "$SHARE" = 1 ]; then echo "# sekimore-vm spike: vz wiring and the work folder share (Issues #3, #7, #4)"
    elif [ "$SYNC" = 1 ]; then echo "# sekimore-vm spike: vz wiring and the work folder sync (Issues #3, #7, #14)"
    elif [ "$MEM" = 1 ]; then echo "# sekimore-vm spike: vz wiring and giving idle VM memory back (Issues #3, #7, #8)"
    elif [ "$HUMAN" = 1 ]; then echo "# sekimore-vm spike: vz wiring and the human VM's environment (Issues #3, #7, #9)"
    elif [ "$IMAGE" = 1 ]; then echo "# sekimore-vm spike: the tuned VM image, assembled once and cached (Issue #24)"
    elif [ "$GITSYNC" = 1 ]; then echo "# sekimore-vm spike: vz wiring and git over the work folder sync (Issues #3, #7, #25)"
    elif [ "$ONEVM" = 1 ]; then echo "# sekimore-vm spike: both zones as two unprivileged containers in one VM (Issue #29)"
    else echo "# sekimore-vm spike: vz wiring (Issues #3, #7)"; fi
    echo
    echo "- run: $TS ($(elapsed)s)"
    echo "- host: $(sysctl -n machdep.cpu.brand_string 2>/dev/null), $(( $(sysctl -n hw.memsize 2>/dev/null || echo 0) / 1073741824 )) GiB, macOS $(sw_vers -productVersion 2>/dev/null)"
    echo "- gateway image: $GW_IMAGE"
    echo "- gw VM WAN: ${WAN_DESC:-$WAN_WHAT}"
    if [ "$IMAGE" = 1 ]; then
      echo "- VM image: tuned, $("$PY" "$HERE/image.py" key --lock "$IMAGE_LOCK" 2>/dev/null) from $(basename "$IMAGE_LOCK") (Debian snapshot $("$PY" -c 'import json,sys; print(json.load(open(sys.argv[1]))["snapshot"])' "$IMAGE_LOCK" 2>/dev/null)), based on Debian"
    else
      echo "- VM image: $(cat "$W/image/image.txt" 2>/dev/null)"
    fi
    [ "$NAMES" = 1 ] && echo "- NAMES=1 (Issue #5): services in the app VMs by name, proxy on 127.0.0.1"
    echo
    echo "| step | result | detail |"
    echo "|---|---|---|"
    [ -f "$R/host-results.txt" ] && rows < "$R/host-results.txt"
    for vm in $VMS; do guest_rows "$vm"; done
  } | mask > "$R/summary.md"
  P=$(grep -c '^| [^|]* | PASS |' "$R/summary.md")
  F=$(grep -c '^| [^|]* | FAIL |' "$R/summary.md")
  I=$(grep -c '^| [^|]* | INFO |' "$R/summary.md")
  printf '\n**%s PASS, %s FAIL, %s INFO**\n' "$P" "$F" "$I" >> "$R/summary.md"
}

# wait_serial <vm> <ok pattern> <fail pattern> <timeout>: 0 found, 1 failed/timeout, 2 VM gone
wait_serial() {
  f=$W/vm/$1/serial.log
  end=$(( $(date +%s) + $4 ))
  while [ "$(date +%s)" -lt "$end" ]; do
    if [ -f "$f" ]; then
      grep -aq "$2" "$f" && return 0
      grep -aq "$3" "$f" && return 1
    fi
    p=$(pid_of "$1")
    if [ -n "$p" ] && ! alive "$p"; then return 2; fi
    if ! alive "$(pid_of launcher)"; then return 2; fi
    sleep 2
  done
  return 1
}
serial_value() { tr -d '\r' < "$W/vm/$1/serial.log" | grep -a "SPIKE $2=" | tail -1 | sed "s/.*SPIKE $2=//"; }
tail_serial() { echo "-- last lines of $1's serial log:"; tail -n 15 "$W/vm/$1/serial.log" 2>/dev/null | tr -d '\r'; tail -n 5 "$W/run/$1.vfkit.log" 2>/dev/null; }

# footprint_of <pid>: macOS's physical footprint (Activity Monitor's Memory column), as the
# tool prints it. Tries footprint (several argument forms), vmmap, then top's MEM column; when
# all fail, the first error line.
footprint_of() {
  _f=; _err=
  if command -v footprint >/dev/null 2>&1; then
    for _a in --pid -p ""; do
      # shellcheck disable=SC2086 # an empty $_a is no argument
      _o=$(footprint $_a "$1" 2>&1)
      _f=$(echo "$_o" | grep -io 'footprint: *[0-9.]* *[KMGT]i*B' | head -n 1)
      [ -n "$_f" ] && break
      [ -n "$_err" ] || _err="footprint: $(echo "$_o" | head -n 1)"
    done
  fi
  if [ -z "$_f" ] && command -v vmmap >/dev/null 2>&1; then
    _o=$(vmmap --summary "$1" 2>&1)
    _f=$(echo "$_o" | grep -i '^Physical footprint:' | head -n 1 | tr -s ' ')
    [ -n "$_f" ] || [ -n "$_err" ] || _err="vmmap: $(echo "$_o" | head -n 1)"
  fi
  if [ -z "$_f" ] && command -v top >/dev/null 2>&1; then
    _o=$(top -l 1 -pid "$1" -stats mem 2>/dev/null | awk 'NF { l = $0 } END { print l }' | tr -d ' ')
    case $_o in [0-9]*[KMGB]*) _f="top MEM $_o" ;; esac
  fi
  echo "${_f:-physical footprint n/a (${_err:-no footprint, vmmap or top})}" | cut -c1-160
}
# start_gvproxy [step]: gvproxy for the gw VM's WAN (sets WAN_SOCK); 1 when its socket does not
# appear. step: the row's name (gvproxy.start; WIRE=1's gw VM restart starts a new one)
start_gvproxy() {
  _gs=${1:-gvproxy.start}
  if [ -z "${GV_GATEWAY:-}" ]; then
    GV_ADDRS=$("$PY" "$KIT" gvproxy-addrs) || die "kit.py gvproxy-addrs failed"
    GV_GATEWAY=${GV_ADDRS%% *}
    GV_HOST=${GV_ADDRS##* }
  fi
  # gvproxy first: vfkit connects to its socket when the gw VM starts. kit.py's config turns off
  # the mapping of GV_HOST to the Mac's 127.0.0.1 and gvproxy's ssh forward; the token closes
  # the API gvproxy serves to the gw VM on GV_GATEWAY:80.
  WAN_SOCK=$W/run/gw-wan.sock
  (umask 077; head -c 32 /dev/urandom | base64 | tr -d '\n' > "$W/run/gvproxy.token") || die "gvproxy token"
  "$PY" "$KIT" gvproxy-config --sock "$WAN_SOCK" --token "$W/run/gvproxy.token" --log-file "$W/run/gvproxy.log" \
    > "$W/run/gvproxy.json" || die "gvproxy config failed"
  "$GVPROXY" -config "$W/run/gvproxy.json" > "$W/run/gvproxy.out" 2>&1 &
  echo $! > "$W/run/gvproxy.pid"
  i=0; while [ ! -S "$WAN_SOCK" ] && alive "$(pid_of gvproxy)" && [ $i -lt 50 ]; do sleep 0.2; i=$((i + 1)); done
  if [ -S "$WAN_SOCK" ]; then
    hres "$_gs" PASS "listening on $WAN_SOCK (gateway $GV_GATEWAY; $GV_HOST not mapped to 127.0.0.1)"
  else
    tail -n 5 "$W/run/gvproxy.out" "$W/run/gvproxy.log" 2>/dev/null
    hres "$_gs" FAIL "no socket at $WAN_SOCK: see gvproxy.log"; return 1
  fi
}

finished=
finish() {
  rc=$?
  trap - EXIT INT TERM
  if [ -z "$finished" ]; then summary; fi
  note "stopping the VMs"
  share_cleanup   # before the VMs: a mount whose server is gone hangs
  suspend_cleanup
  disk_cleanup
  sync_cleanup
  gitsync_cleanup
  names_cleanup
  mem_cleanup
  stop_vms
  collect
  echo
  echo "SUMMARY: ${P:-0} PASS, ${F:-0} FAIL, ${I:-0} INFO -- $R/summary.md"
  if [ "$DISK" = 1 ]; then echo "Paste $R/summary.md into Issue #34; $R/disk/ has every step's output."
  elif [ "$WIRE" = 1 ] && [ "$CABLE" = vsock ]; then echo "Paste $R/summary.md into Issue #59 (and #43)."
  elif [ "$WIRE" = 1 ]; then echo "Paste $R/summary.md into Issue #43."
  elif [ "$SUSPEND" = 1 ]; then echo "Paste $R/summary.md into Issue #26."
  elif [ "$SHARE" = 1 ]; then echo "Paste $R/summary.md into Issue #4 (and #7)."
  elif [ "$SYNC" = 1 ]; then echo "Paste $R/summary.md into Issue #14 (and #7)."
  elif [ "$MEM" = 1 ]; then echo "Paste $R/summary.md into Issue #8 (and #7); $R/mem-samples.tsv has every sample."
  elif [ "$HUMAN" = 1 ]; then echo "Paste $R/summary.md into Issue #9 (and #7)."
  elif [ "$IMAGE" = 1 ]; then echo "Paste $R/summary.md into Issue #24."
  elif [ "$GITSYNC" = 1 ]; then echo "Paste $R/summary.md into Issue #25; $R/gitsync-trials-*.jsonl has every trial."
  elif [ "$ONEVM" = 1 ]; then echo "Paste $R/summary.md into Issue #29."
  else echo "Paste $R/summary.md into Issue #7."; fi
  [ "$NAMES" = 1 ] && echo "For Issue #5: the same summary.md, and what the browsers did ($R/names-browser.md)."
  [ "$WAN" = gvproxy ] && [ "$IMAGE" != 1 ] && echo "For Issue #12 (a VPN on the Mac): the same summary.md and $R/gvproxy.log, and whether the VPN was up."
  exit $rc
}
trap finish EXIT
trap 'echo; echo "interrupted"; exit 130' INT TERM

# ---- 1. prerequisites ------------------------------------------------------------------------

note "1. prerequisites"
[ "$(uname -s)" = Darwin ] || die "macOS only"
[ "$(uname -m)" = arm64 ] || die "Apple silicon only"
osv=$(sw_vers -productVersion)
[ "${osv%%.*}" -ge 13 ] 2>/dev/null || die "macOS 13 or newer is needed for the EFI boot loader (have $osv)"
hres prereq.macos INFO "macOS $osv"
if ! command -v vfkit >/dev/null 2>&1 && [ -z "${VFKIT:-}" ]; then
  command -v brew >/dev/null 2>&1 || die "vfkit is missing: brew install vfkit, or put the binary from https://github.com/crc-org/vfkit/releases on PATH (or set VFKIT=)"
  note "installing vfkit with brew"
  brew install vfkit || die "brew install vfkit failed"
fi
VFKIT=${VFKIT:-$(command -v vfkit)}
hres prereq.vfkit INFO "$("$VFKIT" --version 2>&1 | head -1)"
"$PY" -c 'import sys; sys.exit(sys.version_info < (3, 8))' 2>/dev/null \
  || die "python3 (3.8+) is missing: xcode-select --install, or set PYTHON="
hres prereq.python INFO "$("$PY" --version 2>&1)"
[ "$IMAGE" = 1 ] && image_prereq
[ "$CABLE" = vsock ] && cable_build

# gv_ok <path>: a gvproxy that takes -config with api-token-file (v0.9.0 and later)
gv_ver() { "$1" -version 2>/dev/null | awk '{ print $NF; exit }'; }
gv_ok() {
  [ -x "$1" ] || return 1
  case $(gv_ver "$1") in v0.9.*|v0.[1-9][0-9].*|v[1-9]*) return 0 ;; esac
  return 1
}
# GVPROXY=, then PATH, then the one podman ships (Homebrew's podman: libexec/podman; podman's
# installer: /opt/podman/bin), else the pinned release into $W/bin (no admin rights needed)
find_gvproxy() {
  if [ -n "${GVPROXY:-}" ]; then
    gv_ok "$GVPROXY" || die "GVPROXY=$GVPROXY is not a gvproxy v0.9.0 or later ($(gv_ver "$GVPROXY"))"
    return 0
  fi
  for c in "$(command -v gvproxy 2>/dev/null)" /opt/homebrew/opt/podman/libexec/podman/gvproxy \
           /usr/local/opt/podman/libexec/podman/gvproxy /opt/podman/bin/gvproxy; do
    if [ -n "$c" ] && gv_ok "$c"; then GVPROXY=$c; return 0; fi
  done
  GVPROXY=$W/bin/gvproxy-$GVPROXY_VERSION
  gv_ok "$GVPROXY" && return 0
  note "downloading gvproxy $GVPROXY_VERSION"
  mkdir -p "$W/bin"
  curl -fsSL --retry 3 -o "$GVPROXY.part" "$GVPROXY_URL" || die "gvproxy download failed: $GVPROXY_URL"
  got=$(shasum -a 256 "$GVPROXY.part" | cut -d' ' -f1)
  [ "$got" = "$GVPROXY_SHA256" ] || { rm -f "$GVPROXY.part"; die "gvproxy sha256 mismatch: $got"; }
  chmod 755 "$GVPROXY.part" && mv "$GVPROXY.part" "$GVPROXY"
  gv_ok "$GVPROXY" || die "the downloaded gvproxy does not run: $("$GVPROXY" -version 2>&1 | head -n 1)"
}
if [ "$WAN" = gvproxy ]; then
  find_gvproxy
  WAN_DESC="gvproxy $(gv_ver "$GVPROXY") (user-space NAT, $GVPROXY)"
else
  WAN_DESC="vz NAT (vfkit virtio-net,nat)"
fi
hres prereq.wan INFO "gw VM WAN: $WAN_DESC"
if [ "$WAN" = gvproxy ] && [ "$(gv_ver "$GVPROXY")" != "$GVPROXY_VERSION" ]; then
  hres prereq.wan.version INFO "gvproxy $(gv_ver "$GVPROXY"), not $GVPROXY_VERSION (the config was checked against $GVPROXY_VERSION; the gvproxy.* rows say whether it holds)"
fi
for c in hdiutil curl ssh ssh-keygen nc shasum tar; do
  command -v $c >/dev/null 2>&1 || die "$c is missing"
done
napps=$(( $(echo "$APPS" | wc -w) ))   # BSD wc pads with spaces
need=$(( GW_MEM + napps * APP_MEM ))
[ "$ONEVM" = 1 ] && need=$(( GW_MEM + ZONE_MEM + SOLO_MEM ))
[ "$DISK" = 1 ] || [ "$WIRE" = 1 ] && need=$(( GW_MEM + ZONE_MEM ))
case " $APPS " in *" app-c "*) [ "$MEM" = 1 ] && need=$(( need - APP_MEM + MEM_SMALL_MEM )) ;; esac
have=$(( $(sysctl -n hw.memsize) / 1048576 ))
if [ "$WIRE" = 1 ]; then hres prereq.memory INFO "VMs ${need} MiB (gw, zone ${ZONE_MEM}) of ${have} MiB"; wire_note
elif [ "$DISK" = 1 ]; then hres prereq.memory INFO "VMs ${need} MiB (gw, zone ${ZONE_MEM}) of ${have} MiB"
elif [ "$ONEVM" = 1 ]; then hres prereq.memory INFO "VMs ${need} MiB (gw, zone ${ZONE_MEM}, solo ${SOLO_MEM}) of ${have} MiB"; onevm_note
else hres prereq.memory INFO "VMs ${need} MiB ($napps app VMs) of ${have} MiB"; fi
if [ "$SHARE" = 1 ]; then
  case " $APPS " in *" app-a "*) ;; *) die "SHARE=1 needs app-a (SPIKE_WIRES includes a)" ;; esac
  command -v mount_nfs >/dev/null 2>&1 || die "mount_nfs is missing"
  hres prereq.share INFO "SHARE=1: app-a's work folder over NFS, mounted as $(id -un) without sudo"
fi
if [ "$SYNC" = 1 ]; then
  [ "$SHARE" = 1 ] && die "SYNC=1 and SHARE=1 both use app-a's work folder: run one at a time"
  case $W in *"'"*) die "SPIKE_WORK must not contain a single quote with SYNC=1 (it goes into ssh command lines): $W" ;; esac
  case " $APPS " in *" app-a "*) ;; *) die "SYNC=1 needs app-a (SPIKE_WIRES includes a)" ;; esac
  if [ "$SUSPEND" = 1 ]; then hres prereq.sync INFO "SUSPEND=1: app-a's /srv/work synced with $W/sync/app-a (two-way) across the suspends"
  else hres prereq.sync INFO "SYNC=1: app-a's /srv/work synced with $W/sync/app-a (two-way) and /srv/work/build with $W/sync/app-a-build (vm-to-host)"; fi
fi
if [ "$GITSYNC" = 1 ]; then
  for _m in SHARE SYNC NAMES MEM HUMAN ONEVM SUSPEND IMAGE DISK WIRE; do
    eval "_on=\${$_m:-0}"
    [ "$_on" = 1 ] && die "GITSYNC=1 and $_m=1: run one at a time"
  done
  case " $APPS " in *" app-a "*) ;; *) _ab=no ;; esac
  case " $APPS " in *" app-b "*) ;; *) _ab=no ;; esac
  case ${_ab:-} in "") ;; *) die "GITSYNC=1 needs app-a (sandbox VM) and app-b (trusted VM): SPIKE_WIRES unset or \"a b\"" ;; esac
  case $W in *"'"*) die "SPIKE_WORK must not contain a single quote with GITSYNC=1 (it goes into ssh command lines): $W" ;; esac
  hres prereq.gitsync INFO "GITSYNC=1: app-a (sandbox VM) and app-b (trusted VM) sync /srv/work with $W/gitsync/*/relay; .git ${GITSYNC_VARIANTS:-plain aware}"
fi
[ "$NAMES" = 1 ] && hres prereq.names INFO "NAMES=1: $NAMES_PORTS in each app VM, proxy on 127.0.0.1:$NAMES_PROXY_PORT and the service ports"
[ "$HUMAN" = 1 ] && human_prereq
if [ "$MEM" = 1 ]; then
  [ "$SHARE" = 1 ] || [ "$SYNC" = 1 ] || [ "$NAMES" = 1 ] && die "MEM=1 runs alone (not with SHARE=1, SYNC=1 or NAMES=1)"
  mem_prepare
fi
[ "$SUSPEND" = 1 ] && suspend_prepare
[ "$DISK" = 1 ] && disk_prepare
# vfkit binds its own end of gvproxy's socket as run/vfkit-<pid>-<rand>.sock (at most this long)
for s in "$W/run/gw-22.sock" "$W/run/gw-wan.sock" "$W/run/vfkit-ffffffff-ffff.sock" "$W/run/app-a-rest.sock" "$W/run/cable-zone-a.sock"; do
  [ ${#s} -lt 100 ] || die "socket path too long for macOS ($s); set SPIKE_WORK to a shorter path"
done
for vm in $APPS; do
  for port in 22 2222 2049 20048 7000 "$NAMES_VSOCK"; do
    s="$W/run/$vm-$port.sock"
    [ ${#s} -lt 100 ] || die "socket path too long for macOS ($s); set SPIKE_WORK to a shorter path"
  done
done

# IMAGE=1 (Issue #24): the tuned image, its own steps (image.sh), then the summary
if [ "$IMAGE" = 1 ]; then
  image_run
  summary
  finished=1
  echo
  cat "$R/summary.md"
  [ "$F" = 0 ]
  exit
fi

# ---- 2. image --------------------------------------------------------------------------------

note "2. Debian 13 genericcloud arm64 image"
mkdir -p "$W/image"
if [ ! -f "$W/image/base.raw" ]; then
  t=$(date +%s)
  curl -fsSL --retry 3 -o "$W/image/SHA512SUMS" "$IMAGE_URL/SHA512SUMS" || die "SHA512SUMS download failed"
  curl -fL --retry 3 -o "$W/image/$IMAGE_TAR" "$IMAGE_URL/$IMAGE_TAR" || die "image download failed"
  want=$(awk -v f="$IMAGE_TAR" '$2 == f { print $1 }' "$W/image/SHA512SUMS")
  got=$(shasum -a 512 "$W/image/$IMAGE_TAR" | cut -d' ' -f1)
  [ -n "$want" ] && [ "$want" = "$got" ] || die "sha512 mismatch for $IMAGE_TAR (latest may have moved; run again)"
  rm -rf "$W/image/x" && mkdir -p "$W/image/x"
  tar -xf "$W/image/$IMAGE_TAR" -C "$W/image/x" || die "extracting $IMAGE_TAR failed"
  raw=$(find "$W/image/x" -name '*.raw' | head -1)
  [ -n "$raw" ] || die "no .raw file in $IMAGE_TAR: $(find "$W/image/x" -type f | tr '\n' ' ')"
  mv "$raw" "$W/image/base.raw"
  echo "$IMAGE_TAR sha512 ${got%"${got#????????????????}"}... ($(basename "$raw"), $(date +%Y-%m-%d))" > "$W/image/image.txt"
  rm -rf "$W/image/x" "$W/image/$IMAGE_TAR"
  hres image.download PASS "$(cat "$W/image/image.txt") in $(( $(date +%s) - t ))s"
else
  hres image.download INFO "cached: $(cat "$W/image/image.txt" 2>/dev/null)"
fi

# ---- 3. disks, keys, gw seed -----------------------------------------------------------------

note "3. disks, ssh key, gw seed"
share_cleanup   # a mount or forwarder left from an earlier run
! share_mounted || die "something under $W is still mounted (mount | grep '$W'); unmount it first"
stop_vms   # a vfkit left from an earlier run could still be writing there
rm -rf "$W/vm" "$W/run"
mkdir -p "$W/run" "$W/ssh"
# the VMs' sockets (ssh to root in each VM, MEM=1's balloon API): this user only, whatever the umask
chmod 700 "$W/run"
for vm in $VMS; do
  mkdir -p "$W/vm/$vm"
  # APFS clone: no copy, no space until the guest writes
  cp -c "$W/image/base.raw" "$W/vm/$vm/disk.raw" 2>/dev/null || cp "$W/image/base.raw" "$W/vm/$vm/disk.raw" || die "disk copy failed"
  "$PY" "$KIT" grow "$W/vm/$vm/disk.raw" "$DISK_GB" || die "disk grow failed"
done
[ "$DISK" = 1 ] && disk_disks
[ -f "$W/ssh/id_ed25519" ] || ssh-keygen -q -t ed25519 -N '' -C sekimore-vm-spike -f "$W/ssh/id_ed25519" || die "ssh-keygen failed"

# mkiso <vm>: the NoCloud seed (volume label cidata) from vm/<vm>/seed/
mkiso() {
  rm -f "$W/vm/$1/seed.iso"
  hdiutil makehybrid -quiet -iso -joliet -default-volume-name cidata -o "$W/vm/$1/seed.iso" "$W/vm/$1/seed" \
    || die "hdiutil makehybrid failed for $1"
}
"$PY" "$KIT" seed --work "$W" --vm gw --pubkey "$W/ssh/id_ed25519.pub" --gw-image "$GW_IMAGE" || die "gw seed failed"
mkiso gw

# ---- 4. gw VM --------------------------------------------------------------------------------

note "4. starting the gw VM"
# vz processes of other VMs (Docker Desktop, OrbStack, UTM, ...): not counted in mem.vz-xpc
VZ_BEFORE=" $(pgrep -f com.apple.Virtualization.VirtualMachine | tr '\n' ' ')"
GV_ADDRS=$("$PY" "$KIT" gvproxy-addrs) || die "kit.py gvproxy-addrs failed"
GV_GATEWAY=${GV_ADDRS%% *}
GV_HOST=${GV_ADDRS##* }
wan_args=()
if [ "$WAN" = gvproxy ]; then
  start_gvproxy || exit 1
  wan_args=(--wan-sock "$WAN_SOCK")
fi
mem_args=()
[ "$MEM" = 1 ] && [ -n "$BALLOON_VFKIT" ] && mem_args=(--balloon-vfkit "$BALLOON_VFKIT")
[ "$SUSPEND" = 1 ] && mem_args=(--suspend-vfkit "$SUSPEND_BIN")
[ "$DISK" = 1 ] && [ -n "$DISK_SUSPEND_BIN" ] && mem_args=(--suspend-vfkit "$DISK_SUSPEND_BIN")
# CABLE=vsock: the relays first; the forwarders redial until they are there
[ "$CABLE" = vsock ] && { cable_start || exit 1; }
"$PY" "$KIT" launch --work "$W" --vfkit "$VFKIT" ${wan_args[@]+"${wan_args[@]}"} ${mem_args[@]+"${mem_args[@]}"} \
  > "$W/run/launcher.log" 2>&1 &
echo $! > "$W/run/launcher.pid"
[ "$MEM" = 1 ] && mem_start

# wait_boot <vm>: the guest script's first line; nothing within BOOT_TIMEOUT means EFI, GRUB,
# the kernel or cloud-init failed, which prints nothing on the serial console
wait_boot() {
  wait_serial "$1" "SPIKE $1.boot" 'SPIKE-NEVER' "$BOOT_TIMEOUT"
  case $? in
    0) hres "$1.boot" PASS "$(elapsed)s after start" ;;
    2) tail_serial "$1"; hres "$1.boot" FAIL "the VM or the launcher exited; see vfkit-$1.log"; return 1 ;;
    *) tail_serial "$1"
       hres "$1.boot" FAIL "no 'SPIKE $1.boot' within ${BOOT_TIMEOUT}s: boot or cloud-init failed. See serial-$1.log; rerun with SPIKE_GUI=1 to watch the console"
       return 1 ;;
  esac
}

wait_boot gw || exit 1
wait_serial gw 'SPIKE gw.ready=' 'SPIKE gw.failed' "$GW_TIMEOUT"
case $? in
  0) hres gw.ready PASS "$(elapsed)s after start (guest uptime $(serial_value gw gw.ready)s)" ;;
  2) tail_serial gw; hres gw.ready FAIL "the gw VM or the launcher exited"; exit 1 ;;
  *) tail_serial gw; hres gw.ready FAIL "no 'SPIKE gw.ready' within ${GW_TIMEOUT}s"; exit 1 ;;
esac
GW_IP=$(serial_value gw gw.wan_ip)
GW_ROUTER=$(serial_value gw gw.wan_router)
hres gw.wan INFO "gw VM $GW_IP via $GW_ROUTER ($WAN_WHAT)"

{
  for vm in gw $APPS; do
    printf 'Host spike-%s\n  User debian\n  ProxyCommand nc -U "%s"\n' "$vm" "$W/run/$vm-22.sock"
  done
  cat <<EOF
Host spike-dev-a
  User root
  ProxyCommand nc -U "$W/run/app-a-2222.sock"
Host spike-dev-sandbox
  User dev
  ProxyCommand nc -U "$W/run/zone-2222.sock"
Host spike-*
  IdentityFile "$W/ssh/id_ed25519"
  IdentitiesOnly yes
  StrictHostKeyChecking no
  UserKnownHostsFile /dev/null
  LogLevel ERROR
  ConnectTimeout 10
# ends the spike-* block, in case this file is Included at the top of ~/.ssh/config
Host *
EOF
} > "$W/ssh/config"

rsh() { _h=$1; shift; ssh -F "$W/ssh/config" -o BatchMode=yes "$_h" "$@"; }
# can_connect <addr> <port>: from the Mac itself
can_connect() { "$PY" -c 'import socket, sys; socket.create_connection((sys.argv[1], int(sys.argv[2])), 3).close()' "$1" "$2" 2>/dev/null; }

# Positive control for the deny.host checks against the Mac: a listener bound only to one of
# the Mac's addresses. The gw VM must reach it; the app VMs must not (wiring.deny.host.tcp18080).
# vz NAT: its host side. gvproxy has no address on the Mac: the gw VM's flows are
# dialled by gvproxy, so use the address of the Mac's default route (the VPN's, when the VPN
# takes the default route). That address is on a real network: for this run, peers there can
# connect to the listener too (it accepts and closes).
if [ "$WAN" = gvproxy ]; then
  mif=$(route -n get default 2>/dev/null | awk '/interface:/ { print $2; exit }')
  MAC_ADDR=
  [ -n "$mif" ] && MAC_ADDR=$(ifconfig "$mif" 2>/dev/null | awk '$1 == "inet" { print $2; exit }')
  if [ -z "$MAC_ADDR" ]; then mif=en0; MAC_ADDR=$(ipconfig getifaddr en0 2>/dev/null); fi
  hres gw.wan.mac-addr INFO "the Mac's address for the listener: ${MAC_ADDR:-none} ($mif)"
else
  MAC_ADDR=$GW_ROUTER
fi
if [ -n "$MAC_ADDR" ]; then
  "$PY" "$KIT" listen "$MAC_ADDR" "$LISTEN_PORT" > "$W/run/listener.log" 2>&1 &
  echo $! > "$W/run/listener.pid"
  sleep 1
fi
if [ -z "$MAC_ADDR" ]; then
  hres control.mac-listener FAIL "no IPv4 address on the default route's interface or en0: no listener, no deny.host rows for the Mac"
elif rsh spike-gw "nc -z -w 5 $MAC_ADDR $LISTEN_PORT" >/dev/null 2>&1; then
  hres control.mac-listener PASS "the gw VM reaches $MAC_ADDR:$LISTEN_PORT on the Mac"
else
  hres control.mac-listener FAIL "the gw VM cannot reach $MAC_ADDR:$LISTEN_PORT (macOS firewall?): the deny.host rows for $MAC_ADDR prove nothing"
fi
if [ "$WAN" = gvproxy ]; then
  # gvproxy's own listener (its API on the gateway's port 80): the control for deny.host.tcp80@GV_GATEWAY
  gw80=
  if rsh spike-gw "nc -z -w 5 $GV_GATEWAY 80" >/dev/null 2>&1; then
    gw80=1
    hres control.gvproxy-gateway PASS "the gw VM reaches gvproxy's $GV_GATEWAY:80"
  else
    hres control.gvproxy-gateway FAIL "the gw VM cannot reach $GV_GATEWAY:80: the deny.host rows for $GV_GATEWAY prove nothing"
  fi
  # Without the token gvproxy's API lets the gw VM open listeners on the Mac (forwarder/expose)
  c=$(rsh spike-gw "curl -s -m 5 -o /dev/null -w '%{http_code}' http://$GV_GATEWAY/services/forwarder/all" 2>&1 | tail -n 1)
  if [ "$c" = 401 ]; then hres gvproxy.api PASS "the gw VM gets 401 from http://$GV_GATEWAY/services/forwarder/all (token set)"
  else hres gvproxy.api FAIL "http://$GV_GATEWAY/services/forwarder/all from the gw VM: $c (want 401): it could open listeners on the Mac"; fi
  # gvproxy maps GV_HOST to the Mac's 127.0.0.1 by default; kit.py's config turns that off
  "$PY" "$KIT" listen 127.0.0.1 "$MAC_LO_PORT" > "$W/run/listener-lo.log" 2>&1 &
  echo $! > "$W/run/listener-lo.pid"
  sleep 1
  if ! can_connect 127.0.0.1 "$MAC_LO_PORT"; then
    hres gvproxy.host-loopback INFO "not measured: the Mac's own 127.0.0.1:$MAC_LO_PORT listener did not answer"
  elif [ -z "$gw80" ]; then
    hres gvproxy.host-loopback INFO "not measured: the gw VM did not reach gvproxy's gateway either (ssh or the WAN is down)"
  elif rsh spike-gw "nc -z -w 5 $GV_HOST $MAC_LO_PORT" >/dev/null 2>&1; then
    hres gvproxy.host-loopback FAIL "the gw VM reaches the Mac's 127.0.0.1:$MAC_LO_PORT via $GV_HOST"
  else
    hres gvproxy.host-loopback PASS "the gw VM does not reach the Mac's 127.0.0.1:$MAC_LO_PORT via $GV_HOST (mapping off)"
  fi
  lsp=$(pid_of listener-lo)
  if is_ours "$lsp" "kit.py listen"; then kill -TERM "$lsp" 2>/dev/null; fi
fi

# ---- 5. app VMs ------------------------------------------------------------------------------

note "5. starting the app VMs"
[ "$SHARE" = 1 ] && share_prepare
[ "$SYNC" = 1 ] && sync_prepare
[ "$GITSYNC" = 1 ] && gitsync_prepare
[ "$NAMES" = 1 ] && names_prepare
[ "$ONEVM" = 1 ] && onevm_seed
[ "$ONEVM" = 1 ] || for wn in $WIRES; do
  vm=app-${wn%%:*}; n=${wn#*:}
  extra=
  [ "$SHARE" = 1 ] && [ "$vm" = app-a ] && extra=$(share_seed_args)
  [ "$SYNC" = 1 ] && [ "$vm" = app-a ] && extra=$(sync_seed_args)
  # The host as seen from the app, the Mac's listener address first (app-setup.sh checks its
  # port there): the Mac, gvproxy's gateway and its host address (gvproxy), the gw VM, the gw
  # VM's docker bridge wan-<x>
  hosts="$MAC_ADDR $GW_IP 172.31.$n.1"
  [ "$WAN" = gvproxy ] && hosts="$MAC_ADDR $GV_GATEWAY $GV_HOST $GW_IP 172.31.$n.1"
  hosts=${hosts# }   # no Mac address found
  # shellcheck disable=SC2086 # extra is a list of arguments without spaces
  "$PY" "$KIT" seed --work "$W" --vm "$vm" --pubkey "$W/ssh/id_ed25519.pub" \
    --hosts "$hosts" --listen-port "$LISTEN_PORT" $extra || die "$vm seed failed"
  mkiso "$vm"
done
touch "$W/run/start-apps"
[ "$SUSPEND" = 1 ] && suspend_validate


for vm in $APPS; do
  wait_boot "$vm" || continue
  wait_serial "$vm" "SPIKE $vm.done" 'SPIKE-NEVER' "$APP_TIMEOUT"
  case $? in
    0) st=$(tr -d '\r' < "$W/vm/$vm/serial.log" | grep -a "SPIKE $vm.done " | tail -1 | sed 's/.*status=//')
       if [ "$st" = ok ]; then hres "$vm.done" PASS "$(elapsed)s after start"
       else tail_serial "$vm"; hres "$vm.done" FAIL "setup stopped early (see its rows)"; fi ;;
    2) tail_serial "$vm"; hres "$vm.done" FAIL "the VM or the launcher exited" ;;
    *) tail_serial "$vm"; hres "$vm.done" FAIL "no 'SPIKE $vm.done' within ${APP_TIMEOUT}s" ;;
  esac
done

if [ "$DISK" = 1 ]; then
  disk_run
elif [ "$WIRE" = 1 ]; then
  wire_run
elif [ "$ONEVM" = 1 ]; then
  onevm_run
else
  # ---- 6. Remote-SSH path: host -> vsock -> app-a -> 127.0.0.1:2222 -> sshd in dev ---------------

  note "6. ssh to dev over vsock"
  ok=
  i=0
  while [ $i -lt 6 ]; do
    if out=$(ssh -F "$W/ssh/config" -o BatchMode=yes spike-dev-a "docker info --format '{{.ServerVersion}}'" 2>&1); then ok=1; break; fi
    i=$((i + 1)); sleep 5
  done
  if [ -n "$ok" ]; then hres remote-ssh.docker-info PASS "ssh spike-dev-a docker info: server $out"
  else hres remote-ssh.docker-info FAIL "$(echo "$out" | tail -1)"; fi

  # ---- 7. throughput per hop, measured one at a time while the app VMs are idle -----------------

  note "7. network throughput"
  # dl <step> <host> <vm|dev|nested> <what>: one download of NET_URL (guest/net-download.sh)
  dl() {
    if out=$(rsh "$2" "sudo sh /opt/spike/net-download.sh $3 '$NET_URL'" 2>&1) \
       && echo "$out" | awk 'NF >= 2 && $1 > 0 { ok = 1 } END { exit !ok }'; then
      hres "$1" INFO "$(echo "$out" | awk 'NF >= 2 && $1 > 0 { printf "%.0f Mbit/s (%.1f MB in %.1fs%s)", $1 * 8 / 1e6, $2 / 1e6, $2 / $1, ($3 == "cut" ? ", cut at the time limit" : ""); exit }'): $4"
    else
      hres "$1" INFO "not measured ($4): $(echo "$out" | tail -n 1 | cut -c1-160)"
    fi
  }
  hres net.url INFO "$NET_URL"
  dl net.download.gw spike-gw vm "gw VM, $WAN_WHAT only"
  dl net.download.app-a spike-app-a vm "app-a VM, + cable + gw-a"
  dl net.download.dev-a spike-app-a dev "dev in app-a, + docker bridge"
  dl net.download.nested-a spike-app-a nested "container in dev, + inner docker bridge"
  dl net.download.gw.again spike-gw vm "gw VM again, CDN cache warm"

  # The cable alone: iperf3 between app-a and an iperf3 server on lan0 in gw-a's netns. gw-iperf.sh
  # inserts an ACCEPT for tcp 5201 from app-a only and deletes it on stop.
  wa=${WIRES%% *}; xa=${wa%%:*}; na=${wa#*:}
  if s=$(rsh spike-gw "sudo bash /opt/spike/gw-iperf.sh start $xa" 2>&1); then
    hres net.iperf.server INFO "$s"
    for d in up down; do
      rev=; [ $d = down ] && rev=-R
      out=$(rsh spike-app-a "timeout 40 iperf3 -c 10.100.$na.1 -t 10 -f m --connect-timeout 5000 $rev" 2>&1)
      v=$(echo "$out" | awk '/receiver/ { for (i = 1; i < NF; i++) if ($(i + 1) == "Mbits/sec") v = $i } END { print v }')
      rt=$(echo "$out" | awk '/sender/ { for (i = 1; i < NF; i++) if ($i == "Mbits/sec" && $(i + 1) ~ /^[0-9]+$/) r = $(i + 1) } END { print r }')
      case $d in up) what="app-a -> gw-a" ;; *) what="gw-a -> app-a" ;; esac
      if [ -n "$v" ]; then hres "net.iperf.$d" INFO "$v Mbit/s $what over the cable, 10s TCP, retransmits ${rt:-?}"
      else hres "net.iperf.$d" INFO "not measured ($what): $(echo "$out" | tail -n 1 | cut -c1-160)"; fi
    done
    if s=$(rsh spike-gw "sudo bash /opt/spike/gw-iperf.sh stop $xa" 2>&1); then hres net.iperf.cleanup PASS "$s"
    else hres net.iperf.cleanup FAIL "$s"; fi
  else
    hres net.iperf.server INFO "not measured: $(echo "$s" | tail -n 1 | cut -c1-160)"
    rsh spike-gw "sudo bash /opt/spike/gw-iperf.sh stop $xa" >/dev/null 2>&1
  fi
fi

# ---- 8. memory -------------------------------------------------------------------------------

note "8. memory"
for vm in $VMS; do
  p=$(pid_of "$vm")
  if alive "$p"; then hres "mem.vfkit.$vm" INFO "vfkit RSS $(( $(ps -o rss= -p "$p") / 1024 )) MiB (guest memory is in the VirtualMachine XPC process)"; fi
done
# The guest RAM lives in com.apple.Virtualization.VirtualMachine processes (one per VM, parent launchd).
# MEM=1: the launcher recorded which one is whose (run/<vm>.xpc)
for p in $(pgrep -f com.apple.Virtualization.VirtualMachine); do
  case $VZ_BEFORE in *" $p "*) continue ;; esac
  n=$p
  for vm in $VMS; do [ "$(cat "$W/run/$vm.xpc" 2>/dev/null)" = "$p" ] && n="$vm"; done
  hres "mem.vz-xpc.$n" INFO "RSS $(( $(ps -o rss= -p "$p") / 1024 )) MiB, $(footprint_of "$p") (pid $p, a VirtualMachine process started by this run)"
done
for vm in $VMS; do
  if u=$(rsh "spike-$vm" "free -m | awk '/^Mem:/ { print \"used \" \$3 \" MiB, buff/cache \" \$6 \" MiB, available \" \$7 \" MiB of \" \$2 }'" 2>/dev/null); then
    hres "mem.guest.$vm" INFO "$u (at the end)"
  fi
done

[ "$ONEVM" = 1 ] && [ "$DISK" != 1 ] && [ "$WIRE" != 1 ] && onevm_mem
# before share / sync: those stop app-a at their end
[ "$NAMES" = 1 ] && names_run
[ "$SHARE" = 1 ] && share_run
if [ "$SUSPEND" = 1 ]; then suspend_run
elif [ "$SYNC" = 1 ]; then sync_run; fi
[ "$GITSYNC" = 1 ] && gitsync_run
[ "$MEM" = 1 ] && mem_run
[ "$HUMAN" = 1 ] && human_run

summary
finished=1
if [ "$F" != 0 ]; then
  # which domains a gateway denied: a failed pull or apt shows up here
  for wn in $WIRES; do
    x=${wn%%:*}
    ssh -F "$W/ssh/config" -o BatchMode=yes spike-gw "sudo docker logs --tail 300 gw-$x" > "$R/gateway-gw-$x.log" 2>&1
  done
fi
echo
cat "$R/summary.md"
cp "$W/ssh/config" "$R/ssh_config"
echo
[ "$SHARE" = 1 ] && echo "(SHARE=1 stopped app-a at the end of step 9: spike-dev-a and spike-app-a are gone.)"
[ "$SYNC" = 1 ] && [ "$SUSPEND" != 1 ] && echo "(SYNC=1 stopped app-a at the end of step 10: spike-dev-a and spike-app-a are gone.)"
_dev=spike-dev-a; [ "$ONEVM" = 1 ] && _dev=spike-dev-sandbox
echo "Remote-SSH: add this line at the top of ~/.ssh/config, then connect VS Code to $_dev"
echo "(set \"remote.SSH.localServerDownload\": \"always\"; the gateway does not allow the VS Code server download):"
echo "  Include $W/ssh/config"
[ "$NAMES" = 1 ] && { echo; names_browser_note; }
if [ -t 0 ]; then
  printf '\nThe VMs are still running. Press Enter to stop them. '
  read -r _
fi
[ "$F" = 0 ]
