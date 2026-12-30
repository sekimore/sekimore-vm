# A person's approval of a project's rules (Issue #97), run by accept-gw.ps1 through Rows-File:
# `sekimore-vm approve` on the host, the gateway's rules as the zones feel them. The gateway takes
# the image's own rules again at the end.

$ApDir = Join-Path $Work 'approve'
New-Item -ItemType Directory -Force $ApDir | Out-Null
$ApFile = Join-Path $ApDir 'config.yml'
# not the settings of the person whose machine this is
$ApOldConfig = $env:SEKIMORE_VM_CONFIG
$env:SEKIMORE_VM_CONFIG = Join-Path $ApDir 'settings.toml'

# the whole version, as the command that is printed has it; status shows its first 12 digits
function Ap-Id([string]$out) { if ($out -match '--id ([0-9a-f]{64})(\s|$)') { return $Matches[1] }; return 'none' }
function Ap-Force([string]$v) { return "rules sandbox +accept $v in force\nrules trusted +accept $v in force" }
# what the gateway itself has, not what the CLI says: tenant, state, allowed names, approved version
function Ap-Tenants {
  $o = (Ex 'gw' 'curl -sS -m 20 --unix-socket /run/sekimore-gw/api.sock http://localhost/v1/tenants' 30).Out
  try { $t = @(($o | ConvertFrom-Json).tenants) } catch { return "not known: $o" }
  return ($t | Sort-Object name | ForEach-Object {
      $v = 'none'
      if ($_.applied) { $v = ([string]$_.applied.approval_id).Substring(0, 12) }
      "$($_.name) $($_.state) $($_.allow_domains) $v"
    }) -join ', '
}
# who has access: only this user, by a list of its own or the folder's
function Ap-Acl([string]$path, [bool]$own) {
  $me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
  $acl = Get-Acl $path
  $rules = @($acl.Access)
  $others = @($rules | Where-Object { $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value -ne $me })
  if ($rules.Count -gt 0 -and $others.Count -eq 0 -and (-not $own -or $acl.AreAccessRulesProtected)) { return 'ok' }
  return "$path`: $(($rules | ForEach-Object { "$($_.IdentityReference) $($_.FileSystemRights)" }) -join ', '); protected $($acl.AreAccessRulesProtected)"
}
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
  $ok = $r.Code -eq 1 -and $r.Out -match 'both zones +allow_domains +\S+ +\(line 3\)' -and $r.Out -match 'trusted +trusted\.add' -and $r.Out -match 'not supported yet' -and $r.Out -match 'now +sandbox open by the image' -and $r.Out -match '\nopens \d+ \(wildcards 0\)' -and $id -ne 'none' -and $dns -eq $was
  Row 'rules.look' $(if ($ok) { 'PASS' } else { 'FAIL' }) "without a terminal: exit $($r.Code), the changes and the version ($id) are shown, the zones get what they got before: $dns; $($r.Out)"

  $short = $id.Substring(0, [Math]::Min(12, $id.Length))
  $r = Svm @('approve', 'accept', '--file', $ApFile, '--id', $short)
  $t = Ap-Tenants
  $ok = $r.Code -eq 1 -and $r.Out -match 'not the one given' -and $t -notmatch $short
  Row 'rules.whole-version' $(if ($ok) { 'PASS' } else { 'FAIL' }) "the 12 digits shown approve nothing: exit $($r.Code), $($r.Out); the gateway: $t"

  $t0 = Get-Date
  $r = Svm @('approve', 'accept', '--file', $ApFile, '--id', $id)
  $secs = ((Get-Date) - $t0).TotalSeconds
  $dns = Ap-Dns
  $h = Zn "https $SB $AllowHost $ip" 30
  $inForce = Ap-Force $short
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
  $ok = $s1.Out -match "closed; accept $short is approved, not in force: run up" -and $dns -notmatch ' yes' -and $r.Code -eq 0 -and $r.Out -match $inForce -and $dns2 -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.gateway-crash' $(if ($ok) { 'PASS' } else { 'FAIL' }) "after the gateway was killed the zones are closed and status says so: $dns; after up: $dns2"

  # an entry of the person's ceiling is gone while the gateway runs on with the rules of then
  [IO.File]::WriteAllText($ApFile, $yml, $Utf8)
  [IO.File]::WriteAllText($env:SEKIMORE_VM_CONFIG, "[ceiling]`ndeny_domains = [`"$DeniedHost`"]`n", $Utf8)
  $r0 = Svm @('approve', 'accept', '--id', $id)
  [IO.File]::Delete($env:SEKIMORE_VM_CONFIG)
  $r = Svm @('up')
  $t = Ap-Tenants
  $s1 = Svm @('status')
  $r2 = Svm @('approve', 'accept', '--id', $id)
  $dns = Ap-Dns
  $ok = $r0.Code -eq 0 -and $r.Code -eq 1 -and $r.Out -match 'closed both zones' -and $t -match '^sandbox stopped 0 none, trusted stopped 0 none$' -and $s1.Out -match 'not in force: sekimore-vm approve accept' -and $r2.Code -eq 0 -and $r2.Out -match "opens the approved version $short again" -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.ceiling-gone' $(if ($ok) { 'PASS' } else { 'FAIL' }) "the ceiling is gone: up exits $($r.Code), $t; status: $($s1.Out); approved again: exit $($r2.Code), $dns"

  $dir = Join-Path $VmHome 'approvals'
  $a1 = Ap-Acl $dir $true
  $a2 = Ap-Acl (Join-Path $dir 'key') $false
  Row 'rules.key-acl' $(if ($a1 -eq 'ok' -and $a2 -eq 'ok') { 'PASS' } else { 'FAIL' }) "approvals\ and the key in it open to this user only: folder $a1, key $a2"

  # the gateway cannot be asked while its socket has another name; its rules stay in force
  $null = Ex 'gw' 'mv /run/sekimore-gw/api.sock /run/sekimore-gw/api.sock.away'
  $r = Svm @('approve', 'accept', '--withdraw')
  $null = Ex 'gw' 'mv /run/sekimore-gw/api.sock.away /run/sekimore-gw/api.sock'
  $dns = Ap-Dns
  $s1 = Svm @('status')
  $u = Svm @('up')
  $t = Ap-Tenants
  $dns2 = Ap-Dns
  $ok = $r.Code -eq 1 -and $r.Out -match 'but not closed' -and $dns -match ' yes' -and $s1.Out -match "sandbox +accept $short is still in force, and not approved" -and $u.Code -eq 0 -and $t -match '^sandbox stopped 0 none, trusted stopped 0 none$' -and $dns2 -notmatch ' yes'
  Row 'rules.withdraw-failed' $(if ($ok) { 'PASS' } else { 'FAIL' }) "a withdrawal that does not reach the gateway: exit $($r.Code), $($r.Out); status: $($s1.Out); up closes: exit $($u.Code), $t, $dns2"

  # over 200 KB: many commands of the control channel. The last line counts, so all of it got there
  $pad = '# ' + ('x' * 97) + "`n"
  $big = "allow_domains:`n  - $AllowHost`n" + ($pad * 2100) + "  - $DeniedHost`n"
  [IO.File]::WriteAllText($ApFile, $big, $Utf8)
  $r = Svm @('approve', 'accept', '--file', $ApFile)
  $id = Ap-Id $r.Out
  $short = $id.Substring(0, [Math]::Min(12, $id.Length))
  $t0 = Get-Date
  $r2 = Svm @('approve', 'accept', '--file', $ApFile, '--id', $id)
  $secs = ((Get-Date) - $t0).TotalSeconds
  $dns = Ap-Dns
  $ok = $r.Out -match '\(line 2103\)' -and $r2.Code -eq 0 -and $r2.Out -match (Ap-Force $short) -and $dns -eq (Ap-Want 'yes' 'no' 'no' 'yes')
  Row 'rules.large' $(if ($ok) { 'PASS' } else { 'FAIL' }) ("a file of {0} bytes in force {1:N1}s later: exit {2}, {3}; {4}" -f $big.Length, $secs, $r2.Code, $dns, $r2.Out)

  $r = Svm @('approve', 'accept', '--withdraw')
  $s1 = Svm @('status')
  $t = Ap-Tenants
  $dns = Ap-Dns
  $ok = $r.Code -eq 0 -and $r.Out -match 'both zones are closed' -and $s1.Out -match 'rules  nothing approved$' -and $t -match '^sandbox stopped 0 none, trusted stopped 0 none$' -and $dns -notmatch ' yes'
  Row 'rules.withdraw' $(if ($ok) { 'PASS' } else { 'FAIL' }) "withdrawn: $($r.Out); the gateway: $t; status: $($s1.Out); $dns"
} finally {
  $null = Ex 'gw' 'cd /run/sekimore-gw && [ ! -S api.sock.away ] || mv api.sock.away api.sock'
  $null = Svm @('approve', '--withdraw')
  $null = Ex 'gw' 'mv /etc/sekimore-gw/gateway.yml.accept /etc/sekimore-gw/gateway.yml; systemctl restart sekimore-gw' 60
  $env:SEKIMORE_VM_CONFIG = $ApOldConfig
}
$h = ''
for ($i = 0; $i -lt 20 -and $h -notmatch '^ok [23]\d\d'; $i++) { $h = Zn "https $SB $AllowHost $ip" 30 }
Row 'rules.back' $(if ($h -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "the image's own rules again: sandbox reaches https://$AllowHost/: $h"
