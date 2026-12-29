<#
sekimore-vm spike (Issue #2): two Debian VMs under OpenVMM on Windows, a gw VM and a zone VM,
wired by a cable over vsock. No NIC in either VM during the measured boot; no admin rights.
-Mode onevm (Issue #38): the one-VM zone design: a zone VM with two Incus containers, one cable
each to its gateway container in the gw VM, the folder sync, memory, TRIM, pause, snapshots.

  powershell -ExecutionPolicy Bypass -File .\run.ps1
  powershell -ExecutionPolicy Bypass -File .\run.ps1 -Mode onevm
  powershell -ExecutionPolicy Bypass -File .\run.ps1 -Mode onevm -OpenVmmFork
  powershell -ExecutionPolicy Bypass -File .\run.ps1 -Mode onevm -OpenVmmFork -OpenVmmCommit 22d0ffd75
  powershell -ExecutionPolicy Bypass -File .\run.ps1 -Clean

Writes results\<timestamp>\summary.md next to this script. See README.md.
Windows PowerShell 5.1 or PowerShell 7. ASCII only (5.1 reads a file without a BOM as ANSI).
#>
[CmdletBinding()]
param(
  [ValidateSet('cable', 'onevm')][string]$Mode = 'cable',
  [string]$OpenVmm = $env:OPENVMM,
  [switch]$OpenVmmFork,
  # -OpenVmmFork: the fork commit to use (COMMIT.txt, full or a prefix of 7+); picks that zip among several
  [string]$OpenVmmCommit = '',
  [string]$Work = $env:SPIKE_WORK,
  [string]$Results = $env:SPIKE_RESULTS,
  [string]$Go = $env:GO,
  [string]$Firmware = '',
  [int]$Mtu = 1500,
  [string]$Mem = '2G',
  [int]$Cpus = 2,
  [int]$ProvisionTimeout = 1500,
  [int]$BootTimeout = 300,
  [int]$Dur = 10,
  [int]$Idle = 60,
  [string]$VsockBus = 'pcie:vsock',
  [string[]]$ExtraArgs = @(),
  [string]$ZoneMem = '6G',
  [int]$ZoneCpus = 4,
  [int]$SetupTimeout = 3600,
  [string]$Skip = '',
  [switch]$Reprovision,
  [switch]$KeepVMs,
  [switch]$Clean
)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
# Windows PowerShell 5.1 may offer only TLS 1.0/1.1, which GitHub and go.dev refuse: add 1.2 (keeps 1.3)
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$Here = $PSScriptRoot
if (-not $Work) { $Work = Join-Path $env:LOCALAPPDATA 'sekivm-spike' }
if (-not $Results) { $Results = Join-Path $Here 'results' }
$Mark = Join-Path $Work '.sekimore-vm-spike'
$Run = Join-Path $Work 'run'           # only the vsock sockets: a guest can connect to any <base>_<port> here
$GoVersion = '1.25.14'
$FwVersion = 'v26.0.62'                # mu_msvm, the release OpenVMM's CI uses at the commit read for Issue #2
$ImageUrl = 'https://cloud.debian.org/images/cloud/trixie/latest'
$Vms = @(
  @{ Name = 'gw';   Addr = '10.9.0.1/24'; Ip = '10.9.0.1'; Mac = '02:5e:c0:00:09:01' },
  @{ Name = 'zone'; Addr = '10.9.0.2/24'; Ip = '10.9.0.2'; Mac = '02:5e:c0:00:09:02' }
)
$VmRoot = Join-Path $Work 'vm'
if ($Mode -eq 'onevm') {
  # one cable per wire (a: sandbox, b: trusted), the TAP's MAC per side as spike/vz-wiring's kit.py;
  # the zone VM bootstraps over wire a (10.100.1.2) until zone-setup.sh gives the TAP to sandbox.
  # NicMac: the provisioning NIC's (the gw VM keeps it as its WAN in the measured boot)
  $Vms = @(
    @{ Name = 'gw';   DiskSize = '16G'; NicMac = '02:5e:c0:00:00:01'; Wires = 'a:1024:02:5e:c0:00:01:01,b:1026:02:5e:c0:00:02:01' },
    @{ Name = 'zone'; DiskSize = '48G'; NicMac = '02:5e:c0:00:00:03'; Wires = 'a:1024:02:5e:c0:00:01:02:10.100.1.2/24,b:1026:02:5e:c0:00:02:02' }
  )
  $VmRoot = Join-Path $Work 'vm-onevm'
}
$Utf8 = New-Object System.Text.UTF8Encoding $false

function Note([string]$m) { Write-Host "== $m" }
function Die([string]$m) { throw "run.ps1: $m" }

# --- processes we started, by pid file (guards against pid reuse by the process name) ---------
function PidFile([string]$n) { Join-Path $Work "pid-$n.txt" }
function Save-Pid([string]$n, [int]$id, [string]$pname) { [IO.File]::WriteAllText((PidFile $n), "$id $pname", $Utf8) }
function Get-Ours([string]$n) {
  $f = PidFile $n
  if (-not (Test-Path $f)) { return $null }
  $id, $pn = ([IO.File]::ReadAllText($f)).Trim().Split(' ')
  $p = Get-Process -Id ([int]$id) -ErrorAction SilentlyContinue
  if ($p -and $p.ProcessName -eq $pn) { return $p }
  return $null
}
function Stop-Ours([string]$n, [int]$wait = 0) {
  $p = Get-Ours $n
  if ($p) {
    if ($wait -gt 0) { $null = $p.WaitForExit($wait * 1000) }
    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  }
  Remove-Item -Force -ErrorAction SilentlyContinue (PidFile $n)
}

$Tool = Join-Path $Work 'bin\sekivm-cable.exe'

function Stop-All {
  $ErrorActionPreference = 'Continue'   # 5.1 turns a native command's stderr into a terminating error under Stop
  foreach ($vm in $Vms) {
    $p = Get-Ours "openvmm-$($vm.Name)"
    if ($p -and (Test-Path $Tool)) {
      # a clean poweroff first (the VMs run with --guest-shutdown-action exit)
      & $Tool exec -sock (Join-Path $Run "$($vm.Name).sock") -timeout 5 -- 'systemctl poweroff' 2>$null | Out-Null
    }
  }
  foreach ($vm in $Vms) { Stop-Ours "openvmm-$($vm.Name)" 30; Stop-Ours "launch-$($vm.Name)" 5 }
  foreach ($n in @('relay', 'relay-a', 'relay-b', 'onevm', 'folders', 'openvmm-probe')) { Stop-Ours $n }
}

if ($Clean) {
  if (Test-Path $Work) {
    Stop-All
    if (-not (Test-Path $Mark)) { Die "$Work has no $(Split-Path -Leaf $Mark) file; not deleting it" }
    Remove-Item -Recurse -Force $Work
    Write-Host "removed $Work"
  }
  exit 0
}

# --- results --------------------------------------------------------------------------------
$Ts = Get-Date -Format 'yyyyMMdd-HHmmss'
$R = Join-Path $Results $Ts
New-Item -ItemType Directory -Force -Path $R | Out-Null
$HostRows = Join-Path $R 'host-results.txt'
$MeasureRows = Join-Path $R 'measure-results.txt'
$MetaFile = Join-Path $R 'meta.txt'
$NotesFile = Join-Path $R 'notes.md'
$T0 = Get-Date
foreach ($f in @($HostRows, $MeasureRows, $MetaFile, $NotesFile)) { [IO.File]::WriteAllText($f, '', $Utf8) }
Start-Transcript -Path (Join-Path $R 'run.log') | Out-Null

# Row <step> <PASS|FAIL|INFO> <detail>: a host-side row of the summary
function Row([string]$step, [string]$res, [string]$detail) {
  $d = ($detail -replace '\s+', ' ').Trim()
  [IO.File]::AppendAllText($HostRows, "$step $res $d`n", $Utf8)
  Write-Host ('{0,-5} {1,-28} {2}' -f $res, $step, $d)
}
function Meta([string]$line) { [IO.File]::AppendAllText($MetaFile, "$line`n", $Utf8) }
function Notes([string]$text) { [IO.File]::AppendAllText($NotesFile, "$text`n", $Utf8) }
function Tail([string]$path, [int]$n = 30) {
  if (Test-Path $path) { return ((Get-Content -Tail $n $path) -join "`n") }
  return ''
}

# quote one argument for a Windows command line (CommandLineToArgvW rules)
function Quote-Arg([string]$a) {
  if ($a -ne '' -and $a -notmatch '[\s"]') { return $a }
  $o = '"'; $bs = 0
  foreach ($c in $a.ToCharArray()) {
    if ($c -eq '\') { $bs++; continue }
    if ($c -eq '"') { $o += ('\' * (2 * $bs + 1)) + '"' } else { $o += ('\' * $bs) + $c }
    $bs = 0
  }
  return $o + ('\' * (2 * $bs)) + '"'
}

function Start-Bg([string]$name, [string]$exe, [string[]]$argv, [string]$logBase) {
  $line = ($argv | ForEach-Object { Quote-Arg $_ }) -join ' '
  $empty = Join-Path $Work 'empty-stdin.txt'
  if (-not (Test-Path $empty)) { [IO.File]::WriteAllText($empty, '', $Utf8) }
  $p = Start-Process -FilePath $exe -ArgumentList $line -NoNewWindow -PassThru `
    -RedirectStandardInput $empty -RedirectStandardOutput "$logBase.out" -RedirectStandardError "$logBase.err"
  $null = $p.Handle   # keeps the handle, so ExitCode is readable after the process exits
  Save-Pid $name $p.Id ([IO.Path]::GetFileNameWithoutExtension($exe))
  return $p
}

function Download([string]$url, [string]$out) {
  if (Test-Path $out) { return }
  Note "downloading $url"
  & curl.exe -fL --retry 3 -o "$out.part" $url
  if ($LASTEXITCODE -ne 0) { Remove-Item -Force -ErrorAction SilentlyContinue "$out.part"; Die "download failed: $url" }
  Move-Item -Force "$out.part" $out
}

# --- OpenVMM command lines -----------------------------------------------------------------------
function VmArgs($vm, [string]$phase) {
  $d = Join-Path $VmRoot $vm.Name
  $a = @('--uefi', "firmware=$Firmware,default_boot_always_attempt", '--no-vmbus', '-p', "$Cpus", '-m', $Mem,
    '--pcie-root-complex', 'rc0', '--pcie-root-port', 'rc0:rp0', '--pcie-root-port', 'rc0:vsock')
  if ($phase -eq 'provision') { $a += @('--pcie-root-port', 'rc0:rp1', '--pcie-root-port', 'rc0:net') }
  $a += @('--virtio-blk', "file:$d\disk.raw,pcie_port=rp0")
  if ($phase -eq 'provision') {
    $nic = 'pcie_port=net:consomme'
    if ($vm.NicMac) { $nic = "mac=$($vm.NicMac -replace ':', '-'):$nic" }
    $a += @('--virtio-blk', "file:$d\seed.iso,ro,pcie_port=rp1", '--virtio-net', $nic)
  }
  $a += @('--virtio-vsock-path', (Join-Path $Run "$($vm.Name).sock"), '--virtio-vsock-bus', $VsockBus,
    '--com1', "file=$d\com1-$phase.log", '--guest-shutdown-action', 'exit', '--guest-reset-action', 'exit')
  return $a + $ExtraArgs
}
# Start-Vm: openvmm.exe under "sekivm-cable launch", which holds its stdin open: OpenVMM's REPL
# reads stdin and quits the VM at EOF. Returns the launcher's process (its exit code is openvmm's).
function Start-Vm($vm, [string]$phase) {
  $d = Join-Path $VmRoot $vm.Name
  $argv = VmArgs $vm $phase
  Notes "openvmm ($($vm.Name), $phase):"
  Notes '```'
  Notes ("openvmm.exe " + (($argv | ForEach-Object { Quote-Arg $_ }) -join ' '))
  Notes '```'
  $pidf = Join-Path $d "openvmm-$phase.pid"
  Remove-Item -Force -ErrorAction SilentlyContinue $pidf
  $w = @('launch', '-pidfile', $pidf, '-stdout', (Join-Path $d "openvmm-$phase.out"), '-stderr', (Join-Path $d "openvmm-$phase.err"), '--', $OpenVmm) + $argv
  $p = Start-Bg "launch-$($vm.Name)" $Tool $w (Join-Path $d "launch-$phase")
  for ($i = 0; $i -lt 50 -and -not (Test-Path $pidf); $i++) { Start-Sleep -Milliseconds 100 }
  if (Test-Path $pidf) { Save-Pid "openvmm-$($vm.Name)" ([int]([IO.File]::ReadAllText($pidf).Trim())) ([IO.Path]::GetFileNameWithoutExtension($OpenVmm)) }
  return $p
}
# Get-VmPids: openvmm.exe and its children (it runs the VM in a worker process), for the CPU rows
function Get-VmPids($vm) {
  $p = Get-Ours "openvmm-$($vm.Name)"
  if (-not $p) { return @() }
  $kids = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id)" | ForEach-Object { [int]$_.ProcessId })
  return @($p.Id) + $kids
}
# Wait-Started: the VM's process is still up after a few seconds (OpenVMM accepted the arguments and
# created the partition without admin), else FAIL with its stderr
function Wait-Started($vm, $p, [string]$phase) {
  Start-Sleep -Seconds 5
  $d = Join-Path $VmRoot $vm.Name
  if ($p.HasExited) {
    Row "$($vm.Name).$phase.start" 'FAIL' "openvmm exited with $($p.ExitCode): $(Tail "$d\openvmm-$phase.err" 5) $(Tail "$d\launch-$phase.err" 3)"
    return $false
  }
  Row "$($vm.Name).$phase.start" 'PASS' "openvmm running (pids $((Get-VmPids $vm) -join ' ')) as this non-elevated user"
  return $true
}
function Save-Logs($vm, [string]$phase) {
  $d = Join-Path $VmRoot $vm.Name
  foreach ($f in @("com1-$phase.log", "openvmm-$phase.out", "openvmm-$phase.err", "launch-$phase.err")) {
    if (Test-Path "$d\$f") { Copy-Item -Force "$d\$f" (Join-Path $R "$($vm.Name)-$f") }
  }
}
function Exec-Guest($vm, [string]$cmd, [int]$timeout = 20) {
  $ErrorActionPreference = 'Continue'
  $o = & $Tool exec -sock (Join-Path $Run "$($vm.Name).sock") -timeout $timeout -- $cmd 2>&1 | Out-String
  return @{ Code = $LASTEXITCODE; Out = $o.Trim() }
}

# Get-SacState: Smart App Control from its registry value (HKLM\SYSTEM\CurrentControlSet\Control\CI\Policy,
# VerifiedAndReputablePolicyState): 0 off, 1 on (blocks unsigned programs), 2 evaluation (does not block yet)
function Get-SacState($value) {
  if ($null -eq $value) { return 'unknown' }
  $v = -1
  if (-not [int]::TryParse("$value", [ref]$v)) { return 'unknown' }
  if ($v -eq 0) { return 'off' }
  if ($v -eq 1) { return 'on' }
  if ($v -eq 2) { return 'evaluation' }
  return 'unknown'
}

# Get-Bundle: seed -bundle arguments: spike/vz-wiring's guest scripts that onevm runs in the VMs
# (dest is the path under /opt/spike in the guest)
function Get-Bundle {
  $vz = Join-Path (Split-Path -Parent $Here) 'vz-wiring\guest'
  $wiring = Join-Path (Split-Path -Parent $Here) 'wiring\wiring-test.sh'
  $keys = Join-Path $Work 'authorized_keys'
  # zone-setup.sh puts this file in the containers' authorized_keys; this kit has no Remote-SSH
  [IO.File]::WriteAllText($keys, "# no key: the Windows kit does not ssh into the containers`n", $Utf8)
  $pairs = @("common.sh=$vz\common.sh", "gw-setup.sh=$vz\gw-setup.sh", "wiring-test.sh=$wiring",
    "sync/sync.py=$vz\sync\sync.py", "onevm/authorized_keys=$keys")
  foreach ($f in @(Get-ChildItem -Path (Join-Path $vz 'onevm') -Filter '*.sh' -File)) { $pairs += "onevm/$($f.Name)=$($f.FullName)" }
  $out = @()
  foreach ($x in $pairs) { $out += '-bundle', $x }
  return $out
}

# Find-OpenVmm: -OpenVmm (or OPENVMM) if given, else openvmm.exe on PATH, next to run.ps1, in the
# work dir, or in Downloads: an unpacked one, or the upstream CI artifact's zip
# (x64-windows-openvmm*.zip / aarch64-windows-openvmm*.zip), unpacked into the work dir.
# $fork (-OpenVmmFork): only the sekimore/openvmm fork's zip in Downloads
# (x64-windows-openvmm-sekimore*.zip / aarch64-...), never PATH or an unpacked folder. Without it,
# an openvmm.exe on PATH is taken as is (a fork build too), but never a fork zip or folder.
# the oldest fork commit with every patch the -OpenVmmFork rows need (vsock save/restore and its
# write-error fix, balloon, raw discard); a fork build must be this commit or a descendant
$ForkRequired = '22d0ffd75a14adfd1141e7116cdb3273d0a41d6e'
# the sha256 of openvmm.exe measured per fork commit and CPU (from a real run of that artifact):
# COMMIT.txt is only a claim of the zip; a matching hash binds the exe to the commit. An empty
# hash: no run measured it yet, the commit stays what COMMIT.txt claims (INFO)
$ForkPins = @(
  @{ Commit = '22d0ffd75a14adfd1141e7116cdb3273d0a41d6e'; Arch = 'amd64'; Sha256 = 'cfb9e4018fd4b84621a251f84d616cea58f070c7309807553e0c76178fbdfc30' },
  @{ Commit = '0f89d90ec3630bea1b9c37b360d5ab3948a16948'; Arch = 'arm64'; Sha256 = '' }
)

# Test-CommitText: a git commit id, 7 to 40 lowercase hex digits (COMMIT.txt goes into a URL)
function Test-CommitText([string]$c) { return $c -cmatch '\A[0-9a-f]{7,40}\z' }

# Get-ForkPin: the pinned entry for this commit (full or a prefix) and CPU, else $null
function Get-ForkPin([string]$commit, [string]$cpuArch) {
  foreach ($p in $ForkPins) { if ($p.Arch -eq $cpuArch -and (Commit-Matches $p.Commit $commit)) { return $p } }
  return $null
}

# Zip-Commit: the fork commit in a zip's COMMIT.txt, read without unpacking ('' when none)
function Zip-Commit([string]$path) {
  try {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $z = [IO.Compression.ZipFile]::OpenRead($path)
    try {
      $e = $z.Entries | Where-Object { $_.Name -eq 'COMMIT.txt' } | Select-Object -First 1
      if (-not $e) { return '' }
      $sr = New-Object IO.StreamReader($e.Open())
      try { return $sr.ReadToEnd().Trim() } finally { $sr.Dispose() }
    } finally { $z.Dispose() }
  } catch { return '' }
}

# Commit-Matches: $commit is $want, given in full or as a prefix of 7 or more hex digits
function Commit-Matches([string]$commit, [string]$want) {
  if (-not $commit -or $want.Length -lt 7) { return $false }
  return $commit.ToLower().StartsWith($want.ToLower())
}

# Get-HostArch: amd64 or arm64. Win32_Processor first: an x64 PowerShell emulated on arm64 sees
# PROCESSOR_ARCHITECTURE=AMD64, and .NET Framework's OSArchitecture may say X64 there too
function Get-HostArch($cpu) {
  if ($cpu -and [int]$cpu.Architecture -eq 12) { return 'arm64' }
  if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64' -or $env:PROCESSOR_ARCHITEW6432 -eq 'ARM64') { return 'arm64' }
  try { if ([string][Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq 'Arm64') { return 'arm64' } } catch { }
  return 'amd64'
}
# Get-PeArch: the CPU an .exe is built for, from its PE header's Machine field
function Get-PeArch([string]$path) {
  $b = New-Object byte[] 4096
  $f = [IO.File]::OpenRead($path)
  try { $n = $f.Read($b, 0, $b.Length) } finally { $f.Dispose() }
  if ($n -lt $b.Length) { $b = $b[0..($n - 1)] }
  if ($b.Length -lt 64 -or $b[0] -ne 0x4D -or $b[1] -ne 0x5A) { return 'not an exe' }
  $pe = [BitConverter]::ToInt32($b, 0x3C)
  if ($pe -lt 0 -or $pe + 6 -gt $b.Length -or [BitConverter]::ToUInt32($b, $pe) -ne 0x4550) { return 'not an exe' }
  $m = [BitConverter]::ToUInt16($b, $pe + 4)
  switch ($m) { 0x8664 { return 'amd64' } 0xAA64 { return 'arm64' } 0x014C { return '386' } default { return ('machine 0x{0:x4}' -f $m) } }
}

# where Find-OpenVmm took openvmm.exe from, for the openvmm.source row
$script:OvSource = ''

function Find-OpenVmm([string]$given, [string]$cpuArch, [bool]$fork = $false, [string]$want = '') {
  if ($given) {
    if (-not (Test-Path -PathType Leaf $given)) { Die "no file $given (-OpenVmm)" }
    $script:OvSource = "-OpenVmm $given"
    return (Resolve-Path $given).Path
  }
  if (-not $fork) {
    $onPath = Get-Command openvmm.exe -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($onPath) { $script:OvSource = "PATH $($onPath.Source)"; return $onPath.Source }
  }
  $prefix = @{ amd64 = 'x64'; arm64 = 'aarch64' }[$cpuArch]
  # the Downloads folder may be moved (OneDrive): the shell's own entry, else the profile's
  $dl = Join-Path $env:USERPROFILE 'Downloads'
  try {
    $sf = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders' -ErrorAction Stop
    $v = $sf.'{374DE290-123F-4565-9164-39C4925E467B}'
    if ($v) { $v = [Environment]::ExpandEnvironmentVariables($v); if (Test-Path $v) { $dl = $v } }
  } catch { }
  $unpacked = Join-Path $Work 'openvmm'
  $zips = @(Get-ChildItem -Path $dl -Filter "$prefix-windows-openvmm*.zip" -File -ErrorAction SilentlyContinue |
    Where-Object { ($_.Name -like '*-openvmm-sekimore*') -eq $fork } |
    Sort-Object LastWriteTime -Descending)
  # several downloads of the fork's artifact: the one with the wanted commit, else the newest
  $zip = $zips | Select-Object -First 1
  $listed = @()
  if ($fork) {
    foreach ($z in $zips) {
      $c = Zip-Commit $z.FullName
      $z | Add-Member -Force NoteProperty Commit $c
      $listed += "$($z.Name) ($(if ($c) { $c.Substring(0, [Math]::Min(9, $c.Length)) } else { 'no COMMIT.txt' }), $($z.LastWriteTime.ToString('yyyy-MM-dd HH:mm')))"
    }
    if ($want) {
      $zip = $zips | Where-Object { Commit-Matches $_.Commit $want } | Select-Object -First 1
      if (-not $zip) { Die "no $prefix-windows-openvmm-sekimore*.zip in $dl has COMMIT.txt $want (-OpenVmmCommit); found: $(if ($listed) { $listed -join '; ' } else { 'none' })" }
    }
  }
  if ($zip) {
    # unpacked into a fresh folder, renamed into place whole; redone when the zip changes or is
    # newer than what was unpacked
    $dst = Join-Path $unpacked ([IO.Path]::GetFileNameWithoutExtension($zip.Name))
    $stamp = "$($zip.Length) $($zip.LastWriteTimeUtc.Ticks)"
    $stampFile = Join-Path $dst '.from-zip'
    $fresh = Test-Path -PathType Leaf $stampFile
    if ($fresh) {
      $fresh = (([IO.File]::ReadAllText($stampFile)).Trim() -eq $stamp) -and
        ([IO.File]::GetLastWriteTimeUtc($stampFile) -ge $zip.LastWriteTimeUtc)
    }
    if (-not $fresh) {
      Note "unpacking $($zip.FullName)"
      $tmp = "$dst.part"
      Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmp, $dst
      Expand-Archive -Path $zip.FullName -DestinationPath $tmp -Force
      [IO.File]::WriteAllText((Join-Path $tmp '.from-zip'), $stamp, $Utf8)
      Move-Item $tmp $dst
    }
    # the zip just chosen wins over any other openvmm.exe lying around
    $hit = Get-ChildItem -Path $dst -Recurse -Depth 3 -Filter 'openvmm.exe' -File -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($hit) {
      $script:OvSource = "zip $($zip.FullName) ($($zip.LastWriteTime.ToString('yyyy-MM-dd HH:mm'))), unpacked to $dst"
      if ($listed.Count -gt 1) { $script:OvSource += "; candidates: $($listed -join '; ')" }
      return $hit.FullName
    }
  }
  # -OpenVmmFork takes only a fork zip in Downloads: an unpacked folder may be an older build
  if ($fork) { Die "no $prefix-windows-openvmm-sekimore*.zip in $dl`: download the artifact $prefix-windows-openvmm-sekimore (sekimore/openvmm, README) into $dl, or give -OpenVmm" }
  foreach ($dir in @($Here, $unpacked, $dl)) {
    if (-not (Test-Path $dir)) { continue }
    $hit = Get-ChildItem -Path $dir -Recurse -Depth 3 -Filter 'openvmm.exe' -File -ErrorAction SilentlyContinue |
      Where-Object { $_.FullName -notlike '*-openvmm-sekimore*' } |
      Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($hit) { $script:OvSource = "found $($hit.FullName) ($($hit.LastWriteTime.ToString('yyyy-MM-dd HH:mm'))), no zip"; return $hit.FullName }
  }
  Die "no openvmm.exe: download the upstream CI artifact $prefix-windows-openvmm into $dl (README), or give -OpenVmm"
}

$exitCode = 0
try {
  New-Item -ItemType Directory -Force -Path $Work, $Run, (Join-Path $Work 'bin'), (Join-Path $Work 'dl') | Out-Null
  if (-not (Test-Path $Mark)) { [IO.File]::WriteAllText($Mark, "sekimore-vm spike work dir; .\run.ps1 -Clean deletes it`n", $Utf8) }
  Stop-All   # leftovers of an earlier run

  # --- preflight: who we are, what the machine is -------------------------------------------
  $id = [Security.Principal.WindowsIdentity]::GetCurrent()
  $elevated = (New-Object Security.Principal.WindowsPrincipal $id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
  # by SID: whoami's column names and texts are localized
  $sids = @(& whoami.exe /groups /fo csv /nh | ConvertFrom-Csv -Header Name, Type, SID, Attributes | ForEach-Object { $_.SID })
  $il = $sids | Where-Object { $_ -like 'S-1-16-*' } | Select-Object -First 1
  $levels = @{ 'S-1-16-4096' = 'low'; 'S-1-16-8192' = 'medium'; 'S-1-16-8448' = 'medium plus'; 'S-1-16-12288' = 'high'; 'S-1-16-16384' = 'system' }
  $label = "integrity level $il"
  if ($il -and $levels.ContainsKey($il)) { $label = "integrity level $($levels[$il])" }
  $acct = 'a standard account (not in Administrators)'
  if (@($id.Groups | Where-Object { $_.Value -eq 'S-1-5-32-544' }).Count -gt 0) { $acct = 'an Administrators member, enabled' }
  elseif ($sids -contains 'S-1-5-32-544') { $acct = 'an Administrators member, filtered by UAC' }
  if ($il -in @('S-1-16-12288', 'S-1-16-16384')) { $elevated = $true }
  if ($elevated) {
    Row 'admin.elevated' 'FAIL' "this PowerShell is elevated ($label); run it from a normal, non-elevated window"
    Die 'elevated: the spike must show that no admin rights are needed'
  }
  Row 'admin.elevated' 'PASS' "not elevated: $label; the account is $acct; every process below is started from this one"
  # Smart App Control blocks unsigned programs: this kit builds sekivm-cable.exe here, unsigned
  $sacValue = $null
  try { $sacValue = (Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -Name 'VerifiedAndReputablePolicyState' -ErrorAction Stop).VerifiedAndReputablePolicyState } catch { $sacValue = $null }
  $sac = Get-SacState $sacValue
  if ($sac -eq 'on') {
    Row 'host.smart-app-control' 'FAIL' 'on: it blocks the unsigned sekivm-cable.exe this kit builds'
    Die 'Smart App Control is on and blocks unsigned programs such as sekivm-cable.exe; run this kit on a machine where it is off (see README)'
  }
  Row 'host.smart-app-control' 'INFO' $sac

  $os = Get-CimInstance Win32_OperatingSystem
  $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
  $cs = Get-CimInstance Win32_ComputerSystem
  $arch = Get-HostArch $cpu
  $ovPrefix = @{ amd64 = 'x64'; arm64 = 'aarch64' }[$arch]
  Meta "run: $Ts"
  Meta "host: $($os.Caption) $($os.Version) (build $($os.BuildNumber)), $arch, $($cpu.Name.Trim()), $($cpu.NumberOfLogicalProcessors) logical CPUs, $([math]::Round($cs.TotalPhysicalMemory / 1GB)) GiB"
  Meta "VMs: $Cpus vCPU, $Mem each; cable MTU $Mtu"
  Row 'host.hypervisor' 'INFO' "HypervisorPresent=$($cs.HypervisorPresent)"
  foreach ($feat in @('VirtualMachinePlatform', 'HypervisorPlatform', 'Microsoft-Hyper-V-All')) {
    try {
      $f = Get-CimInstance Win32_OptionalFeature -Filter "Name='$feat'"
      $st = 'not present'
      if ($f) { $st = @{ 1 = 'enabled'; 2 = 'disabled'; 3 = 'absent'; 4 = 'unknown' }[[int]$f.InstallState] }
      Row "host.feature.$feat" 'INFO' $st
    } catch { Row "host.feature.$feat" 'INFO' "not readable without admin: $($_.Exception.Message)" }
  }

  $ovGiven = [bool]$OpenVmm
  $OpenVmm = Find-OpenVmm $OpenVmm $arch ([bool]$OpenVmmFork) $OpenVmmCommit
  Note "openvmm: $OpenVmm"
  Row 'openvmm.source' 'INFO' $script:OvSource
  # an openvmm.exe for the other CPU would run emulated (arm64) or not at all, without WHP
  $ovArch = Get-PeArch $OpenVmm
  if ($ovArch -ne $arch) {
    Row 'openvmm.arch' 'FAIL' "openvmm.exe is $ovArch, this host is $arch ($script:OvSource)"
    Die "$OpenVmm is built for $ovArch; this host needs $ovPrefix-windows-openvmm (README)"
  }
  $ErrorActionPreference = 'Continue'
  $ovVer = (& $OpenVmm --version 2>&1 | Out-String).Trim()
  $ovHelp = (& $OpenVmm --help 2>&1 | Out-String)
  $ErrorActionPreference = 'Stop'
  $ovHash = (Get-FileHash -Algorithm SHA256 $OpenVmm).Hash.ToLower()
  # the fork's artifact carries COMMIT.txt (the fork commit it was built from) next to openvmm.exe
  $ovCommit = ''
  $commitFile = Join-Path (Split-Path -Parent $OpenVmm) 'COMMIT.txt'
  $ovSha = ''
  if (Test-Path -PathType Leaf $commitFile) {
    $ovSha = ([IO.File]::ReadAllText($commitFile)).Trim()
    if (Test-CommitText $ovSha) { $ovCommit = "; sekimore/openvmm fork commit $ovSha (COMMIT.txt)" }
    else { $ovCommit = '; COMMIT.txt is not a commit id' }
  }
  Row 'openvmm.version' 'INFO' "$ovVer$ovCommit; sha256 $ovHash"
  Meta "openvmm: $ovVer$ovCommit (sha256 $ovHash)"
  # -OpenVmmFork: the fork's rows judge (snapshot with vsock, raw-disk TRIM); the balloon only when
  # this openvmm.exe lists the flag (upstream's rejects unknown flags and the zone VM would not start)
  $ovBalloon = $false
  if ($OpenVmmFork) {
    $ovBalloon = $ovHelp -match '--virtio-balloon'
    # checked before the long run: a wrong build would only show as FAILs 15 minutes later
    if ($ovBalloon) { Row 'openvmm.fork.balloon' 'PASS' 'openvmm.exe --help lists --virtio-balloon: the zone VM gets the balloon' }
    else {
      Row 'openvmm.fork.balloon' 'FAIL' "openvmm.exe --help does not list --virtio-balloon: not a fork build with the patches ($script:OvSource)"
      Die "-OpenVmmFork: $OpenVmm has no --virtio-balloon; download the latest $ovPrefix-windows-openvmm-sekimore (README) or give -OpenVmmCommit"
    }
    $short = $ForkRequired.Substring(0, 9)
    if (-not $ovSha) {
      if ($ovGiven -and -not $OpenVmmCommit) {
        # -OpenVmm <path> with -OpenVmmFork: a local build may have no COMMIT.txt
        Row 'openvmm.fork.commit' 'INFO' "no COMMIT.txt next to $OpenVmm (-OpenVmm): the fork commit is unknown, not checked against $short"
      } else {
        Row 'openvmm.fork.commit' 'FAIL' "no COMMIT.txt next to $OpenVmm`: not the artifact $ovPrefix-windows-openvmm-sekimore as downloaded"
        Die '-OpenVmmFork: no COMMIT.txt next to openvmm.exe'
      }
    } elseif (-not (Test-CommitText $ovSha)) {
      Row 'openvmm.fork.commit' 'FAIL' "COMMIT.txt next to $OpenVmm is not a commit id (7 to 40 lowercase hex digits)"
      Die '-OpenVmmFork: COMMIT.txt is not a commit id'
    } elseif ($OpenVmmCommit -and -not (Commit-Matches $ovSha $OpenVmmCommit)) {
      Row 'openvmm.fork.commit' 'FAIL' "fork commit $ovSha is not $OpenVmmCommit (-OpenVmmCommit)"
      Die "-OpenVmmFork: fork commit $ovSha is not $OpenVmmCommit"
    } else {
      # the build must contain every patch: $ForkRequired or a descendant (GitHub's compare API; the
      # fork is public, no token needed)
      $cmp = ''
      try {
        $resp = Invoke-RestMethod -UseBasicParsing -TimeoutSec 20 -Headers @{ 'User-Agent' = 'sekimore-vm-spike' } `
          -Uri "https://api.github.com/repos/sekimore/openvmm/compare/$ForkRequired...$ovSha"
        $cmp = [string]$resp.status
      } catch { $cmp = "unknown ($($_.Exception.Message))" }
      if ($cmp -in @('behind', 'diverged')) {
        Row 'openvmm.fork.commit' 'FAIL' "fork commit $ovSha is $cmp $short`: it lacks patches ($script:OvSource)"
        Die "-OpenVmmFork: fork commit $ovSha lacks patches ($cmp $ForkRequired); download the latest $ovPrefix-windows-openvmm-sekimore"
      }
      # COMMIT.txt is only what the zip claims: PASS needs the exe's sha256 pinned for that commit
      $pin = Get-ForkPin $ovSha $arch
      $claim = 'the commit is only what COMMIT.txt claims'
      $bound = $false
      if (-not $pin) { $bind = "no sha256 pinned for this commit on $arch`: $claim" }
      elseif (-not $pin.Sha256) { $bind = "no sha256 measured yet for this commit on $arch`: $claim" }
      elseif ($pin.Sha256 -ne $ovHash) { $bind = "sha256 is not the one pinned for this commit ($($pin.Sha256)): $claim" }
      else { $bind = 'sha256 matches the one pinned for this commit'; $bound = $true }
      if ($cmp -in @('identical', 'ahead') -and $bound) {
        Row 'openvmm.fork.commit' 'PASS' "fork commit $ovSha contains the patches ($cmp of $short); openvmm.exe $bind"
      } elseif ($cmp -in @('identical', 'ahead')) {
        Row 'openvmm.fork.commit' 'INFO' "fork commit $ovSha contains the patches ($cmp of $short); openvmm.exe $bind"
      } else {
        Row 'openvmm.fork.commit' 'INFO' "fork commit $ovSha; could not check that it contains $short`: $cmp; openvmm.exe $bind"
      }
    }
  }

  # --- the tool: Go builds sekivm-cable for this host and for the guests --------------------
  if (-not $Go) {
    $c = Get-Command go.exe -ErrorAction SilentlyContinue
    if ($c) { $Go = $c.Source }
  }
  if (-not $Go) {
    $Go = Join-Path $Work "go$GoVersion\go\bin\go.exe"
    if (-not (Test-Path $Go)) {
      $zipName = "go$GoVersion.windows-$arch.zip"
      $zip = Join-Path $Work "dl\$zipName"
      Download "https://go.dev/dl/$zipName" $zip
      # the sha256 from go.dev's own list (not pinned in this kit: see README)
      $list = Invoke-RestMethod 'https://go.dev/dl/?mode=json&include=all'
      $want = ($list | ForEach-Object { $_.files } | Where-Object { $_.filename -eq $zipName } | Select-Object -First 1).sha256
      $got = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
      if (-not $want -or $got -ne $want) { Remove-Item -Force $zip; Die "Go zip sha256 $got does not match go.dev's $want" }
      $dst = Join-Path $Work "go$GoVersion"
      New-Item -ItemType Directory -Force -Path $dst | Out-Null
      & tar.exe -xf $zip -C $dst
      if ($LASTEXITCODE -ne 0) { Expand-Archive -Force $zip $dst }
    }
  }
  $goVer = (& $Go version | Out-String).Trim()
  Note "building sekivm-cable with $goVer"
  $guestArch = $arch
  $GuestBin = Join-Path $Work "bin\sekivm-cable-linux-$guestArch"
  Push-Location $Here
  try {
    $env:CGO_ENABLED = '0'
    $env:GOOS = 'windows'; $env:GOARCH = $arch
    & $Go build -trimpath -o $Tool .
    if ($LASTEXITCODE -ne 0) { Die 'go build (windows) failed' }
    $env:GOOS = 'linux'; $env:GOARCH = $guestArch
    & $Go build -trimpath -ldflags=-s -o $GuestBin .
    if ($LASTEXITCODE -ne 0) { Die 'go build (linux) failed' }
  } finally {
    Remove-Item Env:GOOS, Env:GOARCH, Env:CGO_ENABLED -ErrorAction SilentlyContinue
    Pop-Location
  }
  Row 'tool.build' 'INFO' "$goVer; sekivm-cable for windows/$arch and linux/$guestArch"

  # --- UEFI firmware (mu_msvm) -------------------------------------------------------------------
  if (-not $Firmware) { $Firmware = $env:OPENVMM_UEFI_FIRMWARE }
  if (-not $Firmware) {
    $fwArch = @{ amd64 = 'X64'; arm64 = 'AARCH64' }[$arch]
    $Firmware = Join-Path $Work "fw\MSVM-$fwArch.fd"
    if (-not (Test-Path $Firmware)) {
      $tgz = Join-Path $Work "dl\mu_msvm-$FwVersion-$fwArch.tar.gz"
      Download "https://github.com/microsoft/mu_msvm/releases/download/$FwVersion/firmware-RELEASE-$fwArch-CLANGPDB.tar.gz" $tgz
      $x = Join-Path $Work "fw\x-$fwArch"
      New-Item -ItemType Directory -Force -Path $x | Out-Null
      & tar.exe -xzf $tgz -C $x
      if ($LASTEXITCODE -ne 0) { Die "could not unpack $tgz" }
      $fd = Get-ChildItem -Recurse -Path $x -Filter 'MSVM.fd' | Select-Object -First 1
      if (-not $fd) { Die "no MSVM.fd in $tgz" }
      Copy-Item $fd.FullName $Firmware
    }
  }
  $Firmware = (Resolve-Path $Firmware).Path
  Row 'firmware' 'INFO' "$(Split-Path -Leaf $Firmware), sha256 $((Get-FileHash -Algorithm SHA256 $Firmware).Hash.ToLower())"

  # --- Debian 13 genericcloud image ----------------------------------------------------------------
  $imgDir = Join-Path $Work 'image'
  New-Item -ItemType Directory -Force -Path $imgDir | Out-Null
  $base = Join-Path $imgDir "debian-13-genericcloud-$arch.raw"
  if (-not (Test-Path $base)) {
    $sums = Join-Path $imgDir 'SHA512SUMS'
    Remove-Item -Force -ErrorAction SilentlyContinue $sums
    Download "$ImageUrl/SHA512SUMS" $sums
    $sumOf = { param($n) (Get-Content $sums | Where-Object { $_ -match "\s$([regex]::Escape($n))$" } | Select-Object -First 1) -replace '\s.*$', '' }
    # the .tar.xz is 1/6 of the .raw; Windows' tar.exe may lack xz support, then the .raw
    $txz = "debian-13-genericcloud-$arch.tar.xz"
    $raw = "debian-13-genericcloud-$arch.raw"
    $got = $false
    try {
      $f = Join-Path $Work "dl\$txz"
      Download "$ImageUrl/$txz" $f
      if ((Get-FileHash -Algorithm SHA512 $f).Hash.ToLower() -ne (& $sumOf $txz)) { Remove-Item -Force $f; Die "sha512 mismatch: $txz" }
      $ErrorActionPreference = 'Continue'
      & tar.exe -xf $f -C $imgDir 2>&1 | Out-Null
      $ErrorActionPreference = 'Stop'
      if ($LASTEXITCODE -eq 0 -and (Test-Path (Join-Path $imgDir 'disk.raw'))) {
        Move-Item -Force (Join-Path $imgDir 'disk.raw') $base; $got = $true
        Row 'image' 'INFO' "$txz (sha512 checked), unpacked with tar.exe"
      }
    } catch { Write-Host "(${txz}: $($_.Exception.Message); trying the .raw)" }
    if (-not $got) {
      $f = Join-Path $Work "dl\$raw"
      Download "$ImageUrl/$raw" $f
      if ((Get-FileHash -Algorithm SHA512 $f).Hash.ToLower() -ne (& $sumOf $raw)) { Remove-Item -Force $f; Die "sha512 mismatch: $raw" }
      Move-Item -Force $f $base
      Row 'image' 'INFO' "$raw (sha512 checked; tar.exe could not unpack the .tar.xz)"
    }
  } else { Row 'image' 'INFO' "reused $(Split-Path -Leaf $base)" }
  Meta "VM image: Debian 13 genericcloud $arch ($ImageUrl)"

  # --- provisioning boot (consomme NIC + seed): install the cable's guest side, iperf3 -------
  $todo = @()
  foreach ($vm in $Vms) {
    $d = Join-Path $VmRoot $vm.Name
    New-Item -ItemType Directory -Force -Path $d | Out-Null
    # onevm: gw-setup.sh and zone-setup.sh set up once per disk (setup.ran), so those disks are redone
    if ($Reprovision -or -not (Test-Path "$d\provisioned.ok") -or -not (Test-Path "$d\disk.raw") -or (Test-Path "$d\setup.ran")) {
      Remove-Item -Force -ErrorAction SilentlyContinue "$d\provisioned.ok", "$d\setup.ran"
      Note "copying the image for $($vm.Name)"
      if ($Mode -eq 'onevm') {
        # a sparse file: zeros take no space, the VM sees DiskSize (cloud-init grows the root at first boot)
        & $Tool sparsecopy -size $vm.DiskSize $base "$d\disk.raw"
        if ($LASTEXITCODE -ne 0) { Die "sparse copy for $($vm.Name) failed" }
        $seedArgs = @('-wires', $vm.Wires) + (Get-Bundle)
      } else {
        Copy-Item -Force $base "$d\disk.raw"
        $seedArgs = @('-addr', $vm.Addr, '-mac', $vm.Mac)
      }
      & $Tool seed -out "$d\seed.iso" -vm $vm.Name -mtu $Mtu -bin $GuestBin @seedArgs
      if ($LASTEXITCODE -ne 0) { Die "seed for $($vm.Name) failed" }
      $todo += $vm
    } else { Row "$($vm.Name).provision" 'INFO' "reused the provisioned disk ($d\disk.raw); -Reprovision to redo" }
  }
  if ($todo.Count -gt 0) {
    Note "provisioning boot: $(($todo | ForEach-Object { $_.Name }) -join ', ') (consomme NIC, up to ${ProvisionTimeout}s)"
    $procs = @{}
    foreach ($vm in $todo) { $procs[$vm.Name] = Start-Vm $vm 'provision' }
    $alive = @($todo | Where-Object { Wait-Started $_ $procs[$_.Name] 'provision' })
    $t = Get-Date
    $pending = @($alive)
    while ($pending.Count -gt 0 -and ((Get-Date) - $t).TotalSeconds -lt $ProvisionTimeout) {
      Start-Sleep -Seconds 10
      foreach ($vm in @($pending)) {
        if ($procs[$vm.Name].HasExited) {
          Row "$($vm.Name).provision" 'FAIL' "openvmm exited ($($procs[$vm.Name].ExitCode)) during provisioning; serial: $(Tail "$VmRoot\$($vm.Name)\com1-provision.log" 3)"
          $pending = @($pending | Where-Object { $_.Name -ne $vm.Name }); continue
        }
        $gr = Exec-Guest $vm 'cat /var/lib/sekivm/provisioned 2>/dev/null' 10
        if ($gr.Code -eq 0 -and $gr.Out -match '^(ok|FAIL)') {
          $secs = [int]((Get-Date) - $t).TotalSeconds
          if ($gr.Out -match '^ok') {
            Row "$($vm.Name).provision" 'PASS' "${secs}s: vsock control channel up, $($gr.Out)"
            [IO.File]::WriteAllText("$VmRoot\$($vm.Name)\provisioned.ok", $gr.Out, $Utf8)
          } else { Row "$($vm.Name).provision" 'FAIL' "${secs}s: $($gr.Out)" }
          $null = Exec-Guest $vm 'systemctl poweroff' 10
          $pending = @($pending | Where-Object { $_.Name -ne $vm.Name })
        }
      }
    }
    foreach ($vm in $pending) {
      $gr = Exec-Guest $vm 'true' 5
      $ctl = 'no vsock control channel'
      if ($gr.Code -eq 0) { $ctl = 'control channel up' }
      Row "$($vm.Name).provision" 'FAIL' "not done in ${ProvisionTimeout}s ($ctl); serial: $(Tail "$VmRoot\$($vm.Name)\com1-provision.log" 3)"
    }
    foreach ($vm in $todo) {
      $p = $procs[$vm.Name]
      # the launcher exits with openvmm; if openvmm is still up, kill openvmm itself (the launcher follows)
      $exited = $p.WaitForExit(90000)
      Stop-Ours "openvmm-$($vm.Name)"
      Stop-Ours "launch-$($vm.Name)" 10
      Row "$($vm.Name).provision.exit" 'INFO' "openvmm exit code after poweroff: $(if ($exited) { $p.ExitCode } else { 'none, killed after 90s' })"
      Save-Logs $vm 'provision'
    }
  }
  $ready = @($Vms | Where-Object { Test-Path (Join-Path $VmRoot "$($_.Name)\provisioned.ok") })
  if ($ready.Count -lt 2) { Die 'provisioning failed; see the rows above and the *-com1-provision.log files' }

  if ($Mode -eq 'onevm') {
  # --- onevm: sekivm-cable onevm runs the measured boot and the probes (see onevm.go) -------------
  # what the containers must not reach: this host on its LAN address (and its SMB port), the LAN gateway
  $masks = @()
  $hostList = @()
  $cfg = Get-NetIPConfiguration | Where-Object { $_.IPv4DefaultGateway -and $_.NetAdapter.Status -eq 'Up' } | Select-Object -First 1
  if ($cfg) {
    $hostIp = ($cfg.IPv4Address | Select-Object -First 1).IPAddress
    $gwIp = ($cfg.IPv4DefaultGateway | Select-Object -First 1).NextHop
    $hostList += $hostIp, $gwIp
    $masks += "-mask", "$hostIp=<host-lan>", "-mask", "$gwIp=<lan-gateway>"
  }
  Note "onevm: gw VM + zone VM (Incus, two cables), then the probes; up to $([int]($SetupTimeout / 60)) min for the setup"
  # Windows PowerShell 5.1 drops an empty argument to a native command: add only what has a value
  $ov = @('onevm', '-openvmm', $OpenVmm, '-firmware', $Firmware, '-work', $Work, '-vm-root', $VmRoot, '-results', $R,
    '-out', $MeasureRows, '-notes', $NotesFile, '-gw-mem', $Mem, '-gw-cpus', "$Cpus", '-zone-mem', $ZoneMem,
    '-zone-cpus', "$ZoneCpus", '-vsock-bus', $VsockBus, '-setup-timeout', "$SetupTimeout", '-idle', "$Idle", '-pid-dir', $Work)
  if ($hostList.Count -gt 0) { $ov += '-hosts', ($hostList -join ' ') }
  if ($Skip) { $ov += '-skip', $Skip }
  if ($OpenVmmFork) { $ov += '-fork' }
  if ($ovBalloon) { $ov += '-balloon' }
  foreach ($x in $ExtraArgs) { $ov += '-extra', $x }
  $ErrorActionPreference = 'Continue'
  & $Tool @ov
  $ovExit = $LASTEXITCODE
  $ErrorActionPreference = 'Stop'
  if ($ovExit -ne 0) { Row 'onevm.exit' 'INFO' "sekivm-cable onevm exited with $ovExit (its FAIL rows say why)" }
  $upBoth = @(Get-Content -ErrorAction SilentlyContinue $MeasureRows | Where-Object { $_ -match '^(gw|zone)\.ctl PASS ' }).Count -eq 2
  if ($upBoth) {
    Row 'admin.none' 'PASS' 'OpenVMM (every boot), the relays, the folder sync and every check ran from this non-elevated PowerShell'
  } else { Row 'admin.none' 'FAIL' 'the VMs did not both come up (gw.ctl, zone.ctl): nothing to say about running without admin' }
  } else {
  # --- measured boot: no NIC; the relay is the only link between the VMs --------------------------
  Note 'measured boot: no NIC, cable over vsock'
  $statsFile = Join-Path $R 'relay.json'
  $relay = Start-Bg 'relay' $Tool @('relay', '-a', (Join-Path $Run 'gw.sock_1024'), '-b', (Join-Path $Run 'zone.sock_1024'),
    '-name-a', 'gw', '-name-b', 'zone', '-stats', $statsFile) (Join-Path $R 'relay')
  Start-Sleep -Seconds 1
  if ($relay.HasExited) { Die "relay exited: $(Tail (Join-Path $R 'relay.err') 5)" }
  Row 'relay.start' 'PASS' "relay listening on gw.sock_1024 and zone.sock_1024 in the work dir's run\ (pid $($relay.Id))"
  $procs = @{}
  foreach ($vm in $Vms) { $procs[$vm.Name] = Start-Vm $vm 'measure' }
  $started = @($Vms | Where-Object { Wait-Started $_ $procs[$_.Name] 'measure' })
  $files = @(Get-ChildItem -Name $Run)
  Row 'host.run-dir' 'INFO' "sockets in run\: $($files -join ' ')"

  if ($started.Count -eq 2) {
    # what the guests must not reach: this host on its LAN address, the LAN gateway, a public IP.
    # The controls say whether this host itself reaches them (so a PASS is not an empty port).
    $probes = @()
    $masks = @()
    $cfg = Get-NetIPConfiguration | Where-Object { $_.IPv4DefaultGateway -and $_.NetAdapter.Status -eq 'Up' } | Select-Object -First 1
    if ($cfg) {
      $hostIp = ($cfg.IPv4Address | Select-Object -First 1).IPAddress
      $gwIp = ($cfg.IPv4DefaultGateway | Select-Object -First 1).NextHop
      $probes += "host=${hostIp}:445", "lan-gateway=${gwIp}:53"
      $masks += "-mask", "$hostIp=<host-lan>", "-mask", "$gwIp=<lan-gateway>"
    }
    $probes += 'public=1.1.1.1:443'
    foreach ($p in $probes) {
      $l, $t = $p.Split('=')
      $ip, $port = $t.Split(':')
      $c = New-Object Net.Sockets.TcpClient
      $ok = $false
      try { $ok = $c.ConnectAsync($ip, [int]$port).Wait(3000) } catch { $ok = $false }
      $c.Close()
      Row "control.host-reaches.$l" 'INFO' "this host $(if ($ok) { 'reaches' } else { 'does not reach' }) $l on tcp/$port"
    }
    $pids = "openvmm-gw=$((Get-VmPids $Vms[0]) -join '+'),openvmm-zone=$((Get-VmPids $Vms[1]) -join '+'),relay=$($relay.Id)"
    Note 'measuring (sekivm-cable measure)'
    & $Tool measure -gw-sock (Join-Path $Run 'gw.sock') -zone-sock (Join-Path $Run 'zone.sock') `
      -relay-stats $statsFile -out $MeasureRows -dur $Dur -idle $Idle -wait $BootTimeout -probes ($probes -join ',') -pids $pids
    if ($LASTEXITCODE -ne 0) { Row 'measure.exit' 'INFO' "sekivm-cable measure exited with $LASTEXITCODE (its FAIL rows say why)" }
    Row 'admin.none' 'PASS' 'OpenVMM (both VMs, both boots), the relay and every check ran from this non-elevated PowerShell'
  } else { $masks = @() }
  }

  if ($KeepVMs) {
    Write-Host ''
    Write-Host "VMs are up. Run a command in one: & '$Tool' exec -sock '$(Join-Path $Run 'zone.sock')' -- ip addr"
    Read-Host 'Press Enter to stop the VMs' | Out-Null
  }
} catch {
  $exitCode = 1
  Row 'run' 'FAIL' "$($_.Exception.Message)"
} finally {
  if (Test-Path $Tool) { Stop-All }
  foreach ($vm in $Vms) { Save-Logs $vm 'measure' }
  if (Test-Path $Tool) {
    $mask = @('-mask', "$env:USERPROFILE=~")
    if ($env:COMPUTERNAME.Length -ge 4) { $mask += '-mask', "$env:COMPUTERNAME=<computer>" }
    if (Get-Variable masks -ErrorAction SilentlyContinue) { $mask += $masks }
    Meta "time: $([int]((Get-Date) - $T0).TotalSeconds)s"
    $issue = '#2'
    $title = 'sekimore-vm spike: Windows vsock cable (Issue #2)'
    if ($Mode -eq 'onevm') { $issue = '#38'; $title = 'sekimore-vm spike: the one-VM zone design on Windows (Issue #38)' }
    & $Tool summary -out (Join-Path $R 'summary.md') -title $title -meta $MetaFile -rows $HostRows -rows $MeasureRows -notes $NotesFile @mask
    Write-Host "Paste $(Join-Path $R 'summary.md') into Issue $issue."
  } else {
    Write-Host "No summary (the tool was not built). Rows: $HostRows"
  }
  Stop-Transcript | Out-Null
}
exit $exitCode
