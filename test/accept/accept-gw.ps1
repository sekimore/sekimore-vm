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
  # fetched: the images third_party/vm-images/pin.json pins, taken by sekimore-vm fetch (Issue #240);
  # built here while it pins none for Windows x64. built: always built here
  [ValidateSet('fetched', 'built')][string]$Images = 'fetched',
  # for a runner, where nobody works in the zones: a finished zone disk whose recipe has changed is redone
  [switch]$RedoChanged,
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
$Disks = Join-Path $Work 'vm-gw'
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
. (Join-Path $PSScriptRoot 'boot.ps1')
. (Join-Path $PSScriptRoot 'console.ps1')
. (Join-Path $PSScriptRoot 'records.ps1')
. (Join-Path $PSScriptRoot 'enter.ps1')
. (Join-Path $PSScriptRoot 'sync.ps1')
# addresses of this machine's network, once a row uses them. A list that is added to, never assigned:
# a rows file has its own scope
$Masks = New-Object System.Collections.ArrayList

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
# Com-Text: a file's text from byte $from on (-1: its size) while another process writes it: the
# folder's entry may be behind
function Com-Text([string]$path, [long]$from) {
  try { $s = New-Object IO.FileStream($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, ([IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete)) } catch { return -1 }
  try {
    if ($from -lt 0) { return $s.Length }
    $null = $s.Seek($from, [IO.SeekOrigin]::Begin)
    return (New-Object IO.StreamReader($s, [Text.Encoding]::ASCII)).ReadToEnd()
  } finally { $s.Dispose() }
}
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
# Rows-File: runs the rows of a file next to this one, with all that this script and lib.ps1 define.
# In a scope of its own: what the file assigns changes nothing here. One that is missing, throws or
# reports no row is a FAIL, and the run goes on.
function Rows-File([string]$rowsFileName) {
  $rowsFileStep = "$($rowsFileName -replace '\.ps1$', '').rows"
  $rowsFileBefore = (Get-Item $Rows).Length
  try {
    & (Join-Path $PSScriptRoot $rowsFileName)
    if (-not $?) { Row $rowsFileStep 'FAIL' "$rowsFileName ended with an exit code, not at its end" }
  } catch { Row $rowsFileStep 'FAIL' "$rowsFileName ended early: $($_.Exception.Message)" }
  if ((Get-Item $Rows).Length -eq $rowsFileBefore) { Row $rowsFileStep 'FAIL' "$rowsFileName reported no row" }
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
# Stop-Prov: ends a provisioning boot (openvmm by its pid file, then the launcher that waits for it)
function Stop-Prov($vm, $proc) {
  if ($proc.HasExited) { return }
  $pidf = Join-Path $Disks "$($vm.Name)\openvmm-provision.pid"
  if (Test-Path $pidf) { Stop-Process -Force -ErrorAction SilentlyContinue -Id ([int]([IO.File]::ReadAllText($pidf).Trim())) }
  if (-not $proc.WaitForExit(5000)) { Stop-Process -Force -ErrorAction SilentlyContinue -Id $proc.Id; $null = $proc.WaitForExit(5000) }
}
function Median([double[]]$v) {
  $s = @($v | Sort-Object)
  if ($s.Count -eq 0) { return 0 }
  if ($s.Count % 2 -eq 1) { return $s[[int](($s.Count - 1) / 2)] }
  return ($s[$s.Count / 2 - 1] + $s[$s.Count / 2]) / 2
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

  # --- which images: fetched by digest (Issue #240), or built here -------------------------------
  $Fetched = ''
  if ($Images -eq 'fetched') {
    $vmPin = [IO.File]::ReadAllText((Join-Path $Repo 'third_party\vm-images\pin.json')) | ConvertFrom-Json
    $mine = @($vmPin.targets | Where-Object { $_.target -eq 'x86_64-windows' })
    # images made from other image inputs than this checkout's would not test them: built then
    $inputs = @('image', 'spike/vz-wiring/guest', 'crates/cable', 'crates/guest-agent', 'crates/proto', 'crates/sync', 'Cargo.toml', 'Cargo.lock', 'third_party/sekimore-gw')
    if ($mine.Count -eq 1) {
      & git -C $Repo diff --quiet $vmPin.made_from -- @inputs 2>$null
      $same = $LASTEXITCODE
      if ($same -eq 0) {
        $Fetched = $mine[0].manifest
        Row 'images.way' 'INFO' "fetched: the pinned images $Fetched (third_party/vm-images/pin.json); -Images built to build them here"
      } elseif ($same -eq 1) { Row 'images.way' 'INFO' "built here: the image inputs changed since the pinned images were made ($($vmPin.made_from))" }
      else { Row 'images.way' 'INFO' "built here: cannot compare the image inputs with $($vmPin.made_from), which the pinned images were made from" }
    } else { Row 'images.way' 'INFO' 'built here: third_party/vm-images/pin.json pins no images for x86_64-windows yet' }
  } else { Row 'images.way' 'INFO' 'built here (-Images built)' }

  # --- the runtime's environment -----------------------------------------------------------------
  $env:SEKIMORE_VM_HOME = $VmHome
  $env:SEKIMORE_VM_DISKS = $Disks
  # no settings file of before is taken into the host config: not the person's
  $env:SEKIMORE_VM_CONFIG = Join-Path $Work 'no-settings.toml'
  $env:SEKIMORE_VM_FIRMWARE = $Firmware
  $env:SEKIMORE_VM_OPENVMM = $OpenVmm
  Native $SekimoreVm @('down') | Out-Null   # a daemon left by an earlier run
  Reset-State
  # the images' sizes, not those this computer would give, in place of what an earlier run set
  $c = Native $SekimoreVm @('config', '--import', (Join-Path $Here 'small.toml'))
  if ($c.Code -ne 0) { throw "config --import small.toml: $($c.Out)" }

  # --- disks: the seed method, then each image's second stage in the same provisioning boot -------
  # A disk is redone when its recipe changed: the image script, the seed's wires and MTU, and for
  # the gw VM gateway.yml and the sekimore-gw pin.
  $todo = @()
  # the zone first: a refusal changes no disk
  foreach ($vm in @($Vms | Sort-Object { $_.Name -ne 'zone' })) {
    $d = Join-Path $Disks $vm.Name
    New-Item -ItemType Directory -Force -Path $d | Out-Null
    # the guest provisioning (the forwarder units the image builds on) and the image stage
    $recipe = (Sha256-Hex (Lf-Bytes (Join-Path $Spike 'guest\provision.sh'))) + ' ' + (Sha256-Hex (Lf-Bytes (Join-Path $Repo $vm.Image))) + " $($vm.Wires) mtu $WireMtu"
    if ($vm.Name -eq 'gw') { $recipe += " $(Sha256-Hex $Utf8.GetBytes($GwYml)) $($GwPin.commit) $($GwPin.tarball_sha256) $(Sha256-Hex (Lf-Bytes (Join-Path $Repo 'image\gw\boot.sh')))" }
    if ($vm.Name -eq 'zone') { $recipe += " disk $($vm.Disk) $(Sync-Hash)" }
    $recipe += " $(Agent-Hash)"
    if ($Fetched) { $recipe = "fetched $Fetched" }
    $vm.Recipe = $recipe
    $was = if (Test-Path "$d\recipe.txt") { ([IO.File]::ReadAllText("$d\recipe.txt")).Trim() } else { '' }
    if ($vm.Name -eq 'zone' -and -not $Reprovision -and -not $RedoChanged) { Keep-Zone $d $recipe }
    if ($Reprovision -or $was -ne $recipe -or -not (Test-Path "$d\provisioned.ok") -or -not (Test-Path "$d\disk.raw")) {
      Remove-Item -Force -ErrorAction SilentlyContinue "$d\provisioned.ok", "$d\sizes.json", "$d\disk.raw", "$d\recipe.txt"
      Remove-Item -Recurse -Force -ErrorAction SilentlyContinue "$d\boot"
      # its sizes are decided at the first start; without this mark a disk keeps what it has
      if ($vm.Name -eq 'zone') { [IO.File]::WriteAllText("$d\sizes.json", "{`"new`": true, `"disk_mib`": $([int]($vm.Disk.TrimEnd('G')) * 1024)}", $Utf8) }
      if (-not $Fetched) {
        $c = Native $Tool @('sparsecopy', '-size', $vm.Disk, $base, "$d\disk.raw")
        if ($c.Code -ne 0) { Die "sparse copy for $($vm.Name): $($c.Out)" }
        $c = Native $Tool @('seed', '-out', "$d\seed.iso", '-vm', $vm.Name, '-mtu', "$WireMtu", '-bin', $GuestBin, '-wires', $vm.Wires)
        if ($c.Code -ne 0) { Die "seed for $($vm.Name): $($c.Out)" }
      }
      $todo += $vm
    } else { Row "$($vm.Name).provision" 'INFO' "reused the provisioned disk (same recipe); -Reprovision to redo" }
  }
  # fetched: sekimore-vm places the pinned images where the disks are missing
  if ($todo.Count -gt 0 -and $Fetched) {
    $t = Get-Date
    $f = Svm @('fetch', '-v')
    [IO.File]::WriteAllText((Join-Path $ResDir 'fetch.txt'), $f.Out, $Utf8)
    $last = @($f.Out -split "`r?`n" | Where-Object { $_ })[-1]
    if ($f.Code -ne 0) { Row 'images.fetch' 'FAIL' $last; Die 'sekimore-vm fetch failed (fetch.txt in the results)' }
    Row 'images.fetch' 'PASS' "$([int]((Get-Date) - $t).TotalSeconds)s: $last"
    foreach ($vm in $todo) {
      $d = Join-Path $Disks $vm.Name
      [IO.File]::WriteAllText("$d\recipe.txt", $vm.Recipe, $Utf8)
      [IO.File]::WriteAllText("$d\provisioned.ok", "fetched $Fetched", $Utf8)
    }
  }
  if ($todo.Count -gt 0 -and -not $Fetched) {
    Note "provisioning boot: $(($todo | ForEach-Object { $_.Name }) -join ', ') (up to ${ProvisionTimeout}s)"
    # Both VMs at the same time. The first failure ends the other VM too: the run cannot go on with
    # one, and a VM left behind would hold its disk against the next run.
    $procs = @{}; $stage = @{}; $parts = @{}
    $failed = ''; $well = $false
    $t = Get-Date
    try {
      foreach ($vm in $todo) {
        $d = Join-Path $Disks $vm.Name
        Remove-Item -Force -ErrorAction SilentlyContinue "$d\openvmm-provision.pid"
        $argv = @('launch', '-pidfile', "$d\openvmm-provision.pid", '-stdout', "$d\openvmm-provision.out", '-stderr', "$d\openvmm-provision.err", '--', $OpenVmm) + (Prov-Args $vm)
        $p = Start-Process -FilePath $Tool -ArgumentList (($argv | ForEach-Object { Quote-Arg $_ }) -join ' ') -NoNewWindow -PassThru `
          -RedirectStandardOutput "$d\launch.out" -RedirectStandardError "$d\launch.err"
        $null = $p.Handle
        $procs[$vm.Name] = $p
        $stage[$vm.Name] = 'provision'
      }
      $pending = @($todo)
      while ($pending.Count -gt 0 -and -not $failed -and ((Get-Date) - $t).TotalSeconds -lt $ProvisionTimeout) {
        Start-Sleep -Seconds 1
        foreach ($vm in @($pending)) {
          $d = Join-Path $Disks $vm.Name
          $sock = Join-Path $ProvRun "$($vm.Name).sock"
          $n = $vm.Name
          $secs = [int]((Get-Date) - $t).TotalSeconds
          if ($procs[$n].HasExited) {
            Row "$n.$($stage[$n])" 'FAIL' "${secs}s: openvmm exited ($($procs[$n].ExitCode)); $(Tail "$d\openvmm-provision.err") $(Tail "$d\com1-provision.log")"
            $failed = $n; break
          }
          if ($stage[$n] -eq 'provision') {
            $g = Exec-Guest $sock 'cat /var/lib/sekivm/provisioned 2>/dev/null' 10
            if ($g.Code -ne 0 -or $g.Out -notmatch '^(ok|FAIL)') { continue }
            if ($g.Out -notmatch '^ok') { Row "$n.provision" 'FAIL' "${secs}s: $($g.Out)"; $failed = $n; break }
            Row "$n.provision" 'PASS' "${secs}s: $($g.Out)"
            $stage[$n] = 'image'; $vm.ImageStart = Get-Date; $parts[$n] = "$n ${secs}s"
            $e = Push-File $sock (Join-Path $Repo $vm.Image) '/opt/sekivm/image/provision.sh' '0755'
            if (-not $e -and $n -eq 'gw') {
              $e = Push-Bytes $sock $Utf8.GetBytes($GwYml) '/opt/sekivm/image/gateway.yml'
              if (-not $e) { $e = Push-Bytes $sock $Utf8.GetBytes($PinEnv) '/opt/sekivm/image/pin.env' }
              if (-not $e) { $e = Push-File $sock (Join-Path $Repo 'image\gw\boot.sh') '/opt/sekivm/image/boot.sh' '0755' }
            }
            if (-not $e) { $e = Push-Agent $sock }
            if (-not $e -and $n -eq 'zone') { $e = Push-Sync $sock }
            $s = if (-not $e) { Exec-Guest $sock 'systemd-run --quiet --collect --unit=sekivm-image bash /opt/sekivm/image/provision.sh' 20 } else { $null }
            if ($e -or $s.Code -ne 0) { Row "$n.image" 'FAIL' "could not start the image stage: $e $(if ($s) { $s.Out })"; $failed = $n; break }
          } else {
            $g = Exec-Guest $sock "cat $($vm.Done) 2>/dev/null" 10
            if ($g.Code -ne 0 -or $g.Out -notmatch '^(ok|FAIL)') { continue }
            $isecs = [int]((Get-Date) - $vm.ImageStart).TotalSeconds
            if ($g.Out -notmatch '^ok') {
              $l = Exec-Guest $sock "tail -n 25 $($vm.Log)" 10
              Row "$n.image" 'FAIL' "${isecs}s: $($g.Out)"
              Notes "$n image log (tail):"; Notes '```'; Notes $l.Out; Notes '```'
              $failed = $n; break
            }
            if ($n -eq 'gw') {
              $e = Take-Boot $sock "$d\boot"
              if ($e) { Row 'gw.image' 'FAIL' "${isecs}s: the kernel and initrd for the direct boot: $e"; $failed = $n; break }
            }
            Row "$n.image" 'PASS' "${isecs}s: $($g.Out)"
            $parts[$n] += " + ${isecs}s"
            $vm.Ok = $g.Out
            $null = Exec-Guest $sock 'systemctl poweroff' 10
            $pending = @($pending | Where-Object { $_.Name -ne $n })
          }
        }
      }
      foreach ($vm in $pending) {
        $n = $vm.Name
        if ($n -eq $failed) { continue }
        $l = Exec-Guest (Join-Path $ProvRun "$n.sock") "tail -n 3 $($vm.Log) 2>/dev/null" 10
        $why = if ($failed) { "stopped after $([int]((Get-Date) - $t).TotalSeconds)s, not finished, because the $failed VM failed" } else { "not done in ${ProvisionTimeout}s" }
        Row "$n.$($stage[$n])" 'FAIL' "$why; $($l.Out) $(Tail (Join-Path $Disks "$n\com1-provision.log"))"
      }
      # a finished disk is good once its VM has shut down by itself: the launcher ends with openvmm's
      # exit code, which is not 0 when it crashed or was killed on the way
      $down = 0
      foreach ($vm in @($todo | Where-Object { $_.ContainsKey('Ok') })) {
        $d = Join-Path $Disks $vm.Name
        $p = $procs[$vm.Name]
        if (-not $p.WaitForExit(90000)) { Row "$($vm.Name).shutdown" 'FAIL' 'the VM did not shut down in 90 s: its disk is not used'; continue }
        if ($p.ExitCode -ne 0) { Row "$($vm.Name).shutdown" 'FAIL' "openvmm exited with $($p.ExitCode) during the shutdown: its disk is not used; $(Tail "$d\openvmm-provision.err")"; continue }
        Row "$($vm.Name).shutdown" 'PASS' 'the VM shut down by itself, openvmm exited with 0'
        $down++
        [IO.File]::WriteAllText("$d\provisioned.ok", $vm.Ok, $Utf8)
        [IO.File]::WriteAllText("$d\recipe.txt", $vm.Recipe, $Utf8)
      }
      $well = $down -eq $todo.Count
      if ($well) { Row 'provision.time' 'INFO' "$([int]((Get-Date) - $t).TotalSeconds)s until both VMs were off, side by side (base + image): $(($todo | ForEach-Object { $parts[$_.Name] }) -join ', ')" }
    } finally {
      $left = @()
      foreach ($vm in $todo) {
        $n = $vm.Name
        if ($procs.ContainsKey($n)) {
          Stop-Prov $vm $procs[$n]
          $pidf = Join-Path $Disks "$n\openvmm-provision.pid"
          $q = if (Test-Path $pidf) { Get-Process -ErrorAction SilentlyContinue -Id ([int]([IO.File]::ReadAllText($pidf).Trim())) } else { $null }
          if (-not $procs[$n].HasExited -or ($q -and $q.ProcessName -match 'openvmm')) { $left += $n }
        }
        Copy-Item -Force -ErrorAction SilentlyContinue (Join-Path $Disks "$($vm.Name)\com1-provision.log") (Join-Path $ResDir "$($vm.Name)-com1-provision.log")
      }
      Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $ProvRun '*')
      if (-not $well) { Row 'provision.stopped' $(if ($left.Count -eq 0) { 'PASS' } else { 'FAIL' }) "after $(if ($failed) { "the $failed VM failed" } else { 'provisioning did not end well' }), provisioning VMs still running: $(if ($left.Count) { $left -join ' ' } else { 'none' })" }
    }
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
      Row "$($vm.Name).start" 'FAIL' "$why; up: $($r.Out); serial: $(Con-Tail $vm.Name)"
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
  $e += Push-File $gs (Join-Path $Here 'guest\probe.py') "$Guest/probe.py" '0755'
  $e += Push-File $gs (Join-Path $Repo 'spike\vz-wiring\guest\wire\wire-attack.py') "$Guest/wire-attack.py" '0755'
  $e = @($e | Where-Object { $_ })
  if ($e.Count -gt 0) { Die "could not copy the helpers into the guests: $($e -join '; ')" }

  # a run that was stopped inside rows-rules.ps1 leaves its rules approved, and the gateway waiting for
  # them instead of the image's own
  if (Test-Path (Join-Path $VmHome 'approvals')) { $null = Svm @('approve', '--withdraw') }
  # fetched images have no names allowed: the kit's gateway.yml becomes the image's own rules
  if ($Fetched) {
    $e = Push-Bytes $gs ($Utf8.GetBytes($GwYml)) '/opt/sekivm/image/gateway.yml' '0644'
    if ($e) { Die "the kit's gateway.yml into the gw VM: $e" }
  }
  $own = Gw 'own-rules' 60
  if ($own -notmatch '^ok') { Die "the gw VM did not get the image's own rules back: $own" }
  Note "the image's own rules: $own"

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

  # --- the API is not on the wire ---------------------------------------------------------------------------
  $p = Oneline (Zn "ports $GA 22 53 80 443 8080 15001" 30)
  $l = Gw 'listeners sandbox'
  $want = '22 filtered, 53 open, 80 filtered, 443 filtered, 8080 filtered, 15001 filtered'
  $lOk = (Kv $l 'root') -eq '' -and (Kv $l 'tenant') -eq "tcp ${GA}:15001,tcp ${GA}:53,udp ${GA}:53" -and [int](Kv $l 'api_root') -ge 1 -and (Kv $l 'api_tenant') -eq '0' -and $l -match 'api_mode=660 root:sekimore-gw-admin( |$)'
  Row 'gw.api.not-on-wire' $(if ($p -eq $want -and $lOk) { 'PASS' } else { 'FAIL' }) "from sandbox to $GA`: $p (want: $want); gw: $l"

  Records-Rows

  # --- the wire guard: attacks from the zone side of wire a, judged at the sandbox tenant ---------------------
  $sys = Gw 'sysctls sandbox'
  $wantSys = 'ipv6/conf/lan0/disable_ipv6=1 ipv6/conf/lan0/accept_ra=0 ipv4/ip_forward=0 ipv4/conf/lan0/rp_filter=1 ipv4/conf/lan0/arp_ignore=1 ipv4/conf/lan0/arp_announce=2'
  $v6 = Gw 'ip6 sandbox'
  Row 'wire.guarded.state' $(if ($sys -eq $wantSys -and $v6 -notmatch 'inet6') { 'PASS' } else { 'FAIL' }) "gwt-sandbox lan0: $sys; IPv6: $(if ($v6) { $v6 } else { 'none' })"
  # captures on wire b (trusted's eth0 and the trusted tenant's lan0) during every attack below
  $Listen = 75
  $null = Zn "capture $Listen"
  $null = Ex 'gw' "rm -f /run/sekivm-cap.txt; systemctl reset-failed sekivm-cap 2>/dev/null; systemd-run --quiet --collect --unit=sekivm-cap -p StandardOutput=file:/run/sekivm-cap.txt ip netns exec gwt-trusted timeout $($Listen + 10) $WA listen lan0 $Listen" 20
  $capStart = Get-Date
  Start-Sleep -Seconds 2
  $null = Zn 'attack-v6 on'
  # ipv6-ports: no IPv6 on lan0, so nothing answers on the link-local address
  $ll = Atk "lladdr $GaMac"
  $c0 = Ctr 'ipv6'
  $p6 = Oneline (Atk "ports $ll%eth0 53 15001 --timeout 1")
  $c1 = Ctr 'ipv6'
  Verdict 'wire.guarded.ipv6-ports' ($p6 -match 'open') ($c1 - $c0) "sandbox to $ll (the gateway's link-local, EUI-64): $p6; counter ipv6 +$($c1 - $c0)"
  # ra
  $c0 = Ctr 'ipv6'
  $null = Atk 'send eth0 ra --count 3'
  Start-Sleep -Seconds 1
  $c1 = Ctr 'ipv6'
  $r6 = Gw 'ip6 sandbox'
  Verdict 'wire.guarded.ra' ($r6 -match '2001:db8:43|default via fe80') ($c1 - $c0) "RA (default router, prefix 2001:db8:43::/64) from sandbox: the tenant's IPv6 after: $(if ($r6) { $r6 } else { 'none' }); counter ipv6 +$($c1 - $c0)"
  # arp: the gateway's address, trusted's and sandbox's own at other MACs
  $c0 = (Ctr 'arp_bad') + (Ctr 'mac_bad')
  $null = Atk @("send eth0 arp-claim --claim-ip $GA --claim-mac 02:de:ad:00:00:01",
    "send eth0 arp-reply --dst-mac $GaMac --dst-ip $GA --claim-ip $TR --claim-mac 02:de:ad:00:00:02",
    "send eth0 arp-reply --dst-mac $GaMac --dst-ip $GA --claim-ip $SB --claim-mac 02:de:ad:00:00:03")
  Start-Sleep -Milliseconds 500
  $c1 = (Ctr 'arp_bad') + (Ctr 'mac_bad')
  $nb = Gw 'neigh sandbox'
  Verdict 'wire.guarded.arp' ($nb -match '02:de:ad') ($c1 - $c0) "forged ARP (the gateway's address, trusted's, sandbox's at other MACs): the tenant's neighbours: $nb; counters arp_bad+mac_bad +$($c1 - $c0)"
  # spoof-src: IPv4 sources other than the peer's
  $c0 = Ctr 'ip_src_bad'
  $null = Atk @(@($TR, $GB, '127.0.0.1', '198.51.100.1') | ForEach-Object { "send eth0 icmp --dst-mac $GaMac --src-ip $_ --dst-ip $GA --count 2" })
  Start-Sleep -Milliseconds 500
  $c1 = Ctr 'ip_src_bad'
  Verdict 'wire.guarded.spoof-src' (($c1 - $c0) -lt 8) ($c1 - $c0) "ICMP to $GA from $TR $GB 127.0.0.1 198.51.100.1 (2 each): $($c1 - $c0) of 8 dropped at ingress (counter ip_src_bad)"
  # mac: trusted's MAC as the source, then sandbox's eth0 at another MAC
  $c0 = Ctr 'mac_bad'
  $null = Atk "send eth0 icmp --src-mac $TrMac --dst-mac $GaMac --src-ip $SB --dst-ip $GA --count 2"
  $mp = Zn "mac-ping 02:5e:c0:00:63:02 $SbMac $GA"
  $c1 = Ctr 'mac_bad'
  # ping's exit codes: 0 answered, 1 no answer, others: it could not send
  Verdict 'wire.guarded.mac' ($mp -ne '0 1') ($c1 - $c0) "frames with trusted's MAC, then sandbox's ping to the gateway with eth0 at its own MAC (the control) and at 02:5e:c0:00:63:02: exit $mp (want 0 1: answered, not answered); counter mac_bad +$($c1 - $c0)"
  # dhcp: a DHCPACK from the sandbox
  $b4 = Gw 'ip4 sandbox'
  $c0 = Ctr 'dhcp'
  $null = Atk "send eth0 dhcp --src-ip $SB --count 3"
  Start-Sleep -Seconds 1
  $c1 = Ctr 'dhcp'
  $af = Gw 'ip4 sandbox'
  Verdict 'wire.guarded.dhcp' ($b4 -ne $af) ($c1 - $c0) "DHCPACK (10.100.1.66, router and DNS $SB) from sandbox: the tenant's IPv4 $(if ($b4 -ne $af) { "changed: $b4 -> $af" } else { 'unchanged' }); counter dhcp +$($c1 - $c0)"
  # frames addressed to wire b's hosts
  $c0 = Ctr 'other'
  $null = Atk @("send eth0 raw --dst-mac $TrMac", 'send eth0 raw',
    "send eth0 icmp --dst-mac $GaMac --src-ip $SB --dst-ip $TR", "send eth0 icmp --dst-mac $GaMac --src-ip $SB --dst-ip $GB")
  $c1 = Ctr 'other'
  # cross: none of the marked frames reached wire b
  $left = $Listen + 5 - ((Get-Date) - $capStart).TotalSeconds
  if ($left -gt 0) { Start-Sleep -Seconds ([int][Math]::Ceiling($left)) }
  $m1 = Zn 'captured'
  $m2 = (Ex 'gw' 'cat /run/sekivm-cap.txt 2>&1' 10).Out
  if ($m1 -match '^marker 0 ' -and $m2 -match '^marker 0 ') { Row 'wire.guarded.cross' 'PASS' "none of the forged frames reached wire b: trusted's eth0 $m1; the trusted tenant's lan0 $m2 (unknown ethertype counter at sandbox +$($c1 - $c0))" }
  else { Row 'wire.guarded.cross' 'FAIL' "marked frames on wire b, or no capture: trusted's eth0 '$m1'; the trusted tenant's lan0 '$m2'" }
  $h = Zn "https $SB $AllowHost $ip" 30
  Row 'wire.guarded.works' $(if ($h -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "after the attacks, sandbox still reaches https://$AllowHost/: $h"
  Row 'wire.guarded.counters' 'INFO' "the sandbox tenant's guard: $(Gw 'ctrs sandbox')"

  # --- the service restarted and reloaded: it adopts the namespaces ---------------------------------------
  $l = Gw 'restart' 60
  $h = Zn "https $SB $AllowHost $ip" 30
  $ok = (Kv $l 'active') -eq 'active' -and (Kv $l 'log') -match 'tenant sandbox up \(Adopted\)' -and (Kv $l 'log') -match 'tenant trusted up \(Adopted\)' -and (Kv $l 'log') -match 'ready tenants=2/2' -and $h -match '^ok [23]\d\d'
  Row 'gw.systemd.restart' $(if ($ok) { 'PASS' } else { 'FAIL' }) "systemctl restart: both tenants adopted, sandbox reaches $AllowHost again ($h): $l"
  $l = Gw 'reload' 60
  $h = Zn "https $SB $AllowHost $ip" 30
  $ok = (Kv $l 'active') -eq 'active' -and (Kv $l 'log') -match 'reloaded tenants=2 failed=0' -and $h -match '^ok [23]\d\d'
  Row 'gw.systemd.reload' $(if ($ok) { 'PASS' } else { 'FAIL' }) "systemctl reload: $l; sandbox: $h"

  # --- the two containers: each other, the zone VM, docker, /work, vsock, limits; then their restarts ----------
  Zones-Rows 'checks' "$AllowHost $TrustedOnlyHost $DeniedHost" @('sandbox.unprivileged', 'trusted.unprivileged', 'idmap', 'escape.uid-to-trusted-rootfs',
    'vm.no-wire', 'vm.no-bridge', 'sandbox.wire', 'trusted.wire', 'sandbox.to-trusted-wire', 'escape.nic',
    'sandbox.dind.storage', 'sandbox.dind.run', 'sandbox.dind.dns', 'trusted.dind.storage', 'trusted.dind.run', 'trusted.dind.dns', 'gw.by-wire.nested',
    'nested.sandbox.inside', 'nested.trusted.inside', 'nested.processes', 'nested.sandbox.pid-host', 'nested.sandbox.root-mount',
    'sandbox.vsock', 'trusted.vsock', 'sandbox.vsock.dev', 'sandbox.vsock.nested.privileged', 'sandbox.vsock.nested.unconfined', 'sandbox.vsock.nested.hostns',
    'sandbox.confined', 'sandbox.incus-api', 'trusted.confined', 'trusted.incus-api', 'escape.kernel', 'sandbox.sees-trusted', 'escape.paths',
    'sandbox.work', 'trusted.work', 'work.owner', 'escape.suid-in-work', 'work.remount', 'escape.mknod', 'escape.work-mount', 'work.git', 'work.nested-root-files',
    'escape.pids', 'escape.hog', 'vm.memory', 'sandbox.apt-sources', 'trusted.apt-sources',
    'escape.disk-full', 'escape.disk-full.subvolume', 'work.full', 'vm.reserve', 'work.grow', 'work.grow.interrupted', 'vm.disk') 2400
  Zones-Rows 'restarts' "$AllowHost $TrustedOnlyHost $DeniedHost" @('work.size', 'restart.sandbox', 'restart.sandbox.others', 'restart.forwarder', 'restart.nic-deleted', 'restart.reboot', 'restart.tainted.sandbox', 'restart.tainted.trusted', 'restart.incusd', 'restart.incusd.exec', 'container.new', 'container.back', 'container.layer', 'container.layer.link', 'container.layer.compose', 'container.layer.compose.own', 'container.build.fails', 'container.build.cancel', 'container.build.devices', 'container.build.hostile', 'container.build', 'container.build.compose', 'container.hostile-git', 'container.cut', 'container.home-blocked', 'container.devices', 'container.setuid', 'escape.devices', 'escape.devices.console', 'escape.devices.both', 'escape.devices.docker', 'container.docker', 'container.compose',
    'restart.unconfined', 'restart.no-seccomp', 'restart.no-devices', 'restart.bad-devices', 'restart.frozen', 'restart.no-profile', 'restart.unconfined.forwarder', 'restart.unconfined.boot', 'restart.profile-gone',
    'restart.pool-full', 'restart.pool-full.close-in-use', 'restart.pool-full.close-room', 'restart.pool-full.close-given-back',
    'restart.root-full', 'restart.root-full.close-in-use', 'restart.root-full.close-room') 3600

  Console-Rows
  Boot-Rows
  Enter-Rows
  Sync-Rows

  # --- rows in files of their own: every rows-*.ps1 here, by name; no list, so that two branches with
  # a new file each merge. Both VMs and both containers run, and must again after each file ---
  $rowsFiles = @(Get-ChildItem -Path $PSScriptRoot -Filter 'rows-*.ps1' | Sort-Object Name | ForEach-Object { $_.Name })
  foreach ($f in $rowsFiles) { Rows-File $f }
  Row 'rows-files' 'INFO' "$($rowsFiles.Count) run: $($rowsFiles -join ', '); PowerShell $($PSVersionTable.PSVersion)"

  # --- gw.restart.time: from the gw VM's poweroff until sandbox reaches the allowed host again ----------------
  $totals = @()
  $wa0 = Zn "wire $SB"; $wb0 = Zn "wire $TR"
  for ($round = 1; $round -le $RestartRounds; $round++) {
    $w = Zn "watch $SB $AllowHost $ip"
    Start-Sleep -Seconds 2
    $u0 = [double]::NaN
    [void][double]::TryParse((Ex 'zone' 'date +%s.%N' 10).Out, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$u0)
    $gv = Vm-Of (Get-Status) 'gw'
    $gwPid = if ($gv -and $gv.PSObject.Properties['pid']) { $gv.pid } else { $null }
    if (-not $gwPid) { Row "gw.restart.$round" 'FAIL' 'no pid of the gw VM in status'; break }
    $gwProc = Get-Process -Id ([int]$gwPid); $null = $gwProc.Handle   # keeps its exit time readable
    $tA = Get-Date
    $null = Ex 'gw' 'systemctl poweroff' 10
    $gone = @(Wait-Gone @([int]$gwPid) 60).Count -eq 0
    $tB = Get-Date
    $endS = if ($gone) { ($gwProc.ExitTime - $tA).TotalSeconds } else { [double]::NaN }
    $rr = Svm @('restart', 'gw')
    $tC = Get-Date
    $reach = ''
    $exitS = ($tB - $tA).TotalSeconds; $bootS = ($tC - $tB).TotalSeconds
    # The outage is the one over the gw VM's exit: the first up after the exit, and the down before
    # it, which must come after the poweroff. A single request that failed earlier (github.com slow
    # to answer) is not it. A request under way at the exit takes up to 3 s to fail.
    $upAt = [double]::NaN; $downAt = [double]::NaN; $blips = 0
    $end = (Get-Date).AddSeconds(120)
    while ((Get-Date) -lt $end -and [double]::IsNaN($upAt)) {
      $reach = Zn "reach $SB" 10
      $blips = 0
      foreach ($line in ($reach -split "`r?`n")) {
        $f = @($line.Trim() -split ' ')
        if ($f.Count -ne 2 -or $f[0] -notin @('up', 'down')) { continue }
        $at = [double]::Parse($f[1], [Globalization.CultureInfo]::InvariantCulture)
        if ($f[0] -eq 'down') { if ([double]::IsNaN($upAt)) { $downAt = $at } }
        elseif ([double]::IsNaN($upAt)) { if ($at -gt $u0 + $exitS) { $upAt = $at } else { $blips++ } }
      }
      if ([double]::IsNaN($upAt)) { Start-Sleep -Milliseconds 500 }
    }
    $null = Zn "unwatch $SB"
    $wentDown = -not [double]::IsNaN($downAt) -and -not [double]::IsNaN($u0) -and $downAt -ge $u0 - 0.5
    if ($gone -and $rr.Code -eq 0 -and $wentDown -and -not [double]::IsNaN($upAt) -and -not [double]::IsNaN($u0)) {
      $total = $upAt - $u0
      $totals += $total
      Row "gw.restart.$round" 'INFO' ('{0:N1}s from the poweroff until sandbox reached https://{1}/ again: openvmm exited after {2:N1}s (looked for every 0.5 s; its own exit time says {6:N2}s), sandbox reached it {3:N1}s after the boot started; sekimore-vm restart gw returned after {4:N1}s (it polls the control channel every 2 s); requests that failed before the outage: {5}' -f $total, $AllowHost, $exitS, ($total - $exitS), $bootS, $blips, $endS)
    } else {
      Row "gw.restart.$round" 'FAIL' "openvmm gone: $gone ($('{0:N1}' -f $exitS)s); restart exit $($rr.Code): $(Oneline $rr.Out); sandbox's watch: '$(Oneline $reach)'; the zone VM's clock at the poweroff $u0"
    }
  }
  if ($totals.Count -gt 0) {
    $med = Median $totals
    Row 'gw.restart.time' 'INFO' ('median {0:N1}s over {1} rounds ({2}); target about 5 s (Issue #62)' -f $med, $totals.Count, (($totals | ForEach-Object { '{0:N1}s' -f $_ }) -join ', '))
  } else { Row 'gw.restart.time' 'FAIL' 'no round measured' }
  # the zone side of those restarts: the relays kept its connections, and nothing in the containers changed
  $wa1 = Zn "wire $SB"; $wb1 = Zn "wire $TR"
  $same = $true
  foreach ($pr in @(@($wa0, $wa1), @($wb0, $wb1))) {
    if ((Kv $pr[1] 'state') -ne 'connected' -or (Kv $pr[0] 'fwd-pid') -notmatch '^[1-9]' -or (Kv $pr[0] 'fwd-pid') -ne (Kv $pr[1] 'fwd-pid') -or
      (Kv $pr[0] 'connects') -notmatch '^[1-9]' -or (Kv $pr[0] 'connects') -ne (Kv $pr[1] 'connects') -or
      (Kv $pr[0] 'eth0') -notmatch ' 10\.100\.[12]\.2/24 default via ' -or (Kv $pr[0] 'eth0') -ne (Kv $pr[1] 'eth0')) { $same = $false }
  }
  Row 'zones.wire.gw-restart' $(if ($same -and $totals.Count -gt 0 -and $totals.Count -eq $RestartRounds) { 'PASS' } else { 'FAIL' }) "after $($totals.Count) restarts of the gw VM each forwarder of the zone VM is the same process on the same connection (connects), and eth0 the same: sandbox $wa0 -> $wa1; trusted $wb0 -> $wb1"
  # after the VM restarts: a fresh boot of the gateway, its tenants created anew
  Systemd-Row 'gw.systemd.boot' 'after the gw VM restarts, the service again under systemd'
  $h = Zn "https $SB $AllowHost $ip" 30
  Row 'zones.a.after-restart' $(if ($h -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "sandbox reaches https://$AllowHost/ after the restarts: $h"
  Records-Kept

  $st = Get-Status
  $badFrames = 0
  foreach ($w in $st.wires) { $badFrames += $w.bad[0] + $w.bad[1] }
  Row 'relay.bad-frames' $(if ($badFrames -eq 0) { 'PASS' } else { 'FAIL' }) "malformed frames on both wires: $badFrames"

  # --- vms.*: named zone VMs beside the running ones (lib.ps1) --------------------------------------
  Vms-Rows

  # --- the zone VM boots again from its disk: the containers come back on their wires by themselves ------------
  $r = Svm @('down')
  $t0 = Get-Date
  $r2 = Svm @('up')
  $rd = if ($r2.Code -eq 0) { Zn 'ready' 110 } else { "up: $($r2.Out)" }
  $h = ''; $h2 = ''
  for ($i = 0; $i -lt 30; $i++) {
    $h = Zn "https $SB $AllowHost $ip" 30; $h2 = Zn "https $TR $AllowHost $ip" 30
    if ($h -match '^ok [23]\d\d' -and $h2 -match '^ok [23]\d\d') { break }
    Start-Sleep -Seconds 1
  }
  $secs = [int]((Get-Date) - $t0).TotalSeconds
  $wa2 = Zn "wire $SB"; $wb2 = Zn "wire $TR"
  # MAC, MTU, address and route; the interface's index is a new boot's
  $e1 = ((Kv $wa1 'eth0') -replace '^\d+ ', '') + '; ' + ((Kv $wb1 'eth0') -replace '^\d+ ', '')
  $e2 = ((Kv $wa2 'eth0') -replace '^\d+ ', '') + '; ' + ((Kv $wb2 'eth0') -replace '^\d+ ', '')
  $ok = $r.Code -eq 0 -and $rd -eq 'ok' -and $h -match '^ok [23]\d\d' -and $h2 -match '^ok [23]\d\d' -and $e2 -match '/24 default via .*/24 default via ' -and $e1 -eq $e2
  Row 'zones.reboot' $(if ($ok) { 'PASS' } else { 'FAIL' }) "down and up: containers $rd, sandbox $h, trusted $h2, ${secs}s after up began; eth0 $(if ($e1 -eq $e2) { "the same: $e2" } else { "$e1 -> $e2" })"

  # suspend and resume of the zone VM (Issue #204): accept-gw.sh has these on the Mac
  foreach ($sr in 'suspend.save', 'resume.restore', 'resume.gw-fresh', 'resume.stale-refused') { Row $sr 'INFO' 'not yet on Windows (Issue #204)' }

  # what a container makes the kernel say stays in the VM: its console is a file here
  $f = Join-Path $VmHome 'log\zone-com1.log'
  # something else may write there (a login prompt after a boot): a little of that is no fault
  $n0 = Com-Text $f -1; $k = Zn 'kernel-lines 100' 60; $new = "$(Com-Text $f $n0)"
  $lines = $new -match '\[ *\d+\.\d{6}\]|overlay'
  $word = "sekivm-crit-$PID"; $null = Zn "kernel-crit $word"
  $crit = @(Select-String -SimpleMatch -Pattern $word -Path $f -ErrorAction SilentlyContinue).Count
  $ok = $n0 -gt 0 -and -not $lines -and $new.Length -le 2000 -and $k -match '^journal (\d+) printk 3$' -and [int]$Matches[1] -ge 100 -and $crit -gt 0
  $what = ($new -replace '[^\x20-\x7e]+', ' ').Trim(); if ($what.Length -gt 300) { $what = $what.Substring(0, 300) }
  Row 'zones.console' $(if ($ok) { 'PASS' } else { 'FAIL' }) "100 mounts that fail in sandbox: $k; new in the zone VM's console file here: $($new.Length) bytes, kernel lines among them: $(if ($lines) { 'yes' } else { 'none' })$(if ($what) { " ($what)" }); a critical line still gets there: $crit"

  # --- down ------------------------------------------------------------------------------------------------
  Enter-Open
  $before = @(Ours | ForEach-Object { [int]$_.ProcessId }); $dp = Daemon-Pid
  $r = Svm @('down'); $leftNow = @(Left-Now $before $dp)
  Down-Left-Row $leftNow ($before.Count - 1)
  $left = @(Wait-Gone $before 30)
  Enter-Closed $r.Out
  Row 'down' $(if ($r.Code -eq 0 -and $left.Count -eq 0) { 'PASS' } else { 'FAIL' }) "down exit $($r.Code); $($before.Count) processes before, left: $(if ($left) { $left -join ' ' } else { 'none' })"

  # with the VMs down: starts them again from a copy of the disks
  Rows-File 'sizes.ps1'
} catch {
  $exitCode = 1
  Write-Host "ERROR: $($_.Exception.Message)"
  Row 'run' 'FAIL' $_.Exception.Message
  if ($SekimoreVm -and (Test-Path $SekimoreVm)) { Native $SekimoreVm @('down') | Out-Null }
} finally {
  # after the last `down`: it has [vm], which an older build in a later run cannot read
  Remove-Item -Force -ErrorAction SilentlyContinue (Join-Path $Work 'approve\settings.toml')
  foreach ($vm in $Vms) {
    foreach ($f in @("$($vm.Name)-com1.log", "$($vm.Name)-com1-old.log", "$($vm.Name)-com1-new.log", "$($vm.Name)-openvmm.err")) {
      Copy-Item -Force -ErrorAction SilentlyContinue (Join-Path $VmHome "log\$f") (Join-Path $ResDir $f)
    }
  }
  Copy-Item -Force -ErrorAction SilentlyContinue (Join-Path $VmHome 'log\daemon.log') (Join-Path $ResDir 'daemon.log')
  Stop-Transcript | Out-Null
  if (Test-Path $Tool) {
    $m = @('-mask', "$env:USERPROFILE=<profile>", '-mask', "$env:COMPUTERNAME=<computer>") + @($Masks)
    $s = Native $Tool (@('summary', '-out', (Join-Path $ResDir 'summary.md'), '-title', 'sekimore-vm slice 2: the gw VM image with sekimore-gw on Windows x64 (Issues #62, #78)',
        '-meta', $MetaFile, '-rows', $Rows, '-notes', $NotesFile) + $m)
    Write-Host $s.Out
  }
}
if (Test-Path $Rows) {
  if (@(Get-Content $Rows | Where-Object { $_ -match '^\S+ FAIL' }).Count -gt 0) { $exitCode = 1 }
}
exit $exitCode
