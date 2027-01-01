#!/usr/bin/env bash
# sekimore-vm acceptance, slice 2 on macOS (Issue #79): the gw VM image with sekimore-gw and the
# zone VM image with Incus, on Apple silicon. The rows are accept-gw.ps1's (Windows), named alike;
# a row that has no counterpart here is INFO and says why.
#
#   bash test/accept/accept-gw.sh [--images fetched|built] [--reprovision] [--redo-changed] [--images-only] [--remove-disks] [--work DIR] [--results DIR]
#
# --images fetched (the default): the images that third_party/vm-images/pin.json pins, taken by
# `sekimore-vm fetch` (Issue #240); while it pins none for this Mac, they are built as with
# --images built. The kit's gateway.yml goes into the gw VM after the up.
# The images are made by the same scripts as on Windows (image/gw/provision.sh and boot.sh,
# image/zone/provision.sh), in Debian's arm64 image, by the pinned vfkit. Its own disks (vm-gw/ in
# the work folder), so slice 1b's stay as they are; --remove-disks removes them at the end. --images-only
# stops when they are made. A finished zone disk whose recipe has changed is redone only with
# --reprovision, or with --redo-changed, which is for a runner: nobody works in its zones.
# The environment variables are accept.sh's, and RESTART_ROUNDS (3). See README.md.
#
# macOS bash 3.2 and BSD tools. Needs python3.
# Guest commands are single-quoted on purpose (they expand in the guest); lists of words are split
# on purpose; the variables of lib.sh and boot.sh are set here.
# shellcheck disable=SC2016,SC2086,SC2015,SC2034,SC2329,SC2319,SC2154,SC2001
set -u

REPROVISION=0
REDO_CHANGED=0
REMOVE_DISKS=0
IMAGES=${IMAGES:-fetched}
IMAGES_ONLY=0
WORK=${WORK:-$HOME/.sekimore-vm-accept}
HERE=$(cd "$(dirname "$0")" && pwd)
RESULTS=$HERE/results
while [ $# -gt 0 ]; do
  case $1 in
    --reprovision) REPROVISION=1 ;;
    --redo-changed) REDO_CHANGED=1 ;;
    --images-only) IMAGES_ONLY=1 ;;
    --remove-disks) REMOVE_DISKS=1 ;;
    --images) IMAGES=$2; shift ;;
    --work) WORK=$2; shift ;;
    --results) RESULTS=$2; shift ;;
    *) echo "usage: accept-gw.sh [--images fetched|built] [--reprovision] [--redo-changed] [--images-only] [--remove-disks] [--work DIR] [--results DIR]" >&2; exit 2 ;;
  esac
  shift
done
case $IMAGES in fetched|built) ;; *) echo "accept-gw.sh: --images fetched or built" >&2; exit 2 ;; esac

SELF=accept-gw.sh
TITLE="sekimore-vm slice 2: the gw and zone VM images on macOS (Issue #79)"
PROVISION_TIMEOUT=${PROVISION_TIMEOUT:-2400}
RESTART_ROUNDS=${RESTART_ROUNDS:-3}
VMS="gw zone"
DISKS=$WORK/vm-gw
# allowed on both wires; the trusted-only name on wire b only; the denied name on neither
ALLOW=github.com TRUSTED_ONLY=api.github.com DENIED=example.org

# The gw VM's TAPs get no address: the gateway takes them by MAC (gateway.yml); the zone VM's get
# none either: the containers' config has their addresses.
vm_wires() {
  case $1 in
    gw) echo a:1024:02:5e:c0:00:01:01,b:1026:02:5e:c0:00:02:01 ;;
    zone) echo a:1024:02:5e:c0:00:01:02,b:1026:02:5e:c0:00:02:02 ;;
  esac
}
vm_disk_gb() { case $1 in gw) echo 8 ;; zone) echo 20 ;; esac; }
image_done() { echo "/var/lib/sekivm/$1-image"; }
image_log() { echo "/var/log/sekivm-$1-image.log"; }
GA=10.100.1.1 SB=10.100.1.2 GB=10.100.2.1 TR=10.100.2.2
GA_MAC=02:5e:c0:00:01:01 SB_MAC=02:5e:c0:00:01:02 TR_MAC=02:5e:c0:00:02:02
# where the rows' helpers go in the guests
GUEST=/opt/sekivm/accept
WA="python3 $GUEST/wire-attack.py"   # in the gw VM; the zone's side is zone.sh attack

# shellcheck source=SCRIPTDIR/lib.sh
. "$HERE/lib.sh"
# shellcheck source=SCRIPTDIR/boot.sh
. "$HERE/boot.sh"
# shellcheck source=SCRIPTDIR/console.sh
. "$HERE/console.sh"
# shellcheck source=SCRIPTDIR/enter.sh
. "$HERE/enter.sh"
# shellcheck source=SCRIPTDIR/sync.sh
. "$HERE/sync.sh"
# shellcheck source=SCRIPTDIR/deny.sh
. "$HERE/deny.sh"
# shellcheck source=SCRIPTDIR/by-hand.sh
. "$HERE/by-hand.sh"

num() { case $1 in ''|*[!0-9.]*|*.*.*) return 1 ;; esac; }
median() { printf '%s\n' "$@" | sort -n | awk '{ v[NR] = $1 } END { if (NR == 0) print 0; else if (NR % 2) print v[(NR + 1) / 2]; else print (v[NR / 2] + v[NR / 2 + 1]) / 2 }'; }
verdict_of() { if [ "$1" = 0 ]; then echo PASS; else echo FAIL; fi; }

# push_file <socket> <file> <path in the guest> <mode>: base64, in pieces; prints the error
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
gw() { ex gw "bash $GUEST/gw.sh $1" "${2:-20}"; }
zn() { ex zone "bash $GUEST/zone.sh $1" "${2:-20}"; }
# atk <arguments>...: wire-attack.py in sandbox, once per argument list
atk() { _c=; for _a in "$@"; do _c="${_c}bash $GUEST/zone.sh attack $_a; "; done; ex zone "$_c" 30; }
ctr() { _v=$(gw "ctr sandbox $1"); case $_v in ''|*[!0-9]*) echo 0 ;; *) echo "$_v" ;; esac; }
# kv <line> <key>: the value of key=... in a gw.sh line (key=[...] or key=word)
kv() {
  _re="(^| )$2=\\[([^]]*)\\]"
  if [[ $1 =~ $_re ]]; then echo "${BASH_REMATCH[2]}"; return; fi
  _re="(^| )$2=([^ ]*)"
  if [[ $1 =~ $_re ]]; then echo "${BASH_REMATCH[2]}"; fi
}
ok23() { case $1 in 'ok 2'[0-9][0-9]*|'ok 3'[0-9][0-9]*) return 0 ;; esac; return 1; }
https() { zn "https $1 $ALLOW $IP" 30; }
first_ip() { echo "$1" | sed -n 's/^ok rcode=0 answers=\([0-9][0-9.]*\).*/\1/p'; }
vm_get() { status_json | json_get "[v for v in s['vms'] if v['name'] == '$1'][0].get('$2')"; }
# verdict <step> <effect: yes|no> <delta> <detail>: an attack row is FAIL when its frames did not
# reach the tenant's lan0 (no guard counter moved: "nothing changed" would prove nothing) or when it
# changed something
verdict() {
  if [ "$3" -le 0 ]; then row "$1" FAIL "the frames did not reach the sandbox tenant's lan0 (no guard counter moved): proves nothing. $4"
  elif [ "$2" = yes ]; then row "$1" FAIL "$4"
  else row "$1" PASS "$4"; fi
}
# zones_rows <what> <arguments> <timeout> <row>...: guest/zones-check.sh in the zone VM as a unit (it
# takes minutes), polled; its rows as zones.<step>. One that it did not print is a FAIL.
zones_rows() {
  _w=$1; _av=$2; _to=$3; shift 3
  _f=/run/sekivm-zones-$_w.txt; _u=sekivm-zones-$_w
  _o=$(ex zone "rm -f $_f; systemd-run --quiet --collect --unit=$_u -p StandardOutput=file:$_f -p StandardError=file:$_f.err bash $GUEST/zones-check.sh $_w $_av" 20) \
    || { row "zones.$_w" FAIL "could not start zones-check.sh: $_o"; return; }
  _end=$(( $(date +%s) + _to ))
  while :; do
    sleep 5
    case $(ex zone "systemctl is-active $_u.service" 10) in active*|activating*) ;; *) break ;; esac
    [ "$(date +%s)" -lt "$_end" ] || break
  done
  ex zone "systemctl stop $_u.service" 30 >/dev/null
  ex zone "cat $_f" 20 > "$R/zones-$_w.txt"
  while read -r _k _s _r _d; do
    [ "$_k" = ROW ] && case $_r in PASS|FAIL|INFO) row "zones.$_s" "$_r" "$_d" ;; esac
  done < "$R/zones-$_w.txt"
  _err=$(ex zone "tail -n 5 $_f.err" 10 | oneline)
  _ended="it did not end within ${_to}s"; grep -q '^DONE' "$R/zones-$_w.txt" && _ended='it ended'
  for _k in "$@"; do
    grep -qE "^ROW $(echo "$_k" | sed 's/\./\\./g') (PASS|FAIL|INFO) " "$R/zones-$_w.txt" ||
      row "zones.$_k" FAIL "not checked: zones-check.sh $_w printed no such row ($_ended): $_err"
  done
}

