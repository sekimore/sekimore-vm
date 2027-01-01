#!/usr/bin/env bash
# Shared by accept.sh (slice 1b) and accept-gw.sh (slice 2) on macOS: the rows, the helpers, and
# the steps both runs start with. Sourced: the functions see and set the calling script's
# variables. Before it, the caller sets HERE, WORK, RESULTS, DISKS, VMS, SELF (its own name) and
# TITLE (of summary.md); the environment variables are those accept.sh names.
#
# macOS bash 3.2 and BSD tools. Needs python3 (status JSON, the control channel: ctl.py).
# shellcheck disable=SC2034,SC2154,SC2086,SC2012,SC2015,SC2010,SC2329

REPO=$(cd "$HERE/../.." && pwd)
SPIKE=$REPO/spike/win-cable
GO_VERSION=1.25.14
IMAGE_URL=https://cloud.debian.org/images/cloud/trixie/latest
IMAGE_TAR=debian-13-genericcloud-arm64.tar.xz
WIRE_MTU=65520
PY=${PYTHON:-python3}
CTL=$HERE/ctl.py

# the disks as the runtime expects them (crates/service/src/config.rs): wire a on vsock 1024,
# wire b on 1026, the control channel on 1025; the gw VM keeps its provisioning NIC as its WAN
nic_mac() { case $1 in gw) echo 02:5e:c0:00:00:01 ;; zone) echo 02:5e:c0:00:00:03 ;; esac; }

VMHOME=$WORK/home
PROV=$WORK/prov
TOOL=$WORK/bin/sekivm-cable
GUEST_BIN=$WORK/bin/sekivm-cable-linux-arm64

TS=$(date +%Y%m%d-%H%M%S)
R=$RESULTS/$TS
mkdir -p "$R" || exit 1
ROWS=$R/rows.txt
META=$R/meta.txt
NOTES=$R/notes.md
: > "$ROWS"; : > "$META"; : > "$NOTES"
# not the ssh-agent of the person whose Mac this is: the daemon would have it
unset SSH_AUTH_SOCK SSH_AGENT_PID
# Ctrl-C goes to every process of the terminal, so also to this tee. It must outlive the script:
# without it the first echo of finish ends the script (SIGPIPE), and the VMs stay up. -i: some tees
# do not keep an INT that is ignored
exec > >(trap '' INT TERM HUP PIPE; exec tee -i -a "$R/run.log") 2>&1

