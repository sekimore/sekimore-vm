#!/usr/bin/env bash
# Builds the gw and zone VM images on Linux with QEMU (Issue #240): what sekimore/sekimore-images
# publishes. The steps are accept-gw.sh's provisioning, with the same seed, image scripts and files
# pushed over the control channel; QEMU instead of vfkit, vhost-vsock for the control channel.
#
#   image/build/qemu.sh --arch amd64|arm64 --base <genericcloud disk.raw> --go <go binary> --out <dir> [--snapshot <id>] [--work <dir>]
#
# --snapshot 20270101T000000Z: the Debian packages of snapshot.debian.org at that time, in the VMs and
# in the containers' image (apt-snapshot.sh, snapshot-zone.py); the images keep deb.debian.org for later. Without it,
# the mirrors as they are today, as the acceptance kit.
#
# Needs: qemu-system-x86_64 or -aarch64 with its UEFI firmware (ovmf, qemu-efi-aarch64), socat with
# VSOCK, /dev/vhost-vsock, python3, cargo, zstd, and sudo for losetup and mount (the disks are made
# generic after their VMs are off). /dev/kvm when there is one; without it, emulation (hours).
#
# <out>: gw/disk.raw.zst, gw/boot/{vmlinuz,initrd.img,boot.json}, zone/disk.raw.zst, licences.tsv,
# files.json (per file: sha256, size, data_size), keys.txt (names of key files left, for review),
# provision-<vm>.log, inventory-<vm>.tsv, go-modules.tsv (the Go modules of Compose and buildx).
#
# --gw-deb <dir> --gw-sums-sha256 <sha256>: the gw VM installs <dir>/sekimore-gw.deb, which
# gw-cross.sh cross-built from the same pin, instead of building sekimore-gw (Issue #257: the arm64
# images, built under emulation). <sha256> is that of <dir>/SHA256SUMS, which checks the package,
# gw-cross.txt and inventory-gw-build.tsv. The toolchain rows go into licences.tsv (and so into what
# sources.py fetches), gw-cross.txt to <out>.
# shellcheck disable=SC2016,SC2034,SC2154,SC2024 # guest commands expand in the guest; STAGE_* and QEMU_* are set and read by eval; keys.txt is written as this user
set -euo pipefail

ARCH='' BASE='' GO='' OUT='' WORK='' SNAPSHOT='' GW_DEB='' GW_SUMS=''
while [ $# -gt 0 ]; do
  case $1 in
    --arch) ARCH=$2; shift ;;
    --base) BASE=$2; shift ;;
    --go) GO=$2; shift ;;
    --out) OUT=$2; shift ;;
    --work) WORK=$2; shift ;;
    --snapshot) SNAPSHOT=$2; shift ;;
    --gw-deb) GW_DEB=$2; shift ;;
    --gw-sums-sha256) GW_SUMS=$2; shift ;;
    *) echo "usage: qemu.sh --arch amd64|arm64 --base <disk.raw> --go <go> --out <dir> [--snapshot <id>] [--work <dir>] [--gw-deb <dir> --gw-sums-sha256 <sha256>]" >&2; exit 2 ;;
  esac
  shift
