# Measurement branch of Issue #80, last commit: removes the disk copies its runs made
# (vm-gw80 in the kit's work folder). Runs nothing else.
param([switch]$FetchOpenVmm, [switch]$Reprovision)
$ErrorActionPreference = 'Stop'
$d = Join-Path $env:LOCALAPPDATA 'sekimore-vm-accept\vm-gw80'
$was = Test-Path $d
if ($was) { Remove-Item -Recurse -Force $d }
$res = if (Test-Path $d) { 'FAIL' } else { 'PASS' }
$o = Join-Path $PSScriptRoot 'results\cleanup'
New-Item -ItemType Directory -Force -Path $o | Out-Null
$left = @(Get-ChildItem (Join-Path $env:LOCALAPPDATA 'sekimore-vm-accept') | ForEach-Object { $_.Name }) -join ', '
[IO.File]::WriteAllText((Join-Path $o 'summary.md'), "| cleanup | $res | vm-gw80 was there: $was; now in the work folder: $left |`n")
