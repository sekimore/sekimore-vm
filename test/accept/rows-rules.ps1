# A person's approval of a project's rules (Issue #97), run by accept-gw.ps1 through Rows-File:
# `sekimore-vm approve` on the host, the gateway's rules as the zones feel them. The gateway takes
# the image's own rules again at the end.

$ApDir = Join-Path $Work 'approve'
New-Item -ItemType Directory -Force $ApDir | Out-Null
$ApFile = Join-Path $ApDir 'config.yml'
# settings of its own, with the sizes the disks have
$ApOldConfig = $env:SEKIMORE_VM_CONFIG
$ApSettings = [IO.Path]::GetFullPath((Join-Path $ApDir 'settings.toml'))
# these rows write and delete it: only ever in the acceptance's own folder
$ApRoot = [IO.Path]::GetFullPath($Work).TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar
if (-not $ApSettings.StartsWith($ApRoot, [StringComparison]::OrdinalIgnoreCase)) { throw "rows-rules.ps1: $ApSettings is not below $ApRoot" }
$env:SEKIMORE_VM_CONFIG = $ApSettings
[IO.File]::Delete($ApSettings)   # what an earlier run, perhaps of another version, left
$ApSmall = [IO.File]::ReadAllText((Join-Path $Here 'small.toml'))
[IO.File]::WriteAllText($env:SEKIMORE_VM_CONFIG, $ApSmall, $Utf8)

# the whole version, as the command that is printed has it; status shows its first 12 digits
function Ap-Id([string]$out) { if ($out -match '--id ([0-9a-f]{64})(\s|$)') { return $Matches[1] }; return 'none' }
function Ap-Force([string]$v) { return "rules sandbox +accept $v in force\n(?:rules sandbox .*\n)*rules trusted +accept $v in force" }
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
# what each zone gets of the allowed host, the host of trusted only and the denied one, by DNS and by
# https; the wires and, right after, the gw VM itself work, or "closed" would prove nothing
function Ap-Net {
  return "$(Zn "net $AllowHost $TrustedOnlyHost $DeniedHost $ip $ip2" 60), $((Ex 'gw' "bash $Guest/gw.sh direct $AllowHost" 30).Out)"
}
function Ap-Want([string]$allow, [string]$only, [string]$onlyTrusted, [string]$denied) {
  return "sandbox $AllowHost $allow, sandbox $TrustedOnlyHost $only, sandbox $DeniedHost $denied, trusted $AllowHost $allow, trusted $TrustedOnlyHost $onlyTrusted, trusted $DeniedHost $denied, wires ok, gw VM ok"
}
$ApNone = Ap-Want 'closed' 'closed' 'closed' 'closed'
# what each container has of its gateway (zone.sh files), in one line; both use their own files, and
# not the same certificate
function Ap-Files { return ((Zn 'files' 130).Trim() -replace "\r?\n", ', ') }
function Ap-Fine([string]$f) { return $f -match '^sandbox ([0-9a-f]{8}) \d+ ok, trusted ([0-9a-f]{8}) \d+ ok$' -and $Matches[1] -ne $Matches[2] }
function Zone-Now { return [double]::Parse((Ex 'zone' 'date +%s.%N' 10).Out.Trim(), [Globalization.CultureInfo]::InvariantCulture) }
# seconds from $t0 (the zone VM's clock) until the connection was cut, "open" when it was answered since, or why not
function Ap-Cut([string]$kept, [double]$t0) {
  if ($kept -match '^open .* cut ([0-9.]+) ') { return [Math]::Round([double]::Parse($Matches[1], [Globalization.CultureInfo]::InvariantCulture) - $t0, 1) }
  if ($kept -match '^open .* at ([0-9.]+)\s*$') { if ([double]::Parse($Matches[1], [Globalization.CultureInfo]::InvariantCulture) -gt $t0) { return 'open' }; return 'no answer since' }
  return "never open: $kept"
}
function Ap-Soon($cut, [double]$took) { return $cut -is [double] -and $cut -ge 0 -and $cut -le $took + 2 }