done
[ -n "$ARCH" ] && [ -f "$BASE" ] && [ -x "$GO" ] && [ -n "$OUT" ] || { echo "qemu.sh: --arch, --base, --go and --out are needed" >&2; exit 2; }
GW_DEB_SHA256=''
if [ -n "$GW_DEB$GW_SUMS" ]; then
  # every file of gw-cross.sh's that goes on: SHA256SUMS, checked against the sha256 given apart
  # from the files, names exactly them
  [[ $GW_SUMS =~ ^[0-9a-f]{64}$ ]] && [ -d "$GW_DEB" ] || { echo "qemu.sh: --gw-deb <dir> needs --gw-sums-sha256 <sha256>" >&2; exit 2; }
  echo "$GW_SUMS  $GW_DEB/SHA256SUMS" | sha256sum -c --quiet || { echo "qemu.sh: $GW_DEB/SHA256SUMS is not $GW_SUMS" >&2; exit 1; }
  [ "$(awk '{ print $2 }' "$GW_DEB/SHA256SUMS" | sort | paste -sd' ' -)" = "gw-cross.txt inventory-gw-build.tsv sekimore-gw.deb" ] \
    || { echo "qemu.sh: $GW_DEB/SHA256SUMS does not name exactly the package, gw-cross.txt and inventory-gw-build.tsv" >&2; exit 1; }
  (cd "$GW_DEB" && sha256sum -c --quiet SHA256SUMS) || { echo "qemu.sh: $GW_DEB: a file is not the one SHA256SUMS names" >&2; exit 1; }
  GW_DEB_SHA256=$(awk '$2 == "sekimore-gw.deb" { print $1 }' "$GW_DEB/SHA256SUMS")
fi
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
WORK=${WORK:-$(mktemp -d)}
mkdir -p "$OUT" "$WORK"
OUT=$(cd "$OUT" && pwd) WORK=$(cd "$WORK" && pwd)
PY=python3 CTL=$REPO/test/accept/ctl.py SPIKE=$REPO/spike/win-cable
PROV=$WORK/prov R=$WORK/results DISKS=$WORK/disks
mkdir -p "$PROV" "$R" "$DISKS"
WIRE_MTU=65520
TIMEOUT=${PROVISION_TIMEOUT:-2400}

die() { echo "qemu.sh: $*" >&2; exit 1; }
note() { echo "== $*"; }
sha256() { sha256sum "$1" | cut -d' ' -f1; }
tail_of() { [ -f "$1" ] && tail -n "${2:-3}" "$1" 2>/dev/null | tr -d '\r' | tr '\n' '|' | sed 's/|$//; s/|/ | /g'; }
prov_ex() { "$PY" "$CTL" "$PROV/$1.sock" "${3:-20}" "$2" 2>&1; }
pin_get() { "$PY" -c 'import json, sys; p = json.load(open(sys.argv[1])); print(eval(sys.argv[2]))' "$1" "$2"; }

# as the kit (test/accept/accept-gw.sh, lib.sh): the wires, the disks' sizes, the NIC's MAC
vm_wires() {
  case $1 in
    gw) echo a:1024:02:5e:c0:00:01:01,b:1026:02:5e:c0:00:02:01 ;;
    zone) echo a:1024:02:5e:c0:00:01:02,b:1026:02:5e:c0:00:02:02 ;;
  esac
}
vm_disk_gb() { case $1 in gw) echo 8 ;; zone) echo 20 ;; esac; }
nic_mac() { case $1 in gw) echo 02:5e:c0:00:00:01 ;; zone) echo 02:5e:c0:00:00:03 ;; esac; }
vm_cid() { case $1 in gw) echo 3 ;; zone) echo 4 ;; esac; }

# the files the kit pushes (agent_files, sync_files) and take_boot
# shellcheck source=SCRIPTDIR/../../test/accept/enter.sh
. "$REPO/test/accept/enter.sh"
# shellcheck source=SCRIPTDIR/../../test/accept/sync.sh
. "$REPO/test/accept/sync.sh"
# shellcheck source=SCRIPTDIR/../../test/accept/boot.sh
. "$REPO/test/accept/boot.sh"

# push_file <socket> <file> <path in the guest> <mode>: as accept-gw.sh's; prints the error
push_file() {
  _b=$(base64 < "$2" | tr -d '\n'); _want=$(sha256 "$2"); _i=0
  _o=$("$PY" "$CTL" "$1" 20 "mkdir -p ${3%/*} && : > $3.b64" 2>&1) || { echo "$3: mkdir: $_o"; return; }
  while [ $_i -lt ${#_b} ]; do
    _o=$("$PY" "$CTL" "$1" 20 "printf %s ${_b:$_i:48000} >> $3.b64" 2>&1) || { echo "$3: write: $_o"; return; }
    _i=$((_i + 48000))
  done
  _o=$("$PY" "$CTL" "$1" 20 "base64 -d $3.b64 > $3 && rm -f $3.b64 && chmod $4 $3 && sha256sum $3" 2>&1)
  case $_o in "$_want "*) ;; *) echo "$3: check: $_o" ;; esac
}

