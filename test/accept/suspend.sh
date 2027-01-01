#!/usr/bin/env bash
# Suspend and resume of the zone VM (Issue #204), for accept-gw.sh, which sources this while both
# VMs run and the containers can be used, and needs both running again after it. The state is
# saved while the daemon runs and restored by a new daemon (what a host restart in between leaves);
# a real restart of the host is not part of a run. accept-gw.ps1 has these rows as INFO: not yet on
# Windows.
# shellcheck disable=SC2154,SC2319,SC2012,SC2086

# what comes after needs both VMs and the containers again, whatever happened in these rows
_suspend_after() {
  if [ "$(vm_get gw state) $(vm_get zone state)" != 'running running' ]; then
    _r=$(svm up) || die "after the suspend rows the VMs do not run again: $(echo "$_r" | tail -n 3 | oneline)"
    [ "$(zn ready 110)" = ok ] || die "after the suspend rows the containers do not run again"
  fi
}
_zst() { status_json | json_get "[v for v in s['vms'] if v['name'] == 'zone'][0]['state']"; }
_boot() { ex "$1" 'cat /proc/sys/kernel/random/boot_id' 10; }
_saved=$DISKS/zone/saved
_tag=sv$$

# --- suspend.save: the zone VM's state on the disk, user-only; the gw VM off and nothing of it saved --
_b0=$(_boot zone); _g0=$(_boot gw)
_m=$(zn "mark $_tag" 30); _p0=${_m#pid }
_r=$(svm suspend); _c=$?
_zs=$(_zst); _line=$(svm status | grep '^zone ')
_mode=$(stat -f %Lp "$_saved/state.vzvmsave" 2>&1); _dmode=$(stat -f %Lp "$_saved" 2>&1)
_gws=$(ls -A "$DISKS/gw/saved" 2>/dev/null | oneline)
_d=$(svm status -v | head -n 1)
_vz=$(vz_pids "$DISKS" | oneline)
# vfkit-suspend.patch logs whether vz can save this VM's devices (Issue #204's first question)
_can=$(grep -a 'save/restore support: ' "$VMHOME/log/zone-vfkit.err" 2>/dev/null | tail -n 1 | sed 's/.*save\/restore support: //; s/"$//')
[ $_c = 0 ] && [ "$_zs" = suspended ] && [ "$_mode" = 600 ] && [ "$_dmode" = 700 ] && [ -z "$_gws" ] \
  && [ "$_d" = 'daemon not running' ] && [ -z "$_vz" ] && [[ $_line == *'suspended  saved '*' UTC, '* ]] && [[ $_p0 =~ ^[1-9][0-9]*$ ]]
_v=$?
# on a failure, what vfkit logged of it and what the folder had (ls -le: owner, mode, ACL)
_why=; [ $_c = 0 ] || _why="; vfkit: $(grep -a -i -E 'save|permission|error' "$VMHOME/log/zone-vfkit.err" 2>/dev/null | tail -n 4 | cut -c1-300 | oneline); folder: $(ls -lende "$_saved" 2>&1 | oneline)"
# a user who is not the one at the GUI, or whose login keychain is locked, cannot save (vz answers
# "permission denied" wherever the file goes, whatever the devices and the signature: the Mac runs
# of PR #216), as a runner's user: nobody at the GUI (console root), or another person logged in at
# it. That is not the product's verdict, a person's Mac gives it (suspend-probe.sh)
_kc=$(security show-keychain-info "$HOME/Library/Keychains/login.keychain-db" 2>&1); _con=$(stat -f %Su /dev/console 2>&1)
_me=$(id -un)
_cannot=
if [ $_c != 0 ] && [[ $_r == *'permission denied'* ]] \
  && { [ "$_con" != "$_me" ] || [[ $_kc == *'User interaction is not allowed'* ]]; }; then
  _locked=unlocked; [[ $_kc == *'User interaction is not allowed'* ]] && _locked=locked
  _cannot="runner cannot save: locked keychain, no GUI user (console $_con, this user $_me, keychain $_locked; the verdict is suspend-probe.sh's on a person's Mac)"
fi
if [ -n "$_cannot" ]; then
  # the save is not judged here, but what a failed save must leave is: both VMs running on, the zone
  # VM the same boot with the same process in sandbox, the daemon up
  _b1=$(_boot zone); _p1=$(zn "marked $_tag" 30); _p1=${_p1#pid }
  _st=$(vm_get gw state) _d=$(svm status -v | head -n 1)
  [ "$_zs" = running ] && [ "$_st" = running ] && [ "${#_b0}" = 36 ] && [ "$_b1" = "$_b0" ] && [ "$_p1" = "$_p0" ] \
    && [[ $_d != 'daemon not running' ]]
  case $? in 0) _sv=INFO ;; *) _sv=FAIL ;; esac
  row suspend.save $_sv "$_cannot; suspend exit $_c: $(echo "$_r" | grep -E '^sekimore-vm: ' | cut -c1-300 | oneline); after it: zone $_zs (boot $_b0 -> $_b1, sandbox's marked process pid $_p0 -> ${_p1:-none}), gw $_st, $_d"
  for _sr in resume.restore resume.gw-fresh resume.stale-refused; do row "$_sr" INFO "not tried: $_cannot"; done
  zn "unmark $_tag" >/dev/null
  _suspend_after
  return 0
