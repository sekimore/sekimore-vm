#!/usr/bin/env bash
# The gw VM tells which kernel Debian has now, and the status says when it is newer (Issue #92),
# for accept-gw.sh, which sources this while both VMs run. The rows are rows-kernel.ps1's.
# shellcheck disable=SC2154,SC2319

_f=/var/lib/sekivm/newest-kernel
_o=$(ex gw 'systemctl is-active sekivm-newest-kernel.timer' 10)
_k=$(vm_get gw kernel); _t=$(vm_get gw kernel_checked)
# it fires by itself 5 to 10 minutes after a boot: wait for it, the VM is up for most of that already
for _i in $(seq 150); do
  _up=$(ex gw 'cut -d. -f1 /proc/uptime' 10); _l=$(ex gw 'systemctl show -P LastTriggerUSec sekivm-newest-kernel.timer' 10)
  [[ $_l == *:*:* ]] && break
  [[ $_up =~ ^[0-9]+$ ]] && [ "$_up" -ge 720 ] && break
  sleep 5
done
[ "$_o" = active ] && [[ $_t =~ ^[0-9]{10}$ && $_l == *:*:* ]]
row gw.kernel.checked "$(verdict_of $?)" "the gw VM looked for a newer kernel when its image was made (Unix time ${_t:-never}), and its timer is $_o; it fired by itself: ${_l:-never} (the VM is up for ${_up}s; this shows the timer only: within 12 hours of the last look its script ends at once)"

# the look that the timer started may still run, and would write over the line below
ex gw "while [ \$(systemctl show -P ActiveState sekivm-newest-kernel.service) = activating ]; do sleep 1; done" 420 >/dev/null
# a newer one, as the guest would tell it; then text that is no kernel's release
_new=$(echo "$_k" | sed -E 's/^[0-9]+\.[0-9]+\.[0-9]+/99.0.0/')
ex gw "echo '$_new 1767000000' > $_f" 10 >/dev/null
_s=$(svm status | grep 'newer kernel'); _j=$(vm_get gw newer_kernel)
ex gw "echo '99.0.0;evil-cloud 1767000000' > $_f" 10 >/dev/null
_s2=$(svm status | grep -E 'newer kernel|evil')
# the look itself, as the timer starts it; it tries again for minutes when apt-daily has the lists
_o=$(ex gw "rm -f $_f; systemctl start sekivm-newest-kernel.service; cat $_f; date +%s" 420 | oneline)
_re='^[^ ]+ ([0-9]+), ([0-9]+)$'
_ok=1
[ "$_j" = "$_new" ] && [[ $_s == *"$_new (this VM: $_k): build the gw image again"* ]] && [ -z "$_s2" ] \
  && [[ $_o =~ $_re ]] && [ $((BASH_REMATCH[2] - BASH_REMATCH[1])) -lt 120 ] && _ok=0
row gw.kernel.newer "$(verdict_of $_ok)" "with a newer one in the VM's file, status: '$_s', JSON: '$_j'; with a malformed one: '${_s2:-nothing}'; a look now: $_o"
