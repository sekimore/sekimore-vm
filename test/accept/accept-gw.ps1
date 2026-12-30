<#
sekimore-vm acceptance, slice 2 (Issue #62): the gw VM image with sekimore-gw on Windows x64.

  powershell -ExecutionPolicy Bypass -File test\accept\accept-gw.ps1

The gw VM runs sekimore-gw as a systemd service (image\gw\provision.sh: the .deb built from
third_party\sekimore-gw\pin.json, gateway.yml from `sekimore-vm gw-config`, no Docker). The zone
VM runs the sandbox and trusted containers under Incus (image\zone\provision.sh, Issue #78): wire
a is sandbox's eth0, wire b trusted's. Rows: the gateway under systemd, DNS and SNI egress per
wire, the API off the wire, the wire guard, and gw.restart.time.
Its own disks (vm-gw\ in the work folder), so slice 1's disks stay as they are. See README.md.
Windows PowerShell 5.1 or PowerShell 7. ASCII only (5.1 reads a file without a BOM as ANSI).
#>
[CmdletBinding()]
param(
  [string]$Work = '',
  [string]$Results = '',
  [string]$OpenVmm = '',
  [string]$SekimoreVm = '',
  [string]$Go = '',
  [string]$Firmware = '',
  [int]$ProvisionTimeout = 2400,
  [switch]$Reprovision,
  [switch]$FetchOpenVmm,
  [int]$WireMtu = 65520,
  [int]$RestartRounds = 3,
  # allowed on both wires; the trusted-only name on wire b only; the denied name on neither
  [string]$AllowHost = 'github.com',
  [string]$TrustedOnlyHost = 'api.github.com',
  [string]$DeniedHost = 'example.org'
)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
# Windows PowerShell 5.1 may offer only TLS 1.0/1.1, which GitHub and go.dev refuse
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$Here = $PSScriptRoot
$Repo = (Resolve-Path (Join-Path $Here '..\..')).Path
$Spike = Join-Path $Repo 'spike\win-cable'
if (-not $Work) { $Work = Join-Path $env:LOCALAPPDATA 'sekimore-vm-accept' }
if (-not $Results) { $Results = Join-Path $Here 'results' }
$GoVersion = '1.25.14'
$FwVersion = 'v26.0.62'
$ImageUrl = 'https://cloud.debian.org/images/cloud/trixie/latest'
$Utf8 = New-Object System.Text.UTF8Encoding $false
$Pin = Get-Content -Raw (Join-Path $Repo 'third_party\openvmm\pin.json') | ConvertFrom-Json
$PinX64 = $Pin.artifacts | Where-Object { $_.target -eq 'x86_64-windows' } | Select-Object -First 1
$GwPin = Get-Content -Raw (Join-Path $Repo 'third_party\sekimore-gw\pin.json') | ConvertFrom-Json

# The wires as crates/service/src/config.rs has them. The gw VM's TAPs get no address: the
# gateway takes them by MAC (gateway.yml); the zone VM's get none either: the containers' config has
# their addresses. Image: the second provisioning stage, Done: what it writes, Disk: the disk's size.
$Vms = @(
  @{ Name = 'gw'; NicMac = '02:5e:c0:00:00:01'; Wires = 'a:1024:02:5e:c0:00:01:01,b:1026:02:5e:c0:00:02:01'
     Image = 'image\gw\provision.sh'; Done = '/var/lib/sekivm/gw-image'; Log = '/var/log/sekivm-gw-image.log'; Disk = '8G' },
  @{ Name = 'zone'; NicMac = '02:5e:c0:00:00:03'; Wires = 'a:1024:02:5e:c0:00:01:02,b:1026:02:5e:c0:00:02:02'
     Image = 'image\zone\provision.sh'; Done = '/var/lib/sekivm/zone-image'; Log = '/var/log/sekivm-zone-image.log'; Disk = '20G' }
)
$GA = '10.100.1.1'; $SB = '10.100.1.2'; $GB = '10.100.2.1'; $TR = '10.100.2.2'
$GaMac = '02:5e:c0:00:01:01'; $SbMac = '02:5e:c0:00:01:02'; $TrMac = '02:5e:c0:00:02:02'

$VmHome = Join-Path $Work 'home'
$Disks = Join-Path $Work 'vm-gw80'   # measurement only: a copy of vm-gw
$ProvRun = Join-Path $Work 'prov'
$Tool = Join-Path $Work 'bin\sekivm-cable.exe'
# where the rows' helpers go in the guests
$Guest = '/opt/sekivm/accept'
$WA = "python3 $Guest/wire-attack.py"   # in the gw VM; the zone's side is zone.sh attack

$Ts = Get-Date -Format 'yyyyMMdd-HHmmss'
$ResDir = Join-Path $Results $Ts
New-Item -ItemType Directory -Force -Path $ResDir | Out-Null
$Rows = Join-Path $ResDir 'rows.txt'
$MetaFile = Join-Path $ResDir 'meta.txt'
$NotesFile = Join-Path $ResDir 'notes.md'
foreach ($f in @($Rows, $MetaFile, $NotesFile)) { [IO.File]::WriteAllText($f, '', $Utf8) }
Start-Transcript -Path (Join-Path $ResDir 'run.log') | Out-Null

. (Join-Path $PSScriptRoot 'lib.ps1')

# a file's bytes, with CRLF turned into LF (a Windows checkout may have CRLF)
function Lf-Bytes([string]$path) {
  $t = [IO.File]::ReadAllText($path) -replace "`r`n", "`n"
  return $Utf8.GetBytes($t)
}
function Sha256-Hex([byte[]]$b) {
  $h = [Security.Cryptography.SHA256]::Create()
  try { return (($h.ComputeHash($b) | ForEach-Object { $_.ToString('x2') }) -join '') } finally { $h.Dispose() }
}
# Push-Bytes: a file into a guest over its control channel, base64 in pieces (no double quotes
# on the command line: Windows PowerShell 5.1 mangles them for a native program)
function Push-Bytes([string]$sock, [byte[]]$bytes, [string]$dest, [string]$mode = '0644') {
  $b64 = [Convert]::ToBase64String($bytes)
  $tmp = "$dest.b64"
  $dir = $dest.Substring(0, $dest.LastIndexOf('/'))
  $r = Exec-Guest $sock "mkdir -p $dir && : > $tmp" 20
  if ($r.Code -ne 0) { return "mkdir: $($r.Out)" }
  for ($i = 0; $i -lt $b64.Length; $i += 6000) {
    $part = $b64.Substring($i, [Math]::Min(6000, $b64.Length - $i))
    $r = Exec-Guest $sock "printf %s $part >> $tmp" 20
    if ($r.Code -ne 0) { return "write: $($r.Out)" }
  }
  $r = Exec-Guest $sock "base64 -d $tmp > $dest && rm -f $tmp && chmod $mode $dest && sha256sum $dest" 20
  $want = Sha256-Hex $bytes
  if ($r.Code -ne 0 -or $r.Out -notmatch "^$want ") { return "check: $($r.Out)" }
  return ''
}
function Push-File([string]$sock, [string]$path, [string]$dest, [string]$mode = '0644') {
  return Push-Bytes $sock (Lf-Bytes $path) $dest $mode
}
function Gw([string]$cmd, [int]$timeout = 20) { return (Ex 'gw' "bash $Guest/gw.sh $cmd" $timeout).Out }
function Zn([string]$cmd, [int]$timeout = 20) { return (Ex 'zone' "bash $Guest/zone.sh $cmd" $timeout).Out }
# Atk: wire-attack.py in sandbox, once per argument list
function Atk([string[]]$list, [int]$timeout = 30) {
  return (Ex 'zone' (($list | ForEach-Object { "bash $Guest/zone.sh attack $_" }) -join '; ') $timeout).Out
}
function Ctr([string]$name) {
  $v = 0
  [void][int]::TryParse((Gw "ctr sandbox $name"), [ref]$v)
  return $v
}
function Oneline([string]$s) { return ($s -replace "`r?`n", ', ') }
# Zones-Rows: guest\zones-check.sh in the zone VM as a unit (it takes minutes), polled; its rows as
# zones.<step>. $expect: the rows it must print; one that is missing is a FAIL.
function Zones-Rows([string]$what, [string]$argv, [string[]]$expect, [int]$timeout) {
  $f = "/run/sekivm-zones-$what.txt"
  $s = Ex 'zone' "rm -f $f; systemd-run --quiet --collect --unit=sekivm-zones-$what -p StandardOutput=file:$f -p StandardError=file:$f.err bash $Guest/zones-check.sh $what $argv" 20
  if ($s.Code -ne 0) { Row "zones.$what" 'FAIL' "could not start zones-check.sh: $($s.Out)"; return }
  $end = (Get-Date).AddSeconds($timeout)
  do {
    Start-Sleep -Seconds 5
    $st = (Ex 'zone' "systemctl is-active sekivm-zones-$what.service" 10).Out
  } while ($st -match '^(active|activating)' -and (Get-Date) -lt $end)
  $null = Ex 'zone' "systemctl stop sekivm-zones-$what.service" 30
  $o = (Ex 'zone' "cat $f" 20).Out
  $got = @{}
  foreach ($line in ($o -split "`r?`n")) {
    if ($line -match '^ROW (\S+) (PASS|FAIL|INFO) (.*)$') { $k = $Matches[1]; $got[$k] = $true; Row "zones.$k" $Matches[2] $Matches[3] }
  }
  $err = (Ex 'zone' "tail -n 5 $f.err" 10).Out
  foreach ($k in $expect) {
    if (-not $got.ContainsKey($k)) { Row "zones.$k" 'FAIL' "not checked: zones-check.sh $what printed no such row ($(if ($o -match '(^|\n)DONE') { 'it ended' } else { "it did not end within ${timeout}s" })): $(Oneline $err)" }
  }
}
# Verdict: an attack row is FAIL when its frames did not reach the tenant's lan0 (no guard counter
# moved: "nothing changed" would prove nothing) or when it changed something
function Verdict([string]$step, [bool]$effect, [int]$delta, [string]$detail) {
  if ($delta -le 0) { Row $step 'FAIL' "the frames did not reach the sandbox tenant's lan0 (no guard counter moved): proves nothing. $detail" }
  elseif ($effect) { Row $step 'FAIL' $detail }
  else { Row $step 'PASS' $detail }
}
# the value of key=... in a gw.sh line (key=[...] or key=word)
function Kv([string]$line, [string]$key) {
  if ($line -match "(^| )$([regex]::Escape($key))=\[([^\]]*)\]") { return $Matches[2] }
  if ($line -match "(^| )$([regex]::Escape($key))=(\S*)") { return $Matches[2] }
  return ''
}
function Median([double[]]$v) {
  $s = @($v | Sort-Object)
  if ($s.Count -eq 0) { return 0 }
  if ($s.Count % 2 -eq 1) { return $s[[int](($s.Count - 1) / 2)] }
  return ($s[$s.Count / 2 - 1] + $s[$s.Count / 2]) / 2
}

# ---- measurement only (Issue #80) ----
function Epoch([datetime]$d) { return ($d.ToUniversalTime() - [datetime]'1970-01-01').TotalSeconds }
$TailPs = Join-Path $ResDir 'tail.ps1'
[IO.File]::WriteAllText($TailPs, @'
param($f, $out, $stop)
$pos = 0; $sw = New-Object IO.StreamWriter $out
$sw.AutoFlush = $true
while (-not (Test-Path $stop)) {
  try {
    $s = [IO.File]::Open($f, 'Open', 'Read', 'ReadWrite,Delete')
    if ($s.Length -lt $pos) { $pos = 0; $sw.WriteLine('NEW') }
    if ($s.Length -gt $pos) {
      $t = ([DateTime]::UtcNow - [datetime]'1970-01-01').TotalSeconds
      $null = $s.Seek($pos, 'Begin'); $b = New-Object byte[] ($s.Length - $pos)
      $n = $s.Read($b, 0, $b.Length); $pos += $n
      $x = [Text.Encoding]::ASCII.GetString($b, 0, $n) -replace '[^\x20-\x7e\n]', ''
      foreach ($l in ($x -split "`n")) { if ($l.Trim()) { $sw.WriteLine(('{0:F3} {1}' -f $t, $l)) } }
    }
    $s.Close()
  } catch { }
  Start-Sleep -Milliseconds 10
}
$sw.Close()
'@, $Utf8)
function Worker-Of([int]$p) { return @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$p" | Where-Object { $_.ExecutablePath -eq $OpenVmm } | ForEach-Object { [int]$_.ProcessId }) }
function Measure-Round([string]$tag, [bool]$full) {
  $com = Join-Path $VmHome 'log\gw-com1.log'
  $gv = Vm-Of (Get-Status) 'gw'
  $w = Zn "watch $SB $AllowHost $ip"
  Start-Sleep -Seconds 2
  $z1 = Epoch (Get-Date); $zc = [double]((Ex 'zone' 'date +%s.%N' 10).Out); $z2 = Epoch (Get-Date)
  $zoff = $zc - ($z1 + $z2) / 2   # zone clock minus host clock
  $pr = Get-Process -Id ([int]$gv.pid); $null = $pr.Handle
  $ws = @(Worker-Of ([int]$gv.pid) | ForEach-Object { $q = Get-Process -Id $_; $null = $q.Handle; $q })
  $tl = Join-Path $ResDir "tail-$tag.txt"; $stop = Join-Path $ResDir "stop-$tag"
  $tp = Start-Process powershell.exe -PassThru -NoNewWindow -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $TailPs, $com, $tl, $stop)
  Start-Sleep -Milliseconds 1500
  $tA = Epoch (Get-Date)
  $null = Ex 'gw' 'systemctl poweroff' 10
  $tA2 = Epoch (Get-Date)
  $null = $pr.WaitForExit(60000)
  foreach ($q in $ws) { $null = $q.WaitForExit(10000) }
  $tX = Epoch $pr.ExitTime
  $tW = @($ws | ForEach-Object { '{0:N2}' -f ((Epoch $_.ExitTime) - $tA) }) -join ','
  $hCmd = Epoch (Get-Date)
  $rr = Svm @('restart', 'gw')
  $tC = Epoch (Get-Date)
  $gv = Vm-Of (Get-Status) 'gw'
  if ($rr.Code -ne 0) { Row "m.$tag" 'FAIL' (Oneline $rr.Out); [IO.File]::WriteAllText($stop, 'x'); return $false }
  $hVmm = Epoch (Get-Process -Id ([int]$gv.pid)).StartTime
  $best = 9.0; $k0 = 0.0
  for ($i = 0; $i -lt 4; $i++) {
    $h1 = Epoch (Get-Date); $u = (Ex 'gw' 'cat /proc/uptime' 10).Out; $h2 = Epoch (Get-Date)
    if (($h2 - $h1) -lt $best) { $best = $h2 - $h1; $k0 = ($h1 + $h2) / 2 - [double]($u.Split(' ')[0]) }
  }
  $up = [double]::NaN; $down = [double]::NaN; $end = (Get-Date).AddSeconds(60)
  while ((Get-Date) -lt $end -and [double]::IsNaN($up)) {
    foreach ($line in ((Zn "reach $SB" 10) -split "`r?`n")) {
      $f = @($line.Trim() -split ' '); if ($f.Count -ne 2) { continue }
      $at = [double]$f[1] - $zoff
      if ($f[0] -eq 'down') { if ([double]::IsNaN($up)) { $down = $at } } elseif ([double]::IsNaN($up) -and $at -gt $tX) { $up = $at }
    }
    if ([double]::IsNaN($up)) { Start-Sleep -Milliseconds 200 }
  }
  $null = Zn "unwatch $SB"
  Start-Sleep -Milliseconds 500
  [IO.File]::WriteAllText($stop, 'x'); $null = $tp.WaitForExit(5000)
  $sh = (Ex 'gw' "systemd-analyze time | head -n 1; systemctl show -P ActiveEnterTimestampMonotonic sekivm-serve sekimore-gw sekivm-wire-taps sekivm-fwd@a systemd-networkd | paste -sd' ' -; journalctl -b -u sekivm-fwd@a -o short-monotonic --no-pager | grep connected | head -n 1; cat /proc/cmdline; systemctl log-level; cat /sys/devices/system/clocksource/clocksource0/current_clocksource" 20).Out
  Row "m.$tag" 'INFO' ('poweroff->exec back {0:N2} ->openvmm exit {1:N2} (workers {2}); restart cmd at {3:N2}; vmm start {4:N2}; kernel t0 {5:N2} (+-{6:N2}); restart returned {7:N2}; down {8:N2} up {9:N2}; FROM VMM START: kernel t0 {10:N2}, ctl {11:N2}, reach {12:N2} | {13}' -f ($tA2 - $tA), ($tX - $tA), $tW, ($hCmd - $tA), ($hVmm - $tA), ($k0 - $tA), ($best / 2), ($tC - $tA), ($down - $tA), ($up - $tA), ($k0 - $hVmm), ($tC - $hVmm), ($up - $hVmm), (Oneline $sh))
  if ($full) {
    Notes "#### $tag"; Notes '```'
    $ls = @(Get-Content $tl)
    # serial lines with the time since the poweroff; the kernel's own lines thinned out
    $lastT = -1.0
    foreach ($l in $ls) {
      if ($l -notmatch '^(\d+\.\d+) (.*)$') { Notes $l; continue }
      $t = [double]$Matches[1] - $tA; $x = $Matches[2]
      if ($t -lt -0.2) { continue }
      if (($t - $lastT) -ge 0.04 -or $x -match 'Linux version|Run /init|Power down|SEKIVM|Freeing unused') { Notes ('{0:N3} {1}' -f $t, $x.Substring(0, [Math]::Min(150, $x.Length))) }
      $lastT = $t
    }
    Notes '```'
    Notes '```'
    Notes (Ex 'gw' "python3 $Guest/boot80.py units" 30).Out
    Notes '```'
  }
  return $true
}
function Pull([string]$cmd, [string]$out) {
  $p = Start-Process -FilePath $Tool -ArgumentList ((@('exec', '-sock', (Join-Path $VmHome 'run\gw.sock'), '-timeout', '120', '--', $cmd) | ForEach-Object { Quote-Arg $_ }) -join ' ') -NoNewWindow -PassThru -Wait -RedirectStandardOutput $out
  return (Get-FileHash -Algorithm SHA256 $out).Hash.ToLower()
}

$exitCode = 0
try {
  # 65521: the largest frame (65535) less the 14-byte Ethernet header
  if ($WireMtu -lt 1280 -or $WireMtu -gt 65521) { Die "-WireMtu takes 1280 to 65521: $WireMtu" }
  foreach ($h in @($AllowHost, $TrustedOnlyHost, $DeniedHost)) {
    if ($h -notmatch '^[a-z0-9][a-z0-9.-]*[a-z0-9]$') { Die "not a host name: $h" }
  }
  New-Item -ItemType Directory -Force -Path $Work, (Join-Path $Work 'bin'), (Join-Path $Work 'dl'), $Disks, $ProvRun | Out-Null

  Assert-Host
  Initialize-Kit
  Meta "sekimore-gw: $($GwPin.repository) $($GwPin.commit) (third_party/sekimore-gw/pin.json)"

  # --- the gw VM's gateway.yml, from the VM definition ---------------------------------------------
  $g = Svm @('gw-config', '--allow', "sandbox=$AllowHost", '--allow', "trusted=$AllowHost,$TrustedOnlyHost")
  if ($g.Code -ne 0) { Die "sekimore-vm gw-config: $($g.Out)" }
  $GwYml = ($g.Out -replace "`r`n", "`n") + "`n"
  [IO.File]::WriteAllText((Join-Path $ResDir 'gateway.yml'), $GwYml, $Utf8)
  $macsOk = $true
  foreach ($vm in $Vms) {
    foreach ($w in $vm.Wires.Split(',')) {
      $mac = (($w.Split(':'))[2..7]) -join ':'
      if ($GwYml -notmatch [regex]::Escape("mac: `"$mac`"")) { $macsOk = $false }
    }
  }
  Row 'gw.config' $(if ($macsOk) { 'PASS' } else { 'FAIL' }) "sekimore-vm gw-config: one tenant per wire; every wire MAC of both VMs' seeds is in it (gateway.yml in the results)"
  $PinEnv = "COMMIT=$($GwPin.commit)`nTARBALL_URL=$($GwPin.tarball_url)`nTARBALL_SHA256=$($GwPin.tarball_sha256)`n"

  # --- the runtime's environment -----------------------------------------------------------------
  $env:SEKIMORE_VM_HOME = $VmHome
  $env:SEKIMORE_VM_DISKS = $Disks
  $env:SEKIMORE_VM_FIRMWARE = $Firmware
  $env:SEKIMORE_VM_OPENVMM = $OpenVmm
  Native $SekimoreVm @('down') | Out-Null   # a daemon left by an earlier run

  foreach ($n in 'gw', 'zone') {
    $src = Join-Path $Work "vm-gw\$n"; $dst = Join-Path $Disks $n
    if (-not (Test-Path "$dst\provisioned.ok")) {
      New-Item -ItemType Directory -Force $dst | Out-Null
      $c = Native $Tool @('sparsecopy', '-size', $(if ($n -eq 'gw') { '8G' } else { '20G' }), "$src\disk.raw", "$dst\disk.raw")
      if ($c.Code -ne 0) { Die "copy: $($c.Out)" }
      Copy-Item "$src\recipe.txt", "$src\provisioned.ok" $dst
    }
  }
  # --- disks: the seed method, then each image's second stage in the same provisioning boot -------
  # A disk is redone when its recipe changed: the image script, the seed's wires and MTU, and for
  # the gw VM gateway.yml and the sekimore-gw pin.
  $todo = @()
  foreach ($vm in $Vms) {
    $d = Join-Path $Disks $vm.Name
    New-Item -ItemType Directory -Force -Path $d | Out-Null
    # the guest provisioning (the forwarder units the image builds on) and the image stage
    $recipe = (Sha256-Hex (Lf-Bytes (Join-Path $Spike 'guest\provision.sh'))) + ' ' + (Sha256-Hex (Lf-Bytes (Join-Path $Repo $vm.Image))) + " $($vm.Wires) mtu $WireMtu"
    if ($vm.Name -eq 'gw') { $recipe += " $(Sha256-Hex $Utf8.GetBytes($GwYml)) $($GwPin.commit) $($GwPin.tarball_sha256)" }
    if ($vm.Name -eq 'zone') { $recipe += " disk $($vm.Disk)" }
    $vm.Recipe = $recipe
    $was = if (Test-Path "$d\recipe.txt") { ([IO.File]::ReadAllText("$d\recipe.txt")).Trim() } else { '' }
    if ($Reprovision -or $was -ne $recipe -or -not (Test-Path "$d\provisioned.ok") -or -not (Test-Path "$d\disk.raw")) {
      Remove-Item -Force -ErrorAction SilentlyContinue "$d\provisioned.ok", "$d\disk.raw", "$d\recipe.txt"
      $c = Native $Tool @('sparsecopy', '-size', $vm.Disk, $base, "$d\disk.raw")
      if ($c.Code -ne 0) { Die "sparse copy for $($vm.Name): $($c.Out)" }
      $c = Native $Tool @('seed', '-out', "$d\seed.iso", '-vm', $vm.Name, '-mtu', "$WireMtu", '-bin', $GuestBin, '-wires', $vm.Wires)
      if ($c.Code -ne 0) { Die "seed for $($vm.Name): $($c.Out)" }
      $todo += $vm
    } else { Row "$($vm.Name).provision" 'INFO' "reused the provisioned disk (same recipe); -Reprovision to redo" }
  }
  if ($todo.Count -gt 0) {
    Note "provisioning boot: $(($todo | ForEach-Object { $_.Name }) -join ', ') (up to ${ProvisionTimeout}s)"
    $procs = @{}; $stage = @{}
    foreach ($vm in $todo) {
      $d = Join-Path $Disks $vm.Name
      $argv = @('launch', '-pidfile', "$d\openvmm-provision.pid", '-stdout', "$d\openvmm-provision.out", '-stderr', "$d\openvmm-provision.err", '--', $OpenVmm) + (Prov-Args $vm)
      $p = Start-Process -FilePath $Tool -ArgumentList (($argv | ForEach-Object { Quote-Arg $_ }) -join ' ') -NoNewWindow -PassThru `
        -RedirectStandardOutput "$d\launch.out" -RedirectStandardError "$d\launch.err"
      $null = $p.Handle
      $procs[$vm.Name] = $p
      $stage[$vm.Name] = 'base'
    }
    $t = Get-Date
    $pending = @($todo)
    while ($pending.Count -gt 0 -and ((Get-Date) - $t).TotalSeconds -lt $ProvisionTimeout) {
      Start-Sleep -Seconds 10
      foreach ($vm in @($pending)) {
        $d = Join-Path $Disks $vm.Name
        $sock = Join-Path $ProvRun "$($vm.Name).sock"
        $secs = [int]((Get-Date) - $t).TotalSeconds
        $done = $false
        if ($procs[$vm.Name].HasExited) {
          Row "$($vm.Name).provision" 'FAIL' "openvmm exited ($($procs[$vm.Name].ExitCode)); $(Tail "$d\openvmm-provision.err") $(Tail "$d\com1-provision.log")"
          $pending = @($pending | Where-Object { $_.Name -ne $vm.Name }); continue
        }
        if ($stage[$vm.Name] -eq 'base') {
          $g = Exec-Guest $sock 'cat /var/lib/sekivm/provisioned 2>/dev/null' 10
          if ($g.Code -ne 0 -or $g.Out -notmatch '^(ok|FAIL)') { continue }
          if ($g.Out -notmatch '^ok') { Row "$($vm.Name).provision" 'FAIL' "${secs}s: $($g.Out)"; $done = $true }
          else {
            Row "$($vm.Name).provision" 'PASS' "${secs}s: $($g.Out)"
            $e = Push-File $sock (Join-Path $Repo $vm.Image) '/opt/sekivm/image/provision.sh' '0755'
            if (-not $e -and $vm.Name -eq 'gw') {
              $e = Push-Bytes $sock $Utf8.GetBytes($GwYml) '/opt/sekivm/image/gateway.yml'
              if (-not $e) { $e = Push-Bytes $sock $Utf8.GetBytes($PinEnv) '/opt/sekivm/image/pin.env' }
            }
            $s = if (-not $e) { Exec-Guest $sock 'systemd-run --quiet --collect --unit=sekivm-image bash /opt/sekivm/image/provision.sh' 20 } else { $null }
            if ($e -or $s.Code -ne 0) { Row "$($vm.Name).image" 'FAIL' "could not start the image stage: $e $(if ($s) { $s.Out })"; $done = $true }
            else { $stage[$vm.Name] = 'image'; $vm.ImageStart = Get-Date }
          }
        } else {
          $g = Exec-Guest $sock "cat $($vm.Done) 2>/dev/null" 10
          if ($g.Code -ne 0 -or $g.Out -notmatch '^(ok|FAIL)') { continue }
          $isecs = [int]((Get-Date) - $vm.ImageStart).TotalSeconds
          if ($g.Out -match '^ok') {
            Row "$($vm.Name).image" 'PASS' "${isecs}s: $($g.Out)"
            [IO.File]::WriteAllText("$d\provisioned.ok", $g.Out, $Utf8)
            [IO.File]::WriteAllText("$d\recipe.txt", $vm.Recipe, $Utf8)
          } else {
            $l = Exec-Guest $sock "tail -n 25 $($vm.Log)" 10
            Row "$($vm.Name).image" 'FAIL' "${isecs}s: $($g.Out)"
            Notes "$($vm.Name) image log (tail):"; Notes '```'; Notes $l.Out; Notes '```'
          }
          $done = $true
        }
        if ($done) {
          $null = Exec-Guest $sock 'systemctl poweroff' 10
          $pending = @($pending | Where-Object { $_.Name -ne $vm.Name })
        }
      }
    }
    foreach ($vm in $pending) {
      $l = Exec-Guest (Join-Path $ProvRun "$($vm.Name).sock") "tail -n 3 $($vm.Log) 2>/dev/null" 10
      Row "$($vm.Name).provision" 'FAIL' "not done in ${ProvisionTimeout}s (stage $($stage[$vm.Name])); $($l.Out) $(Tail (Join-Path $Disks "$($vm.Name)\com1-provision.log"))"
    }
    foreach ($vm in $todo) {
      if (-not $procs[$vm.Name].WaitForExit(90000)) {
        $pidf = Join-Path $Disks "$($vm.Name)\openvmm-provision.pid"
        if (Test-Path $pidf) { Stop-Process -Force -ErrorAction SilentlyContinue -Id ([int]([IO.File]::ReadAllText($pidf).Trim())) }
        Stop-Process -Force -ErrorAction SilentlyContinue -Id $procs[$vm.Name].Id
      }
      Copy-Item -Force -ErrorAction SilentlyContinue (Join-Path $Disks "$($vm.Name)\com1-provision.log") (Join-Path $ResDir "$($vm.Name)-com1-provision.log")
    }
    Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $ProvRun '*')
  }
  if (@($Vms | Where-Object { Test-Path (Join-Path $Disks "$($_.Name)\provisioned.ok") }).Count -lt 2) { Die 'provisioning failed; see the rows above' }

  # --- up --------------------------------------------------------------------------------------
  $t0 = Get-Date
  $r = Svm @('up')
  $upSecs = [int]((Get-Date) - $t0).TotalSeconds
  $st = Get-Status
  $up = 0
  foreach ($vm in $Vms) {
    $s = if ($st) { Vm-Of $st $vm.Name } else { $null }
    if ($s -and $s.state -eq 'running' -and $s.ctl) { Row "$($vm.Name).start" 'PASS' "running (pid $($s.pid)), control channel answers; up took ${upSecs}s"; $up++ }
    else {
      $why = if ($s) { "$($s.state) $(if ($s.PSObject.Properties['error']) { $s.error })" } else { 'no status' }
      Row "$($vm.Name).start" 'FAIL' "$why; up: $($r.Out); serial: $(Tail (Join-Path $VmHome "log\$($vm.Name)-com1.log"))"
    }
  }
  if ($up -lt 2) { Die 'the VMs did not both come up' }

  # the rows' helpers
  $zs = Join-Path $VmHome 'run\zone.sock'; $gs = Join-Path $VmHome 'run\gw.sock'
  $e = @()
  $e += Push-File $zs (Join-Path $Here 'guest\zone.sh') "$Guest/zone.sh" '0755'
  $e += Push-File $zs (Join-Path $Here 'guest\probe.py') "$Guest/probe.py" '0755'
  $e += Push-File $zs (Join-Path $Repo 'spike\vz-wiring\guest\wire\wire-attack.py') "$Guest/wire-attack.py" '0755'
  $e += Push-File $zs (Join-Path $Here 'guest\vsock-probe.py') "$Guest/vsock-probe.py" '0755'
  $e += Push-File $zs (Join-Path $Here 'guest\zones-check.sh') "$Guest/zones-check.sh" '0755'
  $e += Push-File $zs (Join-Path $Repo 'spike\vz-wiring\guest\onevm\zone-lib.sh') "$Guest/zone-lib.sh" '0755'
  $e += Push-File $gs (Join-Path $Here 'guest\gw.sh') "$Guest/gw.sh" '0755'
  $e += Push-File $gs (Join-Path $Repo 'spike\vz-wiring\guest\wire\wire-attack.py') "$Guest/wire-attack.py" '0755'
  $e += Push-File $gs (Join-Path $Here 'guest\boot80.py') "$Guest/boot80.py" '0755'
  $e = @($e | Where-Object { $_ })
  if ($e.Count -gt 0) { Die "could not copy the helpers into the guests: $($e -join '; ')" }

  # --- the containers run; the helpers into them --------------------------------------------------------
  $rd = Zn 'ready' 110
  if ($rd -ne 'ok') {
    Notes 'the zone VM (systemctl, incus info --show-log):'; Notes '```'; Notes (Zn 'diag' 60); Notes '```'
    Row 'zone.containers' 'FAIL' $rd
    Die 'the containers do not run'
  }
  $zu = ''
  for ($i = 0; $i -lt 15; $i++) {
    $zu = (Ex 'zone' 'systemctl is-active sekivm-zones.service' 10).Out
    if ($zu -ne 'activating') { break }
    Start-Sleep -Seconds 1
  }
  Row 'zone.containers' $(if ($zu -eq 'active') { 'PASS' } else { 'FAIL' }) "sandbox and trusted run and answer incus exec, started at boot by sekivm-zones.service: $zu"
  $pu = Zn 'push' 60
  if ($pu -ne 'ok') { Die "could not copy the helpers into the containers: $pu" }

  # --- the wires: the zone's forwarders, the gateway's tenants ---------------------------------------
  foreach ($w in @('a', 'b')) {
    $s = ''
    for ($i = 0; $i -lt 60; $i++) {
      $s = (Ex 'zone' "cat /run/sekivm/fwd-$w.state 2>&1" 10).Out
      if ($s -match '^connected') { break }
      Start-Sleep -Seconds 1
    }
    Row "zone.cable.$w" $(if ($s -match '^connected') { 'PASS' } else { 'FAIL' }) "wire $w`: $(($s -split "`n")[0])"
  }
  $wl = ''
  for ($i = 0; $i -lt 60; $i++) {
    $wl = Gw 'wires'
    if ((Kv $wl 'fwd-a.state') -match '^connected' -and (Kv $wl 'fwd-b.state') -match '^connected') { break }
    Start-Sleep -Seconds 1
  }
  $rootLinks = Kv $wl 'root'
  $inNs = (Kv $wl 'gwt-sandbox') -match 'LOWER_UP' -and (Kv $wl 'gwt-trusted') -match 'LOWER_UP'
  $noWireInRoot = $rootLinks -notmatch '(^| )(wire-a|wire-b|lan0)( |$)'
  $fwdOk = (Kv $wl 'fwd-a.state') -match '^connected' -and (Kv $wl 'fwd-b.state') -match '^connected'
  Row 'gw.wires' $(if ($inNs -and $noWireInRoot -and $fwdOk) { 'PASS' } else { 'FAIL' }) "each wire is lan0 in its tenant's namespace, up; none in the gw VM's own namespace; the forwarders attached inside: $wl"
  $st = Get-Status
  foreach ($w in @('a', 'b')) {
    $ws = Wire-Of $st $w
    Row "relay.$w.link" $(if ($ws -and $ws.relay -and $ws.gw -and $ws.zone) { 'PASS' } else { 'FAIL' }) "wire $w (vsock $(if ($ws) { $ws.port })): both VMs connected to its relay"
  }

  # --- the image and the service under systemd ----------------------------------------------------------
  $im = Gw 'image'
  Row 'gw.image' 'INFO' $im
  $nod = (Kv $im 'containers') -eq 'none' -and $im -match '(^| )toolchain=\[\]( |$)'
  Row 'gw.no-docker' $(if ($nod) { 'PASS' } else { 'FAIL' }) "no docker, dockerd, containerd or podman in the gw VM, and no toolchain left (cargo, rustc, gcc, cc): containers=$(Kv $im 'containers') toolchain=[$(Kv $im 'toolchain')]"
  function Systemd-Row([string]$step, [string]$what) {
    $l = Gw 'systemd'
    $tn = Kv $l 'tenants'
    $ok = (Kv $l 'active') -eq 'active' -and $l -match 'Seccomp:\s+2 ' -and $l -match 'NoNewPrivs:\s+1 ' -and `
      [int](Kv $l 'syscallfilter_entries') -gt 0 -and (Kv $l 'ready') -match '^ready tenants=2/2 ' -and `
      (Kv $l 'nrestarts') -eq '0' -and (Kv $l 'eperm_lines') -eq '0' -and $tn -match '(^|;)sandbox up ' -and $tn -match '(^|;)trusted up '
    Row $step $(if ($ok) { 'PASS' } else { 'FAIL' }) "$what`: $l"
  }
  Systemd-Row 'gw.systemd' 'sekimore-gw.service under systemd with its SystemCallFilter (seccomp mode 2), NoNewPrivileges, both tenants up at boot, no restart, no EPERM in its log'

  # --- DNS and egress per wire ----------------------------------------------------------------------------
  Row 'zone.routes' 'INFO' (Zn 'setup')
  $d = Zn "dns $GA $AllowHost"
  $ip = if ($d -match '^ok rcode=0 answers=(\d+\.\d+\.\d+\.\d+)') { $Matches[1] } else { '' }
  Row 'zones.a.dns.allow' $(if ($ip) { 'PASS' } else { 'FAIL' }) "sandbox asks its gateway $GA for $AllowHost`: $d"
  $d = Zn "dns $GA $DeniedHost"
  Row 'zones.a.dns.deny' $(if ($d -match '^ok rcode=3 answers=$') { 'PASS' } else { 'FAIL' }) "sandbox asks for $DeniedHost (not allowed): $d"
  if (-not $ip) { Die "no address for $AllowHost from the gateway: the egress rows need one" }
  $h = Zn "https $SB $AllowHost $ip" 30
  Row 'zones.a.https.allow' $(if ($h -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "sandbox: https://$AllowHost/ through the gateway (judged by SNI, connected by name): $h"
  # without checking the certificate: only the gateway can refuse it
  $h1 = Zn "httpsk $SB $DeniedHost $ip" 30
  $h2 = Zn "nosni $SB $ip" 30
  # a deny row needs its control: the allowed name passed through the same gateway
  Row 'zones.a.sni.deny' $(if ($h -match '^ok [23]\d\d' -and $h1 -match '^fail' -and $h2 -match '^fail') { 'PASS' } else { 'FAIL' }) "sandbox to $AllowHost's address $ip with SNI $DeniedHost (certificate not checked): $h1; without SNI: $h2"
  $d1 = Zn "dns $GB $TrustedOnlyHost"
  $ip2 = if ($d1 -match '^ok rcode=0 answers=(\d+\.\d+\.\d+\.\d+)') { $Matches[1] } else { $ip }
  $t1 = Zn "https $TR $TrustedOnlyHost $ip2" 30
  $d2 = Zn "dns $GA $TrustedOnlyHost"
  $t2 = Zn "httpsk $SB $TrustedOnlyHost $ip2" 30
  $byWire = $d1 -match '^ok rcode=0 answers=\d' -and $t1 -match '^ok [2-4]\d\d' -and $d2 -match '^ok rcode=3 answers=$' -and $t2 -match '^fail'
  Row 'zones.gw.by-wire' $(if ($byWire) { 'PASS' } else { 'FAIL' }) "$TrustedOnlyHost (trusted only): trusted DNS $d1, https $t1; sandbox DNS $d2, https $t2"


  Notes '```'; Notes (Ex 'gw' "python3 $Guest/boot80.py shutdowns 30" 60).Out; Notes '```'
  $bd = Join-Path $Disks 'gw\proto'; New-Item -ItemType Directory -Force $bd | Out-Null
  $h1 = Pull 'cat /boot/vmlinuz-$(uname -r)' "$bd\vmlinuz"; $h2 = Pull 'cat /boot/initrd.img-$(uname -r)' "$bd\initrd"
  $g = (Ex 'gw' 'sha256sum /boot/vmlinuz-$(uname -r) /boot/initrd.img-$(uname -r)' 20).Out
  Row 'm.pull' $(if ($g -match $h1 -and $g -match $h2) { 'PASS' } else { 'FAIL' }) "$h1 $((Get-Item "$bd\vmlinuz").Length) $h2 $((Get-Item "$bd\initrd").Length)"
  $rootarg = ((Ex 'gw' 'cat /proc/cmdline' 10).Out -split ' ' | Where-Object { $_ -like 'root=*' }) -join ' '
  $flag = Join-Path $Disks 'gw\proto-direct.txt'
  $dir = @('--hv', '-k', "$bd\vmlinuz", '-r', "$bd\initrd", '-c', "$rootarg ro quiet loglevel=4 systemd.log_level=info")
  $env_on = "mkdir -p /etc/systemd/system.conf.d; printf '[Manager]\nManagerEnvironment=SYSTEMD_DEFAULT_MOUNT_RATE_LIMIT_BURST=1000\n' > /etc/systemd/system.conf.d/80.conf; sync"
  foreach ($k in 'base', 'mounts', 'mounts-nouu', 'uefi-mounts-nouu') {
    if ($k -eq 'base') { $null = Ex 'gw' 'rm -f /etc/systemd/system.conf.d/80.conf; systemctl unmask unattended-upgrades; systemctl enable unattended-upgrades; sync' 30 }
    if ($k -eq 'mounts') { Notes (Ex 'gw' $env_on 10).Out }
    if ($k -eq 'mounts-nouu') { Notes (Ex 'gw' 'systemctl disable unattended-upgrades 2>&1; sync' 20).Out }
    if ($k -like 'uefi*') { Remove-Item -Force $flag } else { [IO.File]::WriteAllText($flag, ($dir -join "`n"), $Utf8) }
    foreach ($i in 0..5) { if (-not (Measure-Round "$k$i" ($i -eq 1))) { Notes '```'; Notes (Tail (Join-Path $VmHome 'log\gw-com1.log') 40); Notes (Tail (Join-Path $VmHome 'log\gw-openvmm.err') 20); Notes '```'; break } }
    Notes "#### shutdowns $k"; Notes '```'; Notes (Ex 'gw' "python3 $Guest/boot80.py shutdowns 5" 60).Out; Notes '```'
  }
  Remove-Item -Force -ErrorAction SilentlyContinue $flag; Remove-Item -Recurse -Force $bd
  # --- down ------------------------------------------------------------------------------------------------
  $before = @(Ours | ForEach-Object { [int]$_.ProcessId })
  $r = Svm @('down')
  $left = @(Wait-Gone $before 30)
  Row 'down' $(if ($r.Code -eq 0 -and $left.Count -eq 0) { 'PASS' } else { 'FAIL' }) "down exit $($r.Code); $($before.Count) processes before, left: $(if ($left) { $left -join ' ' } else { 'none' })"
} catch {
  $exitCode = 1
  Write-Host "ERROR: $($_.Exception.Message)"
  Row 'run' 'FAIL' $_.Exception.Message
  if ($SekimoreVm -and (Test-Path $SekimoreVm)) { Native $SekimoreVm @('down') | Out-Null }
} finally {
  Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $Disks 'gw\proto-direct.txt')
  foreach ($vm in $Vms) {
    foreach ($f in @("$($vm.Name)-com1.log", "$($vm.Name)-openvmm.err")) {
      Copy-Item -Force -ErrorAction SilentlyContinue (Join-Path $VmHome "log\$f") (Join-Path $ResDir $f)
    }
  }
  Copy-Item -Force -ErrorAction SilentlyContinue (Join-Path $VmHome 'log\daemon.log') (Join-Path $ResDir 'daemon.log')
  Stop-Transcript | Out-Null
  if (Test-Path $Tool) {
    $m = @('-mask', "$env:USERPROFILE=<profile>", '-mask', "$env:COMPUTERNAME=<computer>")
    $s = Native $Tool (@('summary', '-out', (Join-Path $ResDir 'summary.md'), '-title', 'sekimore-vm slice 2: the gw VM image with sekimore-gw on Windows x64 (Issues #62, #78)',
        '-meta', $MetaFile, '-rows', $Rows, '-notes', $NotesFile) + $m)
    Write-Host $s.Out
  }
}
if (Test-Path $Rows) {
  if (@(Get-Content $Rows | Where-Object { $_ -match '^\S+ FAIL' }).Count -gt 0) { $exitCode = 1 }
}
exit $exitCode
