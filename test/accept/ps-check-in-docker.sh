#!/bin/bash
# Static checks of every .ps1 here in Linux PowerShell (it cannot run here: OpenVMM and WHP are
# Windows only): it parses, has no syntax Windows PowerShell 5.1 lacks (&&, ||, ternary, ??,
# ?.), is ASCII (5.1 reads a file without a BOM as ANSI), has LF line ends, spells every variable
# one way (PowerShell ignores case: $r and $R are one variable) and assigns no automatic variable.
# Needs docker; downloads PowerShell 7.5.4 for Linux (sha256 checked) into ~/.cache.
#   bash test/accept/ps-check-in-docker.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
die() { echo "ps-check-in-docker: $*" >&2; exit 1; }
PS_VER=7.5.4
case $(uname -m) in
  x86_64) a=x64; sum=1fd7983fe56ca9e6233f126925edb24bf6b6b33e356b69996d925c4db94e2fef ;;
  aarch64|arm64) a=arm64; sum=4b32d4cb86a43dfb83d5602d0294295bf22fafbf9e0785d1aaef81938cda92f8 ;;
  *) die "no PowerShell build for $(uname -m)" ;;
esac
cache=${XDG_CACHE_HOME:-$HOME/.cache}/sekimore-vm
tgz=$cache/powershell-$PS_VER-linux-$a.tar.gz
if [ ! -f "$tgz" ]; then
  mkdir -p "$cache"
  curl -fsSL --retry 3 -o "$tgz.part" "https://github.com/PowerShell/PowerShell/releases/download/v$PS_VER/powershell-$PS_VER-linux-$a.tar.gz" \
    || die "download failed"
  [ "$(sha256sum "$tgz.part" | cut -d' ' -f1)" = "$sum" ] || { rm -f "$tgz.part"; die "sha256 mismatch"; }
  mv "$tgz.part" "$tgz"
