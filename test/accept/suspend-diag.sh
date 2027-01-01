#!/usr/bin/env bash
# For suspend.sh, when `suspend` could not save the zone VM (Issue #204): what the failure depends
# on, in one run. vz's save is written by the Virtualization XPC service, through a sandbox
# extension vfkit hands it for the path, so the path's form counts as much as its mode.
# - suspend.diag.paths: the same VM, which runs on after a failed save, saved by hand over vfkit's
#   REST socket to other places, from the nearest to ours to the farthest, until one works (the VM
#   then stops, and `up` boots it again for the rows after)
# - suspend.diag.process: VMs of this shell's own (no daemon, no guard), as the spike's kit started
#   vfkit: the pinned build, a copy signed as the spike's was, and one kind of device each
# vfkit-suspend.patch pauses before it saves; a failed pause answers "pause: ...", so an error that
# starts with "save: " had the VM paused. Both rows are INFO: suspend.save has the verdict.
# shellcheck disable=SC2154,SC2012

_save_to() { # socket path -> "ok" or vfkit's answer
  curl -s -m 300 --unix-socket "$1" -X POST -H 'Content-Type: application/json' \
    -d "{\"path\": \"$2\"}" http://vfkit/vm/save 2>&1 | tr -d '\r' | cut -c1-240
}
_tmp=${TMPDIR:-$(getconf DARWIN_USER_TEMP_DIR)}; _tmp=${_tmp%/}
_dg=diag$$
_api=$VMHOME/run/zone-vfkit.sock
_vf=$VMHOME/log/zone-vfkit.err
_zpid=$(status_json | json_get "[v for v in s['vms'] if v['name'] == 'zone'][0]['pid']" 2>/dev/null)
_sig=$(codesign -dv --entitlements - "$VFKIT" 2>&1 | grep -E 'flags=|Identifier=|Signature=|virtualization|network|hypervisor' | oneline)
_args=$(ps -o args= -p "$_zpid" 2>/dev/null | cut -c1-600)
_phys=$(cd "$_saved" 2>/dev/null && pwd -P)
# the candidates: "label|folder|its mode" (the file is <folder>/state.vzvmsave)
_cands="saved-0755|$_saved|755
saved-physical|$_phys|700
home-hidden-0755|$HOME/.sekimore-vm-$_dg|755
home-0755|$HOME/sekimore-vm-$_dg|755
tmpdir|$_tmp|keep
tmpdir-private|/private$_tmp|keep"
_tried=; _won=
while IFS='|' read -r _l _dir _m; do
  [ -n "$_won" ] && break
  [ -n "$_dir" ] || { _tried="$_tried; $_l: no folder"; continue; }
  [ "$_l" = saved-physical ] && [ "$_dir" = "$_saved" ] && { _tried="$_tried; $_l: the same as saved"; continue; }
  [ "$_l" = tmpdir-private ] && case $_tmp in /private/*|'') _tried="$_tried; $_l: TMPDIR is $_tmp"; continue ;; esac
  mkdir -p "$_dir" 2>/dev/null
  [ "$_m" = keep ] || chmod "$_m" "$_dir"
  _f=$_dir/state-$_dg.vzvmsave
  _a=$(_save_to "$_api" "$_f")
  case $_a in *pauseMs*) _won=$_l; _r="saved (${_a})" ;; *) _r=$_a ;; esac
  _tried="$_tried; $_l ($(ls -lend "$_dir" 2>&1 | awk '{print $1, $3, $4}') $_dir): $_r"
  [ "$_l" = saved-0755 ] && chmod 700 "$_saved"
  rm -f "$_f"
done <<< "$_cands"
rmdir "$HOME/.sekimore-vm-$_dg" "$HOME/sekimore-vm-$_dg" 2>/dev/null
row suspend.diag.paths INFO "the zone VM saved by hand: ${_won:-no place worked}${_tried}; vfkit's log: $(grep -a -i -E 'save|paus|permission|sandbox' "$_vf" 2>/dev/null | tail -n 6 | cut -c1-200 | oneline); vfkit ${_args:-(pid ${_zpid:-?} not found)}; signature: $_sig"
if [ -n "$_won" ]; then
  # the VM stopped after the save: bring both up again for the rows after
  _u=$(svm up); _uc=$?; _rd=$(zn ready 110)
  note "after the save by hand: up exit $_uc, zone ${_rd:-not ready}"
fi

# --- suspend.diag.context: what differs from the spike's save, which worked (Issue #26: a terminal
# on the person's Mac, macOS 26.7.2). A runner is a launchd service: no GUI session, maybe no
# unlocked login keychain, and vz's save is written by its XPC service
_anc=; _pp=$$
for _i in 1 2 3 4 5 6 7 8; do
  _l=$(ps -o pid=,ppid=,user=,comm= -p "$_pp" 2>/dev/null | awk '{ $1 = $1; print }')
  [ -n "$_l" ] || break
  _anc="$_anc${_anc:+ < }$_l"
  _pp=$(echo "$_l" | awk '{print $2}'); [ "$_pp" -gt 1 ] 2>/dev/null || break
done
_gui=$(launchctl print "gui/$(id -u)" 2>&1); _guirc=$?; _gui=$(echo "$_gui" | head -n 1 | cut -c1-120)
_usr=$(launchctl print "user/$(id -u)" 2>&1 | head -n 1 | cut -c1-120)
_kc=$(security show-keychain-info "$HOME/Library/Keychains/login.keychain-db" 2>&1 | cut -c1-160 | oneline)
row suspend.diag.context INFO "$(sw_vers -productName) $(sw_vers -productVersion) ($(sw_vers -buildVersion)), $(uname -m); user $(id -un) ($(id -u)), console $(stat -f %Su /dev/console 2>&1); manager $(launchctl managername 2>&1); gui/$(id -u): ${_gui:-nothing} (rc $_guirc); user/$(id -u): ${_usr:-nothing}; login keychain: ${_kc:-no answer}; XPC_SERVICE_NAME=${XPC_SERVICE_NAME:-unset}; processes: $_anc"

# --- VMs of this shell's own, as the spike's kit started vfkit (no daemon, no guard) -------------
# suspend.diag.process: each VM boots the kit's Debian image (an APFS clone of it) under EFI, as the
# spike's did: an EFI VM with no disk to boot stops at once, and vfkit with it. First the pinned
# vfkit alone; only when that one runs (REST /vm/state says Running) the rest: a copy signed as the
# spike's was (ad hoc, vfkit's own vf.entitlements, no hardened runtime), and the pinned one with
# one more kind of the zone VM's devices each. Which of them saves says where "permission denied"
# comes from; a VM that does not run says why (its exit code and the last lines of its log).
_md=$DISKS/$_dg; mkdir -p "$_md"; chmod 700 "$_md"
# vfkit answers {"canPause":…,"state":"VirtualMachineStateRunning"}: the state's value, which
# comes last (a cut of the whole answer loses it), or the answer itself when it has none
_state() {
  _sa=$(curl -sS -m 5 --unix-socket "$1" http://vfkit/vm/state 2>&1 | tr -d '\r\n')
  _sv=$(printf '%s' "$_sa" | grep -o '"state": *"[A-Za-z]*"' | cut -d'"' -f4)
  echo "${_sv:-$(printf '%s' "$_sa" | cut -c1-160)}"
}
_n=0
_try() { # label vfkit [device args...] -> one "label: result" line
  _tl=$1 _tb=$2; shift 2
  _n=$((_n + 1)); _td=$_md/t$_n; mkdir -p "$_td"; chmod 700 "$_td"
  "$_tb" --log-level debug --cpus 2 --memory 1024 --bootloader "efi,variable-store=$_td/efi-vars,create" \
    --device "virtio-blk,path=$_md/disk.raw" --restful-uri "unix://$_td/rest.sock" "$@" \
    > "$_td/vfkit.log" 2>&1 3> >(cat > /dev/null) &
  _tp=$!
  _st=
  for _i in $(seq 60); do
    kill -0 "$_tp" 2>/dev/null || break
    [ -S "$_td/rest.sock" ] && _st=$(_state "$_td/rest.sock") && case $_st in *StateRunning|Running) break ;; esac
    sleep 1
  done
  if ! kill -0 "$_tp" 2>/dev/null; then
    wait "$_tp"; _rc=$?
    _res="did not run: vfkit exit $_rc; its log: $(grep -a -v '^$' "$_td/vfkit.log" | tail -n 5 | cut -c1-220 | oneline)"
  elif [[ $_st != *StateRunning && $_st != Running ]]; then
    _res="did not run: no Running in 60 s (state ${_st:-none}); its log: $(tail -n 3 "$_td/vfkit.log" | cut -c1-220 | oneline)"
  else
    sleep 5
    _a=$(curl -sS -m 120 --unix-socket "$_td/rest.sock" -X POST -H 'Content-Type: application/json' \
      -d "{\"path\": \"$_td/state.vzvmsave\"}" -w ' (http %{http_code})' http://vfkit/vm/save 2>&1 | tr -d '\r' | cut -c1-200)
    case $_a in *pauseMs*) _res="SAVED $(ls -ln "$_td/state.vzvmsave" 2>/dev/null | awk '{print $5}') bytes" ;; *) _res="ran, not saved: ${_a:-no answer}" ;; esac
  fi
  kill "$_tp" 2>/dev/null; wait "$_tp" 2>/dev/null
  rm -f "$_td/state.vzvmsave" "$_td/efi-vars" "$_td/rest.sock" "$_td/vfkit.log"
  rmdir "$_td" 2>/dev/null
  echo "$_tl: $_res"
}
# vfkit's own entitlements, from the pinned source (what its Makefile and the spike signed with)
_pin=$REPO/third_party/vfkit/pin.json
_su=$(pin_get "$_pin" "p['source_url']"); _ss=$(pin_get "$_pin" "p['source_sha256']")
_ent=$_md/vf.entitlements _entfrom=
_src=$_md/src _spike='' _spikewhy="the source could not be fetched"
mkdir -p "$_src"
if curl -fsSL --retry 2 -m 120 -o "$_md/src.tar.gz" "$_su" 2>/dev/null && [ "$(sha256 "$_md/src.tar.gz")" = "$_ss" ] \
  && tar -xzf "$_md/src.tar.gz" -C "$_src" 2>/dev/null; then
  _sd=$(ls -d "$_src"/vfkit-* | head -n 1)
  cp "$_sd/vf.entitlements" "$_ent" && _entfrom="vfkit ${_su##*/}"
  # the spike's vfkit as its mem.sh built it: this source with vfkit-suspend.patch alone (not the
  # pinned build's diskcache patch), go build, ad hoc with vfkit's own entitlements
  if (cd "$_sd" && patch -p1 < "$REPO/spike/vz-wiring/vfkit-suspend.patch") > "$_md/spike-build.log" 2>&1 \
    && (cd "$_sd" && CGO_ENABLED=1 GOTOOLCHAIN=local "$GO" build -o "$_md/vfkit-spike" ./cmd/vfkit) >> "$_md/spike-build.log" 2>&1 \
    && codesign --force -s - --entitlements "$_ent" "$_md/vfkit-spike" >> "$_md/spike-build.log" 2>&1; then
    _spike=$_md/vfkit-spike; _spikewhy=
  else
    _spikewhy="the build failed: $(grep -v '^go: downloading' "$_md/spike-build.log" | tail -n 2 | cut -c1-200 | oneline)"
  fi