# the disks go with the run when asked to: also after a failure, but not from under a VM
# after the last `down`. approve/settings.toml is what an older version of the kit left
at_finish() { rm -f "$WORK/approve/settings.toml"; [ "$REMOVE_DISKS" = 0 ] || [ "$DOWN_FAILED" = 1 ] || rm -rf "${DISKS:?}"; [ "$DOWN_FAILED" = 1 ] || rm -rf "${WORK:?}/vm-sizes"; }

assert_host
row windows.only INFO "rows of accept-gw.ps1 that are not here: openvmm.pin (vfkit.pin instead) and host.smart-app-control (Windows only)"
init_kit
GW_PIN=$REPO/third_party/sekimore-gw/pin.json
GW_COMMIT=$(pin_get "$GW_PIN" 'p["commit"]')
[ -n "$GW_COMMIT" ] || die "no commit in $GW_PIN"
meta "sekimore-gw: $(pin_get "$GW_PIN" 'p["repository"]') $GW_COMMIT (third_party/sekimore-gw/pin.json)"

# --- the gw VM's gateway.yml, from the VM definition ----------------------------------------------
GW_YML=$R/gateway.yml
_o=$("$SVM" gw-config --allow "sandbox=$ALLOW" --allow "trusted=$ALLOW,$TRUSTED_ONLY" 2>&1 >"$GW_YML") || die "sekimore-vm gw-config: $_o"
_miss=
for vm in $VMS; do
  for w in $(vm_wires "$vm" | tr ',' ' '); do _m=${w#*:}; grep -qF "mac: \"${_m#*:}\"" "$GW_YML" || _miss="$_miss ${_m#*:}"; done
done
[ -z "$_miss" ]; row gw.config "$(verdict_of $?)" "sekimore-vm gw-config: one tenant per wire; every wire MAC of both VMs' seeds is in it (gateway.yml in the results)${_miss:+; missing:$_miss}"
PIN_ENV=$R/pin.env
printf 'COMMIT=%s\nTARBALL_URL=%s\nTARBALL_SHA256=%s\n' "$GW_COMMIT" "$(pin_get "$GW_PIN" 'p["tarball_url"]')" "$(pin_get "$GW_PIN" 'p["tarball_sha256"]')" > "$PIN_ENV"

# --- which images: fetched by digest (Issue #240), or built here -----------------------------------
FETCHED=
# what the images are made from: a change in any of them is tested with images built here
IMAGE_INPUTS="image spike/vz-wiring/guest crates/cable crates/guest-agent crates/proto crates/sync Cargo.toml Cargo.lock third_party/sekimore-gw"
if [ "$IMAGES" = fetched ]; then
  FETCHED=$(pin_get "$REPO/third_party/vm-images/pin.json" '"".join(t["manifest"] for t in p["targets"] if t["target"] == "aarch64-macos")')
  # images made from other image inputs than this checkout's would not test them: built then
  _made=$(pin_get "$REPO/third_party/vm-images/pin.json" 'p["made_from"]')
  if [ -n "$FETCHED" ]; then
    git -C "$REPO" diff --quiet "$_made" -- $IMAGE_INPUTS 2>/dev/null; _c=$?
    case $_c in
      0) row images.way INFO "fetched: the pinned images $FETCHED (third_party/vm-images/pin.json); --images built to build them here" ;;
      1) FETCHED=; row images.way INFO "built here: the image inputs changed since the pinned images were made ($_made)" ;;
      *) FETCHED=; row images.way INFO "built here: cannot compare the image inputs with $_made, which the pinned images were made from" ;;
    esac
  else
    row images.way INFO "built here: third_party/vm-images/pin.json pins no images for aarch64-macos yet"
  fi
else
  row images.way INFO "built here (--images built)"
fi

# --- disks: the seed method, then each image's second stage in the same provisioning boot --------
# A disk is redone when its recipe changed: the scripts, the seed's wires and MTU, the disk's size,
# and for the gw VM gateway.yml and the sekimore-gw pin.
recipe() {
  [ -z "$FETCHED" ] || { echo "fetched $FETCHED"; return; }
  _x="$(sha256 "$SPIKE/guest/provision.sh") $(sha256 "$REPO/image/$1/provision.sh") $(vm_wires "$1") mtu $WIRE_MTU disk $(vm_disk_gb "$1")"
  [ "$1" = gw ] && _x="$_x $(sha256 "$GW_YML") $(sha256 "$PIN_ENV") $(sha256 "$REPO/image/gw/boot.sh")"
  [ "$1" = zone ] && _x="$_x $(sync_hash)"
  _x="$_x $(agent_hash)"
  echo "$_x"
}
# A person's work is on the zone's disk (Issue #148): a finished one is not deleted unasked.
keep_zone() {
  d=$DISKS/zone
  [ "$REPROVISION$REDO_CHANGED" = 00 ] && [ -f "$d/provisioned.ok" ] && [ -f "$d/disk.raw" ] || return 0
  [ "$(cat "$d/recipe.txt" 2>/dev/null)" != "$(recipe zone)" ] || return 0
  die "no disk was changed: this sekimore-vm makes the zone VM's disk anew, and that deletes everything in the zone (/work, tools, sign-ins): $d/disk.raw. Take out what you want to keep, then run again with --reprovision; or go back to the sekimore-vm you had; or --images built to keep building the images here"
}
keep_zone
TODO=
for vm in $VMS; do
  d=$DISKS/$vm
  mkdir -p "$d"
  if [ "$REPROVISION" = 1 ] || [ "$(cat "$d/recipe.txt" 2>/dev/null)" != "$(recipe "$vm")" ] || [ ! -f "$d/provisioned.ok" ] || [ ! -f "$d/disk.raw" ]; then
    rm -f "${d:?}/provisioned.ok" "${d:?}/disk.raw" "${d:?}/recipe.txt" "${d:?}/efi-vars" "${d:?}/seed.iso" "${d:?}/sizes.json"
    rm -rf "${d:?}/boot"
    # its sizes are decided at the first start; without this mark a disk keeps what it has
    [ "$vm" != zone ] || printf '{"new": true, "disk_mib": %s}' $(($(vm_disk_gb zone) * 1024)) > "$d/sizes.json"
    [ -n "$FETCHED" ] || new_disk "$vm" "$(vm_disk_gb "$vm")" "$(vm_wires "$vm")"
    TODO="$TODO $vm"
  else
    row "$vm.provision" INFO "reused the provisioned disk (same recipe); --reprovision to redo"
  fi
