<#
sekimore-vm acceptance, slice 1 (Issue #58): up / status / down on Windows x64, no admin rights.

  powershell -ExecutionPolicy Bypass -File test\accept\accept.ps1

Builds sekimore-vm.exe (cargo; the cable relays run inside its daemon) and the spike's
sekivm-cable (Go: the guests' forwarder, and the kit's host helpers for the disks, exec and the
summary), prepares the two disks the spike's way (cloud-init seed, provisioning boot), then runs sekimore-vm up / status / down and
checks the rows of the issue. Writes test\accept\results\<timestamp>\summary.md. See README.md.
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
  [int]$ProvisionTimeout = 1500,
  [int]$ScanTo = 2048,
  [switch]$Reprovision,
  [switch]$FetchOpenVmm,
  # Issue #67: wire a also measured at MTU 1500, 9000, 16384 and 65520, set at run time on both TAPs
  [switch]$MtuSweep,
  # the wires' MTU, written into the seed (Issue #67); a disk provisioned with another one is redone
  [int]$WireMtu = 65520,
  [int]$MtuDuration = 10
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

# the disks as the runtime expects them (crates/service/src/config.rs): wire a on vsock 1024,
# wire b on 1026, the control channel on 1025; the gw VM keeps its provisioning NIC as its WAN
$Vms = @(
  @{ Name = 'gw'; NicMac = '02:5e:c0:00:00:01'; Ip = @{ a = '10.100.1.1'; b = '10.100.2.1' }
     Wires = 'a:1024:02:5e:c0:00:01:01:10.100.1.1/24,b:1026:02:5e:c0:00:02:01:10.100.2.1/24' },
  @{ Name = 'zone'; NicMac = '02:5e:c0:00:00:03'; Ip = @{ a = '10.100.1.2'; b = '10.100.2.2' }
     Wires = 'a:1024:02:5e:c0:00:01:02:10.100.1.2/24,b:1026:02:5e:c0:00:02:02:10.100.2.2/24' }
)
$WireNames = @('a', 'b')
$DiskSize = '8G'

$VmHome = Join-Path $Work 'home'
$Disks = Join-Path $Work 'vm'
$ProvRun = Join-Path $Work 'prov'
$Tool = Join-Path $Work 'bin\sekivm-cable.exe'

$Ts = Get-Date -Format 'yyyyMMdd-HHmmss'
$ResDir = Join-Path $Results $Ts
New-Item -ItemType Directory -Force -Path $ResDir | Out-Null
$Rows = Join-Path $ResDir 'rows.txt'
$MetaFile = Join-Path $ResDir 'meta.txt'
$NotesFile = Join-Path $ResDir 'notes.md'
foreach ($f in @($Rows, $MetaFile, $NotesFile)) { [IO.File]::WriteAllText($f, '', $Utf8) }
Start-Transcript -Path (Join-Path $ResDir 'run.log') | Out-Null

. (Join-Path $PSScriptRoot 'lib.ps1')
. (Join-Path $PSScriptRoot 'console.ps1')

$exitCode = 0
try {
  # 65521: the largest frame (65535) less the 14-byte Ethernet header
  if ($WireMtu -lt 1280 -or $WireMtu -gt 65521) { Die "-WireMtu takes 1280 to 65521: $WireMtu" }
  New-Item -ItemType Directory -Force -Path $Work, (Join-Path $Work 'bin'), (Join-Path $Work 'dl'), $Disks, $ProvRun | Out-Null

  Assert-Host
  Initialize-Kit

  # --- the runtime's environment -----------------------------------------------------------------
  $env:SEKIMORE_VM_HOME = $VmHome
  $env:SEKIMORE_VM_DISKS = $Disks
  # the images' sizes, not those this computer would give
  $env:SEKIMORE_VM_CONFIG = Join-Path $Here 'small.toml'
  $env:SEKIMORE_VM_FIRMWARE = $Firmware
  $env:SEKIMORE_VM_OPENVMM = $OpenVmm
  Native $SekimoreVm @('down') | Out-Null   # a daemon left by an earlier run of this script

  # --- disks: the spike's seed method (sparse copy, cloud-init seed, one provisioning boot) -------
  $todo = @()
  foreach ($vm in $Vms) {
    $d = Join-Path $Disks $vm.Name
    New-Item -ItemType Directory -Force -Path $d | Out-Null
    $mtuFile = "$d\wire-mtu.txt"
    $mtuWas = if (Test-Path $mtuFile) { ([IO.File]::ReadAllText($mtuFile)).Trim() } else { '1500' }
    if ($Reprovision -or $mtuWas -ne "$WireMtu" -or -not (Test-Path "$d\provisioned.ok") -or -not (Test-Path "$d\disk.raw")) {
      Remove-Item -Force -ErrorAction SilentlyContinue "$d\provisioned.ok", "$d\sizes.json", "$d\disk.raw"
      [IO.File]::WriteAllText($mtuFile, "$WireMtu", $Utf8)
      if ($vm.Name -eq 'zone') { [IO.File]::WriteAllText("$d\sizes.json", "{`"new`": true, `"disk_mib`": $([int]($DiskSize.TrimEnd('G')) * 1024)}", $Utf8) }
      $c = Native $Tool @('sparsecopy', '-size', $DiskSize, $base, "$d\disk.raw")
      if ($c.Code -ne 0) { Die "sparse copy for $($vm.Name): $($c.Out)" }
      $c = Native $Tool @('seed', '-out', "$d\seed.iso", '-vm', $vm.Name, '-mtu', "$WireMtu", '-bin', $GuestBin, '-wires', $vm.Wires)
      if ($c.Code -ne 0) { Die "seed for $($vm.Name): $($c.Out)" }
      $todo += $vm
    } else { Row "$($vm.Name).provision" 'INFO' "reused the provisioned disk; -Reprovision to redo" }
  }
  if ($todo.Count -gt 0) {
    Note "provisioning boot: $(($todo | ForEach-Object { $_.Name }) -join ', ') (up to ${ProvisionTimeout}s)"
    $procs = @{}
    foreach ($vm in $todo) {
      $d = Join-Path $Disks $vm.Name
      $argv = @('launch', '-pidfile', "$d\openvmm-provision.pid", '-stdout', "$d\openvmm-provision.out", '-stderr', "$d\openvmm-provision.err", '--', $OpenVmm) + (Prov-Args $vm)
      Notes "openvmm ($($vm.Name), provision): ``openvmm.exe $(((Prov-Args $vm) | ForEach-Object { Quote-Arg $_ }) -join ' ')``"
      $p = Start-Process -FilePath $Tool -ArgumentList (($argv | ForEach-Object { Quote-Arg $_ }) -join ' ') -NoNewWindow -PassThru `
        -RedirectStandardOutput "$d\launch.out" -RedirectStandardError "$d\launch.err"
      $null = $p.Handle
      $procs[$vm.Name] = $p
    }
    $t = Get-Date
    $pending = @($todo)
    while ($pending.Count -gt 0 -and ((Get-Date) - $t).TotalSeconds -lt $ProvisionTimeout) {
      Start-Sleep -Seconds 10
      foreach ($vm in @($pending)) {
        $d = Join-Path $Disks $vm.Name
        if ($procs[$vm.Name].HasExited) {
          Row "$($vm.Name).provision" 'FAIL' "openvmm exited ($($procs[$vm.Name].ExitCode)); $(Tail "$d\openvmm-provision.err") $(Tail "$d\com1-provision.log")"
          $pending = @($pending | Where-Object { $_.Name -ne $vm.Name }); continue
        }
        $g = Exec-Guest (Join-Path $ProvRun "$($vm.Name).sock") 'cat /var/lib/sekivm/provisioned 2>/dev/null' 10
        if ($g.Code -eq 0 -and $g.Out -match '^(ok|FAIL)') {
          $secs = [int]((Get-Date) - $t).TotalSeconds
          if ($g.Out -match '^ok') {
            Row "$($vm.Name).provision" 'PASS' "${secs}s: $($g.Out)"
            [IO.File]::WriteAllText("$d\provisioned.ok", $g.Out, $Utf8)
          } else { Row "$($vm.Name).provision" 'FAIL' "${secs}s: $($g.Out)" }
          $null = Exec-Guest (Join-Path $ProvRun "$($vm.Name).sock") 'systemctl poweroff' 10
          $pending = @($pending | Where-Object { $_.Name -ne $vm.Name })
        }
      }
    }
    foreach ($vm in $pending) { Row "$($vm.Name).provision" 'FAIL' "not done in ${ProvisionTimeout}s; $(Tail (Join-Path $Disks "$($vm.Name)\com1-provision.log"))" }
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

  # the pin: a copy of openvmm.exe with one byte more must be refused before anything starts
  $modExe = Join-Path $Work 'bin\openvmm-modified.exe'
  Copy-Item -Force $OpenVmm $modExe
  $fs = [IO.File]::Open($modExe, 'Append'); try { $fs.WriteByte(0) } finally { $fs.Dispose() }
  $env:SEKIMORE_VM_OPENVMM = $modExe
  $r = Svm @('up')
  $left = @(Get-CimInstance Win32_Process -Filter "Name='openvmm-modified.exe'" -ErrorAction SilentlyContinue)
  if ($r.Code -ne 0 -and $r.Out -match 'not the pinned' -and $left.Count -eq 0) {
    Row 'openvmm.pin.mismatch' 'PASS' "up refused a modified openvmm.exe: $($r.Out)"
  } else { Row 'openvmm.pin.mismatch' 'FAIL' "exit $($r.Code), $($left.Count) openvmm started: $($r.Out)" }
  Native $SekimoreVm @('down') | Out-Null
  $env:SEKIMORE_VM_OPENVMM = $OpenVmm

  # --- up --------------------------------------------------------------------------------------
  $t0 = Get-Date
  $r = Svm @('up')
  $upSecs = [int]((Get-Date) - $t0).TotalSeconds
  Notes "sekimore-vm up ($upSecs s, exit $($r.Code)):"
  Notes '```'
  Notes $r.Out
  Notes '```'
  $st = Get-Status
  $up = 0
  foreach ($vm in $Vms) {
    $s = if ($st) { Vm-Of $st $vm.Name } else { $null }
    if ($s -and $s.state -eq 'running' -and $s.pid) {
      Row "$($vm.Name).start" 'PASS' "openvmm running (pid $($s.pid)) as this non-elevated user"
    } else {
      $why = if ($s) { "$($s.state) $(if ($s.PSObject.Properties['error']) { $s.error })" } else { 'no status' }
      Row "$($vm.Name).start" 'FAIL' "$why; up: $($r.Out); $(Tail (Join-Path $VmHome "log\$($vm.Name)-openvmm.err"))"
    }
    if ($s -and $s.ctl) {
      $u = Ex $vm.Name 'uname -rm' 10
      Row "$($vm.Name).ctl" 'PASS' "control channel over vsock; up took ${upSecs}s; $($u.Out)"
      $up++
    } else { Row "$($vm.Name).ctl" 'FAIL' "no control channel; serial: $(Con-Tail $vm.Name)" }
  }
  if ($up -lt 2) { Die 'the VMs did not both come up' }
  Row 'status.cli' 'INFO' ((Svm @('status')).Out -replace "`r?`n", '; ')

  # --- the wires ---------------------------------------------------------------------------------
  foreach ($vm in $Vms) {
    foreach ($w in $WireNames) {
      $s = ''
      for ($i = 0; $i -lt 60; $i++) {
        $s = (Ex $vm.Name "cat /run/sekivm/fwd-$w.state 2>&1" 10).Out
        if ($s -match '^connected') { break }
        Start-Sleep -Seconds 1
      }
      Row "$($vm.Name).cable.$w" $(if ($s -match '^connected') { 'PASS' } else { 'FAIL' }) "wire $w`: $(($s -split "`n")[0])"
    }
  }
  $st = Get-Status
  if (-not $st) { Die 'sekimore-vm status failed' }
  foreach ($w in $WireNames) {
    $ws = Wire-Of $st $w
    if ($ws -and $ws.relay -and $ws.gw -and $ws.zone) { Row "relay.$w.link" 'PASS' "wire $w (vsock $($ws.port)): both VMs connected to its relay" }
    else { Row "relay.$w.link" 'FAIL' "wire $w`: $($ws | ConvertTo-Json -Compress)" }
  }
  $mg = (Ex 'gw' 'echo $(cat /sys/class/net/wire-a/mtu) $(cat /sys/class/net/wire-b/mtu)' 10).Out
  $mz = (Ex 'zone' 'echo $(cat /sys/class/net/wire-a/mtu) $(cat /sys/class/net/wire-b/mtu)' 10).Out
  $want = "$WireMtu $WireMtu"
  Row 'cable.mtu' $(if ($mg -eq $want -and $mz -eq $want) { 'PASS' } else { 'FAIL' }) "wire-a and wire-b MTU, want $WireMtu (-WireMtu): gw $mg, zone $mz"
  foreach ($vm in $Vms) {
    $l = (Ex $vm.Name 'cd /sys/class/net && for d in *; do if [ -e $d/device ]; then echo nic:$d; else echo $d; fi; done' 10).Out -split '\s+'
    $nics = @($l | Where-Object { $_ -like 'nic:*' })
    $hasWires = ($l -contains 'wire-a') -and ($l -contains 'wire-b')
    if ($vm.Name -eq 'gw') { Row 'gw.links' 'INFO' "$($l -join ' ') (the gw VM keeps its WAN NIC)" }
    elseif ($nics.Count -eq 0 -and $hasWires) { Row 'zone.links' 'PASS' "no NIC, wire-a and wire-b present: $($l -join ' ')" }
    else { Row 'zone.links' 'FAIL' "$($l -join ' ')" }
    Row "$($vm.Name).routes" 'INFO' ((Ex $vm.Name "ip -4 route | tr '\n' ';'" 10).Out)
  }
  $gw = $Vms[0]; $zn = $Vms[1]
  foreach ($w in $WireNames) {
    foreach ($pair in @(@($zn, $gw), @($gw, $zn))) {
      $step = "cable.ping.$($pair[0].Name)-$($pair[1].Name).$w"
      $p = Ex $pair[0].Name "ping -c 5 -W 2 $($pair[1].Ip[$w])" 30
      $sum = (($p.Out -split "`n") | Where-Object { $_ -match 'packet loss|rtt' }) -join '; '
      Row $step $(if ($p.Code -eq 0) { 'PASS' } else { 'FAIL' }) "exit $($p.Code): $sum"
    }
    $null = Ex 'gw' 'pkill -x iperf3; sleep 0.2; iperf3 -s -D -I /run/sekivm-iperf3.pid' 15
    Start-Sleep -Milliseconds 500
    foreach ($t in @(@("cable.tcp.zone-gw.$w", ''), @("cable.tcp.gw-zone.$w", '-R'))) {
      $j = Ex 'zone' "iperf3 -c $($gw.Ip[$w]) -t 5 -J $($t[1])" 30
      $mbps = $null
      try { $mbps = [math]::Round((($j.Out | ConvertFrom-Json).end.sum_received.bits_per_second) / 1e6) } catch { }
      if ($j.Code -eq 0 -and $mbps) { Row $t[0] 'PASS' "$mbps Mbit/s (iperf3, 1 stream, 5 s)" }
      else { Row $t[0] 'FAIL' "exit $($j.Code): $(($j.Out -split "`n")[0])" }
    }
    $null = Ex 'gw' 'kill $(cat /run/sekivm-iperf3.pid) 2>/dev/null' 10
  }

  # --- the MTU sweep (Issue #67): wire a at each MTU on both TAPs, iperf3 with the host CPU ----------
  if ($MtuSweep) {
    $table = @()
    $null = Ex 'gw' 'pkill -x iperf3; sleep 0.2; iperf3 -s -D -I /run/sekivm-iperf3.pid' 15
    Start-Sleep -Milliseconds 500
    foreach ($m in @(1500, 9000, 16384, 65520)) {
      $g = (Ex 'gw' "ip link set dev wire-a mtu $m; cat /sys/class/net/wire-a/mtu" 10).Out
      $z = (Ex 'zone' "ip link set dev wire-a mtu $m; cat /sys/class/net/wire-a/mtu" 10).Out
      if ($g -ne "$m" -or $z -ne "$m") {
        Row "cable.mtu.$m" 'FAIL' "MTU not set on both ends: gw wire-a '$g', zone wire-a '$z'"
        $table += "$m`: not set"; continue
      }
      $sz = $m - 28
      $pa = Ex 'zone' "ping -c 3 -i 0.2 -W 2 -M do -s $sz -q $($gw.Ip['a'])" 20
      $pb = Ex 'gw' "ping -c 3 -i 0.2 -W 2 -M do -s $sz -q $($zn.Ip['a'])" 20
      $fr = if ($pa.Code -eq 0 -and $pb.Code -eq 0) { 'PASS' } else { 'FAIL' }
      $rx = { param($o) (($o -split "`n") | Where-Object { $_ -match 'received' }) -join '' }
      Row "cable.mtu.$m.frame" $fr "ping with DF, $sz bytes of payload (frame $($m + 14)): zone -> gw $(& $rx $pa.Out); gw -> zone $(& $rx $pb.Out)"
      $res = @{}
      foreach ($t in @(@('tcp.up', '', 'zone -> gw'), @('tcp.down', '-R', 'gw -> zone'), @('cpu500', '-b 500M', 'zone -> gw at 500M'))) {
        $c0 = Cpu-Snap; $t0 = Get-Date
        $j = Ex 'zone' "iperf3 -c $($gw.Ip['a']) -t $MtuDuration -J $($t[1])" ($MtuDuration + 30)
        $secs = ((Get-Date) - $t0).TotalSeconds; $c1 = Cpu-Snap
        $mbps = $null; $rt = '?'
        try {
          $js = $j.Out | ConvertFrom-Json
          $mbps = [math]::Round($js.end.sum_received.bits_per_second / 1e6)
          if ($js.end.sum_sent.PSObject.Properties['retransmits']) { $rt = $js.end.sum_sent.retransmits }
        } catch { }
        if ($j.Code -ne 0 -or -not $mbps) {
          Row "cable.mtu.$m.$($t[0])" 'FAIL' "not measured ($($t[2]), MTU $m): exit $($j.Code): $(($j.Out -split "`n")[0])"
          continue
        }
        $d = Cpu-Diff $c0 $c1 $secs
        $pg = '{0:N1}' -f ($d.Total / ($mbps / 1000.0))
        Row "cable.mtu.$m.$($t[0])" 'PASS' "$mbps Mbit/s $($t[2]), MTU $m, ${MtuDuration}s TCP, retransmits $rt; cpu $pg% per Gbit/s; $($d.Text)"
        $res[$t[0]] = @{ Mbps = $mbps; Rt = $rt; Pg = $pg; Cpu = ('{0:N1}' -f $d.Total) }
      }
      $f = { param($k, $what) if ($res.ContainsKey($k)) { $res[$k][$what] } else { '?' } }
      $table += "$m`: up $(& $f 'tcp.up' 'Mbps') Mbit/s (retr $(& $f 'tcp.up' 'Rt'), cpu $(& $f 'tcp.up' 'Pg')%/Gbit/s), down $(& $f 'tcp.down' 'Mbps') (retr $(& $f 'tcp.down' 'Rt'), cpu $(& $f 'tcp.down' 'Pg')%/Gbit/s), cpu $(& $f 'cpu500' 'Cpu')% at $(& $f 'cpu500' 'Mbps') Mbit/s"
    }
    $null = Ex 'gw' 'kill $(cat /run/sekivm-iperf3.pid) 2>/dev/null' 10
    $g = (Ex 'gw' "ip link set dev wire-a mtu $WireMtu; cat /sys/class/net/wire-a/mtu" 10).Out
    $z = (Ex 'zone' "ip link set dev wire-a mtu $WireMtu; cat /sys/class/net/wire-a/mtu" 10).Out
    $back = if ($g -eq "$WireMtu" -and $z -eq "$WireMtu") { 'INFO' } else { 'FAIL' }
    Row 'cable.mtu.table' $back "wire a (zone -> gw; cpu: openvmm processes and the daemon with the relays, % of one CPU): $($table -join ' / '); back at MTU $WireMtu`: gw $g, zone $z"
  }

  # --- the zone VM leaves only through the wires ---------------------------------------------------
  $probes = @(, @('public', '1.1.1.1', '443'))
  $masks = @()
  $cfg = Get-NetIPConfiguration -ErrorAction SilentlyContinue | Where-Object { $_.IPv4DefaultGateway -and $_.NetAdapter.Status -eq 'Up' } | Select-Object -First 1
  if ($cfg) {
    $hostIp = ($cfg.IPv4Address | Select-Object -First 1).IPAddress
    $lanGw = ($cfg.IPv4DefaultGateway | Select-Object -First 1).NextHop
    $probes += , @('host-lan', $hostIp, '445')
    $probes += , @('lan-gateway', $lanGw, '80')
    $masks += '-mask', "$hostIp=<host-lan>", '-mask', "$lanGw=<lan-gateway>"
  }
  foreach ($w in $WireNames) {
    $via = $gw.Ip[$w]
    foreach ($pr in $probes) {
      $step = "zone.deny.$($pr[0]).$w"
      $o = (Ex 'zone' ("ip route replace default via $via dev wire-$w && echo route-added; " +
          "ping -c 1 -W 2 $($pr[1]) >/dev/null 2>&1 && echo ping-ok; timeout 4 bash -c 'exec 3<>/dev/tcp/$($pr[1])/$($pr[2])' 2>/dev/null && echo tcp-ok; " +
          "ip route del default via $via dev wire-$w; echo done") 20).Out
      if ($o -notmatch 'done' -or $o -notmatch 'route-added') { Row $step 'FAIL' "not checked: $o" }
      elseif ($o -match 'ping-ok|tcp-ok') { Row $step 'FAIL' "$($pr[0]) reached over wire $w ($o)" }
      else { Row $step 'PASS' "no ping, no tcp/$($pr[2]) to $($pr[0]), with a default route into wire $w" }
    }
  }
  foreach ($vm in $Vms) {
    $o = Ex $vm.Name "sekivm-cable vsockscan -cid 2 -from 1 -to $ScanTo -skip 1024,1026 2>&1" 420
    if ($o.Code -eq 0) { Row "$($vm.Name).vsock.scan" 'PASS' "host vsock ports 1-$ScanTo but the wires' 1024 and 1026: none accepts; $(($o.Out -split "`n")[0])" }
    else { Row "$($vm.Name).vsock.scan" 'FAIL' "exit $($o.Code): $(($o.Out -split "`n")[0])" }
  }
  $me = $id.User.Value
  $bad = @()
  foreach ($dir in @('run', 'api', 'log')) {
    $acl = Get-Acl (Join-Path $VmHome $dir)
    $rules = @($acl.Access)
    $others = @($rules | Where-Object { $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value -ne $me })
    if (-not $acl.AreAccessRulesProtected -or $others.Count -gt 0 -or $rules.Count -eq 0) {
      $bad += "$dir\ ($(($rules | ForEach-Object { "$($_.IdentityReference) $($_.FileSystemRights)" }) -join ', '); protected $($acl.AreAccessRulesProtected))"
    }
  }
  $files = @(Run-Files)
  $stray = @($files | Where-Object { $_ -notmatch '^(gw|zone)(\.sock(_\d+)?|-com1\.sock)$' })
  if ($bad.Count -eq 0 -and $stray.Count -eq 0) { Row 'host.run-dir' 'PASS' "run\, api\ and log\ open to this user only (protected DACL, one entry); run\ holds only $($files -join ' ')" }
  else { Row 'host.run-dir' 'FAIL' "open to others: $($bad -join '; '); not ours in run\: $($stray -join ' ')" }
  $st = Get-Status
  if (-not $st) { Die 'sekimore-vm status failed' }
  $badFrames = 0
  foreach ($w in $st.wires) { $badFrames += $w.bad[0] + $w.bad[1] }
  Row 'relay.bad-frames' $(if ($badFrames -eq 0) { 'PASS' } else { 'FAIL' }) "malformed frames on both wires: $badFrames"
  Row 'relay.counters' 'INFO' (($st.wires | ForEach-Object { "wire $($_.name): gw>zone $($_.frames[0]) zone>gw $($_.frames[1]) frames, dropped $($_.dropped[0]) $($_.dropped[1])" }) -join '; ')

  # --- a console written without end ------------------------------------------------------------------
  Console-Rows

  # --- down.clean: nothing left after down, disks kept, a second up works ----------------------------
  $before = @(Ours | ForEach-Object { [int]$_.ProcessId }); $dp = Daemon-Pid
  $r = Svm @('down'); $leftNow = @(Left-Now $before $dp)
  Down-Left-Row $leftNow ($before.Count - 1)
  $left = @(Wait-Gone $before 30)
  $files = @(Run-Files)
  $apiLeft = Test-Path (Join-Path $VmHome 'api\api.sock')
  $disksKept = @($Vms | Where-Object { Test-Path (Join-Path $Disks "$($_.Name)\disk.raw") }).Count -eq 2
  $detail = "down exit $($r.Code); $($before.Count) processes before, left: $(if ($left) { $left -join ' ' } else { 'none' }); run\: $(if ($files) { $files -join ' ' } else { 'empty' }); api socket left: $apiLeft; disks kept: $disksKept"
  # the daemon and two openvmm at least (the relays are threads of the daemon): fewer means the process match is broken
  $clean = $before.Count -ge 3 -and $r.Code -eq 0 -and $left.Count -eq 0 -and $files.Count -eq 0 -and -not $apiLeft -and $disksKept
  $r2 = Svm @('up')
  $st = Get-Status
  $again = $r2.Code -eq 0 -and $st -and @($st.vms | Where-Object { $_.state -eq 'running' -and $_.ctl }).Count -eq 2
  Row 'down.clean' $(if ($clean -and $again) { 'PASS' } else { 'FAIL' }) "$detail; second up: $(if ($again) { 'both running, ctl ok' } else { $r2.Out })"

  # --- daemon.crash: killing the daemon takes the VMs (and its relays) with it; up rebuilds from the disks ---
  $st = Get-Status
  if ($st -and $st.PSObject.Properties['daemon'] -and $st.daemon) {
    $procs = @(Ours)
    $daemonPid = [int]$st.daemon.pid
    $kids = @($procs | Where-Object { [int]$_.ProcessId -ne $daemonPid } | ForEach-Object { [int]$_.ProcessId })
    Stop-Process -Id $daemonPid -Force
    $left = @(Wait-Gone $kids 20)
    $r3 = Svm @('up')
    $st = Get-Status
    $back = $r3.Code -eq 0 -and $st -and @($st.vms | Where-Object { $_.state -eq 'running' -and $_.ctl }).Count -eq 2
    $d = "killed the daemon (pid $daemonPid); $($kids.Count) processes (openvmm and its workers) gone: $(if ($left) { "no, left $($left -join ' ')" } else { 'yes' }); next up: $(if ($back) { 'both running, ctl ok' } else { $r3.Out })"
    Row 'daemon.crash' $(if ($left.Count -eq 0 -and $kids.Count -ge 2 -and $back) { 'PASS' } else { 'FAIL' }) $d
  } else { Row 'daemon.crash' 'FAIL' 'no daemon in status after the second up' }

  # --- vms.*: named zone VMs are recorded, listed and deleted; the running ones are not touched -------
  Svm @('destroy', 'accept-a', '--yes') | Out-Null # left by a run that stopped half-way
  $vmsLs = Svm @('ls', '--json')
  $vmsFirst = ''
  try { $v0 = @(($vmsLs.Out | ConvertFrom-Json).vms)[0]; $vmsFirst = "$($v0.name) $($v0.default) $($v0.state)" } catch { $vmsFirst = $vmsLs.Out }
  Row 'vms.ls' $(if ($vmsLs.Code -eq 0 -and $vmsFirst -eq 'zone True running') { 'PASS' } else { 'FAIL' }) "ls exit $($vmsLs.Code): $vmsFirst"
  $vc1 = Svm @('create', 'accept-a', '--memory', '4G', '--cpus', '1')
  $vmsSeen = ''
  try { $vmsSeen = (@(((Svm @('ls', '--json')).Out | ConvertFrom-Json).vms | Where-Object { $_.name -eq 'accept-a' }) | ForEach-Object { "$($_.state) $($_.memory_mib) $($_.cpus) $($_.disk_made)" }) -join '; ' } catch { }
  $vc2 = Svm @('create', 'accept-a')
  $vc3 = Svm @('create', 'gw')
  $vc4 = Svm @('create', 'Bad_Name')
  $vmsDetail = "create: exit $($vc1.Code) $($vc1.Out); listed: $vmsSeen; again: exit $($vc2.Code) $($vc2.Out); gw: exit $($vc3.Code); Bad_Name: exit $($vc4.Code)"
  Row 'vms.create' $(if ($vc1.Code -eq 0 -and $vmsSeen -eq 'stopped 4096 1 False' -and $vc2.Code -eq 1 -and $vc3.Code -eq 1 -and $vc4.Code -eq 1) { 'PASS' } else { 'FAIL' }) $vmsDetail
  $vd1 = Svm @('destroy', 'accept-a')
  $vd2 = Svm @('destroy', 'accept-a', '--yes')
  $vmsGone = $false
  try { $vmsGone = -not (@(((Svm @('ls', '--json')).Out | ConvertFrom-Json).vms | Where-Object { $_.name -eq 'accept-a' }).Count -gt 0) } catch { }
  $vd3 = Svm @('destroy', 'accept-a', '--yes')
  $vd4 = Svm @('destroy', 'zone', '--yes')
  $vmsDetail = "without a terminal: exit $($vd1.Code); --yes: exit $($vd2.Code) $($vd2.Out); gone from ls: $vmsGone; again: exit $($vd3.Code) $($vd3.Out); zone: exit $($vd4.Code) $($vd4.Out)"
  Row 'vms.destroy' $(if ($vd1.Code -eq 1 -and $vd2.Code -eq 0 -and $vmsGone -and $vd3.Code -eq 1 -and $vd4.Code -eq 1) { 'PASS' } else { 'FAIL' }) $vmsDetail
  $st = Get-Status
  $vmsRunning = 0; $vmsLinked = 0
  if ($st) {
    $vmsRunning = @($st.vms | Where-Object { $_.state -eq 'running' -and $_.ctl }).Count
    $vmsLinked = @($st.wires | Where-Object { $_.relay -and $_.gw -and $_.zone }).Count
  }
  $vmsKept = Test-Path (Join-Path $Disks 'zone\disk.raw')
  Row 'vms.default-kept' $(if ($vmsRunning -eq 2 -and $vmsLinked -eq 2 -and $vmsKept) { 'PASS' } else { 'FAIL' }) "running with ctl: $vmsRunning; wires linked: $vmsLinked; zone disk kept: $vmsKept"

  $r = Svm @('down')
  if ($r.Code -ne 0) { Row 'down' 'FAIL' $r.Out }
  Row 'admin.none' 'PASS' 'the daemon, OpenVMM (both VMs), the relays and every check ran from this non-elevated PowerShell (admin.elevated)'
} catch {
  $exitCode = 1
  Write-Host "ERROR: $($_.Exception.Message)"
  Row 'run' 'FAIL' $_.Exception.Message
  if ($SekimoreVm -and (Test-Path $SekimoreVm)) { Native $SekimoreVm @('down') | Out-Null }
} finally {
  foreach ($vm in $Vms) {
    foreach ($f in @("$($vm.Name)-com1.log", "$($vm.Name)-com1-old.log", "$($vm.Name)-com1-new.log", "$($vm.Name)-openvmm.err")) {
      Copy-Item -Force -ErrorAction SilentlyContinue (Join-Path $VmHome "log\$f") (Join-Path $ResDir $f)
    }
  }
  foreach ($f in @('daemon.log')) { Copy-Item -Force -ErrorAction SilentlyContinue (Join-Path $VmHome "log\$f") (Join-Path $ResDir $f) }
  Stop-Transcript | Out-Null
  if (Test-Path $Tool) {
    $m = @('-mask', "$env:USERPROFILE=<profile>", '-mask', "$env:COMPUTERNAME=<computer>")
    if (Test-Path variable:masks) { $m += $masks }
    $s = Native $Tool (@('summary', '-out', (Join-Path $ResDir 'summary.md'), '-title', 'sekimore-vm slice 1: up / status / down on Windows x64 (Issue #58)',
        '-meta', $MetaFile, '-rows', $Rows, '-notes', $NotesFile) + $m)
    Write-Host $s.Out
  }
}
if (Test-Path $Rows) {
  if (@(Get-Content $Rows | Where-Object { $_ -match '^\S+ FAIL' }).Count -gt 0) { $exitCode = 1 }
}
exit $exitCode
