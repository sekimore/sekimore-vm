<#
The gw VM tells which kernel Debian has now, and the status says when it is newer (Issue #92). For
accept-gw.ps1, by Rows-File. ASCII only.
#>
$hintFile = '/var/lib/sekivm/newest-kernel'
$timer = (Ex 'gw' 'systemctl is-active sekivm-newest-kernel.timer' 10).Out.Trim()
$v = Vm-Of (Get-Status) 'gw'
# it fires by itself 5 to 10 minutes after a boot: wait for it, the VM is up for most of that already
for ($i = 0; $i -lt 150; $i++) {
  $up = (Ex 'gw' 'cut -d. -f1 /proc/uptime' 10).Out.Trim()
  $fired = (Ex 'gw' 'systemctl show -P LastTriggerUSec sekivm-newest-kernel.timer' 10).Out.Trim()
  if ($fired -match ':\d\d:' -or ($up -match '^\d+$' -and [int]$up -ge 720)) { break }
  Start-Sleep -Seconds 5
}
$checked = if ($v.PSObject.Properties['kernel_checked']) { $v.kernel_checked } else { 'never' }
Row 'gw.kernel.checked' $(if ($timer -eq 'active' -and "$checked" -match '^\d{10}$' -and $fired -match ':\d\d:') { 'PASS' } else { 'FAIL' }) "the gw VM looked for a newer kernel when its image was made (Unix time $checked), and its timer is $timer; it fired by itself: $(if ($fired) { $fired } else { 'never' }) (the VM is up for ${up}s; this shows the timer only: within 12 hours of the last look its script ends at once)"

# the look that the timer started may still run, and would write over the line below
$null = Ex 'gw' 'while [ $(systemctl show -P ActiveState sekivm-newest-kernel.service) = activating ]; do sleep 1; done' 420
# a newer one, as the guest would tell it; then text that is no kernel's release
$fakeRel = $v.kernel -replace '^\d+\.\d+\.\d+', '99.0.0'
$null = Ex 'gw' "echo '$fakeRel 1767000000' > $hintFile" 10
$t = (Svm @('status')).Out
$j = Vm-Of (Get-Status) 'gw'
$jr = if ($j.PSObject.Properties['newer_kernel']) { $j.newer_kernel } else { '' }
$null = Ex 'gw' "echo '99.0.0;evil-cloud 1767000000' > $hintFile" 10
$t2 = (Svm @('status')).Out
# the look itself, as the timer starts it; it tries again for minutes when apt-daily has the lists
$o = (Ex 'gw' "rm -f $hintFile; systemctl start sekivm-newest-kernel.service; cat $hintFile; date +%s" 420).Out
$fresh = $o -match '^(\S+) (\d+)\s+(\d+)\s*$' -and [int64]$Matches[3] - [int64]$Matches[2] -lt 120
$said = @($t -split "`n" | Where-Object { $_ -match 'newer kernel' }) -join ' '
Row 'gw.kernel.newer' $(if ($jr -eq $fakeRel -and $said.Contains("$fakeRel (this VM: $($v.kernel)): build the gw image again") -and $t2 -notmatch 'newer kernel|evil' -and $fresh) { 'PASS' } else { 'FAIL' }) "with a newer one in the VM's file, status: '$($said.Trim())', JSON: '$jr'; with a malformed one nothing: $($t2 -notmatch 'newer kernel|evil'); a look now: $(Oneline $o)"