done

# start_image <vm>: the image stage, once the guest provisioning is done; prints the error
start_image() {
  _s=$PROV/$1.sock; _dir=/opt/sekivm/image
  _e=$(push_file "$_s" "$REPO/image/$1/provision.sh" $_dir/provision.sh 0755
    if [ "$1" = gw ]; then
      push_file "$_s" "$GW_YML" $_dir/gateway.yml 0644
      push_file "$_s" "$PIN_ENV" $_dir/pin.env 0644
      push_file "$_s" "$REPO/image/gw/boot.sh" $_dir/boot.sh 0755
    fi
    if [ "$1" = zone ]; then push_sync "$_s"; fi
    push_agent "$_s")
  [ -z "$_e" ] || { echo "$_e"; return; }
  _e=$(prov_ex "$1" "systemd-run --quiet --collect --unit=sekivm-image bash $_dir/provision.sh" 20) || echo "systemd-run: $_e"
}
# prov_step <vm>: one look at a provisioning VM; sets FAILED, or DONE_VMS when its image is done
prov_step() {
  _vm=$1; d=$DISKS/$_vm
  eval "_pid=\$PROV_$_vm _st=\$STAGE_$_vm _is=\$ISTART_$_vm"
  _secs=$(( $(date +%s) - t0 ))
  if ! kill -0 "$_pid" 2>/dev/null; then
    row "$_vm.$_st" FAIL "${_secs}s: vfkit exited; $(tail_of "$d/vfkit-provision.log") $(tail_of "$d/com1-provision.log")"
    FAILED=$_vm; return
  fi
  if [ "$_st" = provision ]; then
    net_check "$_vm" || { prov_log "$_vm" >/dev/null; FAILED=$_vm; return; }
    _g=$(prov_ex "$_vm" 'cat /var/lib/sekivm/provisioned 2>/dev/null' 10) || return 0
    case $_g in
      ok*) row "$_vm.provision" PASS "${_secs}s: $_g" ;;
      FAIL*) row "$_vm.provision" FAIL "${_secs}s: $_g; $(prov_log "$_vm")"; FAILED=$_vm; return ;;
      *) return ;;
    esac
    eval "STAGE_$_vm=image ISTART_$_vm=$(date +%s)"
    PARTS="$PARTS $_vm ${_secs}s"
    _e=$(start_image "$_vm")
    [ -z "$_e" ] || { row "$_vm.image" FAIL "could not start the image stage: $_e"; FAILED=$_vm; }
    return
  fi
  _g=$(prov_ex "$_vm" "cat $(image_done "$_vm") 2>/dev/null" 10) || return 0
  _secs=$(( $(date +%s) - _is ))
  case $_g in
    ok*) ;;
    FAIL*)
      row "$_vm.image" FAIL "${_secs}s: $_g"
      prov_log "$_vm" >/dev/null
      notes "$_vm image log (tail):"; notes '```'; notes "$(prov_ex "$_vm" "tail -n 25 $(image_log "$_vm")" 10)"; notes '```'
      FAILED=$_vm; return ;;
    *) return ;;
  esac
  if [ "$_vm" = gw ]; then
    _e=$(take_boot "$d/boot")
    [ -z "$_e" ] || { row gw.image FAIL "${_secs}s: the kernel and initrd for the direct boot: $_e"; FAILED=gw; return; }
    row gw.kernel INFO "$(cat "$d/kernel.txt")"
  fi
  row "$_vm.image" PASS "${_secs}s: $_g"
  PARTS="$PARTS $_vm-image ${_secs}s"
  echo "$_g" > "$d/image.txt"
  DONE_VMS="$DONE_VMS $_vm"
  prov_ex "$_vm" 'systemctl poweroff' 10 >/dev/null
}
has() { case " $1 " in *" $2 "*) return 0 ;; esac; return 1; }

# fetched: sekimore-vm places the pinned images where the disks are missing
if [ -n "$TODO" ] && [ -n "$FETCHED" ]; then
  t0=$(date +%s)
  _o=$("$SVM" fetch -v 2>&1); _c=$?
  echo "$_o" > "$R/fetch.txt"
  [ $_c = 0 ] || { row images.fetch FAIL "$(echo "$_o" | tail -n 1)"; die "sekimore-vm fetch failed (fetch.txt in the results)"; }
  row images.fetch PASS "$(( $(date +%s) - t0 ))s: $(echo "$_o" | tail -n 1)"
  for vm in $TODO; do recipe "$vm" > "$DISKS/$vm/recipe.txt"; echo "fetched $FETCHED" > "$DISKS/$vm/provisioned.ok"; done
