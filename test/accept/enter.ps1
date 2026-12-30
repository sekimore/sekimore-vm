<#
exec and shell (enter.*): the guest agent's source for the zone VM's image (image\zone\agent.sh
builds it there), and the rows. Dot-sourced by accept-gw.ps1, which has the helpers. ASCII only.
#>
# Agent-Files: each file of the agent's source, and its place next to the image script
function Agent-Files {
  $o = @(@{ From = (Join-Path $Repo 'image\zone\agent.sh'); To = 'agent.sh' },
    @{ From = (Join-Path $Repo 'image\zone\layer.sh'); To = 'layer.sh' })
  $o += @(Get-ChildItem -File (Join-Path $Repo 'image\zone\layer') | Sort-Object Name | ForEach-Object { @{ From = $_.FullName; To = "layer/$($_.Name)" } })
  foreach ($c in @('proto', 'guest-agent')) {
    $o += @(Get-ChildItem -File (Join-Path $Repo "crates\$c\src\*.rs") | Sort-Object Name | ForEach-Object { @{ From = $_.FullName; To = "agent/$c/$($_.Name)" } })
  }
  return $o
}
# Agent-Hash: changes with any of them
function Agent-Hash {
  $all = (Agent-Files | ForEach-Object { "$($_.To) $(Sha256-Hex (Lf-Bytes $_.From))" }) -join "`n"
  return Sha256-Hex $Utf8.GetBytes($all)
}
# Push-Agent: into the VM; the first error, or nothing
function Push-Agent([string]$sock) {
  foreach ($f in @(Agent-Files)) {
    $e = Push-File $sock $f.From "/opt/sekivm/image/$($f.To)"
    if ($e) { return "$($f.To): $e" }
  }
  return ''
}
# Enter-Rows: crates\cli\tests\live.rs runs the CLI under test against the running VMs, shell in a
# pseudo console, and prints the rows
function Enter-Rows {
  $want = @('exec.sandbox', 'exec.trusted', 'exec.bytes', 'exec.arguments', 'exec.codes', 'exec.root', 'exec.killed', 'way-in', 'shell', 'shell.closed', 'time')
  $cargo = Get-Command cargo.exe -ErrorAction SilentlyContinue
  $o = 'no cargo.exe to build the test with'
  if ($cargo) {
    # a debug build: the running daemon holds target\release\sekimore-vm.exe
    $env:SEKIMORE_VM_EXE = $SekimoreVm
    Push-Location $Repo
    try { $r = Native $cargo.Source @('test', '--locked', '-p', 'sekimore-vm', '--test', 'live', '--', '--ignored', '--nocapture') } finally { Pop-Location; $env:SEKIMORE_VM_EXE = $null }
    $o = $r.Out
  }
  $seen = @()
  foreach ($l in ($o -split "`r?`n")) {
    if ($l -match 'ROW enter\.(\S+) (PASS|FAIL|INFO) (.*)$') { $seen += $Matches[1]; Row "enter.$($Matches[1])" $Matches[2] $Matches[3] }
  }
  foreach ($k in @($want | Where-Object { $seen -notcontains $_ })) {
    Row "enter.$k" 'FAIL' "not checked: $(Oneline $o.Substring([Math]::Max(0, $o.Length - 400)))"
  }
}