note() { echo "== $*"; }
row() { # step result detail
  _d=$(printf '%s' "$3" | tr '\n\r\t' '   ' | tr -s ' ' | sed -e 's/^ //' -e 's/ $//')
  echo "$1 $2 $_d" >> "$ROWS"
  printf '%-5s %-28s %s\n' "$2" "$1" "$_d"
}
meta() { echo "$*" >> "$META"; }
notes() { echo "$*" >> "$NOTES"; }
die() { echo "$SELF: $*" >&2; row run FAIL "$*"; finish 1; }
tail_of() { [ -f "$1" ] && tail -n "${2:-3}" "$1" 2>/dev/null | tr -d '\r' | tr '\n' '|' | sed 's/|$//; s/|/ | /g'; }
# con_tail <vm> [lines]: the last lines of a VM's console; past its first MiB they are in -new.
# The VM chooses what is in them, so printable ASCII only (an escape would act on the terminal)
con_tail() {
  _p=$VMHOME/log/$1-com1.log
  [ -s "${_p%.log}-new.log" ] && _p=${_p%.log}-new.log
  tail_of "$_p" "${2:-3}" | tail -c 600 | LC_ALL=C tr -cd '\040-\176'
}
now() { "$PY" -c 'import time; print("%.3f" % time.time())'; }
calc() { awk "BEGIN { printf \"%.${2:-1}f\", $1 }"; }
holds() { awk "BEGIN { exit !($1) }"; }
oneline() { tr -d '\r' | tr '\n' ',' | sed 's/,$//; s/,/, /g'; }
sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
pin_get() { # file python-expression-on-p
  "$PY" -c 'import json, sys; p = json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2" 2>/dev/null
}
# json_get <expression on s>: reads status JSON on stdin
json_get() { "$PY" -c 'import json, sys
try:
    s = json.load(sys.stdin)
except Exception:
    sys.exit(1)
v = eval(sys.argv[1])
print("" if v is None else v)' "$1" 2>/dev/null; }

# kit_config <key> <value> ...: these keys in place of the host config (what was set is unset first)
kit_config() {
  "$SVM" config --list --json | "$PY" -c 'import json, sys
for k in json.load(sys.stdin)["keys"]:
    if k.get("value") is not None:
        print(k["key"])' | while IFS= read -r _k; do "$SVM" config "$_k" --unset || return 1; done
  while [ $# -ge 2 ]; do "$SVM" config "$1" "$2" || return 1; shift 2; done
}
# the images' sizes, so that the rows fill disks and memory quickly
kit_small() { kit_config vm.memory 2560M vm.cpus 2 vm.disk 20G vm.work 4G vm.sandbox.memory 768M vm.sandbox.disk 4G vm.trusted.memory 768M vm.trusted.disk 4G; }
# slice 1 (accept.sh): the VM's memory and CPUs only. Its zone VM has no containers, so no part of its
# disk is ever recorded; numbers for the parts are refused on a disk that was reused without a record
kit_slice1() { kit_config vm.memory 2560M vm.cpus 2; }

svm() { "$SVM" "$@" 2>&1; }
status_json() { "$SVM" status --json 2>/dev/null; }
# ex <vm> <cmd> [timeout]: runs cmd in the guest over the control channel (through the daemon's run dir)
ex() { "$PY" "$CTL" "$VMHOME/run/$1.sock" "${3:-20}" "$2" 2>&1; }
prov_ex() { "$PY" "$CTL" "$PROV/$1.sock" "${3:-20}" "$2" 2>&1; }
# ours: pids of this run's processes: the daemon, the guards, vfkit and gvproxy. Each but the
# daemon has the home folder in its arguments; the daemon is "<sekimore-vm> daemon".
ours() {
  { pgrep -f -- "$VMHOME/" 2>/dev/null; pgrep -fx -- "$SVM daemon" 2>/dev/null; } | sort -un | grep -vx "$$" | tr '\n' ' '
}
wait_gone() { # seconds pid... -> prints those left
  _end=$(( $(date +%s) + $1 )); shift
  while :; do
    _left=
    for p in "$@"; do kill -0 "$p" 2>/dev/null && _left="$_left $p"; done
    [ -z "$_left" ] && return 0
    [ "$(date +%s)" -ge "$_end" ] && { echo "$_left"; return 1; }
    sleep 0.5
  done
}
# vz_pids <folder>: Apple's processes that run the VMs whose disks are under the folder. They are no
# children of vfkit's, and hold the VMs' memory and disks
vz_pids() { for _z in $(pgrep -f com.apple.Virtualization.VirtualMachine); do lsof -p "$_z" 2>/dev/null | grep -qF "$1/" && echo "$_z"; done; }
# left_now <pid of the daemon> <pid>...: which are there at this moment, with their names, but the
# daemon, which ends right after its answer. For the moment `down` returns: wait_gone would hide
# what `down` did not wait for
left_now() {
  _dp=$1; shift
  for _z in "$@"; do [ "$_z" = "$_dp" ] || { kill -0 "$_z" 2>/dev/null && echo "$_z $(ps -o comm= -p "$_z" | sed 's|.*/||')"; }; done | tr '\n' ',' | sed 's/,$//; s/,/, /g'
}
# down_left_row <left> <pids of the VMs' processes>
down_left_row() {
  _nv=$(echo $2 | wc -w | tr -d ' '); _res=FAIL; [ -z "$1" ] && [ "$_nv" = 2 ] && _res=PASS
  row down.left $_res "the moment down returns, of guards, vfkit, gvproxy and Apple's $_nv VM processes still there: ${1:-none}"
}
run_files() { ls -A "$VMHOME/run" 2>/dev/null | tr '\n' ' ' | sed 's/ $//'; }
# tcp_from <vm> <addr> <port>: "tcp-ok" when the guest opens a TCP connection to addr:port
tcp_from() { ex "$1" "timeout 4 bash -c 'exec 3<>/dev/tcp/$2/$3' 2>/dev/null && echo tcp-ok || echo tcp-no" 15; }
# listen <addr> <port>: a throwaway HTTP server on this Mac (an empty folder), pid in LISTEN_PID
listen() {
  mkdir -p "$WORK/empty"
  "$PY" -m http.server --bind "$1" --directory "$WORK/empty" "$2" >/dev/null 2>&1 &
  LISTEN_PID="$LISTEN_PID $!"
  for _i in $(seq 20); do curl -s -o /dev/null -m 2 "http://$1:$2/" && return 0; sleep 0.25; done
  return 1
}
LISTEN_PID=
ME=$(id -un)
# processes found running as another user: admin.none fails if any
OTHER_USER=

PROV_PIDS=
WAN_PIDS=
FINISHED=0
DOWN_FAILED=0
finish() {
  _rc=$1
  FINISHED=1
  trap '' INT TERM HUP PIPE   # a second Ctrl-C does not cut this short
  for p in $PROV_PIDS $WAN_PIDS $LISTEN_PID ${SIGN_PID:-}; do kill -9 "$p" 2>/dev/null; done
  wan_logs
  rm -f "${PROV:?}"/*   # sockets, and gvproxy's configs and tokens
  # a run that stopped half-way leaves no VM either. Only this script's daemon, not the user's own
  if [ -n "${SVM:-}" ] && [ "${SEKIMORE_VM_HOME:-}" = "$VMHOME" ]; then
    _o=$(svm down) || { DOWN_FAILED=1; row cleanup.down FAIL "sekimore-vm down failed, so VMs may still run and the disks are kept: $_o"; }
  fi
  for vm in $VMS; do
    for _x in '' -old -new; do cp "$VMHOME/log/$vm-com1$_x.log" "$R/" 2>/dev/null; done
    cp "$VMHOME/log/$vm-vfkit.err" "$R/$vm-vfkit.err" 2>/dev/null
  done
  cp "$VMHOME/log/daemon.log" "$R/daemon.log" 2>/dev/null
  cp "$VMHOME/log/gw-gvproxy.log" "$R/gw-gvproxy.log" 2>/dev/null
  if [ -x "$TOOL" ]; then
    _lan=; [ -n "${HOST_IP:-}" ] && _lan="-mask $HOST_IP=<host-lan>"
    [ -n "${LAN_GW:-}" ] && _lan="$_lan -mask $LAN_GW=<lan-gateway>"
    # shellcheck disable=SC2086 # the masks, split on purpose
    "$TOOL" summary -out "$R/summary.md" -title "$TITLE" \
      -meta "$META" -rows "$ROWS" -notes "$NOTES" -mask "$HOME=<home>" -mask "$(hostname -s)=<computer>" \
      -mask "$(id -un)=<user>" $_lan
  else
    # no helper: a plain table, masked the same way
    { echo "# $TITLE"; echo
      echo "| step | result | detail |"; echo "|---|---|---|"
      while read -r s r d; do echo "| $s | $r | $(printf '%s' "$d" | sed 's/|/\\|/g') |"; done < "$ROWS"
    } | sed -e "s|$HOME|<home>|g" -e "s|$(hostname -s)|<computer>|g" > "$R/summary.md"
  fi
  if type at_finish >/dev/null 2>&1; then at_finish; fi   # the caller's
  grep -q '^[^ ]* FAIL' "$ROWS" && _rc=1
  exit "$_rc"
}
trap 'trap "" PIPE; echo "interrupted"; row run FAIL "interrupted"; finish 1' INT TERM HUP
# any other early exit (set -u, a failed command in a subshell that ended the script) still
# writes summary.md, with the end of the log: the run on the self-hosted Mac shows nothing else
on_exit() {
  _x=$?
  [ "$FINISHED" = 1 ] && return
  row run FAIL "$SELF ended early (exit $_x): $(tail_of "$R/run.log" 4)"
  finish 1
}
trap on_exit EXIT

# assert_host: the work folder; refuses root and anything but macOS on Apple silicon
assert_host() {
  mkdir -p "$WORK/bin" "$WORK/dl" "$WORK/image" "$DISKS" "$PROV" && chmod 700 "$PROV" || die "cannot create $WORK"
  case $WORK in *,*|*' '*) die "the work folder must not contain a comma or a space (vfkit splits its options on commas): $WORK" ;; esac
  # --- preflight ----------------------------------------------------------------------------------
  [ "$(uname -s)" = Darwin ] && [ "$(uname -m)" = arm64 ] || die "this slice is macOS on Apple silicon only"
  if [ "$(id -u)" = 0 ]; then
    row admin.elevated FAIL "running as root; run as a normal user"
    die "root: the run must show that no admin rights are needed"
  fi
  _adm=no; id -Gn | tr ' ' '\n' | grep -qx admin && _adm=yes
  row admin.elevated PASS "not root (uid $(id -u); in the admin group: $_adm, never used: no sudo); every process below is started from this shell"
  command -v "$PY" >/dev/null || die "no python3 (status JSON and the control channel need it)"
  meta "run: $TS"
  meta "host: macOS $(sw_vers -productVersion) ($(sw_vers -buildVersion)), $(sysctl -n machdep.cpu.brand_string), $(sysctl -n hw.ncpu) CPUs, $(( $(sysctl -n hw.memsize) / 1073741824 )) GiB"
}

# init_kit: the pinned vfkit and gvproxy, sekimore-vm (cargo), sekivm-cable (Go), the Debian image,
# and the runtime's environment (VFKIT, GVPROXY, SVM, GO, BASE)
init_kit() {
  # --- vfkit: the pinned build, or an explicit one while none is pinned ----------------------------
  VF_PIN=$REPO/third_party/vfkit/pin.json
  VF_WANT=$(pin_get "$VF_PIN" '[a["sha256"] for a in p.get("artifacts", []) if a["target"] == "aarch64-macos"][0]')
  VF_SRC="$(pin_get "$VF_PIN" 'p.get("tag", "")') $(pin_get "$VF_PIN" 'p["commit"][:9]')"
  if [ -n "$VF_WANT" ] && [ -z "${VFKIT:-}" ]; then
    VFKIT=$WORK/bin/vfkit-pinned
    _o=$("$REPO/third_party/vfkit/fetch.sh" "$VFKIT" 2>&1) || die "the pinned vfkit: $_o"
  fi
  [ -n "${VFKIT:-}" ] || die "no VFKIT: no pinned vfkit build to fetch yet (third_party/vfkit/pin.json); give VFKIT=<path>"
  [ -x "$VFKIT" ] || die "VFKIT=$VFKIT is not an executable"
  VF_SHA=$(sha256 "$VFKIT")
  VF_VER=$("$VFKIT" --version 2>&1 | head -n 1)
  meta "vfkit: $VF_VER, sha256 $VF_SHA"
  if [ -n "$VF_WANT" ]; then
    [ "$VF_SHA" = "$VF_WANT" ] || { row vfkit.pin FAIL "sha256 $VF_SHA is not the pinned $VF_WANT ($VFKIT)"; die "vfkit is not the pinned build"; }
    row vfkit.pin PASS "vfkit matches third_party/vfkit/pin.json ($VF_SRC)"
    unset SEKIMORE_VM_VFKIT_SHA256
  else
    row vfkit.pin INFO "no pinned vfkit build yet (third_party/vfkit/pin.json pins the source, $VF_SRC): the explicit VFKIT ($VF_VER, sha256 $VF_SHA), given to the daemon as SEKIMORE_VM_VFKIT_SHA256"
    export SEKIMORE_VM_VFKIT_SHA256=$VF_SHA
  fi

  # --- gvproxy: the pinned release binary ----------------------------------------------------------
  GV_PIN=$REPO/third_party/gvproxy/pin.json
  GV_WANT=$(pin_get "$GV_PIN" '[a["sha256"] for a in p["artifacts"] if a["target"] == "aarch64-macos"][0]')
  GV_URL=$(pin_get "$GV_PIN" '[a["url"] for a in p["artifacts"] if a["target"] == "aarch64-macos"][0]')
  GV_TAG=$(pin_get "$GV_PIN" 'p["tag"]')
  [ -n "$GV_WANT" ] && [ -n "$GV_URL" ] || die "third_party/gvproxy/pin.json has no aarch64-macos build"
  if [ -z "${GVPROXY:-}" ]; then
    GVPROXY=$WORK/bin/gvproxy-$GV_TAG
    if [ ! -x "$GVPROXY" ] || [ "$(sha256 "$GVPROXY")" != "$GV_WANT" ]; then
      note "downloading gvproxy $GV_TAG"
      rm -f "$GVPROXY.part"
      curl -fsSL --proto '=https' --retry 3 -o "$GVPROXY.part" "$GV_URL" || die "gvproxy download failed: $GV_URL"
      [ "$(sha256 "$GVPROXY.part")" = "$GV_WANT" ] || { rm -f "$GVPROXY.part"; die "gvproxy sha256 is not the pinned $GV_WANT"; }
      chmod 755 "$GVPROXY.part" && mv "$GVPROXY.part" "$GVPROXY"
    fi
  fi
  [ "$(sha256 "$GVPROXY")" = "$GV_WANT" ] || die "GVPROXY=$GVPROXY is not the pinned gvproxy $GV_TAG"
  meta "gvproxy: $GV_TAG (third_party/gvproxy/pin.json), sha256 $GV_WANT"

  # --- the tools: sekimore-vm (cargo, with the relays) and the spike's sekivm-cable (Go) -----------
  if [ -z "${SEKIMORE_VM:-}" ]; then
    CARGO=$(command -v cargo 2>/dev/null)
    [ -z "$CARGO" ] && [ -x "$HOME/.cargo/bin/cargo" ] && CARGO=$HOME/.cargo/bin/cargo
    if [ -z "$CARGO" ]; then
      # Rust for this user only, in the work folder
      export RUSTUP_HOME=$WORK/rust/rustup CARGO_HOME=$WORK/rust/cargo
      CARGO=$CARGO_HOME/bin/cargo
      if [ ! -x "$CARGO" ]; then
        note "installing Rust (rustup, minimal profile) into $WORK/rust"
        _ri=$WORK/dl/rustup-init
        _u=https://static.rust-lang.org/rustup/dist/aarch64-apple-darwin/rustup-init
        curl -fsSL --proto '=https' --retry 3 -o "$_ri" "$_u" || die "rustup-init download failed"
        _want=$(curl -fsSL --proto '=https' --retry 3 "$_u.sha256" | cut -d' ' -f1)
        [ -n "$_want" ] && [ "$(sha256 "$_ri")" = "$_want" ] || { rm -f "$_ri"; die "rustup-init sha256 mismatch"; }
        chmod 755 "$_ri" && "$_ri" -y --profile minimal --no-modify-path >/dev/null || die "rustup-init failed"
      fi
    fi
    note "building sekimore-vm (cargo build --release)"
    (cd "$REPO" && "$CARGO" build --release --locked -p sekimore-vm) > "$R/cargo.log" 2>&1 || die "cargo build failed: $(tail_of "$R/cargo.log" 5)"
    SVM=$REPO/target/release/sekimore-vm
  else
    SVM=$SEKIMORE_VM
  fi
  [ -x "$SVM" ] || die "no sekimore-vm at $SVM"
  GO=${GO:-$(command -v go 2>/dev/null)}
  if [ -z "$GO" ]; then
    GO=$WORK/go$GO_VERSION/go/bin/go
    if [ ! -x "$GO" ]; then
      _tgz=go$GO_VERSION.darwin-arm64.tar.gz
      note "downloading $_tgz"
      curl -fsSL --proto '=https' --retry 3 -o "$WORK/dl/$_tgz" "https://go.dev/dl/$_tgz" || die "go download failed"
      _want=$(curl -fsSL --proto '=https' 'https://go.dev/dl/?mode=json&include=all' |
        "$PY" -c 'import json, sys; n = sys.argv[1]; print(next((f["sha256"] for r in json.load(sys.stdin) for f in r["files"] if f["filename"] == n), ""))' "$_tgz")
      [ -n "$_want" ] && [ "$(sha256 "$WORK/dl/$_tgz")" = "$_want" ] || { rm -f "$WORK/dl/$_tgz"; die "go sha256 does not match go.dev's"; }
      mkdir -p "$WORK/go$GO_VERSION" && tar -xzf "$WORK/dl/$_tgz" -C "$WORK/go$GO_VERSION" || die "could not unpack $_tgz"
    fi
  fi
  for _t in darwin:"$TOOL" linux:"$GUEST_BIN"; do
    (cd "$SPIKE" && GOPATH="$WORK/gopath" GOMODCACHE="$WORK/gopath/mod" GOCACHE="$WORK/gopath/cache" GOFLAGS=-modcacherw \
      GOTOOLCHAIN=local CGO_ENABLED=0 GOOS=${_t%%:*} GOARCH=arm64 "$GO" build -trimpath -ldflags=-s -o "${_t#*:}" .) \
      > "$R/go.log" 2>&1 || die "go build (${_t%%:*}/arm64) failed: $(tail_of "$R/go.log" 3)"
  done
  row tool.build INFO "$(svm --version) (relays in-process, crates/cable); sekivm-cable (spike/win-cable) for linux/arm64 (guest forwarder and control agent) and darwin/arm64 (kit helper) with $("$GO" version | awk '{ print $3 }')"

  # --- the Debian image, as the spike gets it ------------------------------------------------------
  BASE=$WORK/image/base.raw
  if [ ! -f "$BASE" ]; then
    note "downloading $IMAGE_TAR"
    curl -fsSL --proto '=https' --retry 3 -o "$WORK/dl/SHA512SUMS" "$IMAGE_URL/SHA512SUMS" || die "SHA512SUMS download failed"
    curl -fsSL --proto '=https' --retry 3 -o "$WORK/dl/$IMAGE_TAR" "$IMAGE_URL/$IMAGE_TAR" || die "image download failed"
    _want=$(awk -v f="$IMAGE_TAR" '$2 == f { print $1 }' "$WORK/dl/SHA512SUMS")
    [ -n "$_want" ] && [ "$(shasum -a 512 "$WORK/dl/$IMAGE_TAR" | cut -d' ' -f1)" = "$_want" ] || { rm -f "$WORK/dl/$IMAGE_TAR"; die "sha512 mismatch: $IMAGE_TAR"; }
    rm -rf "${WORK:?}/image/x" && mkdir -p "$WORK/image/x"
    tar -xf "$WORK/dl/$IMAGE_TAR" -C "$WORK/image/x" || die "extracting $IMAGE_TAR failed"
    mv "$WORK/image/x/disk.raw" "$BASE" || die "no disk.raw in $IMAGE_TAR"
    rm -rf "${WORK:?}/image/x" "${WORK:?}/dl/$IMAGE_TAR"
  fi
  meta "VM image: Debian 13 genericcloud arm64 ($IMAGE_URL)"

  # --- the runtime's environment ------------------------------------------------------------------
  export SEKIMORE_VM_HOME=$VMHOME SEKIMORE_VM_DISKS=$DISKS SEKIMORE_VM_VFKIT=$VFKIT SEKIMORE_VM_GVPROXY=$GVPROXY
  "$SVM" down >/dev/null 2>&1   # a daemon left by an earlier run of this script
  # the runtime's state of an earlier run goes: a build of another branch may have written a schema
  # this one refuses ("written by a newer sekimore-vm"), and the host config is set anew below.
  # Only this kit's own home, below its work folder, and only after the down
  [ "$VMHOME" = "$WORK/home" ] || die "the kit's home is not $WORK/home: $VMHOME"
  rm -f "${VMHOME:?}/state.sqlite3" "${VMHOME:?}/state.sqlite3-wal" "${VMHOME:?}/state.sqlite3-shm"
  # the images' sizes, not those this Mac would give, in place of what an earlier run set
  "${KIT_SETTINGS:-kit_small}" || die "${KIT_SETTINGS:-kit_small} failed"
}

# wan_start <vm>: a gvproxy for the VM's provisioning boot, as the gw VM has one at work, with the
# same configuration (crates/vmm/src/gvproxy.rs says why each entry is there). It is a process of
# this user, so the VM's connections go where this Mac's own go, through a VPN too; vmnet's NAT
# (virtio-net,nat) may not (Issue #174). It forwards no port of this Mac.
wan_start() {
  # left by a run that was killed with -9: only our two programs, as started here with these paths
  _old=$(pgrep -f -- "$GVPROXY -config $PROV/$1-gvproxy\.json|$VFKIT --cpus .*$PROV/$1\.sock,")
  for p in $_old; do kill -9 "$p" 2>/dev/null; done
  _s=$PROV/$1-wan.sock
  rm -f "$_s" "$PROV/$1-gvproxy.log"
  "$PY" -c 'import json, os, secrets, sys
vm, mac, d = sys.argv[1:]
os.umask(0o077)
f = os.path.join(d, vm)
open(f + "-gvproxy.token", "w").write(secrets.token_hex(32))
json.dump({
    "log-level": "info",
    "stack": {
        "mtu": 1500, "subnet": "192.168.127.0/24", "gatewayIP": "192.168.127.1", "deviceIP": "192.168.127.2",
        "hostIP": "192.168.127.254", "gatewayMacAddress": "5a:94:ef:e4:0c:dd",
        "nat": {"192.168.127.254": "192.168.127.254"}, "gatewayVirtualIPs": ["192.168.127.1"],
        "dhcpStaticLeases": {"192.168.127.2": mac},
    },
    "interfaces": {"vfkit": "unixgram://" + f + "-wan.sock"},
    "log-file": f + "-gvproxy.log",
    "api-token-file": f + "-gvproxy.token",
}, open(f + "-gvproxy.json", "w"))' "$1" "$(nic_mac "$1")" "$PROV" || die "gvproxy's configuration for $1"
  "$GVPROXY" -config "$PROV/$1-gvproxy.json" > "$PROV/$1-gvproxy.out" 2>&1 < /dev/null &
  WAN_PIDS="$WAN_PIDS $!"
  for _i in $(seq 100); do
    [ -S "$_s" ] && return 0
    kill -0 "$!" 2>/dev/null || die "gvproxy for $1 ended: $(tail_of "$PROV/$1-gvproxy.out") $(tail_of "$PROV/$1-gvproxy.log")"
    sleep 0.1
  done
  die "gvproxy for $1 made no socket within 10 s: $(tail_of "$PROV/$1-gvproxy.log")"
}
# wan_stop: ends them, after their VMs; their logs go into the results
wan_stop() {
  wan_logs
  for p in $WAN_PIDS; do kill "$p" 2>/dev/null; done
  _left=$(wait_gone 5 $WAN_PIDS)
  for p in $_left; do kill -9 "$p" 2>/dev/null; done
  WAN_PIDS=
}
wan_logs() { for _v in $VMS; do cp "$PROV/$_v-gvproxy.log" "$R/$_v-provision-gvproxy.log" 2>/dev/null; done; }
# net_check <vm>: once, as soon as the control channel answers, so before apt has tried for long.
# 1 with a row when the VM cannot fetch from Debian's mirror
net_check() {
  eval "[ -z \"\${NET_$1:-}\" ]" || return 0
  prov_ex "$1" true 5 >/dev/null || return 0
  eval "NET_$1=seen"
  _g=$(prov_ex "$1" "echo $(base64 < "$HERE/guest/net-check.py" | tr -d '\n') | base64 -d | python3 -" 90)
  case $_g in
    ok*) row "$1.network" PASS "from inside the VM, through gvproxy: $_g"; return 0 ;;
    FAIL*) ;;
    *) row "$1.network" INFO "the check gave no answer, so apt shows it: $_g"; return 0 ;;
  esac
  _u=https://deb.debian.org/debian/dists/trixie/InRelease
  if curl -fsS -o /dev/null -m 15 "$_u" 2>/dev/null; then _h="this Mac itself reaches $_u"; else _h="this Mac itself does not reach $_u either (curl: exit $?)"; fi
  [ -z "${https_proxy:-}${HTTPS_PROXY:-}${all_proxy:-}${ALL_PROXY:-}" ] || _h="$_h, by the proxy that your environment names; the VM has none and connects directly"
  row "$1.network" FAIL "the $1 VM does not get to the network: ${_g#FAIL }. $_h. The VM's connections are made by a program on this Mac, $GVPROXY. Look at a VPN and at a firewall or security software on this Mac: does it block this program, or ask about it? Then run this again"
  return 1
}
# prov_log <vm>: of a boot that failed, its whole log into the results; prints what apt complained of.
# wan_stop has gvproxy's. On the Mac the guest's /dev/console is not the console the host records
prov_log() {
  prov_ex "$1" 'cat /var/log/sekivm-provision.log' 20 > "$R/$1-provision.log" || { echo "no log from the VM"; return; }
  _e=$(grep -aE '^(Err:|E: |W: |  )|FAIL' "$R/$1-provision.log" | tail -n 6 | tr -d '\r' | tr '\n' '|' | sed 's/|$//; s/|/ | /g')
  echo "$1-provision.log in the results: ${_e:-no error in it}"
}

# vfkit's command line for the provisioning boot: the runtime's, plus the seed and a NIC on gvproxy.
# The zone VM has this NIC only here
prov_args() {
  _d=$DISKS/$1
  echo --cpus "${PROV_CPUS:-2}" --memory 2048 --bootloader "efi,variable-store=$_d/efi-vars,create" \
    --device "virtio-blk,path=$_d/disk.raw" --device "virtio-blk,path=$_d/seed.iso,readonly" \
    --device "virtio-net,unixSocketPath=$PROV/$1-wan.sock,mac=$(nic_mac "$1")" --device virtio-rng \
    --device "virtio-serial,logFilePath=$_d/com1-provision.log" \
    --device "virtio-vsock,port=1025,socketURL=$PROV/$1.sock,connect"
}
# new_disk <vm> <GB> <wires>: its disk from the base image, and the seed for its provisioning boot
new_disk() {
  _d=$DISKS/$1
  cp -c "$BASE" "$_d/disk.raw" 2>/dev/null || cp "$BASE" "$_d/disk.raw" || die "disk copy for $1 failed"
  "$PY" -c 'import os, sys; os.truncate(sys.argv[1], int(sys.argv[2]) << 30)' "$_d/disk.raw" "$2" || die "disk grow for $1 failed"
  _o=$("$TOOL" seed -out "$_d/seed.iso" -vm "$1" -mtu "$WIRE_MTU" -bin "$GUEST_BIN" -wires "$3" 2>&1) || die "seed for $1: $_o"
}

# vm_id <name>: the id of a zone VM (z<n>), from the folder of its disk
vm_id() { "$SVM" ls --json 2>/dev/null | json_get "[v['disk'].split('/')[-2] for v in s['vms'] if v['name'] == '$1'][0]"; }
# vm_state <name>: its state as ls has it
vm_state() { "$SVM" ls --json 2>/dev/null | json_get "[v['state'] for v in s['vms'] if v['name'] == '$1'][0]"; }
# in_ct <id> <container> <command>: a command in a container of a named zone VM, as root
in_ct() { ex "$1" "incus exec $2 -- sh -c '$3'" "${4:-30}"; }
# pings <id> <container> <address>: ping's exit code (0 answered, 1 no answer)
pings() { _o=$(in_ct "$1" "$2" "ping -c 2 -W 1 $3 >/dev/null 2>&1; echo \$?"); echo "${_o:-none}"; }

# vms_run_rows: named zone VMs start beside the running ones, each with its own wires to the gw VM
# and none to another, and stop without disturbing the rest (Issue #101). accept-gw.sh, after
# approve.sh (the gateway takes new tenants over its API only when it is managed)
vms_run_rows() {
  for _n in accept-n1 accept-n2 accept-x accept-big; do svm down "$_n" >/dev/null; svm destroy "$_n" --yes >/dev/null; done
  # the gateway takes tenants over its API only when managed: approve.sh's version again (it ends
  # on the image's own rules), the image's own rules again at the end
  # the file as the rows after approve.sh left it: its version is read first (without a terminal
  # approve only shows it), then approved by that id
  _ap=$(svm approve accept --file "$AP_FILE" </dev/null); _vid=$(ap_id "$_ap")
  _ap=$(svm approve accept --file "$AP_FILE" --id "$_vid"); _apc=$?
  for _i in $(seq 20); do _h=$(https $SB); ok23 "$_h" && break; sleep 1; done
  _v=FAIL; [ $_apc = 0 ] && ok23 "$_h" && _v=PASS
  row vms.approved "$_v" "approve accept --id $(printf %.12s "$_vid"): exit $_apc $(echo "$_ap" | tail -n 1); sandbox reaches https://$ALLOW/: $_h"
  # vms.slots: the gw VM was started with the ports of vm.zones.max slots (4 unless set)
  _gp=$(vm_get gw pid); _args=$(ps -o args= -p "$_gp" 2>/dev/null)
  _want=; for _s in 1 2 3 4; do _want="$_want $((1024 + 4 * _s)) $((1026 + 4 * _s))"; done
  _miss=; for _p in $_want; do case $_args in *"port=$_p,"*) ;; *) _miss="$_miss $_p" ;; esac; done
  _v=FAIL; [ -n "$_args" ] && [ -z "$_miss" ] && _v=PASS; row vms.slots "$_v" "the gw VM's vfkit has the vsock ports of 4 slots:$_want${_miss:+; missing:$_miss}"
  # vms.start-named: one starts beside the running ones
  # small: they run beside the gw and the default zone VM on the runner (3G: the least in which
  # sandbox and trusted fit beside what the zone VM keeps)
  _cr=$(svm create accept-n1 --memory 3G --cpus 1; svm create accept-n2 --memory 3G --cpus 1)
  t0=$(date +%s); _r=$(svm up accept-n1); _c=$?; _s=$(( $(date +%s) - t0 ))
  I1=$(vm_id accept-n1)
  _ctl=$(ex "$I1" 'echo ok' 10); _zr=$(ex "$I1" 'systemctl is-active sekivm-zones.service' 20); _wi=$(ex "$I1" 'cat /var/lib/sekivm/wires-now' 10)
  _st=$(status_json | json_get "'%d %d' % (len([v for v in s['vms'] if v['state'] == 'running' and v['ctl']]), len([w for w in s['wires'] if w['relay'] and w['gw'] and w['zone']]))")
  _d="create: $(echo "$_cr" | oneline); up accept-n1: exit $_c in ${_s}s ($_r); ls: $(vm_state accept-n1); id $I1; control channel: $_ctl; containers: $_zr; wires: $_wi; the gw and the default zone VM running with ctl, their wires linked: $_st"
  if [ $_c = 0 ] && [ "$(vm_state accept-n1)" = running ] && [ "$_ctl" = ok ] && [ "$_zr" = active ] && [ "$_wi" = '3 4' ] && [ "$_st" = '2 2' ]; then row vms.start-named PASS "$_d"; else row vms.start-named FAIL "$_d"; fi
  # vms.two-at-once: a second one; each reaches its gateway on both wires, neither the other
  _r=$(svm up accept-n2); _c=$?; I2=$(vm_id accept-n2)
  # (not _i: push_file counts with it)
  _e=$(for _vm in "$I1" "$I2"; do for f in "$HERE/guest/zone.sh" "$REPO/spike/vz-wiring/guest/wire/wire-attack.py"; do push_file "$VMHOME/run/$_vm.sock" "$f" "$GUEST/${f##*/}" 0755; done; ex "$_vm" "bash $GUEST/zone.sh push" 60 | grep -v '^ok$'; done)
  _g="n1 sandbox $(pings "$I1" sandbox 10.100.3.1) trusted $(pings "$I1" trusted 10.100.4.1); n2 sandbox $(pings "$I2" sandbox 10.100.5.1) trusted $(pings "$I2" trusted 10.100.6.1)"
  _x="n1 to n2's sandbox $(pings "$I1" sandbox 10.100.5.2) and gateway $(pings "$I1" sandbox 10.100.5.1); n2 to n1's sandbox $(pings "$I2" sandbox 10.100.3.2)"
  # marked frames from n1's sandbox: seen on n1's own wire at the gw VM (the control), on none of n2's
  LISTEN=20
  in_ct "$I2" sandbox "rm -f /run/sekivm-cap.txt; systemctl reset-failed sekivm-cap.service 2>/dev/null; systemd-run --quiet --collect --unit=sekivm-cap -p StandardOutput=file:/run/sekivm-cap.txt timeout $((LISTEN + 10)) python3 $GUEST/wire-attack.py listen eth0 $LISTEN" >/dev/null
  for _t in "$I1-sandbox" "$I2-sandbox" "$I2-trusted"; do
    ex gw "rm -f /run/sekivm-cap-$_t.txt; systemctl reset-failed sekivm-cap-$_t 2>/dev/null; systemd-run --quiet --collect --unit=sekivm-cap-$_t -p StandardOutput=file:/run/sekivm-cap-$_t.txt ip netns exec gwt-$_t timeout $((LISTEN + 10)) $WA listen lan0 $LISTEN" 20 >/dev/null
  done
  sleep 2
  in_ct "$I1" sandbox "python3 $GUEST/wire-attack.py send eth0 raw --count 5; python3 $GUEST/wire-attack.py send eth0 arp-claim --claim-ip 10.100.5.2 --claim-mac 02:de:ad:00:01:01 --count 3; python3 $GUEST/wire-attack.py send eth0 icmp --dst-mac 02:5e:c0:00:03:01 --src-ip 10.100.3.2 --dst-ip 10.100.5.2 --count 3" >/dev/null
  sleep $((LISTEN + 2))
  _m0=$(ex gw "cat /run/sekivm-cap-$I1-sandbox.txt" 10); _m1=$(in_ct "$I2" sandbox 'cat /run/sekivm-cap.txt'); _m2=$(ex gw "cat /run/sekivm-cap-$I2-sandbox.txt" 10); _m3=$(ex gw "cat /run/sekivm-cap-$I2-trusted.txt" 10)
  _d="up accept-n2: exit $_c ($_r) id $I2; helpers: ${_e:-ok}; ping each its gateway (0 = answered): $_g; ping across (want 1): $_x; n1's marked frames at its own lan0 (control): $_m0; at n2's sandbox eth0: $_m1; n2's lan0 sandbox: $_m2, trusted: $_m3"
  if [ $_c = 0 ] && [ "$_g" = 'n1 sandbox 0 trusted 0; n2 sandbox 0 trusted 0' ] && [[ $_x == *' 1 and gateway 1; n2 to n1'*' 1' ]] \
    && [[ $_m0 == marker* && $_m0 != 'marker 0 '* ]] && [[ $_m1 == 'marker 0 '* && $_m2 == 'marker 0 '* && $_m3 == 'marker 0 '* ]]; then row vms.two-at-once PASS "$_d"; else row vms.two-at-once FAIL "$_d"; fi
  # vms.stop-one: n1 stops (and, running, is neither renamed nor destroyed); n2 and the default zone
  # VM keep their traffic
  _rr=$(svm rename accept-n2 accept-x); _rc=$?; _dr=$(svm destroy accept-n2 --yes); _dc=$?
  zn "watch $SB $ALLOW $IP" >/dev/null
  in_ct "$I2" sandbox "rm -f /run/sekivm-ping; systemd-run --quiet --collect --unit=sekivm-ping sh -c \"ping -i 0.2 -W 1 10.100.5.1 > /run/sekivm-ping\"" >/dev/null
  sleep 2
  _r=$(svm down accept-n1); _c=$?
  sleep 3
  _reach=$(zn "reach $SB"); zn "unwatch $SB" >/dev/null
  in_ct "$I2" sandbox 'systemctl stop sekivm-ping.service' >/dev/null
  # icmp_seq counts from 1: the numbers not answered, of all sent
  _loss=$(in_ct "$I2" sandbox 'cat /run/sekivm-ping' | sed -n 's/.*icmp_seq=\([0-9]*\).*/\1/p' | sort -n | awk '{ n++; m = $1 } END { print "lost " m - n " of " m + 0 }')
  _h=$(https $SB)
  _gone=$(ex gw "ip netns list | grep -c gwt-$I1-" 10)
  _d="running: rename exit $_rc ($_rr), destroy exit $_dc ($_dr); down accept-n1: exit $_c ($_r), ls: $(vm_state accept-n1), n2: $(vm_state accept-n2); n1's tenants left in the gw VM: $_gone; the default sandbox's watch of https://$ALLOW/: ${_reach:-never down}, now $_h; n2's ping to its gateway: $(echo "$_loss" | oneline)"
  if [ $_rc = 1 ] && [ $_dc = 1 ] && [ $_c = 0 ] && [ "$(vm_state accept-n1)" = stopped ] && [ "$(vm_state accept-n2)" = running ] && [ "$_gone" = 0 ] && [ -z "$_reach" ] && ok23 "$_h" && [[ $_loss == 'lost 0 of '* ]] && [ "${_loss##* }" -ge 10 ]; then
    row vms.stop-one PASS "$_d"; else row vms.stop-one FAIL "$_d"; fi
  # vms.too-big: a start that does not fit is refused with the numbers, and nothing stops
  _mem=$(( $(sysctl -n hw.memsize) >> 30 )); _big=$(( _mem * 3 / 4 ))
  _r1=$(svm create accept-big --memory "${_big}G" --cpus 1); _c1=$?
  _r=$(svm up accept-big); _c=$?
  _st=$(status_json | json_get "len([v for v in s['vms'] if v['state'] == 'running' and v['ctl']])")
  _d="create --memory ${_big}G (of ${_mem} GiB): exit $_c1 $_r1; up: exit $_c: $_r; ls: $(vm_state accept-big); still running: gw and zone $_st, accept-n2 $(vm_state accept-n2)"
  if [ $_c1 = 0 ] && [ $_c = 1 ] && [[ $_r == *"accept-big needs ${_big} GiB of memory and "*" is free: this computer has "*"Nothing was stopped"* ]] && [ "$(vm_state accept-big)" = stopped ] && [ "$_st" = 2 ] && [ "$(vm_state accept-n2)" = running ]; then
    row vms.too-big PASS "$_d"; else row vms.too-big FAIL "$_d"; fi
  # the last named one stops; the gw VM runs on for the default zone VM
  _r=$(svm down accept-n2); _c=$?
  _st=$(status_json | json_get "'%d %d' % (len([v for v in s['vms'] if v['state'] == 'running' and v['ctl']]), len([w for w in s['wires'] if w['relay'] and w['gw'] and w['zone']]))")
  _v=FAIL; [ $_c = 0 ] && [ "$_st" = '2 2' ] && _v=PASS; row vms.down-named "$_v" "down accept-n2: exit $_c ($_r); the gw and the default zone VM running with ctl, wires linked: $_st"
  # vms.slots-most: how many slots this Mac's VMM takes. The gw VM starts again with the most
  # (31: 62 vsock ports), then with 4 again
  _cf=$(svm config vm.zones.max 31); _cfc=$?; _cfr=$(svm config vm.zones.max)
  _r=$(svm restart gw); _c=$?; _r=$(echo "$_r" | tail -n 1)
  _args=$(ps -o args= -p "$(vm_get gw pid)" 2>/dev/null); _np=$(echo "$_args" | grep -o 'virtio-vsock,port=' | wc -l | tr -d ' ')
  _ctl=$(ex gw 'echo ok' 10)
  svm config vm.zones.max 4 >/dev/null
  _r2=$(svm restart gw); _c2=$?; _r2=$(echo "$_r2" | tail -n 1)
  row vms.slots-most INFO "config vm.zones.max 31: exit $_cfc ${_cf}, then $_cfr; restart gw exit $_c ($_r), vfkit has $_np vsock devices, control channel: ${_ctl:-none}; back to 4: restart gw exit $_c2 ($_r2)"
  for _n in accept-n1 accept-n2 accept-x accept-big; do svm destroy "$_n" --yes >/dev/null; done
  _r=$(svm approve accept --withdraw) || note "vms: withdraw: $_r"
  _o=$(gw own-rules 60)
  for _i in $(seq 20); do _h=$(https $SB); ok23 "$_h" && break; sleep 1; done
  ok23 "$_h"; _v=$?; row vms.rules-back "$(verdict_of $_v)" "the image's own rules again: sandbox reaches https://$ALLOW/: $_h; gateway.yml $_o"
}

# vms_rows: named zone VMs are recorded, listed and deleted while both VMs run, and the running
# ones are not touched (Issue #101). accept.sh and accept-gw.sh
vms_rows() {
  svm destroy accept-a --yes >/dev/null # left by a run that stopped half-way
  svm destroy accept-b --yes >/dev/null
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
  # rename: the name only; the same disk and sizes, and a taken or reserved name changes nothing
  _disk0=$("$SVM" ls --json 2>/dev/null | json_get "''.join(v['disk'] for v in s['vms'] if v['name'] == 'accept-a')")
  _r1=$(svm rename accept-a accept-b); _c1=$?
  _seen=$("$SVM" ls --json 2>/dev/null | json_get "'; '.join('%s %s %s' % (v['name'], v['disk'], v.get('memory_mib')) for v in s['vms'] if v['name'].startswith('accept-'))")
  _r2=$(svm rename accept-b zone); _c2=$?
  _r3=$(svm rename zone accept-c); _c3=$?
  _r4=$(svm rename accept-b accept-a); _c4=$?
  _d="rename: exit $_c1 $_r1; listed: $_seen; to zone: exit $_c2 $_r2; the default one: exit $_c3 $_r3; back: exit $_c4"
  if [ "$_c1" = 0 ] && [ -n "$_disk0" ] && [ "$_seen" = "accept-b $_disk0 4096" ] && [ "$_c2" = 1 ] && [ "$_c3" = 1 ] && [ "$_c4" = 0 ]; then
    row vms.rename PASS "$_d"; else row vms.rename FAIL "$_d"; fi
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