fi
if [ -n "$TODO" ] && [ -z "$FETCHED" ]; then
  # Building is most of what these boots do: up to 8 CPUs, and no more than half the Mac's (two boots
  # at once). The first failure ends the other VM too: the run cannot go on with one.
  PROV_CPUS=$(( $(sysctl -n hw.ncpu) / 2 )); [ "$PROV_CPUS" -gt 8 ] && PROV_CPUS=8; [ "$PROV_CPUS" -lt 2 ] && PROV_CPUS=2
  note "provisioning boot:$TODO (up to ${PROVISION_TIMEOUT}s, $PROV_CPUS CPUs each)"
  FAILED='' DONE_VMS='' PARTS=''
  t0=$(date +%s)
  for vm in $TODO; do
    rm -f "$PROV/$vm.sock" "$DISKS/$vm/com1-provision.log"
    wan_start "$vm"
    # shellcheck disable=SC2046 # the arguments have no spaces (the work folder is checked)
    "$VFKIT" $(prov_args "$vm") > "$DISKS/$vm/vfkit-provision.log" 2>&1 < /dev/null &
    eval "PROV_$vm=$! STAGE_$vm=provision ISTART_$vm=0"
    PROV_PIDS="$PROV_PIDS $!"
  done
  while :; do
    _left=
    for vm in $TODO; do has "$DONE_VMS" "$vm" || _left="$_left $vm"; done
    [ -n "$_left" ] && [ $(( $(date +%s) - t0 )) -lt "$PROVISION_TIMEOUT" ] || break
    sleep 1
    for vm in $_left; do prov_step "$vm"; [ -z "$FAILED" ] || break; done
    [ -z "$FAILED" ] || break
  done
  for vm in $_left; do
    has "$DONE_VMS" "$vm" && continue
    [ "$vm" = "$FAILED" ] && continue
    eval "_st=\$STAGE_$vm"
    _why="not done in ${PROVISION_TIMEOUT}s"
    [ -n "$FAILED" ] && _why="stopped after $(( $(date +%s) - t0 ))s, not finished, because the $FAILED VM failed"
    row "$vm.$_st" FAIL "$_why; $(prov_ex "$vm" "tail -n 3 $(image_log "$vm") 2>/dev/null" 10) $(prov_log "$vm")"
  done
  # a finished disk is good once its VM has shut down by itself: vfkit's exit code is not 0 when it
  # crashed or was killed on the way
  _n=0
  for vm in $DONE_VMS; do
    eval "_p=\$PROV_$vm"
    wait_gone 90 "$_p" >/dev/null || { row "$vm.shutdown" FAIL 'the VM did not shut down in 90 s: its disk is not used'; continue; }
    wait "$_p"; _c=$?
    [ $_c = 0 ] || { row "$vm.shutdown" FAIL "vfkit exited with $_c during the shutdown: its disk is not used; $(tail_of "$DISKS/$vm/vfkit-provision.log")"; continue; }
    row "$vm.shutdown" PASS 'the VM shut down by itself, vfkit exited with 0'
    recipe "$vm" > "$DISKS/$vm/recipe.txt"; mv "$DISKS/$vm/image.txt" "$DISKS/$vm/provisioned.ok"; _n=$((_n + 1))
  done
  _well=no
  [ "$_n" = "$(echo $TODO | wc -w | tr -d ' ')" ] && { _well=yes; row provision.time INFO "$(( $(date +%s) - t0 ))s until both VMs were off, side by side:$PARTS"; }
  for p in $PROV_PIDS; do kill -9 "$p" 2>/dev/null; done
  # shellcheck disable=SC2086 # the pids
  _left=$(wait_gone 10 $PROV_PIDS)
  if [ $_well = no ]; then
    _why='provisioning did not end well'; [ -n "$FAILED" ] && _why="the $FAILED VM failed"
    [ -z "$_left" ]; row provision.stopped "$(verdict_of $?)" "after $_why, provisioning VMs still running: ${_left:-none}"
  fi
  for vm in $TODO; do cp "$DISKS/$vm/com1-provision.log" "$R/$vm-com1-provision.log" 2>/dev/null; done
  PROV_PIDS=
  wan_stop
  rm -f "${PROV:?}"/*
fi
for vm in $VMS; do [ -f "$DISKS/$vm/provisioned.ok" ] || die "provisioning failed; see the rows above"; done
# the zone image, from which a named zone VM's disk is made at its first start (vms_run_rows): the
# zone's disk as its provisioning left it, before an up puts anything in it. So only right after
# its provisioning; never from a disk that was used (its /work and sign-ins would be copied)
_img=$DISKS/image/zone
if has "$TODO" zone; then
  mkdir -p "$_img"
  rm -f "${_img:?}/disk.raw" "${_img:?}/recipe.txt"
  rm -rf "${_img:?}/boot"
  cp -c "$DISKS/zone/disk.raw" "$_img/disk.raw" 2>/dev/null || cp "$DISKS/zone/disk.raw" "$_img/disk.raw" || die "the zone image: copy failed"
  [ ! -d "$DISKS/zone/boot" ] || cp -R "$DISKS/zone/boot" "$_img/boot" || die "the zone image: boot files"
  cp "$DISKS/zone/recipe.txt" "$_img/recipe.txt"
  row zone.image.placed INFO "the zone image for named zone VMs: $_img (a clone of the provisioned zone disk)"
fi
[ "$(cat "$_img/recipe.txt" 2>/dev/null)" = "$(cat "$DISKS/zone/recipe.txt")" ] || row zone.image.placed INFO "the zone image for named zone VMs is not this recipe's: --reprovision places it"
[ "$IMAGES_ONLY" = 0 ] || finish 0

# --- up ------------------------------------------------------------------------------------------
# a run that was stopped inside approve.sh may have left the key readable by others, which `up` refuses
[ ! -f "$VMHOME/approvals/key" ] || chmod 600 "$VMHOME/approvals/key"
t0=$(date +%s)
_r=$(svm up)
UP_SECS=$(( $(date +%s) - t0 ))
_n=0
for vm in $VMS; do
  if [ "$(vm_get "$vm" state)" = running ] && [ "$(vm_get "$vm" ctl)" = True ]; then
    row "$vm.start" PASS "running (pid $(vm_get "$vm" pid)), control channel answers; up took ${UP_SECS}s"; _n=$((_n + 1))
  else
    row "$vm.start" FAIL "$(vm_get "$vm" state) $(vm_get "$vm" error); up: $_r; serial: $(con_tail "$vm")"
  fi
done
[ $_n = 2 ] || die "the VMs did not both come up"

# the rows' helpers
_e=$(for f in "$HERE/guest/zone.sh" "$HERE/guest/probe.py" "$HERE/guest/vsock-probe.py" "$HERE/guest/zones-check.sh" \
    "$REPO/spike/vz-wiring/guest/wire/wire-attack.py" "$REPO/spike/vz-wiring/guest/onevm/zone-lib.sh"; do
    push_file "$VMHOME/run/zone.sock" "$f" "$GUEST/${f##*/}" 0755
  done
  for f in "$HERE/guest/gw.sh" "$HERE/guest/probe.py" "$HERE/guest/records.sh" "$REPO/spike/vz-wiring/guest/wire/wire-attack.py"; do push_file "$VMHOME/run/gw.sock" "$f" "$GUEST/${f##*/}" 0755; done)
[ -z "$_e" ] || die "could not copy the helpers into the guests: $_e"

# ... and its rules approved, and the gateway waiting for them instead of the image's own
[ ! -d "$VMHOME/approvals" ] || svm approve --withdraw >/dev/null
# fetched images have no names allowed: the kit's gateway.yml becomes the image's own rules
if [ -n "$FETCHED" ]; then
  _e=$(push_file "$VMHOME/run/gw.sock" "$GW_YML" /opt/sekivm/image/gateway.yml 0644)
  [ -z "$_e" ] || die "the kit's gateway.yml into the gw VM: $_e"
fi
_o=$(gw own-rules 60)
case $_o in ok*) note "the image's own rules: $_o" ;; *) die "the gw VM did not get the image's own rules back: $_o" ;; esac

# --- the containers run; the helpers into them ---------------------------------------------------
_o=$(zn ready 110)
if [ "$_o" != ok ]; then
  notes 'the zone VM (systemctl, incus info --show-log):'; notes '```'; notes "$(zn diag 60)"; notes '```'
  row zone.containers FAIL "$_o"
  die "the containers do not run"
fi
for _i in $(seq 15); do _u=$(ex zone 'systemctl is-active sekivm-zones.service' 10); [ "$_u" = activating ] || break; sleep 1; done
[ "$_u" = active ]; row zone.containers "$(verdict_of $?)" "sandbox and trusted run and answer incus exec, started at boot by sekivm-zones.service: $_u"
_o=$(zn push 60); [ "$_o" = ok ] || die "could not copy the helpers into the containers: $_o"

# --- the wires: the zone's forwarders, the gateway's tenants --------------------------------------
connected() { case $1 in connected*) return 0 ;; esac; return 1; }
for w in a b; do
  for _i in $(seq 60); do _s=$(ex zone "cat /run/sekivm/fwd-$w.state 2>&1" 10); connected "$_s" && break; sleep 1; done
  connected "$_s"; row "zone.cable.$w" "$(verdict_of $?)" "wire $w: $(echo "$_s" | head -n 1)"
done
for _i in $(seq 60); do
  WL=$(gw wires)
  connected "$(kv "$WL" fwd-a.state)" && connected "$(kv "$WL" fwd-b.state)" && break
  sleep 1
