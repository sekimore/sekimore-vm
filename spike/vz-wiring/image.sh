# shellcheck shell=bash
# Host side of IMAGE=1 (Issue #24), sourced by run.sh (bash 3.2): the tuned image instead of the
# Debian cloud image and cloud-init. Runs alone (not with SHARE, SYNC, NAMES, MEM, HUMAN, SUSPEND, ONEVM, GITSYNC or DISK).
#   1. setup: image.py assembles the image once (download, check, builder VM) and caches it
#   2. boot 1: the gw VM and the app VMs from the image; boot-to-ready, the guest agent, idle memory
#   3. setup again (the cache: no download, no build), boot 2 with fresh disks: the same rows
# Uses run.sh's W R PY HERE KIT VMS APPS WAN VFKIT and hres / note / die / pid_of / alive /
# stop_vms / start_gvproxy / footprint_of.

IMAGE_LOCK=${IMAGE_LOCK:-$HERE/image/lock.json}
IMAGE_CACHE=${IMAGE_CACHE:-$W/tuned}
# how long each VM may take from its vfkit's start to "ready" (the target is a few seconds)
IMAGE_READY_TIMEOUT=${IMAGE_READY_TIMEOUT:-180}
# after ready: the app VMs' checks through the gateway, then idle before the memory rows
IMAGE_DONE_TIMEOUT=${IMAGE_DONE_TIMEOUT:-300}
IMAGE_IDLE=${IMAGE_IDLE:-60}
IMAGE_DATA_GB=${IMAGE_DATA_GB:-8}
IMAGE_BOOTS=${IMAGE_BOOTS:-2}