case $ARCH in
  amd64) GOARCH=amd64 QEMU=qemu-system-x86_64 MACHINE=q35
    FW_CODE=/usr/share/OVMF/OVMF_CODE_4M.fd FW_VARS=/usr/share/OVMF/OVMF_VARS_4M.fd ;;
  arm64) GOARCH=arm64 QEMU=qemu-system-aarch64 MACHINE=virt,gic-version=max
    FW_CODE=/usr/share/AAVMF/AAVMF_CODE.fd FW_VARS=/usr/share/AAVMF/AAVMF_VARS.fd ;;
  *) die "--arch amd64 or arm64" ;;
esac
command -v "$QEMU" >/dev/null || die "no $QEMU"
[ -f "$FW_CODE" ] && [ -f "$FW_VARS" ] || die "no UEFI firmware at $FW_CODE"
[ -e /dev/vhost-vsock ] || die "no /dev/vhost-vsock: sudo modprobe vhost_vsock"
HOST_GOARCH=$(case $(uname -m) in x86_64) echo amd64 ;; aarch64) echo arm64 ;; esac)
if [ -w /dev/kvm ] && [ "$HOST_GOARCH" = "$GOARCH" ]; then ACCEL="-accel kvm -cpu host"
else ACCEL="-accel tcg,thread=multi -cpu max"; TIMEOUT=${PROVISION_TIMEOUT:-18000}; note "no KVM: emulation, up to ${TIMEOUT}s"; fi

# --- the tools -------------------------------------------------------------------------------------
note "building sekimore-vm and sekivm-cable"
(cd "$REPO" && cargo build --release --locked -p sekimore-vm) > "$R/cargo.log" 2>&1 || die "cargo build: $(tail_of "$R/cargo.log" 5)"
SVM=$REPO/target/release/sekimore-vm
TOOL=$WORK/sekivm-cable GUEST_BIN=$WORK/sekivm-cable-linux-$GOARCH
for t in "$HOST_GOARCH:$TOOL" "$GOARCH:$GUEST_BIN"; do
  (cd "$SPIKE" && GOTOOLCHAIN=local CGO_ENABLED=0 GOOS=linux GOARCH=${t%%:*} GOFLAGS=-modcacherw \
    GOPATH=$WORK/gopath GOCACHE=$WORK/gopath/cache "$GO" build -trimpath -ldflags=-s -o "${t#*:}" .) \
    > "$R/go.log" 2>&1 || die "go build ${t%%:*}: $(tail_of "$R/go.log" 3)"
done

# --- the inputs of the image stage: the product's gateway.yml (no names allowed), the sekimore-gw pin
GW_YML=$WORK/gateway.yml PIN_ENV=$WORK/pin.env
"$SVM" gw-config > "$GW_YML" || die "sekimore-vm gw-config"
GW_PIN=$REPO/third_party/sekimore-gw/pin.json
printf 'COMMIT=%s\nTARBALL_URL=%s\nTARBALL_SHA256=%s\n' "$(pin_get "$GW_PIN" 'p["commit"]')" \
  "$(pin_get "$GW_PIN" 'p["tarball_url"]')" "$(pin_get "$GW_PIN" 'p["tarball_sha256"]')" > "$PIN_ENV"