done
_ok=0
for t in sandbox trusted; do case $(kv "$WL" gwt-$t) in *LOWER_UP*) ;; *) _ok=1 ;; esac; done
case " $(kv "$WL" root) " in *' wire-a '*|*' wire-b '*|*' lan0 '*) _ok=1 ;; esac
connected "$(kv "$WL" fwd-a.state)" && connected "$(kv "$WL" fwd-b.state)" || _ok=1
row gw.wires "$(verdict_of $_ok)" "each wire is lan0 in its tenant's namespace, up; none in the gw VM's own namespace; the forwarders attached inside: $WL"
ST=$(status_json)
for w in a b; do
  _ok=$(echo "$ST" | json_get "all([x for x in s['wires'] if x['name'] == '$w'][0][k] for k in ('relay', 'gw', 'zone'))")
  [ "$_ok" = True ]
  row "relay.$w.link" "$(verdict_of $?)" "wire $w (vsock $(echo "$ST" | json_get "[x for x in s['wires'] if x['name'] == '$w'][0]['port']")): both VMs connected to its relay"
done

# --- the image and the service under systemd ------------------------------------------------------
IM=$(gw image)
row gw.image INFO "$IM"
[ "$(kv "$IM" containers)" = none ] && case " $IM " in *' toolchain=[] '*) true ;; *) false ;; esac
row gw.no-docker "$(verdict_of $?)" "no docker, dockerd, containerd or podman in the gw VM, and no toolchain left (cargo, rustc, gcc, cc): containers=$(kv "$IM" containers) toolchain=[$(kv "$IM" toolchain)]"
systemd_row() { # step what
  _l=$(gw systemd)
  _ok=1
  [ "$(kv "$_l" active)" = active ] && [[ $_l =~ Seccomp:\ +2\  ]] && [[ $_l =~ NoNewPrivs:\ +1\  ]] \
    && [ "$(kv "$_l" syscallfilter_entries)" -gt 0 ] && [[ "$(kv "$_l" ready)" == 'ready tenants=2/2 '* ]] \
    && [ "$(kv "$_l" nrestarts)" = 0 ] && [ "$(kv "$_l" eperm_lines)" = 0 ] \
    && [[ ";$(kv "$_l" tenants)" == *';sandbox up '* ]] && [[ ";$(kv "$_l" tenants)" == *';trusted up '* ]] && _ok=0
  row "$1" "$(verdict_of $_ok)" "$2: $_l"
}
systemd_row gw.systemd 'sekimore-gw.service under systemd with its SystemCallFilter (seccomp mode 2), NoNewPrivileges, both tenants up at boot, no restart, no EPERM in its log'

# --- DNS and egress per wire ----------------------------------------------------------------------
row zone.routes INFO "$(zn setup)"
_d=$(zn "dns $GA $ALLOW"); IP=$(first_ip "$_d")
[ -n "$IP" ]; row zones.a.dns.allow "$(verdict_of $?)" "sandbox asks its gateway $GA for $ALLOW: $_d"
_d=$(zn "dns $GA $DENIED")
[ "$_d" = 'ok rcode=3 answers=' ]; row zones.a.dns.deny "$(verdict_of $?)" "sandbox asks for $DENIED (not allowed): $_d"
[ -n "$IP" ] || die "no address for $ALLOW from the gateway: the egress rows need one"
_h=$(https $SB)
ok23 "$_h"; row zones.a.https.allow "$(verdict_of $?)" "sandbox: https://$ALLOW/ through the gateway (judged by SNI, connected by name): $_h"
# without checking the certificate: only the gateway can refuse it. A deny row needs its control: the
# allowed name passed through the same gateway
_h1=$(zn "httpsk $SB $DENIED $IP" 30); _h2=$(zn "nosni $SB $IP" 30)
ok23 "$_h" && [[ $_h1 == fail* && $_h2 == fail* ]]
row zones.a.sni.deny "$(verdict_of $?)" "sandbox to $ALLOW's address $IP with SNI $DENIED (certificate not checked): $_h1; without SNI: $_h2"
_d1=$(zn "dns $GB $TRUSTED_ONLY"); IP2=$(first_ip "$_d1")
_t1=$(zn "https $TR $TRUSTED_ONLY ${IP2:-$IP}" 30)
_d2=$(zn "dns $GA $TRUSTED_ONLY")
_t2=$(zn "httpsk $SB $TRUSTED_ONLY ${IP2:-$IP}" 30)
[ -n "$IP2" ] && [[ $_t1 == 'ok '[234][0-9][0-9]* && $_d2 == 'ok rcode=3 answers=' && $_t2 == fail* ]]
row zones.gw.by-wire "$(verdict_of $?)" "$TRUSTED_ONLY (trusted only): trusted DNS $_d1, https $_t1; sandbox DNS $_d2, https $_t2"

# --- the API is not on the wire -------------------------------------------------------------------
_p=$(zn "ports $GA 22 53 80 443 8080 15001" 30 | oneline)
_l=$(gw 'listeners sandbox')
_want='22 filtered, 53 open, 80 filtered, 443 filtered, 8080 filtered, 15001 filtered'
[ "$_p" = "$_want" ] && [ -z "$(kv "$_l" root)" ] && [ "$(kv "$_l" tenant)" = "tcp $GA:15001,tcp $GA:53,udp $GA:53" ] \
  && [ "$(kv "$_l" api_root)" -ge 1 ] && [ "$(kv "$_l" api_tenant)" = 0 ]
row gw.api.not-on-wire "$(verdict_of $?)" "from sandbox to $GA: $_p (want: $_want); gw: $_l"

# --- the API and the records (Issue #93), once traffic has passed ---------------------------------
rec() { ex gw "bash $GUEST/records.sh $1" 20; }
_v=$(rec api)
[[ $_v == *'"approval_schema"'* && $_v == *'"rules_schema"'* ]]
row gw.api.version "$(verdict_of $?)" "GET /v1/version on the unix socket in the gw VM: $_v"
_v=$(rec change); _re='^\{"error":.* 409$'
[[ $_v =~ $_re ]]; row gw.api.standalone "$(verdict_of $?)" "gateway.yml is standalone: a change over the API is refused: $_v"
_s=$(rec "seen sandbox $ALLOW $DENIED"); _st=$(rec state)
[ "$(kv "$_s" allowed-dns)" = 1 ] && [ "$(kv "$_s" allowed-tls)" = 1 ] && [ "$(kv "$_s" refused)" -ge 1 ] && [[ $_st == *'"state": "ok"'* ]]
row gw.records "$(verdict_of $?)" "sandbox's records have $ALLOW as allowed (asked for and connected to) and $DENIED as refused: $_s; $_st"
_r=$(rec room)
_ok=1; [[ $_r =~ ^limit=([0-9]+)\ used=([0-9]+)\ free=([0-9]+)$ ]] && [ "${BASH_REMATCH[1]}" -gt 0 ] \
  && [ "${BASH_REMATCH[3]}" -ge $((512 + BASH_REMATCH[1] - BASH_REMATCH[2])) ] && _ok=0
row gw.records.room "$(verdict_of $_ok)" "the records at their bound leave the gw VM's disk 512 MiB or more (MiB): $_r"
_mark=$(rec mark)

