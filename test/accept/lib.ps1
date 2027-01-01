<#
Shared by accept.ps1 (slice 1) and accept-gw.ps1 (slice 2): the rows, the helpers, and the
steps both runs start with. Dot-sourced: the functions see and set the calling script's
variables ($Work, $Rows, $Tool, ... ; $script:X where a step sets one). ASCII only.
#>

function Note([string]$m) { Write-Host "== $m" }
function Die([string]$m) { throw "accept.ps1: $m" }
# A person's work is on the zone's disk (Issue #148): a finished one is not deleted unasked.
function Keep-Zone([string]$dir, [string]$recipe) {
  $disk = Join-Path $dir 'disk.raw'; $of = Join-Path $dir 'recipe.txt'
  if (-not (Test-Path $disk) -or -not (Test-Path (Join-Path $dir 'provisioned.ok'))) { return }
  if ((Test-Path $of) -and ([IO.File]::ReadAllText($of)).Trim() -eq $recipe) { return }
  Die "no disk was changed: this sekimore-vm makes the zone VM's disk anew, and that deletes everything in the zone (/work, tools, sign-ins): $disk. Take out what you want to keep, then run again with -Reprovision; or go back to the sekimore-vm you had; or -Images built to keep building the images here"
}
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
# the last lines of a VM's console; past its first MiB they are in -new. The VM chooses what is in
# them, so printable ASCII only (an escape would act on the terminal)
function Con-Tail([string]$vm, [int]$n = 3) {
  $p = Join-Path $VmHome "log\$vm-com1.log"; $new = Join-Path $VmHome "log\$vm-com1-new.log"
  if ((Test-Path $new) -and (Get-Item $new).Length -gt 0) { $p = $new }
  $t = (Tail $p $n) -replace '[^\x20-\x7e]', ''
  return $t.Substring([Math]::Max(0, $t.Length - 600))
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
# Kit-Config <key> <value> ...: these keys in place of the host config (what was set is unset first)
function Kit-Config([string[]]$pairs) {
  $l = Svm @('config', '--list', '--json')
  if ($l.Code -ne 0) { throw "config --list: $($l.Out)" }
  foreach ($k in ($l.Out | ConvertFrom-Json).keys) {
    # a key that is not set has no "value" at all (StrictMode: ask the property list)
    if ($k.PSObject.Properties['value']) {
      $c = Svm @('config', $k.key, '--unset')
      if ($c.Code -ne 0) { throw "config $($k.key) --unset: $($c.Out)" }
    }
  }
  for ($i = 0; $i -lt $pairs.Count; $i += 2) {
    $c = Svm @('config', $pairs[$i], $pairs[$i + 1])
    if ($c.Code -ne 0) { throw "config $($pairs[$i]): $($c.Out)" }
  }
}
# the images' sizes, so that the rows fill disks and memory quickly
function Kit-Small { Kit-Config @('vm.memory', '2560M', 'vm.cpus', '2', 'vm.disk', '20G', 'vm.work', '4G', 'vm.sandbox.memory', '768M', 'vm.sandbox.disk', '4G', 'vm.trusted.memory', '768M', 'vm.trusted.disk', '4G') }
# slice 1 (accept.ps1): the VM's memory and CPUs only. Its zone VM has no containers, so no part of its
# disk is ever recorded; numbers for the parts are refused on a disk that was reused without a record
function Kit-Slice1 { Kit-Config @('vm.memory', '2560M', 'vm.cpus', '2') }
# Reset-State: the runtime's state of an earlier run goes, after the down: a build of another branch
# may have written a schema this one refuses ("written by a newer sekimore-vm"), and the host config
# is set anew. Only this kit's own home, below its work folder
function Reset-State {
  $want = [IO.Path]::GetFullPath((Join-Path $Work 'home'))
  if ([IO.Path]::GetFullPath($VmHome) -ne $want) { throw "the kit's home is not ${want}: $VmHome" }
  foreach ($n in @('state.sqlite3', 'state.sqlite3-wal', 'state.sqlite3-shm')) {
    Remove-Item -Force -ErrorAction SilentlyContinue -LiteralPath (Join-Path $want $n)
  }
}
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
# Left-Now: which of these processes are there at this moment, but the daemon, which ends right after
# its answer. For the moment `down` returns: Wait-Gone would hide what `down` did not wait for
function Left-Now([int[]]$ids, [int]$daemon) {
  return @($ids | Where-Object { $_ -ne $daemon } | ForEach-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue } |
      ForEach-Object { "$($_.ProcessName) $($_.Id) ($([int]($_.WorkingSet64 / 1MB)) MiB)" })
}
function Daemon-Pid {
  $st = Get-Status
  if ($st -and $st.PSObject.Properties['daemon'] -and $st.daemon) { return [int]$st.daemon.pid }
  return 0
}
# Down-Left-Row: right after `down`; $count is how many openvmm processes there were (two a VM)
function Down-Left-Row([string[]]$leftNow, [int]$count) {
  Row 'down.left' $(if ($leftNow.Count -eq 0 -and $count -ge 4) { 'PASS' } else { 'FAIL' }) "the moment down returns, of $count processes of the VMs (openvmm and its worker each) still there: $(if ($leftNow) { $leftNow -join ', ' } else { 'none' })"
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
  # building is most of what these boots do: up to 8 CPUs, and no more than half the host's (two boots at once)
  $cpus = [Math]::Max(2, [Math]::Min(8, [int][Math]::Floor([Environment]::ProcessorCount / 2)))
  return @('--uefi', "firmware=$Firmware,default_boot_always_attempt", '--no-vmbus', '-p', "$cpus", '-m', '2G',
    '--pcie-root-complex', 'rc0', '--pcie-root-port', 'rc0:rp0', '--pcie-root-port', 'rc0:rp1',
    '--pcie-root-port', 'rc0:vsock', '--pcie-root-port', 'rc0:net',
    '--virtio-blk', "file:$d\disk.raw,pcie_port=rp0", '--virtio-blk', "file:$d\seed.iso,ro,pcie_port=rp1",
    '--virtio-vsock-path', (Join-Path $ProvRun "$($vm.Name).sock"), '--virtio-vsock-bus', 'pcie:vsock',
    '--virtio-net', "mac=$($vm.NicMac -replace ':', '-'):pcie_port=net:consomme",
    '--com1', "file=$d\com1-provision.log", '--guest-shutdown-action', 'exit', '--guest-reset-action', 'exit')
}