if [ -n "$GW_DEB" ]; then
  # provision.sh installs the given package, checked against this sha256, the commit it was made
  # from, and the Debian version of the rustc that made it; DEB_FROM for its result line
  _from=$(sed -n 's/^rustc: \(rustc [^ ]*\).*/\1/p' "$GW_DEB/gw-cross.txt" | head -n 1 | tr -cd 'A-Za-z0-9 .+~-')
  _rustc=$(sed -n 's/^rustc package: //p' "$GW_DEB/gw-cross.txt" | head -n 1 | tr -cd 'A-Za-z0-9.+~:-')
  _commit=$(sed -n 's/^commit: //p' "$GW_DEB/gw-cross.txt" | head -n 1 | tr -cd '0-9a-f')
  [ -n "$_from" ] && [ -n "$_rustc" ] || die "$GW_DEB/gw-cross.txt names no rustc"
  [ "$_commit" = "$(pin_get "$GW_PIN" 'p["commit"]')" ] || die "$GW_DEB/sekimore-gw.deb was made from ${_commit:-?}, not the pinned sekimore-gw"
  printf 'DEB_SHA256=%s\nDEB_FROM=%s on amd64\nDEB_RUSTC=%s\nDEB_COMMIT=%s\n' "$GW_DEB_SHA256" "$_from" "$_rustc" "$_commit" >> "$PIN_ENV"
  cp "$GW_DEB/inventory-gw-build.tsv" "$GW_DEB/gw-cross.txt" "$OUT/"
  note "the gw VM installs the cross-built sekimore-gw ($_from on amd64), sha256 $GW_DEB_SHA256"
fi

