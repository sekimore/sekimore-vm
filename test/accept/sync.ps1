<#
The folder sync (sync.*): the source of the guest's half for the zone VM's image
(image\zone\sync.sh builds it there), and the rows. Dot-sourced by accept-gw.ps1. ASCII only.
#>
# Sync-Files: each file of the source, and its place next to the image script
function Sync-Files {
  $o = @('sync.sh', 'lock-subset.sh' | ForEach-Object { @{ From = (Join-Path $Repo "image\zone\$_"); To = $_ } })
  $o += @('Cargo.toml', 'Cargo.lock', 'crates/sync/Cargo.toml' | ForEach-Object { @{ From = (Join-Path $Repo $_); To = "sync/$_" } })
  $src = Join-Path $Repo 'crates\sync\src'
  $o += @(Get-ChildItem -File -Recurse -Path $src -Filter '*.rs' | Sort-Object FullName | ForEach-Object {
      @{ From = $_.FullName; To = "sync/crates/sync/src/$($_.FullName.Substring($src.Length + 1).Replace('\', '/'))" } })
  return $o
}
function Sync-Hash {
  $all = (Sync-Files | ForEach-Object { "$($_.To) $(Sha256-Hex (Lf-Bytes $_.From))" }) -join "`n"
  return Sha256-Hex $Utf8.GetBytes($all)
}
# Push-Sync: into the VM; the first error, or nothing
function Push-Sync([string]$sock) {
  foreach ($f in @(Sync-Files)) {
    $e = Push-File $sock $f.From "/opt/sekivm/image/$($f.To)"
    if ($e) { return "$($f.To): $e" }
  }
  return ''
}
# Sync-Rows: crates\cli\tests\live_sync.rs runs the CLI under test against the running VMs and prints
# the rows. SVM_SYNC_FILES: how many small files sync.many takes each way
function Sync-Rows {
  $want = @('refused', 'start', 'both-ways', 'conflict', 'hostile', 'question', 'many', 'stop', 'zone-folder')
  $cargo = Get-Command cargo.exe -ErrorAction SilentlyContinue
  $o = 'no cargo.exe to build the test with'
  if ($cargo) {
    $env:SEKIMORE_VM_EXE = $SekimoreVm
    Push-Location $Repo
    try { $o = (Native $cargo.Source @('test', '--locked', '-p', 'sekimore-vm', '--test', 'live_sync', '--', '--ignored', '--nocapture')).Out } finally { Pop-Location; $env:SEKIMORE_VM_EXE = $null }
  }
  $seen = @()
  foreach ($l in ($o -split "`r?`n")) {
    if ($l -match 'ROW sync\.(\S+) (PASS|FAIL|INFO) (.*)$') { $seen += $Matches[1]; Row "sync.$($Matches[1])" $Matches[2] $Matches[3] }
  }
  foreach ($k in @($want | Where-Object { $seen -notcontains $_ })) {
    Row "sync.$k" 'FAIL' "not checked: $(Oneline $o.Substring([Math]::Max(0, $o.Length - 400)))"
  }
}
