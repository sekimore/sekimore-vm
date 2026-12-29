#!/bin/bash
# Static checks of run.ps1 in Linux PowerShell (it cannot run here: OpenVMM, WHP, CIM and the
# Windows tools are Windows only):
#   - it parses, has no syntax Windows PowerShell 5.1 lacks (&&, ||, ternary, ??, ?.), is ASCII
#     (5.1 reads a file without a BOM as ANSI) and has LF line ends (.gitattributes)
#   - Quote-Arg, taken from the script, quotes arguments so that the Windows command-line rules
#     (CommandLineToArgvW) read them back unchanged: paths with spaces, quotes, trailing
#     backslashes, the empty string
# Needs docker; downloads PowerShell 7.5.4 for Linux (sha256 checked) into ~/.cache.
#   bash test/ps-check-in-docker.sh
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
die() { echo "ps-check-in-docker: $*" >&2; exit 1; }
PS_VER=7.5.4
case $(uname -m) in
  x86_64) a=x64; sum=1fd7983fe56ca9e6233f126925edb24bf6b6b33e356b69996d925c4db94e2fef ;;
  aarch64|arm64) a=arm64; sum=4b32d4cb86a43dfb83d5602d0294295bf22fafbf9e0785d1aaef81938cda92f8 ;;
  *) die "no PowerShell build for $(uname -m)" ;;
esac
cache=${XDG_CACHE_HOME:-$HOME/.cache}/sekimore-vm-spike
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
docker build -q -t spike-pwsh "$ctx" >/dev/null || die "docker build"
fails=0
if LC_ALL=C grep -nP '[^\x00-\x7F]' "$here/run.ps1"; then echo "FAIL  run.ps1 is not ASCII"; fails=$((fails + 1)); else echo "ok    run.ps1 is ASCII"; fi
if grep -q $'\r' "$here/run.ps1"; then echo "FAIL  run.ps1 has CR"; fails=$((fails + 1)); else echo "ok    run.ps1 has LF line ends"; fi
cat > "$ctx/check.ps1" <<'PS'

$ErrorActionPreference = 'Stop'
$bad = 0
$tokens = $null; $errs = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile('/k/run.ps1', [ref]$tokens, [ref]$errs)
if ($errs.Count -gt 0) { $errs | ForEach-Object { Write-Host "FAIL  parse: $($_.Extent.StartLineNumber): $($_.Message)" }; $bad++ }
else { Write-Host 'ok    run.ps1 parses' }
$new = $ast.FindAll({ param($a)
    $a -is [System.Management.Automation.Language.PipelineChainAst] -or
    $a -is [System.Management.Automation.Language.TernaryExpressionAst] -or
    ($a -is [System.Management.Automation.Language.BinaryExpressionAst] -and $a.Operator -eq 'QuestionQuestion') -or
    ($a -is [System.Management.Automation.Language.MemberExpressionAst] -and $a.NullConditional) }, $true)
if ($new.Count -gt 0) { $new | ForEach-Object { Write-Host "FAIL  not in 5.1: line $($_.Extent.StartLineNumber): $($_.Extent.Text)" }; $bad++ }
else { Write-Host 'ok    no PowerShell 7-only syntax' }
# PowerShell variables are case-insensitive: $r and $R are one variable (commit 94b9443 fixed one
# that clobbered the results folder). Every name must be spelled one way.
$vars = $ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.VariableExpressionAst] }, $true)
$spell = @{}
foreach ($v in $vars) {
  $n = $v.VariablePath.UserPath
  if ($n -match ':') { continue }   # $env:X, $script:x
  $k = $n.ToLowerInvariant()
  if (-not $spell.ContainsKey($k)) { $spell[$k] = New-Object System.Collections.Generic.HashSet[string] ([StringComparer]::Ordinal) }
  $null = $spell[$k].Add($n)
}
# GetEnumerator: indexing $spell inside a pipeline over $spell.Keys returned nothing, so the check
# passed with $r and $R both in run.ps1
$clash = @($spell.GetEnumerator() | Where-Object { $_.Value.Count -gt 1 } | ForEach-Object { ($_.Value | Sort-Object) -join '/' })
if ($clash.Count -gt 0) { Write-Host "FAIL  one variable, several spellings (PowerShell ignores case): $($clash -join ', ')"; $bad++ }
else { Write-Host "ok    every variable has one spelling ($($spell.Count) names)" }
# assigning to an automatic variable ($input, $host, $args, $matches, ...) breaks it or fails
$auto = @('args', 'input', 'host', 'pid', 'home', 'error', 'matches', 'this', 'psitem', 'event', 'sender', 'myinvocation',
  'profile', 'pwd', 'psboundparameters', 'executioncontext', 'foreach', 'switch', 'ofs', 'stacktrace', 'iswindows', 'islinux', 'ismacos')
