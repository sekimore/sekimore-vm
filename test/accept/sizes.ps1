# The zone VM's sizes, run by accept-gw.ps1 through Rows-File after its last `down`: with this
# computer's defaults, on a copy of the disks (a disk does not shrink, and the other rows want the
# small one). Leaves nothing.

$SzDisks = Join-Path $Work 'vm-sizes'
$SzConfig = Join-Path $Work 'sizes.toml'
$SzRounds = 2
function Sz-Num([string]$cmd) { $n = 0L; [void][long]::TryParse((Ex 'zone' $cmd 40).Out.Trim(), [ref]$n); return $n }
# No " in a command: Windows PowerShell 5.1 drops it from a program's arguments
# what the zone VM and its containers have, asked in there: MiB
function Sz-Is {
  $r = @{ mem = Sz-Num "awk '/MemTotal/ { print int(`$2 / 1024) }' /proc/meminfo"; cpus = Sz-Num 'nproc'; root = Sz-Num 'df -BM --output=size / | tail -n 1 | tr -dc 0-9'
    work = Sz-Num 'df -BM --output=size /srv/work | tail -n 1 | tr -dc 0-9' }
  foreach ($c in 'sandbox', 'trusted') {
    $r["$c-mem"] = Sz-Num "incus exec $c -- cat /sys/fs/cgroup/memory.max | awk '{ print int(`$1 / 1048576) }'"
    $r["$c-pids"] = Sz-Num "incus exec $c -- cat /sys/fs/cgroup/pids.max"
    $r["$c-disk"] = Sz-Num "btrfs filesystem usage -b /var/lib/incus/storage-pools/$c | awk '/Device size:/ { print int(`$3 / 1048576); exit }'"
  }
  return $r
}
# $s: the sizes from status --json. The pool lacks the part that is kept back (256 MiB), a file
# system its own structures
function Sz-Bad($s, $is) {
  $bad = @()
  if ($is.mem -gt $s.memory_mib -or $is.mem -lt $s.memory_mib * 0.9) { $bad += 'memory' }
  if ($is.cpus -ne $s.cpus) { $bad += 'cpus' }
  if ($is.root -lt $s.disk_mib * 0.95 - 512) { $bad += "the VM's file system" }
  if ($is.work -lt $s.work_mib * 0.95) { $bad += '/work' }
  foreach ($c in 'sandbox', 'trusted') {
    if ($is["$c-mem"] -ne $s.$c.memory_mib) { $bad += "$c memory" }
    if ($is["$c-pids"] -ne $s.$c.processes) { $bad += "$c processes" }
    if ($is["$c-disk"] -ne $s.$c.disk_mib - 256) { $bad += "$c disk" }
  }
  if ($s.sandbox.memory_mib + $s.trusted.memory_mib -ge $s.memory_mib) { $bad += 'the containers may take all of the memory' }
  return $bad
}
# the notes on sizes; one on the space this computer has left is not a fault
function Sz-Notes($st) { return @($st.PSObject.Properties | Where-Object { $_.Name -eq 'notes' } | ForEach-Object { $_.Value } | Where-Object { $_ -and $_ -notmatch 'has only' }) }
# what the README promises of that disk and memory: work, sandbox's and trusted's disk, sandbox's and
# trusted's memory (MiB). Worked out here, not asked of the program
function Sz-Want([long]$d, [long]$m) {
  $rest = $d - [Math]::Max(8192, 6144 + [Math]::Floor($d / 50)) - 3 * 4096
  $t = [Math]::Min([Math]::Floor($rest / 9), 12288); $w = [Math]::Floor(($rest - $t) * 3 / 8)
  $left = $m - (192 + [Math]::Floor($m / 48) + 640) - 512 - 768
  $tm = [Math]::Min([Math]::Floor($left / 16), 4096 - 768)
  return "$(4096 + $w) $(4096 + $rest - $t - $w) $(4096 + $t) $(512 + $left - $tm) $(768 + $tm)"
}
function Sz-Parts($s) { return "$($s.work_mib) $($s.sandbox.disk_mib) $($s.trusted.disk_mib) $($s.sandbox.memory_mib) $($s.trusted.memory_mib)" }
# this computer's defaults: memory and disk (MiB)
function Sz-Defaults {
  $g = [Math]::Ceiling((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB)
  if ($g -lt 24) { $g = [Math]::Floor($g * 3 / 8) } else { $g = [Math]::Floor($g / 2) }
  $v = New-Object IO.DriveInfo ([IO.Path]::GetPathRoot($Work))
  $d = [Math]::Floor([Math]::Min($v.TotalSize / 1GB * 2 / 5, $v.AvailableFreeSpace / 1GB / 2))
  return @([long]([Math]::Min($g, 32) * 1024), [long]([Math]::Max(20, [Math]::Min($d, 160)) * 1024))
}
# the two files of sizes.given after a change: "kept", or in words whether they are LOST, or were never
# written, so that nothing is known; or that nobody could look
function Sz-Files { return ((Ex 'zone' 'incus exec sandbox -- cat /root/sizes /work/sizes-mark' 40).Out -replace '\s+', ' ').Trim() }
function Sz-Kept([bool]$written) {
  if (-not $written) { return 'NOT WRITTEN before, so nothing is known about files' }
  $f = Sz-Files
  if ($f -eq 'kept work') { return 'kept' }
  if ($f -match '^cat: /.*No such file') { return "LOST: $f" }
  return "could not be read: $f"
}
# the status after an `up`; one that failed has no sizes, and its own words say why
function Sz-Status($up) {
  $st = Get-Status
  if (-not $st.PSObject.Properties['sizes']) { throw "no sizes in the status, up exited $($up.Code): $($up.Out)" }
  return $st
}
function Sz-Free { return [int]((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1024) }
# up, and what is needed to know why it failed. The next start writes the VMs' logs anew
function Sz-Up {
  $log = Join-Path $VmHome 'log\daemon.log'; $n0 = @(Get-Content -ErrorAction SilentlyContinue $log).Count
  $free = Sz-Free; $vmms = @(Get-Process -ErrorAction SilentlyContinue 'openvmm*').Count
  $t = Get-Date; $r = Svm @('up'); $secs = [int]((Get-Date) - $t).TotalSeconds
  $r.Said = "exit $($r.Code)"; $r.Round = "exit $($r.Code) after ${secs}s ($free MiB free and $vmms openvmm before)"
  if ($r.Code -ne 0) {
    $r.Said += " after ${secs}s ($free MiB free and $vmms openvmm before): $(Sz-Cut $r.Out 600); the zone VM $(if ((Ex 'zone' 'true' 10).Code -eq 0) { 'answers' } else { 'does not answer' })"
    $r.Said += "; daemon.log since: $(Sz-Cut (@(Get-Content -ErrorAction SilentlyContinue $log | Select-Object -Skip $n0) -join ' / ') 900)"
    foreach ($vm in 'zone', 'gw') {
      $r.Said += "; $vm openvmm: $(Sz-Cut (Tail (Join-Path $VmHome "log\$vm-openvmm.err") 5) 500); $vm console: $(Sz-Cut (Tail (Join-Path $VmHome "log\$vm-com1.log") 12) 900)"
    }
  }
  return $r
}
# the end of a text, in one line without control characters. From a whole word on: half an address
# would not be masked
function Sz-Cut([string]$s, [int]$n) {
  $s = ($s -replace '\x1b\[[0-9;?]*[A-Za-z]', '' -replace '[^\x20-\x7e]+', ' ').Trim()
  if ($s.Length -gt $n) { $s = '... ' + ($s.Substring($s.Length - $n) -replace '^\S*\s*', '') }
  return $s
}
# a VM's disk with all that belongs to it. Its record, too: without it `up` refuses the numbers of small.toml
function Sz-Copy($vm) {
  $from = Join-Path $Disks $vm.Name; $to = Join-Path $SzDisks $vm.Name
  New-Item -ItemType Directory -Force $to | Out-Null
  $c = Native $Tool @('sparsecopy', '-size', $vm.Disk, "$from\disk.raw", "$to\disk.raw")
  if ($c.Code -ne 0) { throw "sparse copy of $($vm.Name): $($c.Out)" }
  if (Test-Path "$from\boot") { Copy-Item -Recurse -Force "$from\boot" $to }
  if (Test-Path "$from\sizes.json") { Copy-Item -Force "$from\sizes.json" $to }
}
function Sz-Text($is) { return (($is.Keys | Sort-Object | ForEach-Object { "$_ $($is[$_])" }) -join ', ') }

# Sz-Set <settings>: in place of the host config, through the CLI
function Sz-Set([string]$text) {
  [IO.File]::WriteAllText($SzConfig, $text, $Utf8)
  $c = Svm @('config', '--import', $SzConfig)
  if ($c.Code -ne 0) { Write-Host "== config --import of the sizes failed: $($c.Out)" }
}
$old = @($env:SEKIMORE_VM_DISKS, $env:SEKIMORE_VM_CONFIG); $szJob = $null
Sz-Set ([IO.File]::ReadAllText((Join-Path $Here 'small.toml')))
try {
  foreach ($vm in $Vms) { Sz-Copy $vm }
  $env:SEKIMORE_VM_DISKS = $SzDisks
  # the small sizes first, and files to keep
  $r = Sz-Up
  $null = Ex 'zone' "incus exec sandbox -- sh -c 'echo kept > /root/sizes; echo work > /work/sizes-mark'" 40
  $small = Sz-Is; $s0 = (Sz-Status $r).sizes
  $bad = @(Sz-Bad $s0 $small)
  $f0 = Sz-Files; $written = $f0 -eq 'kept work'
  Row 'sizes.given' $(if ($r.Code -eq 0 -and $bad.Count -eq 0 -and $written) { 'PASS' } else { 'FAIL' }) "the sizes of small.toml: $(Sz-Text $small)$(if ($bad) { "; not as wanted: $($bad -join ', ')" }); two files to keep written: $(if ($written) { 'yes' } else { "no ($f0)" }); $($r.Said)"
  $null = Svm @('down')

  # settings without sizes: the disk stays as it is, memory follows. Then a settings file of before
  # that cannot be taken in
  Sz-Set ''
  $r = Sz-Up; $s = (Sz-Status $r).sizes; $is = Sz-Is; $bad = @(Sz-Bad $s $is); $kept = Sz-Kept $written
  $got = "$($s.disk_mib) $($s.work_mib) $($s.sandbox.disk_mib) $($s.trusted.disk_mib)"; $def = @(Sz-Defaults)
  $ok = $r.Code -eq 0 -and $bad.Count -eq 0 -and $kept -eq 'kept' -and $got -eq '20480 4096 4096 4096' -and $s.memory_mib -eq $def[0]
  Row 'sizes.keep' $(if ($ok) { 'PASS' } else { 'FAIL' }) "the sizes gone from the settings: the disk (all, /work, sandbox, trusted) keeps 20480 4096 4096 4096, is $got; memory by default $($def[0]), is $($s.memory_mib); inside: $(Sz-Text $is)$(if ($bad) { "; not as wanted: $($bad -join ', ')" }); files: $kept; $($r.Said)"
  $null = Svm @('down')
  # its record gone, too: the same, and `up` says what to write
  Remove-Item -Force -ErrorAction SilentlyContinue "$SzDisks\zone\sizes.json"
  $r = Sz-Up; $s = (Sz-Status $r).sizes; $is = Sz-Is; $bad = @(Sz-Bad $s $is); $kept = Sz-Kept $written
  $got = "$($s.disk_mib) $($s.work_mib) $($s.sandbox.disk_mib) $($s.trusted.disk_mib)"
  $ok = $r.Code -eq 0 -and $bad.Count -eq 0 -and $kept -eq 'kept' -and $got -eq '20480 4096 4096 4096' -and $r.Out -match 'nothing is recorded of the zone VM.*sekimore-vm config vm\.disk 60G'
  Row 'sizes.no-record' $(if ($ok) { 'PASS' } else { 'FAIL' }) "no sizes in the settings and no record: the disk keeps 20480 4096 4096 4096, is $got; inside: $(Sz-Text $is)$(if ($bad) { "; not as wanted: $($bad -join ', ')" }); files: $kept; $($r.Said), $(@($r.Out -split "`n" | Where-Object { $_ -match '^note' }) -join ' ')"
  $null = Svm @('down')
  $oldFile = Join-Path $Work 'old-settings.toml'
  [IO.File]::WriteAllText($oldFile, "[vm]`nmemory = `"3G`"`nmemry = `"3G`"`n", $Utf8)
  $env:SEKIMORE_VM_CONFIG = $oldFile
  $r = Sz-Up
  $env:SEKIMORE_VM_CONFIG = $old[1]
  $n = @((Get-Status).vms | Where-Object { $_.PSObject.Properties['pid'] -and $_.pid }).Count
  $m = Svm @('config', 'vm.memory'); $stays = Test-Path $oldFile
  $ok = $r.Code -eq 1 -and $r.Out -match 'old-settings\.toml: line 3: vm\.memry: no such key; nothing was moved in' -and $n -eq 0 -and $stays -and $m.Out -match 'vm\.memory: not set'
  Row 'sizes.old-file' $(if ($ok) { 'PASS' } else { 'FAIL' }) "a settings file of before with a wrong line: up exits $($r.Code), VMs running: $n, the file stays: $stays, vm.memory: $($m.Out); $($r.Out)"
  Remove-Item -Force -ErrorAction SilentlyContinue $oldFile

  # this computer's defaults, on a disk marked as new, as the image build leaves it
  [IO.File]::WriteAllText("$SzDisks\zone\sizes.json", '{"new": true, "disk_mib": 20480}', $Utf8)
  $t0 = Get-Date
  $r = Sz-Up
  $secs = ((Get-Date) - $t0).TotalSeconds
  $st = Sz-Status $r; $s = $st.sizes; $is = Sz-Is
  # what is free, with what the disk takes already, moves while this runs: 8 GiB either way
  $def = @(Sz-Defaults); $want = Sz-Want $s.disk_mib $def[0]; $got = Sz-Parts $s
  $defOk = $s.memory_mib -eq $def[0] -and [Math]::Abs($s.disk_mib - $def[1]) -le 8192
  $kept = Sz-Kept $written
  $bad = @(Sz-Bad $s $is)
  $ok = $r.Code -eq 0 -and $bad.Count -eq 0 -and $kept -eq 'kept' -and $defOk -and $got -eq $want -and @(Sz-Notes $st).Count -eq 0
  Row 'sizes.default' $(if ($ok) { 'PASS' } else { 'FAIL' }) ("the disk as new, with this computer's sizes ({0:N0} GiB memory for the zone VM, disk {1:N0} GiB), up in {2:N1}s: {3}; files from before: {4}{5}; wanted: memory {8}, disk {9} or so, /work, sandbox, trusted (disk), sandbox, trusted (memory) {10}, got {11}; notes: {6}; exit {7}" -f ($s.memory_mib / 1024), ($s.disk_mib / 1024), $secs, (Sz-Text $is), $kept, $(if ($bad) { "; not as wanted: $($bad -join ', ')" }), (@(Sz-Notes $st) -join ' | '), $r.Code, $def[0], $def[1], $want, $got)
  $h = ''
  for ($i = 0; $i -lt 20 -and $h -notmatch '^ok [23]\d\d'; $i++) { $h = Zn "https $SB $AllowHost $ip" 30 }
  Row 'sizes.default.net' $(if ($h -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "sandbox reaches https://$AllowHost/ with those sizes: $h"

  # what the zone VM takes of this computer: idle, during work like a large build, and after it.
  # The daemon's child is only openvmm's front: a worker below it runs the VM. Windows may count the
  # guest's memory for neither (vmmem, or no process at all), so what the computer has free is said too
  $szPid = [int](Vm-Of $st 'zone').pid
  function Sz-Takes {
    $all = @(Get-CimInstance Win32_Process); $tree = @($szPid)
    for ($i = 0; $i -lt $tree.Count; $i++) { $tree += @($all | Where-Object { $_.ParentProcessId -eq $tree[$i] } | ForEach-Object { [int]$_.ProcessId }) }
    $ws = { param($l) [int](($l | ForEach-Object { [double]$_.WorkingSetSize } | Measure-Object -Sum).Sum / 1MB) }
    $own = @($all | Where-Object { $tree -contains [int]$_.ProcessId }); $vmmem = @($all | Where-Object { $_.Name -like 'vmmem*' })
    $sum = 0; if ($own.Count) { $sum = & $ws $own }
    $v = 'none'; if ($vmmem.Count) { $v = "$(& $ws $vmmem) MiB in $($vmmem.Count)" }
    return "computer has $(Sz-Free) MiB free, openvmm's $($own.Count) processes $sum MiB resident, vmmem $v, inside used $(Sz-Num "free -m | awk '/^Mem:/ { print `$3 }'") and cache $(Sz-Num "free -m | awk '/^Mem:/ { print `$6 }'") MiB"
  }
  Start-Sleep -Seconds 30
  $m0 = Sz-Takes; $mb = [int]($s.sandbox.memory_mib * 0.6)
  $szJob = Start-Job { $min = [long]::MaxValue; while ($true) { $f = [long](Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory; if ($f -lt $min) { $min = $f; $f }; Start-Sleep -Seconds 1 } }
  $null = Zn "load $mb" 600
  $low = @(Receive-Job $szJob -ErrorAction SilentlyContinue | Select-Object -Last 1)
  Stop-Job $szJob; Remove-Job -Force $szJob; $szJob = $null
  $m1 = Sz-Takes; Start-Sleep -Seconds 60; $m2 = Sz-Takes
  $null = Ex 'zone' 'sync; echo 3 > /proc/sys/vm/drop_caches' 60; Start-Sleep -Seconds 20; $m3 = Sz-Takes
  $lowText = 'not measured'; if ($low.Count) { $lowText = "$([int]($low[0] / 1024)) MiB" }
  # both containers at their limits at once: each is stopped by its own, the VM goes on
  $h = Zn 'full' 300; $h2 = Zn "https $SB $AllowHost $ip" 30
  Row 'sizes.both-full' $(if ($h -match '^ok' -and $h2 -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "$h; sandbox reaches https://$AllowHost/ after it: $h2"
  $null = Svm @('down'); Start-Sleep -Seconds 5
  Row 'sizes.memory' 'INFO' "what the zone VM takes of the computer. Idle: $m0. Then sandbox filled $mb MiB of memory and wrote and read a file; least free meanwhile: $lowText. At its end: $m1. A minute later: $m2. With the caches in the VM dropped: $m3. After down (both VMs): $(Sz-Free) MiB free"

  # two more starts: the same sizes, no note. A failed one is told, and the next is made all the same
  $same = $true; $now = ''; $each = @()
  foreach ($i in 1..$SzRounds) {
    $ids = @(Ours | ForEach-Object { [int]$_.ProcessId }); $dp = Daemon-Pid
    $null = Svm @('down'); $leftNow = @(Left-Now $ids $dp)
    $r = Sz-Up; $st = Get-Status; $now = 'none'; $why = @()
    if ($leftNow.Count) { $why += "still there as down returned: $($leftNow -join ', ')" }
    if ($st -and $st.PSObject.Properties['sizes']) { $now = Sz-Parts $st.sizes; $why += @(@(Sz-Bad $st.sizes (Sz-Is)) + @(Sz-Notes $st) | Where-Object { $_ }) }
    $ok = $r.Code -eq 0 -and $now -eq $got -and $why.Count -eq 0
    if (-not $ok) { $same = $false }
    $each += "round $i`: $(if ($ok) { $r.Round } else { "$($r.Said); sizes $now; $($why -join ' | ')" })"
  }
  Row 'sizes.again' $(if ($same) { 'PASS' } else { 'FAIL' }) "down and up $SzRounds times: the same sizes: $got; $($each -join '; ')"
  $null = Svm @('down')

  $null = Svm @('down')
  Sz-Set "[vm]`ndisk = `"20G`"`n"
  $r = Sz-Up

  $s1 = Get-Status
  Row 'sizes.shrink' $(if ($r.Code -eq 1 -and $r.Out -match 'a disk does not shrink' -and @($s1.vms | Where-Object { $_.PSObject.Properties['pid'] -and $_.pid }).Count -eq 0) { 'PASS' } else { 'FAIL' }) "a smaller disk is refused and no VM starts: exit $($r.Code), $($r.Out)"

  # larger again by the settings, less memory: at the next start, nothing lost
  $null = Svm @('down')
  Sz-Set "[vm]`nmemory = `"3G`"`ndisk = `"$([int]($s.disk_mib / 1024) + 10)G`"`nwork = `"$([int][Math]::Ceiling($s.work_mib / 1024) + 5)G`"`n"
  $r = Sz-Up
  $st = Sz-Status $r; $s2 = $st.sizes; $is = Sz-Is
  $kept = Sz-Kept $written
  $bad = @(Sz-Bad $s2 $is)
  $ok = $r.Code -eq 0 -and $bad.Count -eq 0 -and $kept -eq 'kept' -and $s2.memory_mib -eq 3072 -and $s2.work_mib -gt $s.work_mib -and @(Sz-Notes $st).Count -eq 0
  Row 'sizes.grow' $(if ($ok) { 'PASS' } else { 'FAIL' }) "new settings at the next start: $(Sz-Text $is); files from before: $kept$(if ($bad) { "; not as wanted: $($bad -join ', ')" }); notes: $(@(Sz-Notes $st) -join ' | '); $($r.Said)"
} finally {
  if ($szJob) { Remove-Job -Force $szJob }
  $null = Svm @('down')
  $env:SEKIMORE_VM_DISKS = $old[0]; $env:SEKIMORE_VM_CONFIG = $old[1]
  Sz-Set ([IO.File]::ReadAllText((Join-Path $Here 'small.toml')))
  Remove-Item -Force -ErrorAction SilentlyContinue $SzConfig
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $SzDisks
}
