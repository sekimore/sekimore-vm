# The zone VM's sizes, run by accept-gw.ps1 through Rows-File after its last `down`: with this
# computer's defaults, on a copy of the disks (a disk does not shrink, and the other rows want the
# small one). Leaves nothing.

$SzDisks = Join-Path $Work 'vm-sizes'
$SzConfig = Join-Path $Work 'sizes.toml'
function Sz-Num([string]$cmd) { $n = 0L; [void][long]::TryParse((Ex 'zone' $cmd 40).Out.Trim(), [ref]$n); return $n }
# what the zone VM and its containers have, asked in there: MiB
function Sz-Is {
  $r = @{ mem = Sz-Num "awk '/MemTotal/ { print int(`$2 / 1024) }' /proc/meminfo"; cpus = Sz-Num 'nproc'; root = Sz-Num 'df -BM --output=size / | tail -n 1 | tr -dc 0-9'
    work = Sz-Num 'df -BM --output=size /srv/work | tail -n 1 | tr -dc 0-9' }
  foreach ($c in 'sandbox', 'trusted') {
    $r["$c-mem"] = Sz-Num "incus exec $c -- cat /sys/fs/cgroup/memory.max | awk '{ printf `"%d`", `$1 / 1048576 }'"
    $r["$c-pids"] = Sz-Num "incus exec $c -- cat /sys/fs/cgroup/pids.max"
    $r["$c-disk"] = Sz-Num "btrfs filesystem usage -b /var/lib/incus/storage-pools/$c | awk '/Device size:/ { printf `"%d`", `$3 / 1048576; exit }'"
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
function Sz-Text($is) { return (($is.Keys | Sort-Object | ForEach-Object { "$_ $($is[$_])" }) -join ', ') }

