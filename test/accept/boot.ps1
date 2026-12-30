<#
The gw VM's direct kernel boot (Issue #80), for accept-gw.ps1, which dot-sources this after
lib.ps1: Take-Boot when the image is built, Boot-Rows on the running VMs. ASCII only.
#>

# Take-Boot: what image\gw\boot.sh left in the VM, into <disks>\gw\boot, checked against the VM's
# own sha256 and pinned by sekimore-vm boot-files. Returns the error, or ''.
function Take-Boot([string]$sock, [string]$dir) {
  $i = Exec-Guest $sock 'cat /var/lib/sekivm/boot/info' 20
  if ($i.Code -ne 0 -or $i.Out -notmatch '^RELEASE=(\S+) ROOT=(\S+) KERNEL=(\S+) INITRD=(\S+) BASE=(\S+)$') { return "info: $($i.Out)" }
  $rel = $Matches[1]; $rootId = $Matches[2]; $ks = $Matches[3]; $rs = $Matches[4]; $baseRel = $Matches[5]
  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  foreach ($n in @('vmlinuz', 'initrd.img')) {
    $argv = @('exec', '-sock', $sock, '-timeout', '120', '--', "cat /var/lib/sekivm/boot/$n")
    $p = Start-Process -FilePath $Tool -ArgumentList (($argv | ForEach-Object { Quote-Arg $_ }) -join ' ') -NoNewWindow -PassThru -Wait `
      -RedirectStandardOutput (Join-Path $dir $n) -RedirectStandardError "$dir.err"
    if ($p.ExitCode -ne 0) { return "$n`: exit $($p.ExitCode) $(Tail "$dir.err")" }
  }
  $r = Svm @('boot-files', $dir, '--release', $rel, '--root', $rootId, '--kernel-sha256', $ks, '--initrd-sha256', $rs)
  if ($r.Code -ne 0) { return $r.Out }
  $null = Exec-Guest $sock 'rm -rf /var/lib/sekivm/boot' 20
  Row 'gw.kernel' 'INFO' "the image has Debian's current kernel, ${rel}; the base image came with ${baseRel}$(if ($rel -eq $baseRel) { ', the same' })"
  return ''
}

# How the gw VM was booted, by the status and by the guest: 'direct <kernel>', 'uefi <kernel>', or
# what does not fit
function Boot-How {
  $v = Vm-Of (Get-Status) 'gw'
  if (-not $v -or -not $v.PSObject.Properties['boot']) { return 'no boot in the status' }
  $r = Ex 'gw' 'uname -r; cat /proc/cmdline; ls /usr/lib/modules/$(uname -r)/modules.dep'
  $l = @($r.Out -split "`r?`n")
  if ($r.Code -ne 0 -or $l.Count -ne 3) { return "guest: $(Oneline $r.Out)" }
  $marked = " $($l[1]) " -match ' sekivm\.boot=direct '
  if ($marked -ne ($v.boot -eq 'direct')) { return "status says $($v.boot), the guest's command line: $($l[1])" }
  if ($v.boot -eq 'direct' -and $v.kernel -ne $l[0]) { return "status says kernel $($v.kernel), the guest $($l[0])" }
  return "$($v.boot) $($l[0])"
}

# Where the gw VM's last boot spent its time, in seconds from the start of openvmm's process
function Boot-Parts {
  $v = Vm-Of (Get-Status) 'gw'
  $start = (Get-Process -Id ([int]$v.pid)).StartTime
  $a = Get-Date
  $r = Ex 'gw' 'cut -d'' '' -f1 /proc/uptime; systemctl show -p UserspaceTimestampMonotonic --value; systemctl show -p ActiveEnterTimestampMonotonic --value sekimore-gw.service; systemctl show -p ActiveEnterTimestampMonotonic --value sekivm-fwd@a.service'
  $b = Get-Date
  $n = @($r.Out -split "`r?`n" | Where-Object { $_ -match '^[\d.]+$' } | ForEach-Object { [double]::Parse($_, [Globalization.CultureInfo]::InvariantCulture) })
  if ($n.Count -ne 4) { return $null }
  $k = (($a - $start).TotalSeconds + ($b - $start).TotalSeconds) / 2 - $n[0]
  return @($k, ($k + $n[1] / 1e6), ($k + $n[2] / 1e6), ($k + $n[3] / 1e6))
}

