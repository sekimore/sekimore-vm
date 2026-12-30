#!/usr/bin/env bash
# The gw VM tells which kernel Debian has now, and the status says when it is newer (Issue #92),
# for accept-gw.sh, which sources this while both VMs run. The rows are kernel.ps1's.
# shellcheck disable=SC2154,SC2319

_f=/var/lib/sekivm/newest-kernel
_o=$(ex gw 'systemctl is-active sekivm-newest-kernel.timer' 10)
_k=$(vm_get gw kernel); _t=$(vm_get gw kernel_checked)
# it fires by itself 5 to 10 minutes after a boot, and an hour after it did
_l=$(ex gw 'cut -d. -f1 /proc/uptime; systemctl show -P LastTriggerUSec sekivm-newest-kernel.timer' 10 | oneline)
_up=${_l%%,*}; _l=${_l#*,}; _l=$(echo $_l); [ "$_l" = "$_up" ] && _l=
[ "$_o" = active ] && [[ $_t =~ ^[0-9]{10}$ && $_up =~ ^[0-9]+$ ]] && { [ "$_up" -lt 720 ] || [ -n "$_l" ]; }
row gw.kernel.checked "$(verdict_of $?)" "the gw VM looked for a newer kernel when its image was made (Unix time ${_t:-never}), and its timer is $_o; it last fired: ${_l:-not yet} (the VM is up for ${_up}s; it fires 5 to 10 minutes after a boot)"

# a newer one, as the guest would tell it; then text that is no kernel's release
_new=$(echo "$_k" | sed -E 's/^[0-9]+\.[0-9]+\.[0-9]+/99.0.0/')
ex gw "echo '$_new 1767000000' > $_f" 10 >/dev/null
_s=$(svm status | grep 'newer kernel'); _j=$(vm_get gw newer_kernel)
ex gw "echo '99.0.0;evil-cloud 1767000000' > $_f" 10 >/dev/null
_s2=$(svm status | grep -E 'newer kernel|evil')
# the look itself, as the timer starts it
_o=$(ex gw "rm -f $_f; systemctl start sekivm-newest-kernel.service; cat $_f; date +%s" 120 | oneline)
_re='^[^ ]+ ([0-9]+), ([0-9]+)$'
_ok=1
[ "$_j" = "$_new" ] && [[ $_s == *"$_new (this VM: $_k): build the gw image again"* ]] && [ -z "$_s2" ] \
  && [[ $_o =~ $_re ]] && [ $((BASH_REMATCH[2] - BASH_REMATCH[1])) -lt 120 ] && _ok=0
row gw.kernel.newer "$(verdict_of $_ok)" "with a newer one in the VM's file, status: '$_s', JSON: '$_j'; with a malformed one: '${_s2:-nothing}'; a look now: $_o"