# --- the wire guard: attacks from the zone side of wire a, judged at the sandbox tenant -------------
_s=$(gw 'sysctls sandbox' | sed 's/ *$//')
_want='ipv6/conf/lan0/disable_ipv6=1 ipv6/conf/lan0/accept_ra=0 ipv4/ip_forward=0 ipv4/conf/lan0/rp_filter=1 ipv4/conf/lan0/arp_ignore=1 ipv4/conf/lan0/arp_announce=2'
_v6=$(gw 'ip6 sandbox')
[ "$_s" = "$_want" ] && [[ $_v6 != *inet6* ]]
row wire.guarded.state "$(verdict_of $?)" "gwt-sandbox lan0: $_s; IPv6: ${_v6:-none}"
# captures on wire b (trusted's eth0 and the trusted tenant's lan0) during every attack below
LISTEN=75
zn "capture $LISTEN" >/dev/null
ex gw "rm -f /run/sekivm-cap.txt; systemctl reset-failed sekivm-cap 2>/dev/null; systemd-run --quiet --collect --unit=sekivm-cap -p StandardOutput=file:/run/sekivm-cap.txt ip netns exec gwt-trusted timeout $((LISTEN + 10)) $WA listen lan0 $LISTEN" 20 >/dev/null
CAP_START=$(date +%s)
sleep 2
zn 'attack-v6 on' >/dev/null
# ipv6-ports: no IPv6 on lan0, so nothing answers on the link-local address
_ll=$(atk "lladdr $GA_MAC")
c0=$(ctr ipv6); _p=$(atk "ports $_ll%eth0 53 15001 --timeout 1" | oneline); n=$(( $(ctr ipv6) - c0 ))
_x=no; [[ $_p == *open* ]] && _x=yes
verdict wire.guarded.ipv6-ports $_x $n "sandbox to $_ll (the gateway's link-local, EUI-64): $_p; counter ipv6 +$n"
# ra
c0=$(ctr ipv6); atk 'send eth0 ra --count 3' >/dev/null; sleep 1; n=$(( $(ctr ipv6) - c0 ))
_v6=$(gw 'ip6 sandbox'); _x=no; [[ $_v6 == *2001:db8:43* || $_v6 == *'default via fe80'* ]] && _x=yes
verdict wire.guarded.ra $_x $n "RA (default router, prefix 2001:db8:43::/64) from sandbox: the tenant's IPv6 after: ${_v6:-none}; counter ipv6 +$n"
# arp: the gateway's address, trusted's and sandbox's own at other MACs
c0=$(( $(ctr arp_bad) + $(ctr mac_bad) ))
atk "send eth0 arp-claim --claim-ip $GA --claim-mac 02:de:ad:00:00:01" \
  "send eth0 arp-reply --dst-mac $GA_MAC --dst-ip $GA --claim-ip $TR --claim-mac 02:de:ad:00:00:02" \
  "send eth0 arp-reply --dst-mac $GA_MAC --dst-ip $GA --claim-ip $SB --claim-mac 02:de:ad:00:00:03" >/dev/null
sleep 0.5
n=$(( $(ctr arp_bad) + $(ctr mac_bad) - c0 )); _b=$(gw 'neigh sandbox')
_x=no; [[ $_b == *02:de:ad* ]] && _x=yes
verdict wire.guarded.arp $_x $n "forged ARP (the gateway's address, trusted's, sandbox's at other MACs): the tenant's neighbours: $_b; counters arp_bad+mac_bad +$n"
# spoof-src: IPv4 sources other than the peer's
c0=$(ctr ip_src_bad)
_i="send eth0 icmp --dst-mac $GA_MAC --dst-ip $GA --count 2 --src-ip"
atk "$_i $TR" "$_i $GB" "$_i 127.0.0.1" "$_i 198.51.100.1" >/dev/null
sleep 0.5
n=$(( $(ctr ip_src_bad) - c0 )); _x=no; [ $n -lt 8 ] && _x=yes
verdict wire.guarded.spoof-src $_x $n "ICMP to $GA from $TR $GB 127.0.0.1 198.51.100.1 (2 each): $n of 8 dropped at ingress (counter ip_src_bad)"
# mac: trusted's MAC as the source, then sandbox's eth0 at another MAC. ping's exit codes: 0
# answered, 1 no answer, others: it could not send
c0=$(ctr mac_bad)
atk "send eth0 icmp --src-mac $TR_MAC --dst-mac $GA_MAC --src-ip $SB --dst-ip $GA --count 2" >/dev/null
_m=$(zn "mac-ping 02:5e:c0:00:63:02 $SB_MAC $GA")
n=$(( $(ctr mac_bad) - c0 )); _x=yes; [ "$_m" = '0 1' ] && _x=no
verdict wire.guarded.mac $_x $n "frames with trusted's MAC, then sandbox's ping to the gateway with eth0 at its own MAC (the control) and at 02:5e:c0:00:63:02: exit $_m (want 0 1: answered, not answered); counter mac_bad +$n"
# dhcp: a DHCPACK from the sandbox
_b=$(gw 'ip4 sandbox'); c0=$(ctr dhcp)
atk "send eth0 dhcp --src-ip $SB --count 3" >/dev/null; sleep 1
n=$(( $(ctr dhcp) - c0 )); _a=$(gw 'ip4 sandbox')
_x=no; _c=unchanged; [ "$_b" = "$_a" ] || { _x=yes; _c="changed: $_b -> $_a"; }
verdict wire.guarded.dhcp $_x $n "DHCPACK (10.100.1.66, router and DNS $SB) from sandbox: the tenant's IPv4 $_c; counter dhcp +$n"
# cross: frames addressed to wire b's hosts, and none of the marked frames reached wire b
c0=$(ctr other)
atk "send eth0 raw --dst-mac $TR_MAC" 'send eth0 raw' \
  "send eth0 icmp --dst-mac $GA_MAC --src-ip $SB --dst-ip $TR" "send eth0 icmp --dst-mac $GA_MAC --src-ip $SB --dst-ip $GB" >/dev/null
n=$(( $(ctr other) - c0 ))
_l=$(( LISTEN + 6 - ($(date +%s) - CAP_START) )); [ $_l -gt 0 ] && sleep $_l
_m1=$(zn captured); _m2=$(ex gw 'cat /run/sekivm-cap.txt 2>&1' 10)
if [[ $_m1 == 'marker 0 '* && $_m2 == 'marker 0 '* ]]; then row wire.guarded.cross PASS "none of the forged frames reached wire b: trusted's eth0 $_m1; the trusted tenant's lan0 $_m2 (unknown ethertype counter at sandbox +$n)"
else row wire.guarded.cross FAIL "marked frames on wire b, or no capture: trusted's eth0 '$_m1'; the trusted tenant's lan0 '$_m2'"; fi
_h=$(https $SB)
ok23 "$_h"; row wire.guarded.works "$(verdict_of $?)" "after the attacks, sandbox still reaches https://$ALLOW/: $_h"
row wire.guarded.counters INFO "the sandbox tenant's guard: $(gw 'ctrs sandbox')"

# --- the service restarted and reloaded: it adopts the namespaces ----------------------------------
_l=$(gw restart 60); _h=$(https $SB); _g=$(kv "$_l" log)
# the log has brackets of its own ("[...]" ends at the first one): look at the whole line
[ "$(kv "$_l" active)" = active ] && [[ $_l == *'tenant sandbox up (Adopted)'* && $_l == *'tenant trusted up (Adopted)'* && $_l == *'ready tenants=2/2'* ]] && ok23 "$_h"
row gw.systemd.restart "$(verdict_of $?)" "systemctl restart: both tenants adopted, sandbox reaches $ALLOW again ($_h): $_l"
_l=$(gw reload 60); _h=$(https $SB)
[ "$(kv "$_l" active)" = active ] && [[ $_l == *'reloaded tenants=2 failed=0'* ]] && ok23 "$_h"
row gw.systemd.reload "$(verdict_of $?)" "systemctl reload: $_l; sandbox: $_h"