# --- the disks and the provisioning boots -----------------------------------------------------------
CPUS=$(( $(nproc) / 2 )); [ "$CPUS" -lt 1 ] && CPUS=1
PIDS=''
cleanup() { for p in $PIDS; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT
for vm in gw zone; do
  d=$DISKS/$vm; mkdir -p "$d"
  cp --sparse=always "$BASE" "$d/disk.raw"
  truncate -s "$(vm_disk_gb $vm)G" "$d/disk.raw"
  [ -z "$SNAPSHOT" ] || sudo bash "$HERE/apt-snapshot.sh" "$d/disk.raw" "$WORK/mnt-$vm" "$SNAPSHOT" > "$R/apt-snapshot-$vm.log" 2>&1 \
    || die "apt-snapshot.sh $vm: $(tail_of "$R/apt-snapshot-$vm.log")"
  cp "$FW_VARS" "$d/efi-vars.fd"
  "$TOOL" seed -out "$d/seed.iso" -vm "$vm" -mtu "$WIRE_MTU" -bin "$GUEST_BIN" -wires "$(vm_wires $vm)" > "$R/seed-$vm.log" 2>&1 || die "seed $vm: $(tail_of "$R/seed-$vm.log")"
  # shellcheck disable=SC2086 # ACCEL is words
  "$QEMU" -machine "$MACHINE" $ACCEL -smp "$CPUS" -m 2048 -nographic -no-reboot \
    -drive "if=pflash,format=raw,readonly=on,file=$FW_CODE" -drive "if=pflash,format=raw,file=$d/efi-vars.fd" \
    -drive "if=virtio,format=raw,file=$d/disk.raw" -drive "if=virtio,format=raw,readonly=on,file=$d/seed.iso" \
    -netdev user,id=n0 -device "virtio-net-pci,netdev=n0,mac=$(nic_mac $vm)" \
    -device "vhost-vsock-pci,guest-cid=$(vm_cid $vm)" -device virtio-rng-pci \
    -serial "file:$d/com1.log" -monitor none > "$d/qemu.log" 2>&1 < /dev/null &
  eval "QEMU_$vm=$!"; PIDS="$PIDS $!"
  socat "UNIX-LISTEN:$PROV/$vm.sock,fork" "VSOCK-CONNECT:$(vm_cid $vm):1025" 2> "$R/socat-$vm.log" &
  PIDS="$PIDS $!"
done

# start_image <vm>: the image stage, as accept-gw.sh's start_image; prints the error
start_image() {
  _s=$PROV/$1.sock _dir=/opt/sekivm/image
  _p=$REPO/image/$1/provision.sh
  if [ -n "$SNAPSHOT" ] && [ "$1" = zone ]; then
    _p=$WORK/zone-provision.sh
    "$PY" "$HERE/snapshot-zone.py" "$REPO/image/zone/provision.sh" "$SNAPSHOT" > "$_p" 2>&1 || { echo "snapshot-zone.py: $(tail -n 1 "$_p")"; return; }
  fi
  _e=$(push_file "$_s" "$_p" $_dir/provision.sh 0755
    if [ "$1" = gw ]; then
      push_file "$_s" "$GW_YML" $_dir/gateway.yml 0644
      push_file "$_s" "$PIN_ENV" $_dir/pin.env 0644
      [ -z "$GW_DEB" ] || push_file "$_s" "$GW_DEB/sekimore-gw.deb" $_dir/sekimore-gw.deb 0644
      push_file "$_s" "$REPO/image/gw/boot.sh" $_dir/boot.sh 0755
    fi
    if [ "$1" = zone ]; then push_sync "$_s"; fi
    push_agent "$_s")
  [ -z "$_e" ] || { echo "$_e"; return; }
  _e=$(prov_ex "$1" "systemd-run --quiet --collect --unit=sekivm-image bash $_dir/provision.sh" 20) || echo "systemd-run: $_e"
}

t0=$(date +%s) STAGE_gw=provision STAGE_zone=provision DONE=''
while :; do
  left=''
  for vm in gw zone; do case " $DONE " in *" $vm "*) ;; *) left="$left $vm" ;; esac; done
  [ -n "$left" ] || break
  [ $(( $(date +%s) - t0 )) -lt "$TIMEOUT" ] || die "not done in ${TIMEOUT}s:$left; $(tail_of "$DISKS/gw/com1.log") $(tail_of "$DISKS/zone/com1.log")"
  sleep 5
  for vm in $left; do
    eval "_pid=\$QEMU_$vm _st=\$STAGE_$vm"
    kill -0 "$_pid" 2>/dev/null || die "$vm: QEMU exited during $_st: $(tail_of "$DISKS/$vm/qemu.log") $(tail_of "$DISKS/$vm/com1.log")"
    if [ "$_st" = provision ]; then
      _g=$(prov_ex "$vm" 'cat /var/lib/sekivm/provisioned 2>/dev/null' 10) || continue
      case $_g in
        ok*) note "$vm provisioned after $(( $(date +%s) - t0 ))s: $_g" ;;
        FAIL*) prov_ex "$vm" 'cat /var/log/sekivm-provision.log' 20 > "$OUT/provision-$vm.log"; die "$vm provisioning: $_g" ;;
        *) continue ;;
      esac
      _e=$(start_image "$vm"); [ -z "$_e" ] || die "$vm image stage: $_e"
      eval "STAGE_$vm=image"
      continue
    fi
    _g=$(prov_ex "$vm" "cat /var/lib/sekivm/$vm-image 2>/dev/null" 10) || continue
    case $_g in
      ok*) ;;
      FAIL*) prov_ex "$vm" "cat /var/log/sekivm-$vm-image.log" 20 > "$OUT/provision-$vm.log"; die "$vm image: $_g" ;;
      *) continue ;;
    esac
    note "$vm image after $(( $(date +%s) - t0 ))s: $_g"
    prov_ex "$vm" "cat /var/log/sekivm-$vm-image.log" 20 > "$OUT/provision-$vm.log" || true
    if [ "$vm" = gw ]; then
      mkdir -p "$OUT/gw"
      _e=$(take_boot "$OUT/gw/boot"); [ -z "$_e" ] || die "the gw's kernel and initrd: $_e"
      note "$(cat "$OUT/gw/kernel.txt")"
    fi
    # what is in it, from inside: the packages, their sources and licences
    _e=$(push_file "$PROV/$vm.sock" "$HERE/inventory.sh" /opt/sekivm/inventory.sh 0755)
    [ -z "$_e" ] || die "$vm inventory: $_e"
    prov_ex "$vm" "bash /opt/sekivm/inventory.sh $vm" 600 > "$OUT/inventory-$vm.tsv" || die "$vm inventory: $(tail -n 3 "$OUT/inventory-$vm.tsv")"
    # Compose and buildx, as they are in the app layer: their Go modules, whose sources and licence
    # texts sources.py takes
    if [ "$vm" = zone ]; then
      : > "$OUT/go-modules.tsv"
      for p in docker-compose docker-buildx; do
        "$PY" "$CTL" "$PROV/zone.sock" 120 "cat /opt/sekimore/libexec/plugins/$p" > "$WORK/$p" 2> "$R/$p.err" || die "$p out of the zone VM: $(tail_of "$R/$p.err")"
        "$GO" version -m "$WORK/$p" | "$PY" "$HERE/files.py" gomods "$p" > "$WORK/$p.mods" || die "go version -m $p"
        # a program built from vendor/ carries no sums: those from sum.golang.org, through Go
        "$PY" "$HERE/files.py" gosums "$GO" "$WORK/gomodcache-$p" < "$WORK/$p.mods" >> "$OUT/go-modules.tsv" 2> "$R/$p.sums" \
          || die "the sums of $p's modules: $(tail_of "$R/$p.sums")"
      done
      # a row each in the licence list; the texts are in the source artifact (go-licences/)
      cut -f2,3 "$OUT/go-modules.tsv" | sort -u | awk -F'\t' '{ printf "layer\t%s\t%s\t%s\t%s\tNOASSERTION\t\n", $1, $2, $1, $2 }' > "$OUT/inventory-go.tsv"
    fi
    prov_ex "$vm" 'rm -rf /opt/sekivm/inventory.sh; systemctl poweroff' 10 > /dev/null || true
    DONE="$DONE $vm"
  done
