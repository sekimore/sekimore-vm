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

function Note([string]$m) { Write-Host "== $m" }
function Die([string]$m) { throw "accept.ps1: $m" }
function Row([string]$step, [string]$res, [string]$detail) {
  $d = ($detail -replace '\s+', ' ').Trim()
  [IO.File]::AppendAllText($Rows, "$step $res $d`n", $Utf8)
  Write-Host ('{0,-5} {1,-28} {2}' -f $res, $step, $d)
}
function Meta([string]$line) { [IO.File]::AppendAllText($MetaFile, "$line`n", $Utf8) }
function Notes([string]$text) { [IO.File]::AppendAllText($NotesFile, "$text`n", $Utf8) }
function Tail([string]$path, [int]$n = 3) {
  if (Test-Path $path) { return ((Get-Content -Tail $n $path) -join ' | ') }
  return ''
}
function Download([string]$url, [string]$out) {
  if (Test-Path $out) { return }
  Note "downloading $url"
  & curl.exe -fL --retry 3 -o "$out.part" $url
  if ($LASTEXITCODE -ne 0) { Remove-Item -Force -ErrorAction SilentlyContinue "$out.part"; Die "download failed: $url" }
  Move-Item -Force "$out.part" $out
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
# Native: run a program, return its exit code and output (stdout and stderr); 5.1 would turn
# stderr into a terminating error under Stop
function Native([string]$exe, [string[]]$argv) {
  $ErrorActionPreference = 'Continue'
  # each line as text: 5.1 would render native stderr as ErrorRecords and wrap them
  $o = (& $exe @argv 2>&1 | ForEach-Object { "$_" }) -join "`n"
  return @{ Code = $LASTEXITCODE; Out = $o.Trim() }
}
function Svm([string[]]$argv) { return Native $SekimoreVm $argv }
function Get-Status {
  $r = Svm @('status', '--json')
  if ($r.Code -ne 0) { return $null }
  try { return ($r.Out | ConvertFrom-Json) } catch { return $null }
}
function Vm-Of($st, [string]$name) { return $st.vms | Where-Object { $_.name -eq $name } | Select-Object -First 1 }
function Wire-Of($st, [string]$name) { return $st.wires | Where-Object { $_.name -eq $name } | Select-Object -First 1 }
function Exec-Guest([string]$sockBase, [string]$cmd, [int]$timeout = 20) {
  return Native $Tool @('exec', '-sock', $sockBase, '-timeout', "$timeout", '--', $cmd)
}
function Ex([string]$vm, [string]$cmd, [int]$timeout = 20) { return Exec-Guest (Join-Path $VmHome "run\$vm.sock") $cmd $timeout }
# Ours: the processes of this run: openvmm.exe (and its worker) from our path and the daemon (the relays run in it)
function Ours {
  $all = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)
  return @($all | Where-Object {
      $_.ExecutablePath -and ($_.ExecutablePath -eq $OpenVmm -or $_.ExecutablePath -eq $SekimoreVm)
    })
}
function Wait-Gone([int[]]$ids, [int]$secs) {
  $end = (Get-Date).AddSeconds($secs)
  do {
    $left = @($ids | Where-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
    if ($left.Count -eq 0) { return @() }
    Start-Sleep -Milliseconds 500
  } while ((Get-Date) -lt $end)
  return $left
}
# Cpu-Snap: CPU seconds (user + kernel) of this run's processes by role: openvmm-gw, openvmm-zone
# (the VM processes from status and their workers), openvmm-other, daemon (the relays are its threads)
function Cpu-Snap {
  $st = Get-Status
  $roles = @{}
  if ($st) {
    foreach ($v in @($st.vms)) { if ($v.pid) { $roles[[int]$v.pid] = "openvmm-$($v.name)" } }
    if ($st.PSObject.Properties['daemon'] -and $st.daemon) { $roles[[int]$st.daemon.pid] = 'daemon' }
  }
  $snap = @{}
  foreach ($p in @(Ours)) {
    $id = [int]$p.ProcessId
    # openvmm runs each VM in a worker process of its own: the worker counts for its parent's VM
    $parent = [int]$p.ParentProcessId
    $role = if ($roles.ContainsKey($id)) { $roles[$id] } elseif ($roles.ContainsKey($parent)) { $roles[$parent] } else { 'openvmm-other' }
    $gp = Get-Process -Id $id -ErrorAction SilentlyContinue
    if (-not $gp) { continue }
    if (-not $snap.ContainsKey($role)) { $snap[$role] = 0.0 }
    $snap[$role] += $gp.TotalProcessorTime.TotalSeconds
  }
  return $snap
}
# Cpu-Diff: "name N%, ...; total N%" (% of one CPU over $secs) and the total alone
function Cpu-Diff($a, $b, [double]$secs) {
  $parts = @(); $tot = 0.0
  foreach ($k in @('openvmm-gw', 'openvmm-zone', 'openvmm-other', 'daemon')) {
    if (-not $b.ContainsKey($k) -or $secs -le 0) { continue }
    $before = if ($a.ContainsKey($k)) { $a[$k] } else { 0.0 }
    $pc = 100.0 * ($b[$k] - $before) / $secs
    $tot += $pc
    $parts += ('{0} {1:N1}%' -f $k, $pc)
  }
  return @{ Text = "$($parts -join ', '); total $('{0:N1}' -f $tot)%"; Total = $tot }
}
# Run-Files: the names in run\ (a missing folder is an error, not an empty list)
function Run-Files { return @([IO.Directory]::GetFileSystemEntries((Join-Path $VmHome 'run')) | ForEach-Object { [IO.Path]::GetFileName($_) }) }
function Get-SacState($value) {
  $v = -1
  if ($null -eq $value -or -not [int]::TryParse("$value", [ref]$v)) { return 'unknown' }
  switch ($v) { 0 { return 'off' } 1 { return 'on' } 2 { return 'evaluation' } default { return 'unknown' } }
}
function Get-Downloads {
  $dl = Join-Path $env:USERPROFILE 'Downloads'
  try {
    $sf = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders' -ErrorAction Stop
    $v = $sf.'{374DE290-123F-4565-9164-39C4925E467B}'
    if ($v) { $v = [Environment]::ExpandEnvironmentVariables($v); if (Test-Path $v) { $dl = $v } }
  } catch { }
  return $dl
}
# Fetch-OpenVmm: the pinned zip from the fork's release (zip_url, zip_sha256 in pin.json). Refuses a
# zip or an openvmm.exe that is not the pinned one; a cached zip is checked again on every run.
function Fetch-OpenVmm {
  $url = ''; $zipWant = ''
  if ($PinX64.PSObject.Properties['zip_url']) { $url = [string]$PinX64.zip_url }
  if ($PinX64.PSObject.Properties['zip_sha256']) { $zipWant = ([string]$PinX64.zip_sha256).ToLower() }
  if (-not $url -or $zipWant -notmatch '^[0-9a-f]{64}$') {
    Die 'third_party/openvmm/pin.json has no zip_url and zip_sha256 for x86_64-windows: -FetchOpenVmm needs them; use the zip in Downloads or -OpenVmm'
  }
  if ($url -notlike 'https://github.com/sekimore/openvmm/releases/download/*') { Die "zip_url $url is not a release asset of sekimore/openvmm" }
  $zip = Join-Path $Work ('dl\' + $url.Substring($url.LastIndexOf('/') + 1))
  if (-not (Test-Path $zip)) {
    Note "downloading $url"
    & curl.exe -fL --proto '=https' --tlsv1.2 --retry 3 -o "$zip.part" $url
    if ($LASTEXITCODE -ne 0) { Remove-Item -Force -ErrorAction SilentlyContinue "$zip.part"; Die "download failed: $url" }
    Move-Item -Force "$zip.part" $zip
  }
  $zipGot = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
  if ($zipGot -ne $zipWant) { Remove-Item -Force $zip; Die "zip sha256 $zipGot is not the pinned $zipWant ($url); removed it" }
  # unpacked again on every run, so a changed copy from an earlier run is never used
  $dst = Join-Path $Work ('openvmm\release-' + $Pin.commit.Substring(0, 9))
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue "$dst.part", $dst
  if (Test-Path $dst) { Die "could not remove $dst (an openvmm.exe from it still running?)" }
  Expand-Archive -Path $zip -DestinationPath "$dst.part" -Force
  Move-Item "$dst.part" $dst
  $exe = Join-Path $dst $PinX64.file
  if (-not (Test-Path -PathType Leaf $exe)) { Die "no $($PinX64.file) at the top of $zip" }
  $exeGot = (Get-FileHash -Algorithm SHA256 $exe).Hash.ToLower()
  if ($exeGot -ne $PinX64.sha256) { Die "$($PinX64.file) in $zip has sha256 $exeGot, not the pinned $($PinX64.sha256)" }
  return $exe
}
# Find-OpenVmm: -OpenVmm, -FetchOpenVmm, else the fork's artifact zip in Downloads whose COMMIT.txt is the pinned commit
function Find-OpenVmm {
  if ($FetchOpenVmm) {
    if ($OpenVmm) { Die 'give -OpenVmm or -FetchOpenVmm, not both' }
    return Fetch-OpenVmm
  }
  if ($OpenVmm) {
    if (-not (Test-Path -PathType Leaf $OpenVmm)) { Die "no file $OpenVmm (-OpenVmm)" }
    return (Resolve-Path $OpenVmm).Path
  }
  $dl = Get-Downloads
  Add-Type -AssemblyName System.IO.Compression.FileSystem
  $zips = @(Get-ChildItem -Path $dl -Filter "$($PinX64.ci_artifact)*.zip" -File -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending)
  foreach ($z in $zips) {
    $c = ''
    try {
      $zf = [IO.Compression.ZipFile]::OpenRead($z.FullName)
      try {
        $e = $zf.Entries | Where-Object { $_.Name -eq 'COMMIT.txt' } | Select-Object -First 1
        if ($e) { $sr = New-Object IO.StreamReader($e.Open()); try { $c = $sr.ReadToEnd().Trim() } finally { $sr.Dispose() } }
      } finally { $zf.Dispose() }
    } catch { $c = '' }
    if ($c -ne $Pin.commit) { continue }
    $dst = Join-Path $Work ('openvmm\' + [IO.Path]::GetFileNameWithoutExtension($z.Name))
    if (-not (Test-Path (Join-Path $dst 'openvmm.exe'))) {
      Note "unpacking $($z.FullName)"
      Remove-Item -Recurse -Force -ErrorAction SilentlyContinue "$dst.part", $dst
      Expand-Archive -Path $z.FullName -DestinationPath "$dst.part" -Force
      Move-Item "$dst.part" $dst
    }
    $hit = Get-ChildItem -Path $dst -Recurse -Filter 'openvmm.exe' -File | Select-Object -First 1
    if ($hit) { return $hit.FullName }
  }
  Die "no $($PinX64.ci_artifact)*.zip with COMMIT.txt $($Pin.commit) in $dl`: download that artifact of sekimore/openvmm (spike/win-cable/README.md, -OpenVmmFork), or give -OpenVmm or -FetchOpenVmm"
}
# openvmm's command line for the provisioning boot (the runtime's, plus the seed and a NIC)
function Prov-Args($vm) {
  $d = Join-Path $Disks $vm.Name
  return @('--uefi', "firmware=$Firmware,default_boot_always_attempt", '--no-vmbus', '-p', '2', '-m', '2G',
    '--pcie-root-complex', 'rc0', '--pcie-root-port', 'rc0:rp0', '--pcie-root-port', 'rc0:rp1',
    '--pcie-root-port', 'rc0:vsock', '--pcie-root-port', 'rc0:net',
    '--virtio-blk', "file:$d\disk.raw,pcie_port=rp0", '--virtio-blk', "file:$d\seed.iso,ro,pcie_port=rp1",
    '--virtio-vsock-path', (Join-Path $ProvRun "$($vm.Name).sock"), '--virtio-vsock-bus', 'pcie:vsock',
    '--virtio-net', "mac=$($vm.NicMac -replace ':', '-'):pcie_port=net:consomme",
    '--com1', "file=$d\com1-provision.log", '--guest-shutdown-action', 'exit', '--guest-reset-action', 'exit')
}

$exitCode = 0
try {
  # 65521: the largest frame (65535) less the 14-byte Ethernet header
  if ($WireMtu -lt 1280 -or $WireMtu -gt 65521) { Die "-WireMtu takes 1280 to 65521: $WireMtu" }
  New-Item -ItemType Directory -Force -Path $Work, (Join-Path $Work 'bin'), (Join-Path $Work 'dl'), $Disks, $ProvRun | Out-Null

  # --- preflight -----------------------------------------------------------------------------
  $id = [Security.Principal.WindowsIdentity]::GetCurrent()
  $elevated = (New-Object Security.Principal.WindowsPrincipal $id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
  $sids = @(& whoami.exe /groups /fo csv /nh | ConvertFrom-Csv -Header Name, Type, SID, Attributes | ForEach-Object { $_.SID })
  $il = $sids | Where-Object { $_ -like 'S-1-16-*' } | Select-Object -First 1
  # A service started as a standard user runs at high integrity in session 0 without any admin
  # right (the self-hosted runner). Elsewhere high integrity means an elevated window.
  $session = (Get-Process -Id $PID).SessionId
  $service = ($session -eq 0) -and -not $elevated
  if (($il -in @('S-1-16-12288', 'S-1-16-16384')) -and -not $service) { $elevated = $true }
  if ($elevated) {
    Row 'admin.elevated' 'FAIL' 'this PowerShell is elevated; run it from a normal, non-elevated window'
    Die 'elevated: the run must show that no admin rights are needed'
  }
  if ($service) {
    Row 'admin.elevated' 'PASS' "not an administrator: a service of a standard user (session 0, integrity $il); every process below is started from this one"
  } else {
    Row 'admin.elevated' 'PASS' "not elevated (integrity $il); every process below is started from this one"
  }
  $sacValue = $null
  try { $sacValue = (Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' -Name 'VerifiedAndReputablePolicyState' -ErrorAction Stop).VerifiedAndReputablePolicyState } catch { }
  $sac = Get-SacState $sacValue
  if ($sac -eq 'on') {
    Row 'host.smart-app-control' 'FAIL' 'on: it blocks the unsigned sekimore-vm.exe and sekivm-cable.exe built here'
    Die 'Smart App Control is on; use a machine where it is off'
  }
  Row 'host.smart-app-control' 'INFO' $sac
  $os = Get-CimInstance Win32_OperatingSystem
  $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
  if ([int]$cpu.Architecture -ne 9) { Die 'this slice is Windows x64 only' }
  Meta "run: $Ts"
  Meta "host: $($os.Caption) $($os.Version) (build $($os.BuildNumber)), $($cpu.Name.Trim()), $($cpu.NumberOfLogicalProcessors) logical CPUs"

  # --- openvmm: the pinned fork build --------------------------------------------------------
  $OpenVmm = Find-OpenVmm
  $ovHash = (Get-FileHash -Algorithm SHA256 $OpenVmm).Hash.ToLower()
  Meta "openvmm: sekimore/openvmm $($Pin.commit), sha256 $ovHash"
  if ($ovHash -ne $PinX64.sha256) {
    Row 'openvmm.pin' 'FAIL' "sha256 $ovHash is not the pinned $($PinX64.sha256) ($OpenVmm)"
    Die 'openvmm.exe is not the pinned build; sekimore-vm up would refuse it'
  }
  Row 'openvmm.pin' 'PASS' "openvmm.exe matches third_party/openvmm/pin.json (commit $($Pin.commit.Substring(0, 9)))"

  # --- the tools: sekimore-vm (cargo, with the relays) and the spike's sekivm-cable (Go) ---------
  # sekivm-cable: linux/amd64 is the guests' forwarder; windows/amd64 is only the kit's helper here
  # (sparsecopy, seed, launch, exec, summary). It is not a relay any more.
  if (-not $SekimoreVm) {
    $cargo = Get-Command cargo.exe -ErrorAction SilentlyContinue
    if (-not $cargo) { Die 'no cargo.exe: install Rust for this user (rustup-init.exe; the x86_64-pc-windows-gnu host needs no Visual Studio), or give -SekimoreVm' }
    Note 'building sekimore-vm (cargo build --release)'
    Push-Location $Repo
    try { $b = Native $cargo.Source @('build', '--release', '--locked', '-p', 'sekimore-vm') } finally { Pop-Location }
    if ($b.Code -ne 0) { Die "cargo build failed: $($b.Out)" }
    $SekimoreVm = Join-Path $Repo 'target\release\sekimore-vm.exe'
  }
  $SekimoreVm = (Resolve-Path $SekimoreVm).Path
  if (-not $Go) { $c = Get-Command go.exe -ErrorAction SilentlyContinue; if ($c) { $Go = $c.Source } }
  if (-not $Go) {
    $Go = Join-Path $Work "go$GoVersion\go\bin\go.exe"
    if (-not (Test-Path $Go)) {
      $zipName = "go$GoVersion.windows-amd64.zip"
      $zip = Join-Path $Work "dl\$zipName"
      Download "https://go.dev/dl/$zipName" $zip
      $list = Invoke-RestMethod 'https://go.dev/dl/?mode=json&include=all'
      $want = ($list | ForEach-Object { $_.files } | Where-Object { $_.filename -eq $zipName } | Select-Object -First 1).sha256
      $got = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
      if (-not $want -or $got -ne $want) { Remove-Item -Force $zip; Die "Go zip sha256 $got does not match go.dev's $want" }
      $dst = Join-Path $Work "go$GoVersion"
      New-Item -ItemType Directory -Force -Path $dst | Out-Null
      & tar.exe -xf $zip -C $dst
      if ($LASTEXITCODE -ne 0) { Die "could not unpack $zip" }
    }
  }
  $GuestBin = Join-Path $Work 'bin\sekivm-cable-linux-amd64'
  Push-Location $Spike
  try {
    $env:CGO_ENABLED = '0'
    $env:GOOS = 'windows'; $env:GOARCH = 'amd64'
    $b = Native $Go @('build', '-trimpath', '-o', $Tool, '.')
    if ($b.Code -ne 0) { Die "go build (windows) failed: $($b.Out)" }
    $env:GOOS = 'linux'
    $b = Native $Go @('build', '-trimpath', '-ldflags=-s', '-o', $GuestBin, '.')
    if ($b.Code -ne 0) { Die "go build (linux) failed: $($b.Out)" }
  } finally {
    Remove-Item Env:GOOS, Env:GOARCH, Env:CGO_ENABLED -ErrorAction SilentlyContinue
    Pop-Location
  }
  $ver = (Svm @('--version')).Out
  Row 'tool.build' 'INFO' "$ver (relays in-process, crates/cable); sekivm-cable (spike/win-cable) for linux/amd64 (guest forwarder) and windows/amd64 (kit helper) with $((Native $Go @('version')).Out)"

  # --- UEFI firmware and the Debian image, as the spike gets them --------------------------------
  if (-not $Firmware) {
    $Firmware = Join-Path $Work 'fw\MSVM-X64.fd'
    if (-not (Test-Path $Firmware)) {
      $tgz = Join-Path $Work "dl\mu_msvm-$FwVersion-X64.tar.gz"
      Download "https://github.com/microsoft/mu_msvm/releases/download/$FwVersion/firmware-RELEASE-X64-CLANGPDB.tar.gz" $tgz
      $x = Join-Path $Work 'fw\x'
      New-Item -ItemType Directory -Force -Path $x | Out-Null
      & tar.exe -xzf $tgz -C $x
      if ($LASTEXITCODE -ne 0) { Die "could not unpack $tgz" }
      $fd = Get-ChildItem -Recurse -Path $x -Filter 'MSVM.fd' | Select-Object -First 1
      if (-not $fd) { Die "no MSVM.fd in $tgz" }
      Copy-Item $fd.FullName $Firmware
    }
  }
  $Firmware = (Resolve-Path $Firmware).Path
  $base = Join-Path $Work 'image\debian-13-genericcloud-amd64.raw'
  if (-not (Test-Path $base)) {
    New-Item -ItemType Directory -Force -Path (Join-Path $Work 'image') | Out-Null
    $sums = Join-Path $Work 'dl\SHA512SUMS'
    Remove-Item -Force -ErrorAction SilentlyContinue $sums
    Download "$ImageUrl/SHA512SUMS" $sums
    $raw = 'debian-13-genericcloud-amd64.raw'
    $want = (Get-Content $sums | Where-Object { $_ -match "\s$([regex]::Escape($raw))$" } | Select-Object -First 1) -replace '\s.*$', ''
    $f = Join-Path $Work "dl\$raw"
    Download "$ImageUrl/$raw" $f
    if ((Get-FileHash -Algorithm SHA512 $f).Hash.ToLower() -ne $want) { Remove-Item -Force $f; Die "sha512 mismatch: $raw" }
    Move-Item -Force $f $base
  }
  Meta "VM image: Debian 13 genericcloud amd64 ($ImageUrl); firmware mu_msvm $FwVersion"

  # --- the runtime's environment -----------------------------------------------------------------
  $env:SEKIMORE_VM_HOME = $VmHome
  $env:SEKIMORE_VM_DISKS = $Disks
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
      Remove-Item -Force -ErrorAction SilentlyContinue "$d\provisioned.ok", "$d\disk.raw"
      [IO.File]::WriteAllText($mtuFile, "$WireMtu", $Utf8)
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
    } else { Row "$($vm.Name).ctl" 'FAIL' "no control channel; serial: $(Tail (Join-Path $VmHome "log\$($vm.Name)-com1.log"))" }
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
  $stray = @($files | Where-Object { $_ -notmatch '^(gw|zone)\.sock(_\d+)?$' })
  if ($bad.Count -eq 0 -and $stray.Count -eq 0) { Row 'host.run-dir' 'PASS' "run\, api\ and log\ open to this user only (protected DACL, one entry); run\ holds only $($files -join ' ')" }
  else { Row 'host.run-dir' 'FAIL' "open to others: $($bad -join '; '); not ours in run\: $($stray -join ' ')" }
  $st = Get-Status
  if (-not $st) { Die 'sekimore-vm status failed' }
  $badFrames = 0
  foreach ($w in $st.wires) { $badFrames += $w.bad[0] + $w.bad[1] }
  Row 'relay.bad-frames' $(if ($badFrames -eq 0) { 'PASS' } else { 'FAIL' }) "malformed frames on both wires: $badFrames"
  Row 'relay.counters' 'INFO' (($st.wires | ForEach-Object { "wire $($_.name): gw>zone $($_.frames[0]) zone>gw $($_.frames[1]) frames, dropped $($_.dropped[0]) $($_.dropped[1])" }) -join '; ')

  # --- down.clean: nothing left after down, disks kept, a second up works ----------------------------
  $before = @(Ours | ForEach-Object { [int]$_.ProcessId })
  $r = Svm @('down')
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
    foreach ($f in @("$($vm.Name)-com1.log", "$($vm.Name)-openvmm.err")) {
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