try {
  $yml = "name: accept`nallow_domains:`n  - $AllowHost`ntrusted:`n  add: [$TrustedOnlyHost]`n"
  [IO.File]::WriteAllText($ApFile, $yml, $Utf8)
  $r = Svm @('approve', 'accept', '--file', $ApFile)
  $id = Ap-Id $r.Out
  $dns = Ap-Net
  $ok = $r.Code -eq 1 -and $r.Out -match 'both zones +allow_domains +\S+ +\(line 3\)' -and $r.Out -match 'trusted +trusted\.add' -and $r.Out -match 'not supported yet' -and $r.Out -match 'now +sandbox open by the image' -and $r.Out -match '\nopens \d+ \(wildcards 0\)' -and $id -ne 'none' -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.look' $(if ($ok) { 'PASS' } else { 'FAIL' }) "without a terminal: exit $($r.Code), the changes and the version ($id) are shown, the zones still get what the image's own rules give: $dns; $($r.Out)"

  $short = $id.Substring(0, [Math]::Min(12, $id.Length))
  $r = Svm @('approve', 'accept', '--file', $ApFile, '--id', $short)
  $t = Ap-Tenants
  $ok = $r.Code -eq 1 -and $r.Out -match 'not the one given' -and $t -notmatch $short
  Row 'rules.whole-version' $(if ($ok) { 'PASS' } else { 'FAIL' }) "the 12 digits shown approve nothing: exit $($r.Code), $($r.Out); the gateway: $t"

  $t0 = Get-Date
  $r = Svm @('approve', 'accept', '--file', $ApFile, '--id', $id)
  $secs = ((Get-Date) - $t0).TotalSeconds
  $dns = Ap-Net
  $inForce = Ap-Force $short
  $ok = $r.Code -eq 0 -and $r.Out -match $inForce -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.approve' $(if ($ok) { 'PASS' } else { 'FAIL' }) ("in force {0:N1}s later: {1}; exit {2}" -f $secs, $dns, $r.Code)
  $files = Ap-Files
  Row 'files.approve' $(if (Ap-Fine $files) { 'PASS' } else { 'FAIL' }) "after an approval each container uses the files of its own gateway (certificate, init): $files"

  # connections that are open when the rules change: one per zone, trusted's own host, and from
  # the gw VM itself to the same two hosts, which nobody closes
  $null = Gw "keep a $AllowHost"; $null = Gw "keep o $TrustedOnlyHost"; $gw0 = Gw 'service'
  $null = Zn "keep $SB s $AllowHost $ip"; $null = Zn "keep $TR t $AllowHost $ip"; $null = Zn "keep $TR own $TrustedOnlyHost $ip2"
  Start-Sleep -Seconds 5
  [IO.File]::WriteAllText($ApFile, "name: accept`nallow_domains:`n  - $AllowHost`n", $Utf8)
  $id2 = Ap-Id (Svm @('approve', 'accept', '--file', $ApFile)).Out
  $t0 = Zone-Now; $r = Svm @('approve', 'accept', '--file', $ApFile, '--id', $id2); $took = (Zone-Now) - $t0
  Start-Sleep -Seconds 5
  $w1 = Zn "kept $TR own"; $kg = Ap-Cut (Gw 'kept o') 0; $gw1 = Gw 'service'
  $k1 = Ap-Cut $w1 $t0; $k2 = Ap-Cut (Zn "kept $SB s") $t0; $k3 = Ap-Cut (Zn "kept $TR t") $t0
  $ok = $r.Code -eq 0 -and (Ap-Soon $k1 $took) -and $k2 -eq 'open' -and $k3 -eq 'open' -and $kg -eq 'open' -and $gw1 -eq $gw0
  Row 'rules.open.taken-away' $(if ($ok) { 'PASS' } else { 'FAIL' }) ("an approval takes $TrustedOnlyHost away while trusted has a connection to it: cut after {0}s (approve took {1:N1}s, exit {2}); those to $AllowHost, still allowed: sandbox {3}, trusted {4}; the gw VM's own to $TrustedOnlyHost`: {5}; the gateway ran on: {6}, {7}; the one that was cut: {8}" -f $k1, $took, $r.Code, $k2, $k3, $kg, $gw0, $gw1, $w1)
  $t0 = Zone-Now; $r = Svm @('approve', 'accept', '--withdraw'); $took = (Zone-Now) - $t0
  Start-Sleep -Seconds 5
  $s1 = Zn "kept $SB s"
  $k2 = Ap-Cut $s1 $t0; $k3 = Ap-Cut (Zn "kept $TR t") $t0; $kg = Ap-Cut (Gw 'kept a') 0; $gw1 = Gw 'service'; $t = Ap-Tenants
  $ok = $r.Code -eq 0 -and (Ap-Soon $k2 $took) -and (Ap-Soon $k3 $took) -and $kg -eq 'open' -and $gw1 -eq $gw0 -and $t -match '^sandbox stopped 0 none, trusted stopped 0 none$'
  Row 'rules.open.withdraw' $(if ($ok) { 'PASS' } else { 'FAIL' }) ("a withdrawal while both zones have a connection to $AllowHost`: sandbox cut after {0}s, trusted after {1}s (withdraw took {2:N1}s, exit {3}); the gw VM's own to the same host: {4}; the gateway ran on: {6}, {7}, {8}; sandbox's: {5}" -f $k2, $k3, $took, $r.Code, $kg, $s1, $gw0, $gw1, $t)
  $null = Gw 'unkeep a'; $null = Gw 'unkeep o'
  foreach ($x in "$SB s", "$TR t", "$TR own") { $null = Zn "unkeep $x" }
  [IO.File]::WriteAllText($ApFile, $yml, $Utf8)
  $null = Svm @('approve', 'accept', '--file', $ApFile, '--id', $id)

  [IO.File]::WriteAllText($ApFile, $yml.Replace("  - $AllowHost", "  - $AllowHost`n  - $DeniedHost"), $Utf8)
  $r = Svm @('status')
  $dns = Ap-Net
  $ok = $r.Out -match $inForce -and $r.Out -match 'waits for you: sekimore-vm approve accept' -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.request' $(if ($ok) { 'PASS' } else { 'FAIL' }) "the project's file now asks for $DeniedHost, nobody approved it: $dns; status: $($r.Out)"

  # a wire may need some seconds to be connected again. Until then nothing gets through, and nothing more than allowed
  $r = Svm @('restart', 'gw'); $t0 = Get-Date; $more = 'no'; $first = ''
  $o = Zn "first $AllowHost $TrustedOnlyHost $DeniedHost $ip $ip2" 60
  $f, $dns = $o -split ' \| ', 2
  $dns = "$dns, $((Ex 'gw' "bash $Guest/gw.sh direct $AllowHost" 30).Out)"
  $times = (Ex 'gw' "journalctl -b -o short-monotonic --no-pager -u sekimore-gw -u sekivm-fwd@a -u sekivm-fwd@b | grep -E 'Started|connected' | cut -c1-150 | tail -n 8" 20).Out
  Row 'rules.restart-gw.first' $(if ($r.Code -eq 0 -and $f -match '^sandbox ok query 1, .*, trusted ok query 1, ') { 'PASS' } else { 'FAIL' }) "restart gw returns once both zones can use their network: the first DNS query of each is answered: $f; exit $($r.Code); in the gw VM, seconds after its boot: $times"
  for ($i = 0; $i -lt 10; $i++) {
    if ($i) { $dns = Ap-Net }
    if ($dns -eq (Ap-Want 'yes' 'no' 'yes' 'no')) { break }
    if (-not $first) { $first = "; the first look: $dns" }
    if ($dns -match "(sandbox ($TrustedOnlyHost|$DeniedHost)|trusted $DeniedHost) (yes|odd)") { $more = $dns }
    if (((Get-Date) - $t0).TotalSeconds -ge 15) { break }
  }
  $ok = $r.Code -eq 0 -and $r.Out -match $inForce -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no') -and $more -eq 'no'
  Row 'rules.restart-gw' $(if ($ok) { 'PASS' } else { 'FAIL' }) ("after restart gw the approved version is in force again, nobody asked: exit {0}, {1:N0}s after it returned: {2}; more than allowed before: {3}{4}" -f $r.Code, ((Get-Date) - $t0).TotalSeconds, $dns, $more, $first)

  # the gateway makes new certificates at each start; the containers run on
  $f = Ap-Files; $a = -split $files; $b = -split $f
  $ok = (Ap-Fine $f) -and $a[2] -eq $b[2] -and $a[6] -eq $b[6] -and $a[1] -ne $b[1] -and $a[5] -ne $b[5]
  Row 'files.restart-gw' $(if ($ok) { 'PASS' } else { 'FAIL' }) "after restart gw the containers, which ran on, trust the new certificates and not the old ones: $files; then $f"

  $r0 = Svm @('down'); $r = Svm @('up'); $f = Ap-Files; $rd = Zn 'ready' 110
  for ($i = 0; $i -lt 30; $i++) { $dns = Ap-Net; if ($dns -eq (Ap-Want 'yes' 'no' 'yes' 'no')) { break }; Start-Sleep -Seconds 1 }
  $ok = $r0.Code -eq 0 -and $r.Code -eq 0 -and $rd -eq 'ok' -and $r.Out -match $inForce -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.down-up' $(if ($ok) { 'PASS' } else { 'FAIL' }) "the same after down and up: exit $($r0.Code) and $($r.Code), containers $rd, $dns"
  Row 'files.down-up' $(if (Ap-Fine $f) { 'PASS' } else { 'FAIL' }) "as soon as up returned: $f"

  $null = Ex 'gw' 'systemctl kill -s KILL sekimore-gw; sleep 3; systemctl start sekimore-gw' 40
  $s1 = Svm @('status')
  $dns = Ap-Net
  $r = Svm @('up')
  $dns2 = Ap-Net
  $ok = $s1.Out -match "closed; accept $short is approved, not in force: run up" -and $dns -eq $ApNone -and $r.Code -eq 0 -and $r.Out -match $inForce -and $dns2 -eq (Ap-Want 'yes' 'no' 'yes' 'no')
  Row 'rules.gateway-crash' $(if ($ok) { 'PASS' } else { 'FAIL' }) "after the gateway was killed the zones are closed and status says so: $dns; after up: $dns2"

  # an entry of the person's ceiling is gone while the gateway runs on with the rules of then
  [IO.File]::WriteAllText($ApFile, $yml, $Utf8)
  [IO.File]::WriteAllText($env:SEKIMORE_VM_CONFIG, "$ApSmall`n[ceiling]`ndeny_domains = [`"$DeniedHost`"]`n", $Utf8)
  $r0 = Svm @('approve', 'accept', '--id', $id)
  [IO.File]::WriteAllText($env:SEKIMORE_VM_CONFIG, $ApSmall, $Utf8)
  $r = Svm @('up')
  $t = Ap-Tenants
  $s1 = Svm @('status')
  $r2 = Svm @('approve', 'accept', '--id', $id)
  $dns = Ap-Net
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
  $dns = Ap-Net
  $s1 = Svm @('status')
  $u = Svm @('up')
  $t = Ap-Tenants
  $dns2 = Ap-Net
  $ok = $r.Code -eq 1 -and $r.Out -match 'but not closed' -and $dns -eq (Ap-Want 'yes' 'no' 'yes' 'no') -and $s1.Out -match "sandbox +accept $short is still in force, and not approved" -and $u.Code -eq 0 -and $t -match '^sandbox stopped 0 none, trusted stopped 0 none$' -and $dns2 -eq $ApNone
  Row 'rules.withdraw-failed' $(if ($ok) { 'PASS' } else { 'FAIL' }) "a withdrawal that does not reach the gateway: exit $($r.Code), $($r.Out); status: $($s1.Out); up closes: exit $($u.Code), $t, $dns2"

  # hosts at private addresses: nothing is there. What the real gateway makes of the entries, not a connection
  $priv = "name: accept`nallow_domains: [$AllowHost]`nallow_private: [{host: inside.example, range: 10.254.7.0/24}]`ntrusted: {add: [{host: only.example, range: 10.254.8.9, ports: [22]}]}`n"
  [IO.File]::WriteAllText($ApFile, $priv, $Utf8)
  $r = Svm @('approve', 'accept', '--file', $ApFile)
  $idPriv = Ap-Id $r.Out
  $r2 = Svm @('approve', 'accept', '--file', $ApFile, '--id', $idPriv)
  $s1 = Svm @('status')
  $o = (Ex 'gw' 'curl -sS -m 20 --unix-socket /run/sekimore-gw/api.sock http://localhost/v1/tenants' 30).Out
  try { $g = (@(($o | ConvertFrom-Json).tenants) | Sort-Object name | ForEach-Object { "$($_.name): $($_.allow_private -join ', ')" }) -join '; ' } catch { $g = "not known: $o" }
  $ok = $r.Out -match 'opens in your own network, and can do harm:' -and $r.Out -match '\n  both zones +allow_private +inside\.example in 10\.254\.7\.0/24: the AI in sandbox, and trusted, reach ' -and $r.Out -match '\n  trusted +trusted\.add +only\.example in 10\.254\.8\.9/32 on port 22' -and $r.Out -match '\nopens \d+ .*; 2 in your own network can do harm'
  $ok = $ok -and $r2.Code -eq 0 -and $s1.Out -match (Ap-Force ($idPriv.Substring(0, [Math]::Min(12, $idPriv.Length)))) -and $s1.Out -match 'rules sandbox +reaches inside\.example in 10\.254\.7\.0/24, a private address' -and $s1.Out -match 'rules trusted +reaches only\.example in 10\.254\.8\.9/32 on port 22, a private address' -and $s1.Out -notmatch 'rules sandbox .*only\.example'
  $ok = $ok -and $g -match '^sandbox: inside\.example in 10\.254\.7\.0/24; trusted: .*only\.example'
  Row 'rules.private' $(if ($ok) { 'PASS' } else { 'FAIL' }) "one host at a private address for both zones, one for trusted: $($r.Out); approved: exit $($r2.Code); status: $($s1.Out); the gateway: $g"

  # an upstream proxy, with the rules just approved. It runs in the gw VM itself and wants no password, so
  # nothing gets into this user's Credential Manager
  $o = "$(Gw 'proxy on')".Trim()
  [IO.File]::WriteAllText($env:SEKIMORE_VM_CONFIG, "$ApSmall`n[proxy]`nurl = `"http://10.253.0.1:3128`"`n", $Utf8)
  $r = Svm @('up'); $n = Ap-Net; $p = "$(Gw 'proxy seen')".Trim(); $s1 = Svm @('status'); $k = Svm @('proxy', 'check')
  $ok = $o -eq 'on' -and $r.Code -eq 0 -and $n -eq (Ap-Want 'yes' 'no' 'no' 'no') -and $p -match "^([2-9]|[1-9][0-9]+) CONNECT $([regex]::Escape($AllowHost)):443$" -and $s1.Out -match 'proxy +http://10\.253\.0\.1:3128 +it looks the names up itself' -and $k.Code -eq 0
  Row 'proxy.on' $(if ($ok) { 'PASS' } else { 'FAIL' }) "[proxy] in the settings, then up (exit $($r.Code)): $n; the proxy was asked for: $p; proxy check: exit $($k.Code), $($k.Out); status: $($s1.Out)"
  $o = Gw 'proxy off'; $n = Ap-Net; $s1 = Svm @('status'); $k = Svm @('proxy', 'check')
  $ok = $n -notmatch "(sandbox|trusted) $([regex]::Escape($AllowHost)) yes" -and $n -match 'wires ok, gw VM ok' -and $s1.Out -match 'proxy .*no connection to the upstream proxy' -and $k.Code -ne 0
  Row 'proxy.away' $(if ($ok) { 'PASS' } else { 'FAIL' }) "the proxy is gone: $n; proxy check: exit $($k.Code), $($k.Out); status: $($s1.Out)"
  [IO.File]::WriteAllText($env:SEKIMORE_VM_CONFIG, $ApSmall, $Utf8)
  $r = Svm @('up'); $n = Ap-Net; $s1 = Svm @('status')
  $ok = $r.Code -eq 0 -and $n -eq (Ap-Want 'yes' 'no' 'no' 'no') -and $s1.Out -notmatch '(?m)^proxy '
  Row 'proxy.none' $(if ($ok) { 'PASS' } else { 'FAIL' }) "without [proxy] again, then up (exit $($r.Code)): $n; status: $($s1.Out)"

  # a secret for a forge that nobody signed in to: the gateway asks the host over its stream, the host says
  # what to type, git in the zone shows it, and nothing goes to the forge. No token is anywhere here
  $forge = "name: accept`nallow_domains: [$AllowHost, github.com, api.github.com]`nsecrets: {github: {to: [github.com, api.github.com], as: forge, zone: both}}`nforges: [{host: github.com, repos: [{name: sekimore/sekimore-vm}, {name: sekimore/sekimore-gw}]}]`n"
  [IO.File]::WriteAllText($ApFile, $forge, $Utf8)
  $r = Svm @('approve', 'accept', '--file', $ApFile)
  # --all before the approval: afterwards nothing differs, and nothing is listed
  $all = Svm @('approve', 'accept', '--file', $ApFile, '--all')
  $r2 = Svm @('approve', 'accept', '--file', $ApFile, '--id', (Ap-Id $r.Out))
  $s1 = Svm @('status')
  $ok = $r.Out -match 'opens on a forge, and can do harm:' -and $r.Out -match 'the credential goes to github\.com and api\.github\.com' -and $r.Out -match '\n  github\.com, 2 repositories, 2 rules:' -and $r.Out -match '\n    sekimore/sekimore-gw, sekimore/sekimore-vm\r?\n' -and $r.Out -match '\neach rule for a forge by itself: --all' -and $r.Out -match '\nopens \d+ .*; \d+ on a forge can do harm' -and $all.Out -match '\n  github\.com sekimore/sekimore-gw git-fetch  \(' -and $all.Out -match '\n  github\.com sekimore/sekimore-vm git-fetch  \('
  Row 'rules.forge' $(if ($ok) { 'PASS' } else { 'FAIL' }) "rules for two repositories of a forge: $($r.Out)"
  for ($i = 1; $i -le 6; $i++) {
    $g = (Ex 'zone' 'incus exec sandbox -- timeout 30 git ls-remote https://github.com/sekimore/sekimore-vm.git 2>&1; echo "exit $?"' 60).Out
    $l = (Ex 'gw' "journalctl -b --no-pager -o cat -u sekimore-gw | grep 'secret tenant=sandbox name=github' | tail -n 1" 20).Out
    if ($l -match 'on the host, run sekimore-vm login github') { break }
    Start-Sleep -Seconds 5
  }
  $ok = $r2.Code -eq 0 -and $s1.Out -match 'secret github +github\.com +sandbox, trusted +not signed in: sekimore-vm login github' -and $g -match 'sekimore-gw: .*on the host, run sekimore-vm login github' -and $g -match 'exit 128' -and $l -match 'on the host, run sekimore-vm login github'
  Row 'secrets.not-signed-in' $(if ($ok) { 'PASS' } else { 'FAIL' }) "rules with a forge and a secret nobody signed in for: approve exits $($r2.Code); status: $($s1.Out); git in sandbox: $g; the gateway's log, attempt ${i}: $l"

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
  $dns = Ap-Net
  $ok = $r.Out -match '\(line 2103\)' -and $r2.Code -eq 0 -and $r2.Out -match (Ap-Force $short) -and $dns -eq (Ap-Want 'yes' 'no' 'no' 'yes')
  Row 'rules.large' $(if ($ok) { 'PASS' } else { 'FAIL' }) ("a file of {0} bytes in force {1:N1}s later: exit {2}, {3}; {4}" -f $big.Length, $secs, $r2.Code, $dns, $r2.Out)

  $r = Svm @('approve', 'accept', '--withdraw')
  $s1 = Svm @('status')
  $t = Ap-Tenants
  $dns = Ap-Net
  $ok = $r.Code -eq 0 -and $r.Out -match 'both zones are closed' -and $s1.Out -match 'rules  nothing approved$' -and $t -match '^sandbox stopped 0 none, trusted stopped 0 none$' -and $dns -eq $ApNone
  Row 'rules.withdraw' $(if ($ok) { 'PASS' } else { 'FAIL' }) "withdrawn: $($r.Out); the gateway: $t; status: $($s1.Out); $dns"
  $f = Ap-Files
  Row 'files.withdraw' $(if ($f -eq 'sandbox none, trusted none') { 'PASS' } else { 'FAIL' }) "after a withdrawal the containers have none and trust no gateway: $f"

  # sandbox's own command for certificates does nothing and says that all is well: no success before the
  # trust itself is right, also for the next command
  $b = "$(Zn 'ca-breaks' 30)"
  $r = Svm @('approve', 'accept', '--file', $ApFile, '--id', $id)
  $b += "$(Zn 'ca-mends' 30)"
  $r2 = Svm @('up')
  $f = Ap-Files
  $b += "$(Zn 'ca-breaks' 30)"
  $r3 = Svm @('approve', 'accept', '--withdraw')
  $r4 = Svm @('up')
  $b += "$(Zn 'ca-mends' 30)"
  $r5 = Svm @('up')
  $f2 = Ap-Files
  $ok = $b -eq 'okokokok' -and $r.Code -eq 1 -and $r.Out -match 'sandbox: .*certificate is not in' -and $r2.Code -eq 0 -and (Ap-Fine $f)
  $ok = $ok -and $r3.Code -eq 1 -and $r3.Out -match 'sandbox: .*certificate of before is still in' -and $r4.Code -eq 1 -and $r4.Out -match 'certificate of before is still in' -and $r5.Code -eq 0 -and $f2 -eq 'sandbox none, trusted none'
  Row 'files.trust-is-seen' $(if ($ok) { 'PASS' } else { 'FAIL' }) "sandbox's update-ca-certificates does nothing: approved, exit $($r.Code): $($r.Out); mended, up: exit $($r2.Code), $f; again so, withdrawn: exit $($r3.Code): $($r3.Out); up: exit $($r4.Code); mended, up: exit $($r5.Code), $f2"

  # withdrawn while nothing runs: the container still trusts the certificate from before, on its own disk
  $r0 = Svm @('approve', 'accept', '--file', $ApFile, '--id', $id)
  $f0 = Ap-Files
  $null = Svm @('down')
  $r = Svm @('approve', 'accept', '--withdraw')
  $r2 = Svm @('up')
  $f = Ap-Files
  $ok = $r0.Code -eq 0 -and (Ap-Fine $f0) -and $r.Code -eq 0 -and $r2.Code -eq 0 -and $f -eq 'sandbox none, trusted none'
  Row 'files.withdraw-down' $(if ($ok) { 'PASS' } else { 'FAIL' }) "approved (exit $($r0.Code): $f0), down, withdrawn (exit $($r.Code): $($r.Out)), up (exit $($r2.Code)$(if ($r2.Code -ne 0) { ": $($r2.Out)" })): $f"

  # closed zones are what the person chose: a start is no failure then, and an approval alone opens them
  $r0 = Svm @('down')
  $r = Svm @('up')
  $r2 = Svm @('restart', 'gw')
  $dns = Ap-Net
  $r3 = Svm @('approve', 'accept', '--file', $ApFile, '--id', $id)
  $want = Ap-Want 'yes' 'no' 'no' 'yes'
  $dns2 = ''
  for ($i = 0; $i -lt 20 -and $dns2 -ne $want; $i++) { if ($i) { Start-Sleep 1 }; $dns2 = Ap-Net }
  $ok = $r0.Code -eq 0 -and $r.Code -eq 0 -and $r.Out -match 'rules  nothing approved' -and $r2.Code -eq 0 -and ($dns -replace ', wires .*') -eq ($ApNone -replace ', wires .*') -and $dns -match ', gw VM ok$' -and $r3.Code -eq 0 -and $dns2 -eq $want
  Row 'rules.withdraw.start' $(if ($ok) { 'PASS' } else { 'FAIL' }) "down and up with nothing approved: exit $($r0.Code) and $($r.Code), $($r.Out); restart gw: exit $($r2.Code), $($r2.Out); $dns; then approved, without another up: exit $($r3.Code), $dns2"
} finally {
  $null = Ex 'gw' 'cd /run/sekimore-gw && [ ! -S api.sock.away ] || mv api.sock.away api.sock'
  $null = Zn 'ca-mends' 30
  $null = Svm @('approve', '--withdraw')
  $own = Gw 'own-rules' 60
  # settings.toml stays until the end of the run: the daemon that runs now was started with it
  $env:SEKIMORE_VM_CONFIG = $ApOldConfig
}
$h = ''
for ($i = 0; $i -lt 20 -and $h -notmatch '^ok [23]\d\d'; $i++) { $h = Zn "https $SB $AllowHost $ip" 30 }
Row 'rules.back' $(if ($h -match '^ok [23]\d\d') { 'PASS' } else { 'FAIL' }) "the image's own rules again: sandbox reaches https://$AllowHost/: $h; gateway.yml $own"