function Boot-Rows {
  $dir = Join-Path $Disks 'gw\boot'
  $json = Join-Path $dir 'boot.json'; $off = Join-Path $dir 'boot.json.off'
  $ok = Join-Path $Disks 'gw\provisioned.ok'
  $how = Boot-How
  Row 'gw.boot' $(if ($how -match '^direct \S+$') { 'PASS' } else { 'FAIL' }) "the gw VM booted the image's kernel directly, by the status and by the guest's own command line and uname, with that kernel's modules on its disk: $how"
  if ($how -notmatch '^direct \S+$') { Row 'gw.boot.rows' 'FAIL' 'the other rows of the direct boot did not run'; return }

  # From here a stop half-way leaves the image changed: the next run then builds it again.
  $okText = [IO.File]::ReadAllText($ok); Remove-Item -Force $ok
  $good = [IO.File]::ReadAllText($json)

  # the files of a running VM cannot be changed, removed or replaced: each try must end in a sharing
  # violation (0x80070020), not in just any error
  $odd = @()
  foreach ($n in @('vmlinuz', 'initrd.img')) {
    $f = Join-Path $dir $n
    foreach ($do in @('write', 'rename', 'delete')) {
      $got = 'done'
      try {
        if ($do -eq 'write') { $s = [IO.File]::Open($f, 'Open', 'Write', 'ReadWrite, Delete'); $s.Dispose() }
        elseif ($do -eq 'rename') { [IO.File]::Move($f, "$f.moved"); [IO.File]::Move("$f.moved", $f) }
        else { [IO.File]::Delete($f) }
      } catch { $got = '0x{0:X8}' -f $_.Exception.GetBaseException().HResult }
      if ($got -ne '0x80070020') { $odd += "$do $n`: $got" }
    }
  }
  Row 'gw.boot.held' $(if ($odd.Count -eq 0) { 'PASS' } else { 'FAIL' }) "vmlinuz and initrd.img cannot be written, renamed or deleted while the VM runs: $(if ($odd.Count) { $odd -join ', ' } else { 'a sharing violation each time' })"
  if ($odd.Count -gt 0) { Row 'gw.boot.rows' 'FAIL' 'the other rows of the direct boot did not run'; return }

  # another hash: refused before the running VM is stopped
  $was = (Vm-Of (Get-Status) 'gw').pid
  $bad = [regex]::Replace($good, '("kernel":\s*\{\s*"sha256":\s*")[0-9a-f]{8}', '${1}00000000')
  [IO.File]::WriteAllText($json, $bad, $Utf8)
  $r = Svm @('restart', 'gw')
  [IO.File]::WriteAllText($json, $good, $Utf8)
  $v = Vm-Of (Get-Status) 'gw'
  $up = (Ex 'gw' 'echo alive').Out
  Row 'gw.boot.mismatch' $(if ($bad -ne $good -and $r.Code -ne 0 -and $r.Out -match 'vmlinuz: sha256 [0-9a-f]{64}, want 0{8}' -and $v.pid -eq $was -and $up -eq 'alive') { 'PASS' } else { 'FAIL' }) "a kernel that is not the pinned one: restart gw exits $($r.Code) ($(Oneline $r.Out)); the running VM stays (pid $was, now $($v.pid), $up)"

  # both ways to boot, in turn: the times, and that a disk without boot.json still boots
  $parts = @{ direct = @(); uefi = @() }; $odd = @()
  for ($i = 1; $i -le $RestartRounds; $i++) {
    foreach ($mode in @('uefi', 'direct')) {
      if ($mode -eq 'uefi') { Move-Item -Force $json $off } else { Move-Item -Force $off $json }
      $r = Svm @('restart', 'gw')
      $h = if ($r.Code -eq 0) { Boot-How } else { "restart: $(Oneline $r.Out)" }
      if ($h -notmatch "^$mode \S+$") { $odd += "$mode $i`: $h"; continue }
      # sekimore-gw and the forwarder may still be starting
      $q = $null
      for ($j = 0; $j -lt 20; $j++) { $q = Boot-Parts; if ($q -and $q[3] -gt $q[0] -and $q[2] -gt $q[0]) { break }; Start-Sleep -Milliseconds 500 }
      if ($q -and $q[3] -gt $q[0] -and $q[2] -gt $q[0]) { $parts[$mode] += , $q } else { $odd += "$mode $i`: no times" }
    }
  }
  $h = Zn "https $SB $AllowHost $ip" 30
  Row 'gw.boot.uefi' $(if ($odd.Count -eq 0 -and $h -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "without boot.json the gw VM boots with UEFI and says so, and with it directly again, $RestartRounds times each; then sandbox: $h $($odd -join '; ')"
  foreach ($mode in @('uefi', 'direct')) {
    $m = @($parts[$mode])
    if ($m.Count -eq 0) { Row "gw.boot.time.$mode" 'FAIL' 'no round measured'; continue }
    $c = @(0..3 | ForEach-Object { $x = $_; Median @($m | ForEach-Object { $_[$x] }) })
    Row "gw.boot.time.$mode" 'INFO' ('medians of {0}, seconds after openvmm started: the kernel runs {1:N2}, systemd {2:N2}, sekimore-gw is ready {3:N2}, the forwarder of sandbox''s wire runs {4:N2}' -f $m.Count, $c[0], $c[1], $c[2], $c[3])
  }

  # The kernel's modules gone from the disk. A unit puts them back at the next boot that gets as
  # far as systemd: the UEFI one below.
  $unit = @('[Unit]', 'DefaultDependencies=no', 'After=systemd-remount-fs.service', 'Before=systemd-modules-load.service systemd-udevd.service',
    'ConditionPathExists=/usr/lib/modules.away', '[Service]', 'Type=oneshot', 'ExecStart=/bin/mv /usr/lib/modules.away /usr/lib/modules', '[Install]', 'WantedBy=sysinit.target') -join "`n"
  $e = Push-Bytes (Join-Path $VmHome 'run\gw.sock') $Utf8.GetBytes("$unit`n") '/etc/systemd/system/sekivm-accept-modules.service'
  $r = Ex 'gw' 'systemctl enable sekivm-accept-modules.service && mv /usr/lib/modules /usr/lib/modules.away && sync && echo moved'
  if ($e -or $r.Out -notmatch 'moved$') { Row 'gw.boot.no-modules' 'FAIL' "could not move the modules away: $e $(Oneline $r.Out)"; return }
  # openvmm empties the console's file at each start; so a line found later is this boot's
  $com = Join-Path $VmHome 'log\gw-com1.log'; $said = 'sekivm: this disk has no modules'
  $old = Select-String -Path $com -Pattern $said -Quiet
  $t = Get-Date
  $r = Svm @('restart', 'gw')
  $secs = ((Get-Date) - $t).TotalSeconds
  $con = Select-String -Path $com -Pattern $said | Select-Object -First 1
  Move-Item -Force $json $off
  $r2 = Svm @('up')
  $h = if ($r2.Code -eq 0) { Boot-How } else { "up: $(Oneline $r2.Out)" }
  $c = Ex 'gw' 'systemctl disable sekivm-accept-modules.service; rm -f /etc/systemd/system/sekivm-accept-modules.service; [ -e /usr/lib/modules.away ] && echo away || echo back; sync'
  Move-Item -Force $off $json
  $r3 = Svm @('restart', 'gw')
  $h3 = if ($r3.Code -eq 0) { Boot-How } else { "restart: $(Oneline $r3.Out)" }
  $pass = $r.Code -ne 0 -and $r.Out -match 'exited with .*direct boot of kernel' -and $secs -lt 30 -and -not $old -and $con -and $h -match '^uefi ' -and $h3 -match '^direct '
  Row 'gw.boot.no-modules' $(if ($pass) { 'PASS' } else { 'FAIL' }) ('a disk without the kernel''s modules: restart gw fails after {0:N1}s, not at a timeout: {1}; the console: {2}; with the modules back: {3}, then {4}' -f $secs, (Oneline $r.Out), $(if ($con) { $con.Line.Trim() } else { 'nothing' }), $h, $h3)
  if ($pass -and $c.Out -match '(?m)^back\s*$') { [IO.File]::WriteAllText($ok, $okText, $Utf8) }
}