image_prereq() {
  for _v in SHARE SYNC NAMES MEM HUMAN SUSPEND ONEVM GITSYNC DISK WIRE; do
    _on=0
    eval "_on=\${$_v:-0}"
    [ "$_on" = 1 ] && die "IMAGE=1 runs alone (not with $_v=1)"
  done
  "$PY" -c 'import lzma' 2>/dev/null || die "python3 has no lzma module (needed to read Debian's packages): use another python3 (PYTHON=)"
  [ -f "$IMAGE_LOCK" ] || die "no lock file $IMAGE_LOCK"
  case $IMAGE_CACHE in /*) ;; *) die "IMAGE_CACHE must be an absolute path: $IMAGE_CACHE" ;; esac
  case $IMAGE_CACHE in *,*) die "IMAGE_CACHE must not contain a comma (vfkit splits its options on commas): $IMAGE_CACHE" ;; esac
  hres prereq.image INFO "IMAGE=1: lock $(basename "$IMAGE_LOCK") (key $("$PY" "$HERE/image.py" key --lock "$IMAGE_LOCK")), cache $IMAGE_CACHE"
}

# image_setup <n>: image.py setup; its ROW lines become rows, its PATH lines IMAGE_* paths
image_setup() {
  note "image setup ($1)"
  _o=$R/image-setup-$1.out
  "$PY" "$HERE/image.py" setup --lock "$IMAGE_LOCK" --cache "$IMAGE_CACHE" --vfkit "$VFKIT" > "$_o" 2> "$R/image-setup-$1.log"
  _rc=$?
  while read -r _k _s _st _d; do
    [ "$_k" = ROW ] && hres "setup$1.$_s" "$_st" "$_d"
  done < "$_o"
  _key=$("$PY" "$HERE/image.py" key --lock "$IMAGE_LOCK")
  for _f in build-serial.log build.cmd build-vfkit.log; do
    [ -f "$IMAGE_CACHE/$_key/$_f" ] && cp "$IMAGE_CACHE/$_key/$_f" "$R/setup$1-$_f"
  done
  [ $_rc = 0 ] || { tail -n 5 "$R/image-setup-$1.log"; return 1; }
  IMAGE_KERNEL=$(awk '$1 == "PATH" && $2 == "Image" { print $3 }' "$_o")
  IMAGE_INITRD=$(awk '$1 == "PATH" && $2 == "boot.cpio" { print $3 }' "$_o")
  IMAGE_GW_RAW=$(awk '$1 == "PATH" && $2 == "gw.raw" { print $3 }' "$_o")
  IMAGE_APP_RAW=$(awk '$1 == "PATH" && $2 == "app.raw" { print $3 }' "$_o")
  export IMAGE_KERNEL IMAGE_INITRD
}

image_ssh_config() {
  {
    for vm in $VMS; do
      printf 'Host spike-%s\n  User debian\n  ProxyCommand nc -U "%s"\n' "$vm" "$W/run/$vm-22.sock"
    done
    cat <<EOF
Host spike-*
  IdentityFile "$W/ssh/id_ed25519"
  IdentitiesOnly yes
  StrictHostKeyChecking no
  UserKnownHostsFile /dev/null
  LogLevel ERROR
  ConnectTimeout 10
Host *
EOF
  } > "$W/ssh/config"
}

# image_disks: per VM a clone of the image (APFS: no copy), its config disk, an empty data disk
image_disks() {
  stop_vms
  rm -rf "$W/vm" "$W/run"
  mkdir -p "$W/run" "$W/ssh"
  chmod 700 "$W/run"
  [ -f "$W/ssh/id_ed25519" ] || ssh-keygen -q -t ed25519 -N '' -C sekimore-vm-spike -f "$W/ssh/id_ed25519" || die "ssh-keygen failed"
  for vm in $VMS; do
    mkdir -p "$W/vm/$vm"
    _src=$IMAGE_APP_RAW; [ "$vm" = gw ] && _src=$IMAGE_GW_RAW
    cp -c "$_src" "$W/vm/$vm/root.raw" 2>/dev/null || cp "$_src" "$W/vm/$vm/root.raw" || die "root disk copy failed for $vm"
    { : > "$W/vm/$vm/data.raw" && "$PY" "$KIT" grow "$W/vm/$vm/data.raw" "$IMAGE_DATA_GB"; } || die "data disk failed for $vm"
    "$PY" "$KIT" image-config --work "$W" --vm "$vm" --pubkey "$W/ssh/id_ed25519.pub" --gw-image "$GW_IMAGE" \
      || die "config disk failed for $vm"
  done
  image_ssh_config
}

# image_wait <n> <vm>: boot-to-ready of one VM, from its vfkit's start (run/<vm>.t0)
image_wait() {
  _vm=$2
  _ok="SPIKE $_vm\\.ready=([0-9.]+)"
  _fail="SPIKE ($_vm\\.failed|$_vm\\.done .*status=failed|config\\.failed|role\\.failed)|SEKIMORE init\\.failed"
  _r=$("$PY" "$HERE/image.py" wait --file "$W/vm/$_vm/serial.log" --ok "$_ok" --fail "$_fail" \
       --t0 "$W/run/$_vm.t0" --timeout "$IMAGE_READY_TIMEOUT" --pid "$(pid_of launcher)")
  case $? in
    0) hres "boot$1.$_vm.ready" PASS "${_r%% *}s after its vfkit started (guest uptime ${_r#* }s)" ;;
    2) tail_serial "$_vm"; hres "boot$1.$_vm.ready" FAIL "the VM or the launcher exited; see serial-$_vm-boot$1.log" ;;
    *) tail_serial "$_vm"; hres "boot$1.$_vm.ready" FAIL "not ready within ${IMAGE_READY_TIMEOUT}s; see serial-$_vm-boot$1.log" ;;
  esac
  # the initrd's hand-over to systemd, and when the kernel started relative to vfkit
  _i=$(tr -d '\r' < "$W/vm/$_vm/serial.log" 2>/dev/null | sed -n 's/.*SEKIMORE init.root uptime=\([0-9.]*\).*/\1/p' | head -n 1)
  [ -n "$_i" ] && hres "boot$1.$_vm.initrd" INFO "root mounted, systemd started at guest uptime ${_i}s"
  _a=$("$PY" "$HERE/image.py" agent --sock "$W/run/$_vm-1024.sock" ready 2>&1 | head -n 1)
  case $_a in
    "ready "*) hres "boot$1.$_vm.guest-agent" PASS "vsock 1024 'ready' -> '$_a'" ;;
    *) hres "boot$1.$_vm.guest-agent" FAIL "vsock 1024 'ready' -> '$_a'" ;;
  esac
}