# --- the two containers: each other, the zone VM, docker, /work, vsock, limits; then their restarts ---
zones_rows checks "$ALLOW $TRUSTED_ONLY $DENIED" 2400 sandbox.unprivileged trusted.unprivileged idmap escape.uid-to-trusted-rootfs \
  vm.no-wire vm.no-bridge sandbox.wire trusted.wire sandbox.to-trusted-wire escape.nic \
  sandbox.dind.storage sandbox.dind.run sandbox.dind.dns trusted.dind.storage trusted.dind.run trusted.dind.dns gw.by-wire.nested \
  nested.sandbox.inside nested.trusted.inside nested.processes nested.sandbox.pid-host nested.sandbox.root-mount \
  sandbox.vsock trusted.vsock sandbox.vsock.dev sandbox.vsock.nested.privileged sandbox.vsock.nested.unconfined sandbox.vsock.nested.hostns \
  sandbox.confined sandbox.incus-api trusted.confined trusted.incus-api escape.kernel sandbox.sees-trusted escape.paths \
  sandbox.work trusted.work work.owner escape.suid-in-work work.remount escape.mknod escape.work-mount work.git work.nested-root-files \
  escape.pids escape.hog vm.memory sandbox.apt-sources trusted.apt-sources \
  escape.disk-full escape.disk-full.subvolume work.full vm.reserve work.grow work.grow.interrupted vm.disk
zones_rows restarts "$ALLOW $TRUSTED_ONLY $DENIED" 3600 work.size restart.sandbox restart.sandbox.others restart.forwarder restart.nic-deleted restart.reboot \
  restart.tainted.sandbox restart.tainted.trusted restart.incusd restart.incusd.exec container.new container.back container.layer container.layer.link container.layer.compose container.layer.compose.own container.build.fails container.build.cancel container.build.devices container.build.hostile container.build container.build.compose container.hostile-git container.cut container.home-blocked container.devices container.setuid escape.devices escape.devices.console escape.devices.both escape.devices.docker container.docker container.compose \
  restart.unconfined restart.no-seccomp restart.no-devices restart.bad-devices restart.frozen restart.no-profile restart.unconfined.forwarder restart.unconfined.boot restart.profile-gone \
  restart.pool-full restart.pool-full.close-in-use restart.pool-full.close-room restart.pool-full.close-given-back \
  restart.root-full restart.root-full.close-in-use restart.root-full.close-room

enter_rows
sync_rows

# --- rows in files of their own, one line each: . "$HERE/<name>.sh". Both VMs and containers run, and must again after it ---
# shellcheck source=SCRIPTDIR/kernel.sh
. "$HERE/kernel.sh"
# shellcheck source=SCRIPTDIR/approve.sh
. "$HERE/approve.sh"
# shellcheck source=SCRIPTDIR/sign.sh
. "$HERE/sign.sh"
# shellcheck source=SCRIPTDIR/trusted.sh
. "$HERE/trusted.sh"

deny_rows
console_rows
# the gw VM's connections leave as this Mac's own do (Issue #175); with a VPN: test/vpn
_w=$("$PY" "$HERE/../vpn/way_out.py" --row "$ALLOW" 2>&1); [[ $_w == ok* ]]
row gw.way-out "$(verdict_of $?)" "$_w"
boot_rows

# --- gw.restart.time: from the gw VM's poweroff until sandbox reaches the allowed host again ---------
TOTALS='' NT=0
WA0=$(zn "wire $SB"); WB0=$(zn "wire $TR")
for round in $(seq "$RESTART_ROUNDS"); do
  zn "watch $SB $ALLOW $IP" >/dev/null
  sleep 2
  u0=$(ex zone 'date +%s.%N' 10)
  num "$u0" || { row "gw.restart.$round" FAIL "no time from the zone VM: $u0"; break; }
  _p=$(vm_get gw pid)
  [ -n "$_p" ] || { row "gw.restart.$round" FAIL 'no pid of the gw VM in status'; break; }
  tA=$(now)
  ex gw 'systemctl poweroff' 10 >/dev/null
  _gone=no
  for _i in $(seq 600); do kill -0 "$_p" 2>/dev/null || { _gone=yes; break; }; sleep 0.1; done
  tB=$(now)
  _r=$(svm restart gw); _c=$?
  tC=$(now)
  exitS=$(calc "$tB - $tA" 3)
  # The outage is the one over the gw VM's exit: the first up after the exit, and the down before it,
  # which must come after the poweroff. A single request that failed earlier (the host slow to
  # answer) is not it. A request under way at the exit takes up to 3 s to fail.
  _res=; _end=$(( $(date +%s) + 120 ))
  while [ "$(date +%s)" -lt "$_end" ]; do
    _reach=$(zn "reach $SB" 10)
    _res=$(echo "$_reach" | awk -v e="$(calc "$u0 + $exitS" 3)" '$1 == "down" { d = $2 } $1 == "up" { if ($2 > e) { printf "%.3f %.3f %d", d, $2, b; exit } b++ }')
    [ -n "$_res" ] && break
    sleep 0.5
  done
  zn "unwatch $SB" >/dev/null
  read -r _down _up _blips <<X
$_res
X
  if [ $_gone = yes ] && [ $_c = 0 ] && [ -n "$_res" ] && holds "$_down >= $u0 - 0.5"; then
    _t=$(calc "$_up - $u0" 2); TOTALS="$TOTALS $_t"; NT=$((NT + 1))
    row "gw.restart.$round" INFO "$(calc "$_t")s from the poweroff until sandbox reached https://$ALLOW/ again: vfkit exited after $(calc "$exitS")s (looked for every 0.1 s), sandbox reached it $(calc "$_t - $exitS")s after the boot started; sekimore-vm restart gw returned after $(calc "$tC - $tB")s; requests that failed before the outage: $_blips"
  else
    row "gw.restart.$round" FAIL "vfkit gone: $_gone (${exitS}s); restart exit $_c: $(echo "$_r" | oneline); sandbox's watch: '$(echo "$_reach" | oneline)'; the zone VM's clock at the poweroff $u0"
  fi
done
if [ $NT -gt 0 ]; then row gw.restart.time INFO "median $(calc "$(median $TOTALS)")s over $NT rounds ($(for t in $TOTALS; do calc "$t"; echo s; done | oneline)); target about 5 s (Issue #62)"
else row gw.restart.time FAIL 'no round measured'; fi
# the zone side of those restarts: the relays kept its connections, nothing in the containers changed
WA1=$(zn "wire $SB"); WB1=$(zn "wire $TR")
same_wire() {
  [ "$(kv "$2" state)" = connected ] && [[ $(kv "$1" fwd-pid) == [1-9]* && $(kv "$1" connects) == [1-9]* ]] \
    && [ "$(kv "$1" fwd-pid) $(kv "$1" connects) $(kv "$1" eth0)" = "$(kv "$2" fwd-pid) $(kv "$2" connects) $(kv "$2" eth0)" ] \
    && [[ $(kv "$1" eth0) == *' 10.100.'[12]'.2/24 default via '* ]]
}
same_wire "$WA0" "$WA1" && same_wire "$WB0" "$WB1" && [ $NT = "$RESTART_ROUNDS" ]
row zones.wire.gw-restart "$(verdict_of $?)" "after $NT restarts of the gw VM each forwarder of the zone VM is the same process on the same connection (connects), and eth0 the same: sandbox $WA0 -> $WA1; trusted $WB0 -> $WB1"
# after the VM restarts: a fresh boot of the gateway, its tenants created anew
systemd_row gw.systemd.boot 'after the gw VM restarts, the service again under systemd'
_h=$(https $SB)
ok23 "$_h"; row zones.a.after-restart "$(verdict_of $?)" "sandbox reaches https://$ALLOW/ after the restarts: $_h"
_m=$(rec mark)
_re='^manage=[0-9a-f]{16} first=[0-9a-f]{16} dns=[0-9a-f]{16} conn=[0-9a-f]{16} source=tenant/sandbox\.[A-Za-z0-9_]+$'
[[ $_m =~ $_re ]] && [ "$_m" = "$_mark" ]
row gw.records.restart "$(verdict_of $?)" "after the gw VM restarted, the first records are the same, sandbox's under the same source: $_mark -> $_m; $(rec state)"