fi
rm -rf "${_src:?}"
if [ -z "$_entfrom" ]; then
  # the source was not to be had: vfkit's vf.entitlements as the kit knows it
  cat > "$_ent" <<'XML'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>com.apple.security.network.client</key>
	<true/>
	<key>com.apple.security.network.server</key>
	<true/>
	<key>com.apple.security.virtualization</key>
	<true/>
</dict>
</plist>
XML
  _entfrom="the kit's copy (the source could not be fetched)"
fi
_adhoc=$_md/vfkit-adhoc
cp "$VFKIT" "$_adhoc" && _cs=$(codesign --force -s - --entitlements "$_ent" "$_adhoc" 2>&1 | oneline)
_adsig=$(codesign -dv "$_adhoc" 2>&1 | grep -E 'flags=' | oneline)
_ents=$(grep -o 'com\.apple\.[a-z.-]*' "$_ent" | oneline)
cp -c "$BASE" "$_md/disk.raw" 2>/dev/null || cp "$BASE" "$_md/disk.raw"
_res=$(_try pinned "$VFKIT")
case $_res in
  *'did not run'*) _res="$_res; the rest not tried: the pinned vfkit did not run here" ;;
  *)
    _res=$(
      echo "$_res"
      _try adhoc "$_adhoc"
      _try pinned+serial-file "$VFKIT" --device "virtio-serial,logFilePath=$_md/serial.log"
      _try pinned+serial-pipe "$VFKIT" --device "virtio-serial,logFilePath=/dev/fd/3"
      _try pinned+vsock "$VFKIT" --device "virtio-vsock,port=1025,socketURL=$_md/v.sock,connect" --device "virtio-vsock,port=1024,socketURL=$_md/v.sock_1024,listen"
      _try pinned+net-nat "$VFKIT" --device "virtio-net,nat,mac=02:5e:c0:00:00:7f"
      _try adhoc+serial-pipe "$_adhoc" --device "virtio-serial,logFilePath=/dev/fd/3"
      if [ -n "$_spike" ]; then _try spike-build "$_spike"; else echo "spike-build: not tried: $_spikewhy"; fi
      # in the person's GUI session, where the spike ran from a terminal (launchctl asuser)
      # shellcheck disable=SC2016
      printf '#!/bin/sh\nexec launchctl asuser "$(id -u)" "$@"\n' > "$_md/asuser"; chmod 755 "$_md/asuser"
      _try pinned-asuser "$_md/asuser" "$VFKIT"
    ) ;;
esac
row suspend.diag.process INFO "$(echo "$_res" | tr -d '\r' | tr '\n' ';' | sed 's/;$//; s/;/; /g'); the copy: $_adsig, entitlements $_ents from $_entfrom${_cs:+ ($_cs)}"
rm -f "$_md/disk.raw" "$_md/serial.log" "$_md/src.tar.gz" "$_md/spike-build.log" "$_md/vfkit-spike" "$_md/asuser" "$_adhoc" "$_ent" "$_md/v.sock" "$_md/v.sock_1024"
rmdir "$_md" 2>/dev/null
