# A person's approval of a project's rules (Issue #97), run by accept-gw.ps1 through Rows-File:
# `sekimore-vm approve` on the host, the gateway's rules as the zones feel them. The gateway takes
# the image's own rules again at the end.

$ApDir = Join-Path $Work 'approve'
New-Item -ItemType Directory -Force $ApDir | Out-Null
$ApFile = Join-Path $ApDir 'config.yml'
# not the settings of the person whose machine this is
$ApOldConfig = $env:SEKIMORE_VM_CONFIG
$env:SEKIMORE_VM_CONFIG = Join-Path $ApDir 'settings.toml'

function Ap-Id([string]$out) { if ($out -match '--id ([0-9a-f]{12})') { return $Matches[1] }; return 'none' }
# what each zone gets: the allowed host, the host of trusted only, the denied one
function Ap-Dns {
  $s = @()
  foreach ($zone in @(@('sandbox', $GA), @('trusted', $GB))) {
    foreach ($name in @($AllowHost, $TrustedOnlyHost, $DeniedHost)) {
      $a = Zn "dns $($zone[1]) $name" 30
      $s += "$($zone[0]) $name $(if ($a -match '^ok rcode=0 answers=\d') { 'yes' } elseif ($a -match '^ok rcode=3') { 'no' } else { 'closed' })"
    }
  }
  return $s -join ', '
}
function Ap-Want([string]$allow, [string]$only, [string]$onlyTrusted, [string]$denied) {
  return "sandbox $AllowHost $allow, sandbox $TrustedOnlyHost $only, sandbox $DeniedHost $denied, trusted $AllowHost $allow, trusted $TrustedOnlyHost $onlyTrusted, trusted $DeniedHost $denied"
}

$null = Ex 'gw' 'cp -p /etc/sekimore-gw/gateway.yml /etc/sekimore-gw/gateway.yml.accept'
try {
  $yml = "name: accept`nallow_domains:`n  - $AllowHost`ntrusted:`n  add: [$TrustedOnlyHost]`n"
  [IO.File]::WriteAllText($ApFile, $yml, $Utf8)
  $was = Ap-Dns
  $r = Svm @('approve', 'accept', '--file', $ApFile)
  $id = Ap-Id $r.Out
  $dns = Ap-Dns
  $ok = $r.Code -eq 1 -and $r.Out -match 'both zones +allow_domains +\S+ +\(line 3\)' -and $r.Out -match 'trusted +trusted\.add' -and $r.Out -match 'not supported yet' -and $id -ne 'none' -and $dns -eq $was
  Row 'rules.look' $(if ($ok) { 'PASS' } else { 'FAIL' }) "without a terminal: exit $($r.Code), the changes and the version ($id) are shown, the zones get what they got before: $dns; $($r.Out)"

  $t0 = Get-Date
  $r = Svm @('approve', 'accept', '--file', $ApFile, '--id', $id)
  $secs = ((Get-Date) - $t0).TotalSeconds
  $dns = Ap-Dns
  $h = Zn "https $SB $AllowHost $ip" 30
  $inForce = "rules sandbox +accept $id in force\nrules trusted +accept $id in force"
  $ok = $r.Code -eq 0 -and $r.Out -match $inForce -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no') -and $h -match '^ok [23]\d\d'
  Row 'rules.approve' $(if ($ok) { 'PASS' } else { 'FAIL' }) ("in force {0:N1}s later: {1}; sandbox https {2}; exit {3}" -f $secs, $dns, $h, $r.Code)

  [IO.File]::WriteAllText($ApFile, $yml.Replace("  - $AllowHost", "  - $AllowHost`n  - $DeniedHost"), $Utf8)
  $r = Svm @('status')
  $dns = Ap-Dns
  $ok = $r.Out -match $inForce -and $r.Out -match 'waits for you: sekimore-vm approve accept' -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.request' $(if ($ok) { 'PASS' } else { 'FAIL' }) "the project's file now asks for $DeniedHost, nobody approved it: $dns; status: $($r.Out)"

  $r = Svm @('restart', 'gw')
  $dns = Ap-Dns
  $ok = $r.Code -eq 0 -and $r.Out -match $inForce -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.restart-gw' $(if ($ok) { 'PASS' } else { 'FAIL' }) "after restart gw the approved version is in force again, nobody asked: exit $($r.Code), $dns"

  $null = Ex 'gw' 'systemctl kill -s KILL sekimore-gw; sleep 3; systemctl start sekimore-gw' 40
  $s1 = Svm @('status')
  $dns = Ap-Dns
  $r = Svm @('up')
  $dns2 = Ap-Dns
  $ok = $s1.Out -match "closed; accept $id is approved, not in force: run up" -and $dns -notmatch ' yes' -and $r.Code -eq 0 -and $r.Out -match $inForce -and $dns2 -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.gateway-crash' $(if ($ok) { 'PASS' } else { 'FAIL' }) "after the gateway was killed the zones are closed and status says so: $dns; after up: $dns2"

  $r = Svm @('approve', 'accept', '--withdraw')
  $dns = Ap-Dns
  Row 'rules.withdraw' $(if ($r.Code -eq 0 -and $dns -notmatch ' yes') { 'PASS' } else { 'FAIL' }) "withdrawn: $dns; $($r.Out)"
} finally {
  $null = Svm @('approve', '--withdraw')
  $null = Ex 'gw' 'mv /etc/sekimore-gw/gateway.yml.accept /etc/sekimore-gw/gateway.yml; systemctl restart sekimore-gw' 60
  $env:SEKIMORE_VM_CONFIG = $ApOldConfig
}
$h = ''
for ($i = 0; $i -lt 20 -and $h -notmatch '^ok [23]\d\d'; $i++) { $h = Zn "https $SB $AllowHost $ip" 30 }
Row 'rules.back' $(if ($h -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "the image's own rules again: sandbox reaches https://$AllowHost/: $h"
