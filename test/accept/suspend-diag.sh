#!/usr/bin/env bash
# For suspend.sh, when `suspend` could not save the zone VM (Issue #204): what the failure depends
# on, in one run. vz's save is written by the Virtualization XPC service, through a sandbox
# extension vfkit hands it for the path, so the path's form counts as much as its mode.
# - suspend.diag.paths: the same VM, which runs on after a failed save, saved by hand over vfkit's
#   REST socket to other places, from the nearest to ours to the farthest, until one works (the VM
#   then stops, and `up` boots it again for the rows after)
# - suspend.diag.process: a VM of this shell's own (no disk, no console pipe, no guard, no daemon),
#   as the spike's kit started vfkit, saved to a folder like ours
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

# --- a VM of this shell's own, as the spike's kit started vfkit ------------------------------------
_md=$DISKS/$_dg; mkdir -p "$_md"; chmod 700 "$_md"
"$VFKIT" --cpus 1 --memory 512 --bootloader "efi,variable-store=$_md/efi-vars,create" \
  --restful-uri "unix://$_md/rest.sock" > "$_md/vfkit.log" 2>&1 &
_vp=$!
for _i in $(seq 30); do [ -S "$_md/rest.sock" ] && break; sleep 1; done
sleep 3
_a=$(_save_to "$_md/rest.sock" "$_md/state.vzvmsave")
_sz=$(ls -ln "$_md/state.vzvmsave" 2>/dev/null | awk '{print $5}')
sleep 2; kill "$_vp" 2>/dev/null; wait "$_vp" 2>/dev/null
row suspend.diag.process INFO "vfkit started from this shell (pid $_vp, 512 MiB, EFI only), saved to $_md (drwx------): ${_a:-no answer}${_sz:+, $_sz bytes}; its log: $(grep -a -i -E 'save|paus|permission|error' "$_md/vfkit.log" | tail -n 4 | cut -c1-200 | oneline)"
rm -f "$_md/state.vzvmsave" "$_md/efi-vars" "$_md/vfkit.log" "$_md/rest.sock"
rmdir "$_md" 2>/dev/null