$assigned = $ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.AssignmentStatementAst] }, $true) |
  ForEach-Object { $_.Left.FindAll({ param($b) $b -is [System.Management.Automation.Language.VariableExpressionAst] }, $true) }
$assigned += $ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.ForEachStatementAst] }, $true) | ForEach-Object { $_.Variable }
$assigned += $ast.FindAll({ param($a) $a -is [System.Management.Automation.Language.ParameterAst] }, $true) | ForEach-Object { $_.Name }
$hit = @($assigned | Where-Object { $_ -and $auto -contains $_.VariablePath.UserPath.ToLowerInvariant() } | ForEach-Object { "line $($_.Extent.StartLineNumber): `$$($_.VariablePath.UserPath)" })
if ($hit.Count -gt 0) { Write-Host "FAIL  assigns an automatic variable: $($hit -join ', ')"; $bad++ }
else { Write-Host 'ok    no automatic variable assigned' }
$f = $ast.Find({ param($a) $a -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq 'Quote-Arg' }, $true)
Invoke-Expression $f.Extent.Text
# the reference: a C-runtime style parse of the quoted line (CommandLineToArgvW rules)
function Split-Win([string]$s) {
  $out = @(); $i = 0; $n = $s.Length
  while ($i -lt $n) {
    while ($i -lt $n -and $s[$i] -eq ' ') { $i++ }
    if ($i -ge $n) { break }
    $cur = ''; $inq = $false
    while ($i -lt $n -and ($inq -or $s[$i] -ne ' ')) {
      $bs = 0
      while ($i -lt $n -and $s[$i] -eq '\') { $bs++; $i++ }
      if ($i -lt $n -and $s[$i] -eq '"') {
        $cur += '\' * [math]::Floor($bs / 2)
        if ($bs % 2 -eq 1) { $cur += '"' } else { $inq = -not $inq }
        $i++
      } else { $cur += '\' * $bs; if ($i -lt $n -and ($inq -or $s[$i] -ne ' ')) { $cur += $s[$i]; $i++ } }
    }
    $out += ,$cur
  }
  return ,$out
}
$cases = @('plain', 'file:C:\Users\A B\vm\disk.raw,pcie_port=rp0', 'C:\dir with space\', 'say "hi"', 'a\"b', '', 'tail\\', 'firmware=C:\x y\MSVM.fd,default_boot_always_attempt')
$line = ($cases | ForEach-Object { Quote-Arg $_ }) -join ' '
$back = Split-Win $line
$ok = ($back.Count -eq $cases.Count)
for ($k = 0; $ok -and $k -lt $cases.Count; $k++) { if ($back[$k] -cne $cases[$k]) { $ok = $false; Write-Host "  [$k] '$($cases[$k])' -> '$($back[$k])'" } }
if ($ok) { Write-Host 'ok    Quote-Arg round-trips (spaces, quotes, trailing backslashes, empty)' } else { Write-Host "FAIL  Quote-Arg: $line"; $bad++ }
# Find-OpenVmm, taken from the script: the CI artifact's zip in Downloads is unpacked once into
# the work dir, again only when the zip changes; -OpenVmm wins; nothing found is one clear error
# the Archive module's localized strings fail to load in globalization-invariant mode (not an error on Windows)
$ErrorActionPreference = 'Continue'; Import-Module Microsoft.PowerShell.Archive 2>$null; $ErrorActionPreference = 'Stop'
$tmpRoot = Join-Path ([IO.Path]::GetTempPath()) "find-openvmm-$PID"
$env:USERPROFILE = Join-Path $tmpRoot 'profile'
$Work = Join-Path $tmpRoot 'work'; $Here = Join-Path $tmpRoot 'kit'
$zbin = [IO.Path]::Combine($tmpRoot, 'z', 'bin')
$dls = Join-Path $env:USERPROFILE 'Downloads'
$artifact = Join-Path $dls 'x64-windows-openvmm.zip'
$Utf8 = New-Object System.Text.UTF8Encoding $false
$notes = New-Object System.Collections.Generic.List[string]
function Note([string]$m) { $notes.Add($m) }
function Die([string]$m) { throw "run.ps1: $m" }
$null = New-Item -ItemType Directory -Force -Path $dls, $Work, $Here, $zbin
[IO.File]::WriteAllText((Join-Path $zbin 'openvmm.exe'), 'x')
Compress-Archive -Path $zbin -DestinationPath $artifact
foreach ($fn in @('Find-OpenVmm', 'Zip-Commit', 'Commit-Matches')) {
  $f = $ast.Find({ param($a) $a -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq $fn }, $true)
  Invoke-Expression $f.Extent.Text
}
$got1 = Find-OpenVmm '' 'amd64'
$got2 = Find-OpenVmm '' 'amd64'
$want = [IO.Path]::Combine($Work, 'openvmm', 'x64-windows-openvmm', 'bin', 'openvmm.exe')
if ($got1 -eq $want -and $got2 -eq $want -and $notes.Count -eq 1) { Write-Host 'ok    Find-OpenVmm unpacks the artifact zip from Downloads, once' }
else { Write-Host "FAIL  Find-OpenVmm: '$got1' '$got2' (want '$want'), notes: $($notes -join '; ')"; $bad++ }
(Get-Item $artifact).LastWriteTimeUtc = (Get-Date).ToUniversalTime().AddMinutes(5)
$null = Find-OpenVmm '' 'amd64'
if ($notes.Count -eq 2) { Write-Host 'ok    Find-OpenVmm unpacks again when the zip changes' } else { Write-Host 'FAIL  Find-OpenVmm did not unpack the changed zip'; $bad++ }
$given = Join-Path $zbin 'openvmm.exe'
if ((Find-OpenVmm $given 'amd64') -eq $given) { Write-Host 'ok    Find-OpenVmm takes -OpenVmm as given' } else { Write-Host 'FAIL  Find-OpenVmm ignored -OpenVmm'; $bad++ }
# the fork's artifact (files at the zip's root, COMMIT.txt beside openvmm.exe), newer than the upstream one:
# -OpenVmmFork takes it, a run without the switch keeps upstream's
$forkSrc = Join-Path $tmpRoot 'fz'
$null = New-Item -ItemType Directory -Force -Path $forkSrc
[IO.File]::WriteAllText((Join-Path $forkSrc 'openvmm.exe'), 'y')
[IO.File]::WriteAllText((Join-Path $forkSrc 'COMMIT.txt'), "abc123`r`n")
$forkZip = Join-Path $dls 'x64-windows-openvmm-sekimore.zip'
Compress-Archive -Path (Join-Path $forkSrc '*') -DestinationPath $forkZip
(Get-Item $forkZip).LastWriteTimeUtc = (Get-Date).ToUniversalTime().AddMinutes(10)
$gotUp = Find-OpenVmm '' 'amd64'
$gotFork = Find-OpenVmm '' 'amd64' $true
$wantFork = [IO.Path]::Combine($Work, 'openvmm', 'x64-windows-openvmm-sekimore', 'openvmm.exe')
if ($gotUp -eq $want -and $gotFork -eq $wantFork -and (Test-Path (Join-Path (Split-Path -Parent $gotFork) 'COMMIT.txt'))) { Write-Host 'ok    Find-OpenVmm: -OpenVmmFork takes the fork artifact, without it upstream is kept' }
else { Write-Host "FAIL  Find-OpenVmm fork: '$gotUp' (want '$want'), '$gotFork' (want '$wantFork')"; $bad++ }
# several fork downloads: -OpenVmmCommit picks by COMMIT.txt, else the newest zip; the row names it
$older = Join-Path $dls 'x64-windows-openvmm-sekimore (1).zip'
[IO.File]::WriteAllText((Join-Path $forkSrc 'COMMIT.txt'), "aaaaaaa1111`n")
[IO.File]::WriteAllText((Join-Path $forkSrc 'openvmm.exe'), 'old')
Compress-Archive -Path (Join-Path $forkSrc '*') -DestinationPath $older
(Get-Item $older).LastWriteTimeUtc = (Get-Date).ToUniversalTime().AddMinutes(-30)
$gotNew = Find-OpenVmm '' 'amd64' $true
$srcNew = $script:OvSource
$gotOld = Find-OpenVmm '' 'amd64' $true 'aaaaaaa'
$srcOld = $script:OvSource
$wantOld = [IO.Path]::Combine($Work, 'openvmm', 'x64-windows-openvmm-sekimore (1)', 'openvmm.exe')
if ($gotNew -eq $wantFork -and $gotOld -eq $wantOld -and [IO.File]::ReadAllText($gotOld) -eq 'old' -and
    $srcNew -match 'sekimore\.zip' -and $srcNew -match 'candidates:.*abc123.*aaaaaaa11' -and $srcOld -match 'sekimore \(1\)\.zip') {
  Write-Host 'ok    Find-OpenVmm: several fork zips: the newest, or the one with -OpenVmmCommit; the source names the zip and the candidates'
} else { Write-Host "FAIL  Find-OpenVmm several zips: '$gotNew' ($srcNew), '$gotOld' ($srcOld)"; $bad++ }
try { $null = Find-OpenVmm '' 'amd64' $true 'ccccccc'; Write-Host 'FAIL  Find-OpenVmm took a zip without the wanted commit'; $bad++ }
catch { if ("$_" -match 'ccccccc' -and "$_" -match 'aaaaaaa11') { Write-Host 'ok    Find-OpenVmm: no zip with -OpenVmmCommit is one line listing the candidates' } else { Write-Host "FAIL  Find-OpenVmm wanted commit: $_"; $bad++ } }
# a zip newer than what was unpacked from it is unpacked again
$n = $notes.Count
(Get-Item $older).LastWriteTimeUtc = (Get-Date).ToUniversalTime().AddMinutes(20)
$null = Find-OpenVmm '' 'amd64' $true 'aaaaaaa'
if ($notes.Count -eq $n + 1) { Write-Host 'ok    Find-OpenVmm unpacks again a zip newer than its unpacked folder' } else { Write-Host 'FAIL  Find-OpenVmm kept a stale unpacked folder'; $bad++ }
Remove-Item -Force $forkZip, $older
# the unpacked fork folders are still there: -OpenVmmFork without a zip stops, it does not take an old build
try { $got = Find-OpenVmm '' 'amd64' $true; Write-Host "FAIL  Find-OpenVmm -OpenVmmFork without a zip took '$got'"; $bad++ }
catch { if ("$_" -match 'openvmm-sekimore') { Write-Host 'ok    Find-OpenVmm -OpenVmmFork: no fork zip is one line naming its artifact (unpacked folders not taken)' } else { Write-Host "FAIL  Find-OpenVmm fork: $_"; $bad++ } }
if ((Find-OpenVmm '' 'amd64') -eq $want) { Write-Host 'ok    Find-OpenVmm: without the switch an unpacked fork folder is not taken' } else { Write-Host 'FAIL  Find-OpenVmm took a fork folder without -OpenVmmFork'; $bad++ }
Remove-Item -Recurse -Force ([IO.Path]::Combine($Work, 'openvmm', 'x64-windows-openvmm-sekimore')), ([IO.Path]::Combine($Work, 'openvmm', 'x64-windows-openvmm-sekimore (1)'))
# an arm64 host: the aarch64 zips, never the x64 ones (and an amd64 host never the aarch64 ones)
$armUp = Join-Path $dls 'aarch64-windows-openvmm.zip'
$armFork = Join-Path $dls 'aarch64-windows-openvmm-sekimore.zip'
Compress-Archive -Path $zbin -DestinationPath $armUp
[IO.File]::WriteAllText((Join-Path $forkSrc 'COMMIT.txt'), "def4567`n")
Compress-Archive -Path (Join-Path $forkSrc '*') -DestinationPath $armFork
(Get-Item $armUp).LastWriteTimeUtc = (Get-Date).ToUniversalTime().AddMinutes(30)
$gotArmUp = Find-OpenVmm '' 'arm64'
$gotArmFork = Find-OpenVmm '' 'arm64' $true
$gotX64 = Find-OpenVmm '' 'amd64'
$wantArmUp = [IO.Path]::Combine($Work, 'openvmm', 'aarch64-windows-openvmm', 'bin', 'openvmm.exe')
$wantArmFork = [IO.Path]::Combine($Work, 'openvmm', 'aarch64-windows-openvmm-sekimore', 'openvmm.exe')
if ($gotArmUp -eq $wantArmUp -and $gotArmFork -eq $wantArmFork -and $gotX64 -eq $want) { Write-Host 'ok    Find-OpenVmm: arm64 takes the aarch64 zips (upstream and fork), amd64 keeps x64' }
else { Write-Host "FAIL  Find-OpenVmm arm64: '$gotArmUp' (want '$wantArmUp'), '$gotArmFork' (want '$wantArmFork'), amd64 '$gotX64'"; $bad++ }
Remove-Item -Force $armUp, $armFork
Remove-Item -Recurse -Force ([IO.Path]::Combine($Work, 'openvmm', 'aarch64-windows-openvmm')), ([IO.Path]::Combine($Work, 'openvmm', 'aarch64-windows-openvmm-sekimore'))
Remove-Item -Recurse -Force $artifact, (Join-Path $Work 'openvmm')
try { $null = Find-OpenVmm '' 'arm64'; Write-Host 'FAIL  Find-OpenVmm found something in an empty Downloads'; $bad++ }
catch { if ("$_" -match 'aarch64-windows-openvmm') { Write-Host 'ok    Find-OpenVmm: nothing found is one line naming the artifact' } else { Write-Host "FAIL  Find-OpenVmm: $_"; $bad++ } }
Remove-Item -Recurse -Force $tmpRoot
# Test-CommitText: COMMIT.txt goes into the compare API URL; Get-ForkPin binds openvmm.exe to a commit
foreach ($fn in @('Test-CommitText', 'Get-ForkPin')) {
  $f = $ast.Find({ param($a) $a -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq $fn }, $true)
  Invoke-Expression $f.Extent.Text
}
$pinAst = $ast.Find({ param($a) $a -is [System.Management.Automation.Language.AssignmentStatementAst] -and $a.Left.Extent.Text -eq '$ForkPins' }, $true)
Invoke-Expression $pinAst.Extent.Text
$ctBad = @(@('22d0ffd', $true), @('22d0ffd75a14adfd1141e7116cdb3273d0a41d6e', $true), @('22d0ff', $false), @('22D0FFD75', $false),
  @('22d0ffd75a14adfd1141e7116cdb3273d0a41d6e0', $false), @('22d0ffd/../x', $false), @("22d0ffd`n", $false), @('', $false)) |
  Where-Object { (Test-CommitText $_[0]) -ne $_[1] } | ForEach-Object { "'$($_[0])'" }
if (@($ctBad).Count -eq 0) { Write-Host 'ok    Test-CommitText: 7 to 40 lowercase hex digits only' } else { Write-Host "FAIL  Test-CommitText: $($ctBad -join ', ')"; $bad++ }
$p1 = Get-ForkPin '22d0ffd75' 'amd64'; $p2 = Get-ForkPin '22d0ffd75' 'arm64'; $p3 = Get-ForkPin '0f89d90ec3630bea1b9c37b360d5ab3948a16948' 'arm64'; $p4 = Get-ForkPin 'abcdef0' 'amd64'
if ($p1 -and $p1.Sha256 -eq 'cfb9e4018fd4b84621a251f84d616cea58f070c7309807553e0c76178fbdfc30' -and -not $p2 -and $p3 -and -not $p3.Sha256 -and -not $p4) {
  Write-Host 'ok    Get-ForkPin: x64 22d0ffd75 pinned, aarch64 0f89d90e listed without a hash, others none'
} else { Write-Host 'FAIL  Get-ForkPin'; $bad++ }
# Get-SacState: Smart App Control's registry value -> on / off / evaluation / unknown
$f = $ast.Find({ param($a) $a -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq 'Get-SacState' }, $true)
Invoke-Expression $f.Extent.Text
$sacCases = @(@(0, 'off'), @(1, 'on'), @(2, 'evaluation'), @($null, 'unknown'), @(7, 'unknown'), @('1', 'on'), @('x', 'unknown'))
$sacBad = @($sacCases | Where-Object { (Get-SacState $_[0]) -ne $_[1] } | ForEach-Object { "$($_[0])->$(Get-SacState $_[0])" })
if ($sacBad.Count -eq 0) { Write-Host 'ok    Get-SacState: 0 off, 1 on, 2 evaluation, else unknown' } else { Write-Host "FAIL  Get-SacState: $($sacBad -join ', ')"; $bad++ }
# Get-PeArch: the PE Machine field; Get-HostArch: Win32_Processor's Architecture 12 is arm64
foreach ($fn in @('Get-PeArch', 'Get-HostArch')) {
  $f = $ast.Find({ param($a) $a -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq $fn }, $true)
  Invoke-Expression $f.Extent.Text
}
$peDir = Join-Path ([IO.Path]::GetTempPath()) "pe-$PID"
$null = New-Item -ItemType Directory -Force -Path $peDir
function New-Pe([string]$name, [int]$machine) {
  $b = New-Object byte[] 512
  $b[0] = 0x4D; $b[1] = 0x5A; $b[0x3C] = 0x80
  $b[0x80] = 0x50; $b[0x81] = 0x45; $b[0x84] = $machine -band 0xFF; $b[0x85] = $machine -shr 8
  $p = Join-Path $peDir $name; [IO.File]::WriteAllBytes($p, $b); return $p
}
$peGot = @((Get-PeArch (New-Pe 'a.exe' 0x8664)), (Get-PeArch (New-Pe 'b.exe' 0xAA64)), (Get-PeArch (New-Pe 'c.exe' 0x01C4)))
[IO.File]::WriteAllText((Join-Path $peDir 'd.exe'), 'x'); $peGot += Get-PeArch (Join-Path $peDir 'd.exe')
if (($peGot -join ',') -eq 'amd64,arm64,machine 0x01c4,not an exe') { Write-Host 'ok    Get-PeArch: amd64, arm64, other machine, not an exe' } else { Write-Host "FAIL  Get-PeArch: $($peGot -join ',')"; $bad++ }
Remove-Item -Recurse -Force $peDir
$env:PROCESSOR_ARCHITECTURE = 'AMD64'; $env:PROCESSOR_ARCHITEW6432 = $null
$h1 = Get-HostArch ([pscustomobject]@{ Architecture = 12 })
$h2 = Get-HostArch ([pscustomobject]@{ Architecture = 9 })
$env:PROCESSOR_ARCHITECTURE = 'ARM64'
$h3 = Get-HostArch ([pscustomobject]@{ Architecture = 9 })
$wantH2 = 'amd64'; if ([string][Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq 'Arm64') { $wantH2 = 'arm64' }
if ($h1 -eq 'arm64' -and $h2 -eq $wantH2 -and $h3 -eq 'arm64') { Write-Host 'ok    Get-HostArch: Win32_Processor 12 is arm64 even under an emulated x64 shell' } else { Write-Host "FAIL  Get-HostArch: $h1 $h2 $h3"; $bad++ }
if ($bad) { exit 1 }
PS
docker run --rm -v "$here:/k:ro" -v "$ctx/check.ps1:/check.ps1:ro" spike-pwsh /opt/pwsh/pwsh -NoProfile -NonInteractive -File /check.ps1 \
  || fails=$((fails + 1))
if [ $fails = 0 ]; then echo "ps-check-in-docker: all checks passed"; exit 0; fi
echo "ps-check-in-docker: $fails failed"; exit 1