done
for vm in gw zone; do
  eval "_pid=\$QEMU_$vm"
  for _ in $(seq 90); do kill -0 "$_pid" 2>/dev/null || break; sleep 1; done
  kill -0 "$_pid" 2>/dev/null && die "$vm did not power off in 90s"
  wait "$_pid" || die "$vm: QEMU exited with $? at the poweroff: $(tail_of "$DISKS/$vm/qemu.log")"
done
cleanup; PIDS=''
rm -f "$OUT/gw/kernel.txt"

# --- generic disks: nothing of this build that must differ between computers ------------------------
note "making the disks generic"
: > "$OUT/keys.txt"
for vm in gw zone; do
  sudo bash "$HERE/generic.sh" "$DISKS/$vm/disk.raw" "$WORK/mnt-$vm" >> "$OUT/keys.txt" || die "generic.sh $vm"
done

# --- the files -------------------------------------------------------------------------------------
note "compressing"
for vm in gw zone; do
  mkdir -p "$OUT/$vm"
  "$PY" "$HERE/files.py" record "$DISKS/$vm/disk.raw" "$vm/disk.raw" >> "$WORK/files.tsv"
  zstd -q -T0 -10 --sparse -o "$OUT/$vm/disk.raw.zst" "$DISKS/$vm/disk.raw"
done
for f in vmlinuz initrd.img boot.json; do "$PY" "$HERE/files.py" record "$OUT/gw/boot/$f" "gw/boot/$f" >> "$WORK/files.tsv"; done
cat "$OUT"/inventory-*.tsv | "$PY" "$HERE/files.py" licences > "$OUT/licences.tsv"
"$PY" "$HERE/files.py" record "$OUT/licences.tsv" licences.tsv >> "$WORK/files.tsv"
"$PY" "$HERE/files.py" json < "$WORK/files.tsv" > "$OUT/files.json"
note "done: $(du -sh "$OUT" | cut -f1) in $OUT"