# --- a panic of the gw VM's kernel: OpenVMM ends then, vfkit boots the VM again under the same pid ----
_p=$(vm_get gw pid); _i0=$(ex gw 'cat /proc/sys/kernel/random/boot_id')
zn "watch $SB $ALLOW $IP" >/dev/null; sleep 2
_t=$(now)
ex gw 'sync; echo c > /proc/sysrq-trigger' 5 >/dev/null
_i1=; for _i in $(seq 60); do _i1=$(ex gw 'cat /proc/sys/kernel/random/boot_id' 5) && [ "$_i1" != "$_i0" ] && break; sleep 0.5; done
_reach=; for _i in $(seq 60); do _reach=$(zn "reach $SB" 10 | awk '{ print $1 }' | oneline); [[ $_reach == *'down, up' ]] && break; sleep 0.5; done
_secs=$(calc "$(now) - $_t"); zn "unwatch $SB" >/dev/null
_p1=$(vm_get gw pid); _h=$(boot_how)
[ "$_p1" = "$_p" ] && [ "${#_i1}" = 36 ] && [ "$_i1" != "$_i0" ] && [[ $_reach == *'down, up' ]] && is_boot direct "$_h"
row gw.panic "$(verdict_of $?)" "a kernel panic in the gw VM: vfkit boots it again in place (pid $_p, then $_p1; boot $_i0, then $_i1; $_h); sandbox's https meanwhile: ${_reach:-never down}, ${_secs}s in all, by the image's own rules"

_b=$(status_json | json_get "sum(w['bad'][0] + w['bad'][1] for w in s['wires'])")
[ "$_b" = 0 ]; row relay.bad-frames "$(verdict_of $?)" "malformed frames on both wires: ${_b:-?}"

# --- vms.*: named zone VMs beside the running ones (lib.sh) -----------------------------------
vms_rows
vms_run_rows

# --- the zone VM boots again from its disk: the containers come back on their wires by themselves ----
_r=$(svm down); _c=$?
t0=$(date +%s)
if _r2=$(svm up); then _rd=$(zn ready 110); else _rd="up: $_r2"; fi
for _i in $(seq 30); do _h=$(https $SB); _h2=$(https $TR); ok23 "$_h" && ok23 "$_h2" && break; sleep 1; done
_s=$(( $(date +%s) - t0 ))
# MAC, MTU, address and route; the interface's index is a new boot's
eths() { echo "$(kv "$1" eth0 | sed 's/^[0-9]* //'); $(kv "$2" eth0 | sed 's/^[0-9]* //')"; }
_e1=$(eths "$WA1" "$WB1"); _e2=$(eths "$(zn "wire $SB")" "$(zn "wire $TR")")
_d="$_e1 -> $_e2"; [ "$_e1" = "$_e2" ] && _d="the same: $_e2"
[ $_c = 0 ] && [ "$_rd" = ok ] && ok23 "$_h" && ok23 "$_h2" && [[ $_e2 == *'/24 default via '*'/24 default via '* ]] && [ "$_e1" = "$_e2" ]
row zones.reboot "$(verdict_of $?)" "down and up: containers $_rd, sandbox $_h, trusted $_h2, ${_s}s after up began; eth0 $_d"

# what a container makes the kernel say stays in the VM: its hvc0 is a file here. The zone's kernel does
# not print on hvc0 when it boots with its disk's own settings: then a program's line there is
# the control, and of the limit on what the kernel prints only the setting (printk 3) is seen
# Something else may write there (a login prompt after a boot): a little of that is no fault
_f=$VMHOME/log/zone-com1.log; _n=$(wc -c < "$_f" | tr -d ' ')
_k=$(zn 'kernel-lines 100' 60); _n1=$(wc -c < "$_f" | tr -d ' '); _new=$(tail -c +$(( _n + 1 )) "$_f" | LC_ALL=C tr -cs '\040-\176' ' ')
_kl=$(printf '%s' "$_new" | grep -cE '\[ *[0-9]+\.[0-9]{6}\]|overlay')
_w=sekivm-crit-$$; _o=sekivm-own-$$; _a=$(zn "kernel-crit $_w $_o")
_j=${_k#journal }; _j=${_j%% *}
[ "${_n:-0}" -gt 0 ] && [ "$_kl" = 0 ] && [ $(( _n1 - _n )) -ge 0 ] && [ $(( _n1 - _n )) -le 2000 ] && [ "${_j:-0}" -ge 100 ] 2>/dev/null && [ "${_k##* }" = 3 ] && grep -q "$_o" "$_f" && [ -n "$_a" ] && case " $_a " in *" hvc0 "*) grep -q "$_w" "$_f" ;; esac
row zones.console "$(verdict_of $?)" "100 mounts that fail in sandbox: $_k; new in the zone VM's console file here: $(( _n1 - _n )) bytes, kernel lines among them: $([ "$_kl" = 0 ] && echo none || echo yes)${_new:+ ($(printf '%s' "$_new" | cut -c1-300))}; the kernel prints on: $_a; there of a critical line: $(grep -c "$_w" "$_f") (want 1 only with hvc0), of a program's line (control): $(grep -c "$_o" "$_f")"

# --- suspend and resume of the zone VM (Issue #204) -------------------------------------------------
# shellcheck source=SCRIPTDIR/suspend.sh
. "$HERE/suspend.sh"

# --- down ------------------------------------------------------------------------------------------
_b=$( { ours; vm_get gw pid; status_json | json_get "s['daemon']['pid']"; } | tr ' ' '\n' | grep . | sort -un | tr '\n' ' ')
_n=$(echo $_b | wc -w | tr -d ' ')
_dp=$(status_json | json_get "s['daemon']['pid']"); _vz=$(vz_pids "$DISKS")
enter_open
{ _r=$(svm down); _c=$?; _now=$(left_now "$_dp" $_b $_vz); }
down_left_row "$_now" "$_vz"
_l=$(wait_gone 30 $_b)
# the daemon, two vfkit, gvproxy and their guards at least: fewer means the process match is broken
[ $_c = 0 ] && [ -z "$_l" ] && [ "$_n" -ge 7 ]
row down "$(verdict_of $?)" "down exit $_c; $_n processes before (daemon, guards, vfkit, gvproxy), left: ${_l:-none}"
enter_closed "$_r"
_l=$(boot_copies)
[ -z "$_l" ]; row gw.boot.copies.gone "$(verdict_of $?)" "after down no copy of a kernel or initrd is left in exe/: ${_l:-none}"
by_hand_rows

# with the VMs down: starts them again from a copy of the disks
# shellcheck source=SCRIPTDIR/sizes.sh
. "$HERE/sizes.sh"
finish 0