$old = @($env:SEKIMORE_VM_DISKS, $env:SEKIMORE_VM_CONFIG)
try {
  foreach ($vm in $Vms) {
    $from = Join-Path $Disks $vm.Name; $to = Join-Path $SzDisks $vm.Name
    New-Item -ItemType Directory -Force $to | Out-Null
    $c = Native $Tool @('sparsecopy', '-size', $vm.Disk, "$from\disk.raw", "$to\disk.raw")
    if ($c.Code -ne 0) { throw "sparse copy of $($vm.Name): $($c.Out)" }
    if (Test-Path "$from\boot") { Copy-Item -Recurse -Force "$from\boot" $to }
  }
  $env:SEKIMORE_VM_DISKS = $SzDisks
  # the small sizes first, and files to keep
  $r = Svm @('up')
  $null = Ex 'zone' 'incus exec sandbox -- sh -c "echo kept > /root/sizes; echo work > /work/sizes-mark"' 40
  $small = Sz-Is; $s0 = (Get-Status).sizes
  $bad = @(Sz-Bad $s0 $small)
  Row 'sizes.given' $(if ($r.Code -eq 0 -and $bad.Count -eq 0) { 'PASS' } else { 'FAIL' }) "the sizes of small.toml: $(Sz-Text $small)$(if ($bad) { "; not as wanted: $($bad -join ', ')" })"
  $null = Svm @('down')

  # no settings: this computer's defaults
  $env:SEKIMORE_VM_CONFIG = Join-Path $Work 'no-such.toml'
  $t0 = Get-Date
  $r = Svm @('up')
  $secs = ((Get-Date) - $t0).TotalSeconds
  $st = Get-Status; $s = $st.sizes; $is = Sz-Is
  $kept = (Ex 'zone' 'incus exec sandbox -- cat /root/sizes /work/sizes-mark' 40).Out -replace '\s+', ' '
  $bad = @(Sz-Bad $s $is)
  $ok = $r.Code -eq 0 -and $bad.Count -eq 0 -and $kept.Trim() -eq 'kept work' -and $s.disk_mib -ge 40960 -and $s.sandbox.disk_mib -gt $s0.sandbox.disk_mib
  Row 'sizes.default' $(if ($ok) { 'PASS' } else { 'FAIL' }) ("the same disk with this computer's sizes ({0:N0} GiB memory for the zone VM, disk {1:N0} GiB), up in {2:N1}s: {3}; files from before: {4}{5}; notes: {6}; exit {7}" -f ($s.memory_mib / 1024), ($s.disk_mib / 1024), $secs, (Sz-Text $is), $kept, $(if ($bad) { "; not as wanted: $($bad -join ', ')" }), (@($st.notes) -join ' | '), $r.Code)
  $h = ''
  for ($i = 0; $i -lt 20 -and $h -notmatch '^ok [23]\d\d'; $i++) { $h = Zn "https $SB $AllowHost $ip" 30 }
  Row 'sizes.default.net' $(if ($h -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "sandbox reaches https://$AllowHost/ with those sizes: $h"

  # what the zone VM takes of this computer: idle, during work like a large build, and after it
  $szPid = [int](Vm-Of $st 'zone').pid
  function Sz-Takes { $p = Get-Process -Id $szPid; return ('{0:N0} MiB in the working set, {1:N0} private, inside used {2} and cache {3} MiB' -f ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB), (Sz-Num "free -m | awk '/^Mem:/ { print `$3 }'"), (Sz-Num "free -m | awk '/^Mem:/ { print `$6 }'")) }
  Start-Sleep -Seconds 30
  $m0 = Sz-Takes; $mb = [int]($s.sandbox.memory_mib * 0.6)
  $null = Zn "load $mb" 600
  $peak = (Get-Process -Id $szPid).PeakWorkingSet64 / 1MB
  $m1 = Sz-Takes; Start-Sleep -Seconds 60; $m2 = Sz-Takes
  $null = Ex 'zone' 'sync; echo 3 > /proc/sys/vm/drop_caches' 60; Start-Sleep -Seconds 20; $m3 = Sz-Takes
  Row 'sizes.memory' 'INFO' ("what the zone VM takes of the computer. Idle: {0}. Then sandbox filled {1} MiB of memory and wrote and read a file; most: {2:N0} MiB. At its end: {3}. A minute later: {4}. With the caches in the VM dropped: {5}" -f $m0, $mb, $peak, $m1, $m2, $m3)

  $null = Svm @('down')
  [IO.File]::WriteAllText($SzConfig, "[vm]`ndisk = `"20G`"`n", $Utf8)
  $env:SEKIMORE_VM_CONFIG = $SzConfig
  $r = Svm @('up')

  $s1 = Get-Status
  Row 'sizes.shrink' $(if ($r.Code -eq 1 -and $r.Out -match 'a disk does not shrink' -and @($s1.vms | Where-Object { $_.pid }).Count -eq 0) { 'PASS' } else { 'FAIL' }) "a smaller disk is refused and no VM starts: exit $($r.Code), $($r.Out)"

  # larger again by the settings, less memory: at the next start, nothing lost
  $null = Svm @('down')
  [IO.File]::WriteAllText($SzConfig, "[vm]`nmemory = `"3G`"`ndisk = `"$([int]($s.disk_mib / 1024) + 10)G`"`nwork = `"$([int][Math]::Ceiling($s.work_mib / 1024) + 5)G`"`n", $Utf8)
  $r = Svm @('up')
  $s2 = (Get-Status).sizes; $is = Sz-Is
  $kept = (Ex 'zone' 'incus exec sandbox -- cat /root/sizes /work/sizes-mark' 40).Out -replace '\s+', ' '
  $bad = @(Sz-Bad $s2 $is)
  $ok = $r.Code -eq 0 -and $bad.Count -eq 0 -and $kept.Trim() -eq 'kept work' -and $s2.memory_mib -eq 3072 -and $s2.work_mib -gt $s.work_mib
  Row 'sizes.grow' $(if ($ok) { 'PASS' } else { 'FAIL' }) "new settings at the next start: $(Sz-Text $is); files from before: $kept$(if ($bad) { "; not as wanted: $($bad -join ', ')" }); exit $($r.Code)"
} finally {
  $null = Svm @('down')
  $env:SEKIMORE_VM_DISKS = $old[0]; $env:SEKIMORE_VM_CONFIG = $old[1]
  Remove-Item -Force -ErrorAction SilentlyContinue $SzConfig
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $SzDisks
}