# image_boot <n>: start every VM at once, wait for each, then the checks after ready, idle, memory
image_boot() {
  note "boot $1"
  image_disks
  VZ_BEFORE=" $(pgrep -f com.apple.Virtualization.VirtualMachine | tr '\n' ' ')"
  wan_args=()
  if [ "$WAN" = gvproxy ]; then
    start_gvproxy || return 1
    wan_args=(--wan-sock "$WAN_SOCK")
  fi
  # every VM together, as a zone starts (the launcher starts them a second or so apart, to tell
  # their VirtualMachine processes apart)
  touch "$W/run/start-apps"
  "$PY" "$KIT" launch --work "$W" --vfkit "$VFKIT" ${wan_args[@]+"${wan_args[@]}"} > "$W/run/launcher.log" 2>&1 &
  echo $! > "$W/run/launcher.pid"
  for vm in $VMS; do image_wait "$1" "$vm"; done
  # the app VMs' checks through the gateway (LAN, an allowed and a denied site)
  for vm in $APPS; do
    "$PY" "$HERE/image.py" wait --file "$W/vm/$vm/serial.log" --ok "SPIKE $vm\\.done" --t0 "$W/run/$vm.t0" \
      --timeout "$IMAGE_DONE_TIMEOUT" --pid "$(pid_of launcher)" > /dev/null \
      || hres "boot$1.$vm.done" FAIL "no 'SPIKE $vm.done' within ${IMAGE_DONE_TIMEOUT}s"
  done
  note "idle ${IMAGE_IDLE}s"
  sleep "$IMAGE_IDLE"
  for p in $(pgrep -f com.apple.Virtualization.VirtualMachine); do
    case $VZ_BEFORE in *" $p "*) continue ;; esac
    n=$p
    for vm in $VMS; do [ "$(cat "$W/run/$vm.xpc" 2>/dev/null)" = "$p" ] && n=$vm; done
    _rss=$(ps -o rss= -p "$p" 2>/dev/null | tr -d ' ')
    [ -n "$_rss" ] || continue   # gone since pgrep
    hres "boot$1.mem.vz-xpc.$n" INFO "RSS $(( _rss / 1024 )) MiB, $(footprint_of "$p") after ${IMAGE_IDLE}s idle"
  done
  for vm in $VMS; do
    if u=$(ssh -F "$W/ssh/config" -o BatchMode=yes "spike-$vm" "free -m | awk '/^Mem:/ { print \"used \" \$3 \" MiB, buff/cache \" \$6 \" MiB, available \" \$7 \" MiB of \" \$2 }'" 2>/dev/null); then
      hres "boot$1.mem.guest.$vm" INFO "$u (idle)"
    else
      hres "boot$1.mem.guest.$vm" INFO "not measured: ssh spike-$vm failed"
    fi
  done
  stop_vms
  # the guests' own rows, named by boot
  for vm in $VMS; do
    _s=$W/vm/$vm/serial.log
    [ -f "$_s" ] || continue
    cp "$_s" "$R/serial-$vm-boot$1.log"
    tr -d '\r' < "$_s" | grep -a 'SPIKE RESULT ' | sed 's/.*SPIKE RESULT //' | awk '!seen[$0]++' \
      | while read -r _st _r _d; do hres "boot$1.$_st" "$_r" "$_d"; done
  done
}

image_run() {
  image_setup 1 || exit 1
  b=1
  while [ $b -le "$IMAGE_BOOTS" ]; do
    # every boot after the first: setup again, which must take the cache
    [ $b -gt 1 ] && { image_setup $b || exit 1; }
    image_boot $b || exit 1
    b=$((b + 1))
  done
}
