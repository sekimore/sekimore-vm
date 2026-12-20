#!/bin/bash
# sekimore-vm spike (Issues #3, #7): a sekimore-gw gateway VM and three DinD app VMs under vz
# (vfkit), wired by socketpair cables; Remote-SSH to the dev container over vsock; git clone and
# docker compose in dev; throughput per hop. See README.md.
#
#   ./run.sh         run the spike, write results/<timestamp>/summary.md
#   SHARE=1 ./run.sh also mount app-a's work folder over NFS as this user (Issue #4, share.sh)
#   ./run.sh clean   unmount, stop the VMs and delete the work dir
#
# macOS bash 3.2. Only vfkit is installed (brew); everything else stays under $SPIKE_WORK.
set -o pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
W=${SPIKE_WORK:-$HOME/sekimore-vm-spike}
GW_IMAGE=${GW_IMAGE:-ghcr.io/amakata/sekimore-gw:0.3.2-beta.15}
IMAGE_URL=${IMAGE_URL:-https://cloud.debian.org/images/cloud/trixie/latest}
IMAGE_TAR=debian-13-genericcloud-arm64.tar.xz
DISK_GB=${DISK_GB:-20}
BOOT_TIMEOUT=${BOOT_TIMEOUT:-300}
# above the guest scripts' own worst cases (sum of their timeouts: gw ~2700s, app ~3700s)
GW_TIMEOUT=${GW_TIMEOUT:-3000}
APP_TIMEOUT=${APP_TIMEOUT:-4200}
# SHARE=1 adds share/share-setup.sh's own worst case (~6400s) to app-a's
[ "${SHARE:-0}" = 1 ] && APP_TIMEOUT=${APP_TIMEOUT_SHARE:-10800}
LISTEN_PORT=18080
# a large file on an allowed domain for the throughput rows (~38 MB; changes only at point releases)
NET_URL=${NET_URL:-https://deb.debian.org/debian/dists/trixie/main/Contents-all.gz}
export GW_CPUS=${GW_CPUS:-2} GW_MEM=${GW_MEM:-2048} APP_CPUS=${APP_CPUS:-2} APP_MEM=${APP_MEM:-3072}
MARK=.sekimore-vm-spike
PY=${PYTHON:-python3}
KIT=$HERE/kit.py
export SHARE=${SHARE:-0}
# shellcheck source=share.sh
. "$HERE/share.sh"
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
  lsp=$(pid_of listener)
  if is_ours "$lsp" "kit.py listen"; then kill -TERM "$lsp" 2>/dev/null; fi
  lp=$(pid_of launcher)
  if is_ours "$lp" kit.py; then
    kill -TERM "$lp" 2>/dev/null
    i=0; while alive "$lp" && [ $i -lt 40 ]; do sleep 1; i=$((i + 1)); done
  fi
  for vm in $VMS; do
    p=$(pid_of "$vm")
    if is_ours "$p" vfkit; then
      kill -TERM "$p" 2>/dev/null; sleep 5
      if alive "$p"; then kill -KILL "$p" 2>/dev/null; fi
    fi
  done
  rm -f "$W/run/launcher.pid"
}

clean() {
  share_cleanup
  stop_vms
  if [ -d "$W" ]; then
    [ -f "$W/$MARK" ] || die "$W has no $MARK file; not deleting it"
    ! share_mounted || die "something under $W is still mounted (mount | grep '$W'); not deleting it"
    rm -rf "$W"
    echo "removed $W"
  fi
}

case "${1:-}" in
  "") ;;
  clean) clean; exit 0 ;;
  *) echo "usage: $0 [clean]" >&2; exit 2 ;;
esac