# Assert-Host: refuses an elevated run, Smart App Control on, or a non-x64 machine; sets $id
function Assert-Host {
  $script:id = [Security.Principal.WindowsIdentity]::GetCurrent()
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
}

# Initialize-Kit: the pinned openvmm.exe, sekimore-vm (cargo), sekivm-cable (Go), the UEFI firmware
# and the Debian image ($OpenVmm, $SekimoreVm, $Go, $GuestBin, $Firmware, $base)
function Initialize-Kit {
  # --- openvmm: the pinned fork build --------------------------------------------------------
  $script:OpenVmm = Find-OpenVmm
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
    $script:SekimoreVm = Join-Path $Repo 'target\release\sekimore-vm.exe'
  }
  $script:SekimoreVm = (Resolve-Path $SekimoreVm).Path
  if (-not $Go) { $c = Get-Command go.exe -ErrorAction SilentlyContinue; if ($c) { $script:Go = $c.Source } }
  if (-not $Go) {
    $script:Go = Join-Path $Work "go$GoVersion\go\bin\go.exe"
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
  $script:GuestBin = Join-Path $Work 'bin\sekivm-cable-linux-amd64'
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
    $script:Firmware = Join-Path $Work 'fw\MSVM-X64.fd'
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
  $script:Firmware = (Resolve-Path $Firmware).Path
  $script:base = Join-Path $Work 'image\debian-13-genericcloud-amd64.raw'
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
}

# Vms-Rows: named zone VMs are recorded, listed and deleted while both VMs run, and the running ones
# are not touched (Issue #101). accept.ps1 and accept-gw.ps1
function Vms-Rows {
  Svm @('destroy', 'accept-a', '--yes') | Out-Null # left by a run that stopped half-way
  Svm @('destroy', 'accept-b', '--yes') | Out-Null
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
  # rename: the name only; the same disk and sizes, and a taken or reserved name changes nothing
  $vmsDisk0 = ''
  try { $vmsDisk0 = (@(((Svm @('ls', '--json')).Out | ConvertFrom-Json).vms | Where-Object { $_.name -eq 'accept-a' }))[0].disk } catch { }
  $vr1 = Svm @('rename', 'accept-a', 'accept-b')
  $vmsSeen = ''
  try { $vmsSeen = (@(((Svm @('ls', '--json')).Out | ConvertFrom-Json).vms | Where-Object { $_.name -like 'accept-*' }) | ForEach-Object { "$($_.name) $($_.disk) $($_.memory_mib)" }) -join '; ' } catch { }
  $vr2 = Svm @('rename', 'accept-b', 'zone')
  $vr3 = Svm @('rename', 'zone', 'accept-c')
  $vr4 = Svm @('rename', 'accept-b', 'accept-a')
  $vmsDetail = "rename: exit $($vr1.Code) $($vr1.Out); listed: $vmsSeen; to zone: exit $($vr2.Code); the default one: exit $($vr3.Code); back: exit $($vr4.Code)"
  Row 'vms.rename' $(if ($vr1.Code -eq 0 -and $vmsDisk0 -and $vmsSeen -eq "accept-b $vmsDisk0 4096" -and $vr2.Code -eq 1 -and $vr3.Code -eq 1 -and $vr4.Code -eq 0) { 'PASS' } else { 'FAIL' }) $vmsDetail
  # vms.start-named: not on this system yet; the running ones are as they were (Issue #101)
  $vu = Svm @('up', 'accept-a')
  $vuSt = ''
  try { $vuSt = ((Svm @('ls', '--json')).Out | ConvertFrom-Json).vms | ForEach-Object { "$($_.name) $($_.state)" } } catch { }
  $vuSt = @($vuSt) -join ', '
  Row 'vms.start-named' $(if ($vu.Code -eq 1 -and $vu.Out -like '*does not start on this system yet*' -and $vuSt -like '*zone running*' -and $vuSt -like '*accept-a stopped*') { 'PASS' } else { 'FAIL' }) "up accept-a: exit $($vu.Code) $($vu.Out); ls: $vuSt"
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
}