fi
ctx=$(mktemp -d); trap 'rm -rf "$ctx"' EXIT
cp "$tgz" "$ctx/pwsh.tgz"
printf 'FROM debian:trixie\nADD pwsh.tgz /opt/pwsh/\nRUN chmod +x /opt/pwsh/pwsh\nENV DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1 POWERSHELL_TELEMETRY_OPTOUT=1\n' > "$ctx/Dockerfile"
docker build -q -t sekimore-vm-pwsh "$ctx" >/dev/null || die "docker build"
fails=0
for f in "$here"/*.ps1; do
  n=$(basename "$f")
  if LC_ALL=C grep -nP '[^\x00-\x7F]' "$f"; then echo "FAIL  $n is not ASCII"; fails=$((fails + 1)); else echo "ok    $n is ASCII"; fi
  if grep -q $'\r' "$f"; then echo "FAIL  $n has CR"; fails=$((fails + 1)); else echo "ok    $n has LF line ends"; fi
done
cat > "$ctx/check.ps1" <<'PS'
$ErrorActionPreference = 'Stop'
$bad = 0
function Parse([string]$path) {
  $tokens = $null; $errs = $null
  $ast = [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$tokens, [ref]$errs)
  $n = Split-Path -Leaf $path
  if ($errs.Count -gt 0) { $errs | ForEach-Object { Write-Host "FAIL  $n parse: $($_.Extent.StartLineNumber): $($_.Message)" }; $script:bad++ }
  else { Write-Host "ok    $n parses" }
  return $ast
}
$asts = @{}
foreach ($n in @(Get-ChildItem /k/*.ps1 | ForEach-Object { $_.Name })) { $asts[$n] = Parse "/k/$n" }
foreach ($n in $asts.Keys) {
  $ast = $asts[$n]
  $new = $ast.FindAll({ param($a)
      $a -is [System.Management.Automation.Language.PipelineChainAst] -or
      $a -is [System.Management.Automation.Language.TernaryExpressionAst] -or
      ($a -is [System.Management.Automation.Language.BinaryExpressionAst] -and $a.Operator -eq 'QuestionQuestion') -or
      ($a -is [System.Management.Automation.Language.MemberExpressionAst] -and $a.NullConditional) }, $true)
  if ($new.Count -gt 0) { $new | ForEach-Object { Write-Host "FAIL  $n not in 5.1: line $($_.Extent.StartLineNumber): $($_.Extent.Text)" }; $bad++ }
  else { Write-Host "ok    $n has no PowerShell 7-only syntax" }
  $auto = @('args', 'input', 'host', 'pid', 'home', 'error', 'matches', 'this', 'psitem', 'event', 'sender', 'myinvocation',
    'profile', 'pwd', 'psboundparameters', 'executioncontext', 'foreach', 'switch', 'ofs', 'stacktrace', 'iswindows', 'islinux', 'ismacos')
  $assigned = $ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.AssignmentStatementAst] }, $true) |
    ForEach-Object { $_.Left.FindAll({ param($b) $b -is [System.Management.Automation.Language.VariableExpressionAst] }, $true) }
  $assigned += $ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.ForEachStatementAst] }, $true) | ForEach-Object { $_.Variable }
  $assigned += $ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.ParameterAst] }, $true) | ForEach-Object { $_.Name }
  $hit = @($assigned | Where-Object { $_ -and $auto -contains $_.VariablePath.UserPath.ToLowerInvariant() } | ForEach-Object { "line $($_.Extent.StartLineNumber): `$$($_.VariablePath.UserPath)" })
  if ($hit.Count -gt 0) { Write-Host "FAIL  $n assigns an automatic variable: $($hit -join ', ')"; $bad++ }
  else { Write-Host "ok    $n assigns no automatic variable" }
}
# one spelling per variable, over each script together with what it dot-sources (accept.ps1 only lib.ps1, accept-gw.ps1 all the others)
foreach ($n in @('accept.ps1', 'accept-gw.ps1')) {
  $with = @(if ($n -eq 'accept.ps1') { $asts[$n]; $asts['lib.ps1'] } else { $asts.Keys | Where-Object { $_ -ne 'accept.ps1' } | ForEach-Object { $asts[$_] } })
  $vars = $with | ForEach-Object { $_.FindAll({ param($a) $a -is [System.Management.Automation.Language.VariableExpressionAst] }, $true) }
  $spell = @{}
  foreach ($v in $vars) {
    $vn = $v.VariablePath.UserPath
    if ($vn -match ':') { $vn = $vn.Substring($vn.IndexOf(':') + 1); if ($v.VariablePath.UserPath -notmatch '^script:') { continue } }
    $k = $vn.ToLowerInvariant()
    if (-not $spell.ContainsKey($k)) { $spell[$k] = New-Object System.Collections.Generic.HashSet[string] ([StringComparer]::Ordinal) }
    $null = $spell[$k].Add($vn)
  }
  $clash = @($spell.GetEnumerator() | Where-Object { $_.Value.Count -gt 1 } | ForEach-Object { ($_.Value | Sort-Object) -join '/' })
  if ($clash.Count -gt 0) { Write-Host "FAIL  $n + lib.ps1: one variable, several spellings (PowerShell ignores case): $($clash -join ', ')"; $bad++ }
  else { Write-Host "ok    $n + lib.ps1: every variable has one spelling ($($spell.Count) names)" }
}
$ast = $asts['accept.ps1']
# the deny probes: a list of 3-element lists, not one flat list
$p = $ast.Find({ param($a) $a -is [System.Management.Automation.Language.AssignmentStatementAst] -and $a.Left.Extent.Text -eq '$probes' }, $true)
# returned with a leading comma, so the pipeline does not unroll the outer list
$probes = Invoke-Expression ('$x = ' + $p.Right.Extent.Text + '; , $x')
if ($probes.Count -eq 1 -and $probes[0].Count -eq 3) { Write-Host 'ok    the probe list holds one probe of three fields' }
else { Write-Host "FAIL  the probe list is $($probes.Count) items"; $bad++ }
# a used zone is refused, and no file changes
. /k/lib.ps1
$z = '/tmp/zone'; $null = New-Item -ItemType Directory $z
foreach ($t in @(@('no disk', @(), 'new', $false), @('an unfinished one', @('disk.raw'), 'new', $false), @('a finished one of another recipe', @('disk.raw', 'provisioned.ok', 'recipe.txt'), 'new', $true), @('the same recipe', @(), 'old', $false))) {
  foreach ($f in $t[1]) { [IO.File]::WriteAllText("$z/$f", "old`n") }
  $before = @(Get-ChildItem $z | ForEach-Object { "$($_.Name) $($_.LastWriteTimeUtc.Ticks) $($_.Length)" }) -join ','
  $said = ''; try { Keep-Zone $z $t[2] } catch { $said = "$_" }
  $after = @(Get-ChildItem $z | ForEach-Object { "$($_.Name) $($_.LastWriteTimeUtc.Ticks) $($_.Length)" }) -join ','
  if (($said -match 'deletes everything in the zone.*disk\.raw.*-Reprovision') -eq $t[3] -and $after -eq $before) { Write-Host "ok    Keep-Zone: $($t[0])" }
  else { Write-Host "FAIL  Keep-Zone: $($t[0]): '$said', files $before, then $after"; $bad++ }
}
# a rows file runs in a scope of its own (Rows-File's &): $script: there is not accept-gw.ps1's
foreach ($n in @($asts.Keys | Where-Object { $_ -like 'rows-*.ps1' } | Sort-Object)) {
  $s = @($asts[$n].FindAll({ param($a) $a -is [System.Management.Automation.Language.VariableExpressionAst] -and $a.VariablePath.UserPath -match '^script:' }, $true) | ForEach-Object { "line $($_.Extent.StartLineNumber): $($_.Extent.Text)" })
  if ($s.Count -gt 0) { Write-Host "FAIL  $n uses its own scope for accept-gw.ps1's: $($s -join ', ')"; $bad++ } else { Write-Host "ok    $n uses no `$script:" }
}
# with accept-gw.ps1's own lines: the addresses that rows-deny.ps1 adds get to the tool that masks them
$gw = $asts['accept-gw.ps1']
$parts = @(
  $gw.Find({ param($a) $a -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq 'Rows-File' }, $true)
  $gw.Find({ param($a) $a -is [System.Management.Automation.Language.AssignmentStatementAst] -and $a.Left.Extent.Text -eq '$Masks' }, $true)
  $gw.Find({ param($a) $a -is [System.Management.Automation.Language.AssignmentStatementAst] -and $a.Left.Extent.Text -eq '$m' -and $a.Right.Extent.Text -match '<profile>' }, $true)
  $asts['rows-deny.ps1'].Find({ param($a) $a -is [System.Management.Automation.Language.InvokeMemberExpressionAst] -and $a.Expression.Extent.Text -eq '$Masks' }, $true)
)
if (@($parts | Where-Object { $_ }).Count -ne 4) { Write-Host 'FAIL  masks: accept-gw.ps1 or rows-deny.ps1 changed, this check does not find its lines'; $bad++ }
else {
  $null = New-Item -ItemType Directory /tmp/masks
  $added = '$denyHost = "192.0.2.7"; $denyLan = "192.0.2.1"; ' + $parts[3].Extent.Text + '; Row "x" "PASS" "x"'
  [IO.File]::WriteAllText('/tmp/masks/rows-x.ps1', $added)
  $main = 'Set-StrictMode -Version 2; $ErrorActionPreference = "Stop"; $Rows = "/tmp/masks/rows"; Set-Content $Rows "head"; function Row($a, $b, $c) { Add-Content $Rows "$a $b $c" }' + "`n" +
    (($parts[0..1] | ForEach-Object { $_.Extent.Text }) -join "`n") + "`nRows-File 'rows-x.ps1'`n" + $parts[2].Extent.Text + "`n" + '($m -join " ") + " | " + ((Get-Content $Rows) -join ", ")'
  [IO.File]::WriteAllText('/tmp/masks/main.ps1', $main)
  $said = @(& /tmp/masks/main.ps1) -join ' / '
  if ($said -match '-mask 192\.0\.2\.7=<host-lan> -mask 192\.0\.2\.1=<lan-gateway> \| head, x PASS x$') { Write-Host 'ok    the addresses a rows file adds are masked' }
  else { Write-Host "FAIL  the addresses a rows file adds are not masked: $said"; $bad++ }
}
# sizes.ps1's copy of a VM has the disk's record, and an `up` that failed is told in its own words
Set-StrictMode -Version Latest
foreach ($f in $asts['sizes.ps1'].FindAll({ param($a) $a -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -in 'Sz-Copy', 'Sz-Status' }, $true)) { . ([scriptblock]::Create($f.Extent.Text)) }
$Disks = '/tmp/disks'; $SzDisks = '/tmp/sizes'; $Tool = 'tool'
function Native($exe, $argv) { return [pscustomobject]@{ Code = 0; Out = '' } }
$null = New-Item -ItemType Directory "$Disks/zone/boot", "$Disks/gw"
[IO.File]::WriteAllText("$Disks/zone/sizes.json", 'record'); [IO.File]::WriteAllText("$Disks/zone/boot/kernel", 'k')
foreach ($v in 'gw', 'zone') { Sz-Copy ([pscustomobject]@{ Name = $v; Disk = '20G' }) }
$got = @(Get-ChildItem -Recurse -File $SzDisks | ForEach-Object { $_.FullName.Substring(11) } | Sort-Object) -join ' '
if ($got -eq 'zone/boot/kernel zone/sizes.json') { Write-Host 'ok    Sz-Copy: the record of the disk and the boot files go with it' }
else { Write-Host "FAIL  Sz-Copy: '$got'"; $bad++ }
function Get-Status { return [pscustomobject]@{ vms = @() } }
$said = ''; try { $null = Sz-Status ([pscustomobject]@{ Code = 1; Out = 'why not' }) } catch { $said = "$_" }
if ($said -match 'exited 1: why not') { Write-Host 'ok    Sz-Status: a failed up is told in its own words' }
else { Write-Host "FAIL  Sz-Status: '$said'"; $bad++ }
exit $bad
PS
docker run --rm -v "$here:/k:ro" -v "$ctx/check.ps1:/check.ps1:ro" sekimore-vm-pwsh /opt/pwsh/pwsh -NoProfile -File /check.ps1 || fails=$((fails + $?))
[ "$fails" -eq 0 ] && echo "ps-check: all ok" || { echo "ps-check: $fails failed"; exit 1; }