fi
row suspend.save "$(verdict_of $_v)" "suspend exit $_c: $(echo "$_r" | grep -E '^(gw|zone) |^sekimore-vm: ' | oneline); vz can save it: ${_can:-no line in zone-vfkit.err}; status: $_line (JSON $_zs); state file mode ${_mode}, folder ${_dmode}; under gw/saved: ${_gws:-nothing}; $_d; VM processes left: ${_vz:-none}; sandbox's marked process before: pid $_p0$_why"

# a failed save: what it depends on (suspend-diag.sh)
# shellcheck source=SCRIPTDIR/suspend-diag.sh
[ $_c = 0 ] || . "$HERE/suspend-diag.sh"

# --- resume.restore: the same boot, the same process in sandbox, the clock set, the state used once -----
sleep 5
_r=$(svm up); _c=$?
_b1=$(_boot zone); _p1=$(zn "marked $_tag" 30); _p1=${_p1#pid }
_gt=$(ex zone 'date +%s.%N' 10); _ht=$(now)
_skew=$(calc "$_gt - $_ht" 2); _line=$(svm status | grep '^zone ')
_left=$(ls -A "$_saved" 2>/dev/null | oneline)
[ $_c = 0 ] && [ "${#_b0}" = 36 ] && [ "$_b1" = "$_b0" ] && [ "$_p1" = "$_p0" ] && num "${_skew#-}" && holds "${_skew#-} < 1.5" \
  && [[ $_line == *'resumed (saved '* ]] && [ -z "$_left" ]
row resume.restore "$(verdict_of $?)" "up exit $_c: zone boot $_b0 -> $_b1; sandbox's marked process pid $_p0 -> ${_p1:-none}; guest clock minus host's ${_skew}s; status: $_line; left in the saved folder: ${_left:-nothing}$([ $_c = 0 ] || echo "; up: $(echo "$_r" | tail -n 3 | oneline)")"

# --- resume.gw-fresh: a new gw VM, the wires to it, the rules in force again ---------------------------
_g1=$(_boot gw)
for _i in $(seq 60); do _h=$(https $SB); _h2=$(https $TR); ok23 "$_h" && ok23 "$_h2" && break; sleep 1; done
_dn=$(zn "dns $GA $DENIED")
_ln=$(status_json | json_get "' '.join(w['name'] + ('=linked' if w['relay'] and w['gw'] and w['zone'] else '=not') for w in s['wires'])")
_gws=$(ls -A "$DISKS/gw/saved" 2>/dev/null | oneline)
[ "${#_g1}" = 36 ] && [ "$_g1" != "$_g0" ] && ok23 "$_h" && ok23 "$_h2" && [ "$_dn" = 'ok rcode=3 answers=' ] \
  && [ "$_ln" = 'a=linked b=linked' ] && [ -z "$_gws" ]
row resume.gw-fresh "$(verdict_of $?)" "the gw VM booted anew (boot $_g0 -> $_g1), nothing of it saved (${_gws:-nothing}); wires: $_ln; sandbox https://$ALLOW/: $_h, trusted: $_h2; $DENIED from sandbox: $_dn"
zn "unmark $_tag" >/dev/null

# --- resume.stale-refused: a disk changed since the save: refused, booted from the disk, the state gone --
_m=$(zn "mark ${_tag}b" 30); _p0=${_m#pid }
_b2=$(_boot zone)
_r0=$(svm suspend); _c0=$?
touch "$DISKS/zone/disk.raw"
_r=$(svm up); _c=$?
_rd=$(zn ready 110)
_b3=$(_boot zone); _p1=$(zn "marked ${_tag}b" 30)
_left=$(ls -A "$_saved" 2>/dev/null | oneline); _zs=$(_zst)
[ $_c0 = 0 ] && [ $_c = 1 ] && [[ $_r == *'saved state of the zone VM was not used (its disk changed since the save): it booted from its disk'* ]] \
  && [ "${#_b3}" = 36 ] && [ "$_b3" != "$_b2" ] && [ "$_rd" = ok ] && [ "$_zs" = running ] && [ -z "$_left" ]
row resume.stale-refused "$(verdict_of $?)" "suspend exit $_c0$([ $_c0 = 0 ] || echo " ($(echo "$_r0" | grep '^sekimore-vm: ' | oneline))"), the disk touched, up exit $_c: $(echo "$_r" | grep -E '^sekimore-vm: |^zone ' | oneline); zone boot $_b2 -> $_b3; containers $_rd; sandbox's marked process: $_p1; left in the saved folder: ${_left:-nothing}"

_suspend_after
