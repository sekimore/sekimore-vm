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
# shellcheck disable=SC2016,SC2086,SC2012,SC2015,SC2010,SC2116,SC2329
set -u

REPROVISION=0
WORK=${WORK:-$HOME/.sekimore-vm-accept}
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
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

SPIKE=$REPO/spike/win-cable
GO_VERSION=1.25.14
IMAGE_URL=https://cloud.debian.org/images/cloud/trixie/latest
IMAGE_TAR=debian-13-genericcloud-arm64.tar.xz
WIRE_MTU=65520
DISK_GB=8
PROVISION_TIMEOUT=${PROVISION_TIMEOUT:-1500}
SCAN_TO=${SCAN_TO:-2048}
PY=${PYTHON:-python3}
CTL=$HERE/ctl.py

VMS="gw zone"
WIRES="a b"
# the disks as the runtime expects them (crates/service/src/config.rs): wire a on vsock 1024,
# wire b on 1026, the control channel on 1025; the gw VM keeps its provisioning NIC as its WAN
nic_mac() { case $1 in gw) echo 02:5e:c0:00:00:01 ;; zone) echo 02:5e:c0:00:00:03 ;; esac; }
vm_wires() {
  case $1 in
    gw) echo a:1024:02:5e:c0:00:01:01:10.100.1.1/24,b:1026:02:5e:c0:00:02:01:10.100.2.1/24 ;;
    zone) echo a:1024:02:5e:c0:00:01:02:10.100.1.2/24,b:1026:02:5e:c0:00:02:02:10.100.2.2/24 ;;
  esac
}
vm_ip() { # vm wire
  case $1.$2 in gw.a) echo 10.100.1.1 ;; gw.b) echo 10.100.2.1 ;; zone.a) echo 10.100.1.2 ;; zone.b) echo 10.100.2.2 ;; esac
}

VMHOME=$WORK/home
DISKS=$WORK/vm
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
exec > >(tee -a "$R/run.log") 2>&1

note() { echo "== $*"; }
row() { # step result detail
  _d=$(printf '%s' "$3" | tr '\n\r\t' '   ' | tr -s ' ' | sed -e 's/^ //' -e 's/ $//')
  echo "$1 $2 $_d" >> "$ROWS"
  printf '%-5s %-28s %s\n' "$2" "$1" "$_d"
}
meta() { echo "$*" >> "$META"; }
notes() { echo "$*" >> "$NOTES"; }
die() { echo "accept.sh: $*" >&2; row run FAIL "$*"; finish 1; }
tail_of() { [ -f "$1" ] && tail -n "${2:-3}" "$1" 2>/dev/null | tr -d '\r' | tr '\n' '|' | sed 's/|$//; s/|/ | /g'; }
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
FINISHED=0
finish() {
  _rc=$1
  FINISHED=1
  for p in $PROV_PIDS $LISTEN_PID; do kill -9 "$p" 2>/dev/null; done
  for vm in $VMS; do
    cp "$VMHOME/log/$vm-com1.log" "$R/$vm-com1.log" 2>/dev/null
    cp "$VMHOME/log/$vm-vfkit.err" "$R/$vm-vfkit.err" 2>/dev/null
  done
  cp "$VMHOME/log/daemon.log" "$R/daemon.log" 2>/dev/null
  cp "$VMHOME/log/gw-gvproxy.log" "$R/gw-gvproxy.log" 2>/dev/null
  if [ -x "$TOOL" ]; then
    _lan=; [ -n "${HOST_IP:-}" ] && _lan="-mask $HOST_IP=<host-lan>"
    [ -n "${LAN_GW:-}" ] && _lan="$_lan -mask $LAN_GW=<lan-gateway>"
    # shellcheck disable=SC2086 # the masks, split on purpose
    "$TOOL" summary -out "$R/summary.md" -title "sekimore-vm slice 1b: up / status / down on macOS (Issue #59)" \
      -meta "$META" -rows "$ROWS" -notes "$NOTES" -mask "$HOME=<home>" -mask "$(hostname -s)=<computer>" \
      -mask "$(id -un)=<user>" $_lan
  else
    # no helper: a plain table, masked the same way
    { echo "# sekimore-vm slice 1b: up / status / down on macOS (Issue #59)"; echo
      echo "| step | result | detail |"; echo "|---|---|---|"
      while read -r s r d; do echo "| $s | $r | $(printf '%s' "$d" | sed 's/|/\\|/g') |"; done < "$ROWS"
    } | sed -e "s|$HOME|<home>|g" -e "s|$(hostname -s)|<computer>|g" > "$R/summary.md"
  fi
  grep -q '^[^ ]* FAIL' "$ROWS" && _rc=1
  exit "$_rc"
}
trap 'echo "interrupted"; row run FAIL "interrupted"; [ -n "${SVM:-}" ] && "$SVM" down >/dev/null 2>&1; finish 1' INT TERM
# any other early exit (set -u, a failed command in a subshell that ended the script) still
# writes summary.md, with the end of the log: the run on the self-hosted Mac shows nothing else
on_exit() {
  _x=$?
  [ "$FINISHED" = 1 ] && return
  row run FAIL "accept.sh ended early (exit $_x): $(tail_of "$R/run.log" 4)"
  [ -n "${SVM:-}" ] && "$SVM" down >/dev/null 2>&1
  finish 1
}
trap on_exit EXIT