case $W in
  /*) ;;
  *) die "SPIKE_WORK must be an absolute path: $W" ;;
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
R=$W/results/$TS
mkdir -p "$R"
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
  f=$R/spike-$1.log
  [ -s "$f" ] || f=$W/vm/$1/serial.log
  [ -f "$f" ] || return 0
  tr -d '\r' < "$f" | grep -a 'SPIKE RESULT ' | sed 's/.*SPIKE RESULT //' | awk '!seen[$0]++' | rows
}

# fetch_spike_logs: each VM's /var/log/spike.log into $R (skipped once fetched, or without ssh config)
fetch_spike_logs() {
  [ -f "$W/ssh/config" ] || return 0
  for vm in $VMS; do
    [ -s "$R/spike-$vm.log" ] && continue
    ssh -F "$W/ssh/config" -o BatchMode=yes "spike-$vm" "sudo cat /var/log/spike.log" > "$R/spike-$vm.log" 2>/dev/null \
      || rm -f "$R/spike-$vm.log"
  done
}

summary() {
  collect
  fetch_spike_logs
  {
    if [ "$SHARE" = 1 ]; then echo "# sekimore-vm spike: vz wiring and the work folder share (Issues #3, #7, #4)"
    else echo "# sekimore-vm spike: vz wiring (Issues #3, #7)"; fi
    echo
    echo "- run: $TS ($(elapsed)s)"
    echo "- host: $(sysctl -n machdep.cpu.brand_string 2>/dev/null), $(( $(sysctl -n hw.memsize 2>/dev/null || echo 0) / 1073741824 )) GiB, macOS $(sw_vers -productVersion 2>/dev/null)"
    echo "- gateway image: $GW_IMAGE"
    echo "- VM image: $(cat "$W/image/image.txt" 2>/dev/null)"
    echo
    echo "| step | result | detail |"
    echo "|---|---|---|"
    [ -f "$R/host-results.txt" ] && rows < "$R/host-results.txt"
    for vm in $VMS; do guest_rows "$vm"; done
  } > "$R/summary.md"
  P=$(grep -c '^| [^|]* | PASS |' "$R/summary.md")
  F=$(grep -c '^| [^|]* | FAIL |' "$R/summary.md")
  I=$(grep -c '^| [^|]* | INFO |' "$R/summary.md")
  printf '\n**%s PASS, %s FAIL, %s INFO**\n' "$P" "$F" "$I" >> "$R/summary.md"
}

finished=
finish() {
  rc=$?
  trap - EXIT INT TERM
  if [ -z "$finished" ]; then summary; fi
  note "stopping the VMs"
  share_cleanup   # before the VMs: a mount whose server is gone hangs
  stop_vms
  collect
  echo
  echo "SUMMARY: ${P:-0} PASS, ${F:-0} FAIL, ${I:-0} INFO -- $R/summary.md"
  if [ "$SHARE" = 1 ]; then echo "Paste $R/summary.md into Issue #4 (and #7)."
  else echo "Paste $R/summary.md into Issue #7."; fi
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
for c in hdiutil curl ssh ssh-keygen nc shasum tar; do
  command -v $c >/dev/null 2>&1 || die "$c is missing"
done
napps=$(( $(echo "$APPS" | wc -w) ))   # BSD wc pads with spaces
need=$(( GW_MEM + napps * APP_MEM ))
have=$(( $(sysctl -n hw.memsize) / 1048576 ))
hres prereq.memory INFO "VMs ${need} MiB ($napps app VMs) of ${have} MiB"
if [ "$SHARE" = 1 ]; then
  case " $APPS " in *" app-a "*) ;; *) die "SHARE=1 needs app-a (SPIKE_WIRES includes a)" ;; esac
  command -v mount_nfs >/dev/null 2>&1 || die "mount_nfs is missing"
  hres prereq.share INFO "SHARE=1: app-a's work folder over NFS, mounted as $(id -un) without sudo"
fi
for vm in $APPS; do
  for port in 22 2222 2049 20048; do
    s="$W/run/$vm-$port.sock"
    [ ${#s} -lt 100 ] || die "socket path too long for macOS ($s); set SPIKE_WORK to a shorter path"
  done
done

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
for vm in $VMS; do
  mkdir -p "$W/vm/$vm"
  # APFS clone: no copy, no space until the guest writes
  cp -c "$W/image/base.raw" "$W/vm/$vm/disk.raw" 2>/dev/null || cp "$W/image/base.raw" "$W/vm/$vm/disk.raw" || die "disk copy failed"
  "$PY" "$KIT" grow "$W/vm/$vm/disk.raw" "$DISK_GB" || die "disk grow failed"
done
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
"$PY" "$KIT" launch --work "$W" --vfkit "$VFKIT" > "$W/run/launcher.log" 2>&1 &
echo $! > "$W/run/launcher.pid"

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
hres gw.wan INFO "gw VM $GW_IP, vz NAT host side $GW_ROUTER"

{
  printf 'Host spike-gw\n  HostName %s\n  User debian\n' "$GW_IP"
  for vm in $APPS; do
    printf 'Host spike-%s\n  User debian\n  ProxyCommand nc -U "%s"\n' "$vm" "$W/run/$vm-22.sock"
  done
  cat <<EOF
Host spike-dev-a
  User root
  ProxyCommand nc -U "$W/run/app-a-2222.sock"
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

# Positive control for the deny.host checks against the Mac: a listener bound only to the vz
# NAT address. The gw VM must reach it; the app VMs must not (wiring.deny.host.tcp18080).
"$PY" "$KIT" listen "$GW_ROUTER" "$LISTEN_PORT" > "$W/run/listener.log" 2>&1 &
echo $! > "$W/run/listener.pid"
sleep 1
if ssh -F "$W/ssh/config" -o BatchMode=yes spike-gw "nc -z -w 5 $GW_ROUTER $LISTEN_PORT" >/dev/null 2>&1; then
  hres control.mac-listener PASS "the gw VM reaches $GW_ROUTER:$LISTEN_PORT on the Mac"
else
  hres control.mac-listener FAIL "the gw VM cannot reach $GW_ROUTER:$LISTEN_PORT (macOS firewall?): the deny.host rows for $GW_ROUTER prove nothing"
fi

# ---- 5. app VMs ------------------------------------------------------------------------------

note "5. starting the app VMs"
[ "$SHARE" = 1 ] && share_prepare
for wn in $WIRES; do
  vm=app-${wn%%:*}; n=${wn#*:}
  extra=
  [ "$SHARE" = 1 ] && [ "$vm" = app-a ] && extra=$(share_seed_args)
  # The host as seen from the app: the Mac (vz NAT), the gw VM, the gw VM's docker bridge wan-<x>
  # shellcheck disable=SC2086 # extra is a list of arguments without spaces
  "$PY" "$KIT" seed --work "$W" --vm "$vm" --pubkey "$W/ssh/id_ed25519.pub" \
    --hosts "$GW_ROUTER $GW_IP 172.31.$n.1" --listen-port "$LISTEN_PORT" $extra || die "$vm seed failed"
  mkiso "$vm"
done
touch "$W/run/start-apps"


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
rsh() { _h=$1; shift; ssh -F "$W/ssh/config" -o BatchMode=yes "$_h" "$@"; }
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
dl net.download.gw spike-gw vm "gw VM, vz NAT only"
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

# ---- 8. memory -------------------------------------------------------------------------------

note "8. memory"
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
for vm in $VMS; do
  p=$(pid_of "$vm")
  if alive "$p"; then hres "mem.vfkit.$vm" INFO "vfkit RSS $(( $(ps -o rss= -p "$p") / 1024 )) MiB (guest memory is in the VirtualMachine XPC process)"; fi
done
# The guest RAM lives in com.apple.Virtualization.VirtualMachine processes (one per VM, parent launchd).
for p in $(pgrep -f com.apple.Virtualization.VirtualMachine); do
  case $VZ_BEFORE in *" $p "*) continue ;; esac
  hres "mem.vz-xpc.$p" INFO "RSS $(( $(ps -o rss= -p "$p") / 1024 )) MiB, $(footprint_of "$p") (a VirtualMachine process started by this run)"
done
for vm in $VMS; do
  if u=$(rsh "spike-$vm" "free -m | awk '/^Mem:/ { print \"used \" \$3 \" MiB, buff/cache \" \$6 \" MiB, available \" \$7 \" MiB of \" \$2 }'" 2>/dev/null); then
    hres "mem.guest.$vm" INFO "$u (at the end)"
  fi
done

[ "$SHARE" = 1 ] && share_run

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
echo "Remote-SSH: add this line at the top of ~/.ssh/config, then connect VS Code to spike-dev-a"
echo "(set \"remote.SSH.localServerDownload\": \"always\"; the gateway does not allow the VS Code server download):"
echo "  Include $W/ssh/config"
if [ -t 0 ]; then
  printf '\nThe VMs are still running. Press Enter to stop them. '
  read -r _
fi
[ "$F" = 0 ]