mkdir -p "$WORK/bin" "$WORK/dl" "$WORK/image" "$DISKS" "$PROV" || die "cannot create $WORK"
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
    _want=$(curl -fsSL --proto '=https' 'https://go.dev/dl/?mode=json&include=all' | "$PY" -c 'import json, sys
n = sys.argv[1]
print(next((f["sha256"] for r in json.load(sys.stdin) for f in r["files"] if f["filename"] == n), ""))' "$_tgz")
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
  rm -rf "$WORK/image/x" && mkdir -p "$WORK/image/x"
  tar -xf "$WORK/dl/$IMAGE_TAR" -C "$WORK/image/x" || die "extracting $IMAGE_TAR failed"
  mv "$WORK/image/x/disk.raw" "$BASE" || die "no disk.raw in $IMAGE_TAR"
  rm -rf "$WORK/image/x" "$WORK/dl/$IMAGE_TAR"
fi
meta "VM image: Debian 13 genericcloud arm64 ($IMAGE_URL)"

# --- the runtime's environment ------------------------------------------------------------------
export SEKIMORE_VM_HOME=$VMHOME SEKIMORE_VM_DISKS=$DISKS SEKIMORE_VM_VFKIT=$VFKIT SEKIMORE_VM_GVPROXY=$GVPROXY
"$SVM" down >/dev/null 2>&1   # a daemon left by an earlier run of this script

# --- disks: the spike's seed method (copy, cloud-init seed, one provisioning boot) ---------------
TODO=
for vm in $VMS; do
  d=$DISKS/$vm
  mkdir -p "$d"
  _was=1500; [ -f "$d/wire-mtu.txt" ] && _was=$(cat "$d/wire-mtu.txt")
  if [ "$REPROVISION" = 1 ] || [ "$_was" != "$WIRE_MTU" ] || [ ! -f "$d/provisioned.ok" ] || [ ! -f "$d/disk.raw" ]; then
    rm -f "$d/provisioned.ok" "$d/disk.raw" "$d/efi-vars" "$d/seed.iso"
    echo "$WIRE_MTU" > "$d/wire-mtu.txt"
    cp -c "$BASE" "$d/disk.raw" 2>/dev/null || cp "$BASE" "$d/disk.raw" || die "disk copy for $vm failed"
    "$PY" -c 'import os, sys; os.truncate(sys.argv[1], int(sys.argv[2]) << 30)' "$d/disk.raw" "$DISK_GB" || die "disk grow for $vm failed"
    _o=$("$TOOL" seed -out "$d/seed.iso" -vm "$vm" -mtu "$WIRE_MTU" -bin "$GUEST_BIN" -wires "$(vm_wires "$vm")" 2>&1) || die "seed for $vm: $_o"
    TODO="$TODO $vm"
  else
    row "$vm.provision" INFO "reused the provisioned disk; --reprovision to redo"
  fi
done
# vfkit's command line for the provisioning boot: the runtime's, plus the seed and a vz NAT NIC
prov_args() {
  _d=$DISKS/$1
  echo --cpus 2 --memory 2048 --bootloader "efi,variable-store=$_d/efi-vars,create" \
    --device "virtio-blk,path=$_d/disk.raw" --device "virtio-blk,path=$_d/seed.iso,readonly" \
    --device "virtio-net,nat,mac=$(nic_mac "$1")" --device virtio-rng \
    --device "virtio-serial,logFilePath=$_d/com1-provision.log" \
    --device "virtio-vsock,port=1025,socketURL=$PROV/$1.sock,connect"
}
if [ -n "$TODO" ]; then
  note "provisioning boot:$TODO (up to ${PROVISION_TIMEOUT}s)"
  for vm in $TODO; do
    rm -f "$PROV/$vm.sock" "$DISKS/$vm/com1-provision.log"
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
      _g=$(prov_ex "$vm" 'cat /var/lib/sekivm/provisioned 2>/dev/null' 10)
      case $_g in
        ok*|FAIL*)
          _s=$(( $(date +%s) - t0 ))
          case $_g in
            ok*) row "$vm.provision" PASS "${_s}s: $_g"; echo "$_g" > "$DISKS/$vm/provisioned.ok" ;;
            *) row "$vm.provision" FAIL "${_s}s: $_g" ;;
          esac
          prov_ex "$vm" 'systemctl poweroff' 10 >/dev/null
          pending=$(echo "$pending" | tr ' ' '\n' | grep -vx "$vm" | tr '\n' ' ') ;;
      esac
    done
    pending=$(echo $pending)
  done
  for vm in $pending; do row "$vm.provision" FAIL "not done in ${PROVISION_TIMEOUT}s; $(tail_of "$DISKS/$vm/com1-provision.log")"; done
  for vm in $TODO; do
    eval "_p=\$PROV_$vm"
    wait_gone 90 "$_p" >/dev/null || { kill "$_p" 2>/dev/null; sleep 6; kill -9 "$_p" 2>/dev/null; }
    cp "$DISKS/$vm/com1-provision.log" "$R/$vm-com1-provision.log" 2>/dev/null
  done
  PROV_PIDS=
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
    row "$vm.ctl" FAIL "no control channel; serial: $(tail_of "$VMHOME/log/$vm-com1.log")"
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

# --- down.clean: nothing left after down, disks kept, a second up works -------------------------
# the daemon by its pid too: its path may be spelled differently from $SVM
BEFORE=$( { ours; status_json | json_get "s['daemon']['pid']"; } | tr ' ' '\n' | grep . | sort -un | tr '\n' ' ')
_nb=$(echo $BEFORE | wc -w | tr -d ' ')
_r=$(svm down); _c=$?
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

_r=$(svm down) || row down FAIL "$_r"
# derived: admin.elevated passed (not root) and every process checked (each VM's vfkit, and all
# of the daemon's) ran as this user
if grep -q '^admin.elevated PASS' "$ROWS" && [ -z "$OTHER_USER" ]; then
  row admin.none PASS "admin.elevated passed, and the daemon, guards, vfkit (both VMs) and gvproxy ran as $ME, never as root"
else
  row admin.none FAIL "admin.elevated: $(grep '^admin.elevated' "$ROWS" | cut -d' ' -f2); as another user:${OTHER_USER:- none}"
fi
finish 0
