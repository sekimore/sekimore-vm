<#
From the sandbox container through the gateway to this machine and its network (Issue #121), for
accept-gw.ps1 by Rows-File. The rows are deny.sh's (macOS). ASCII only.

A TCP connection alone says nothing: the gateway takes it itself, then judges it. Its records say
why it refused: by the address, which it judges before the port and the name. Another reason (a port
it does not carry, a name that is not allowed) would leave the address itself open.

Nothing listens here for these rows: a new listener on the LAN address makes the firewall ask the
person at the machine. The port is one that Windows serves itself.
#>
function Deny-Tcp([string]$addr, [int]$port) {
  return (Ex 'gw' "timeout 4 bash -c 'exec 3<>/dev/tcp/$addr/$port' 2>/dev/null && echo tcp-ok || echo tcp-no" 15).Out.Trim() -eq 'tcp-ok'
}
# the first of the ports that the gw VM itself reaches there, 0 for none; port 9 must not answer, or
# the NAT takes every connection and the control says nothing
function Deny-Port([string]$addr, [int[]]$ports) {
  if (Deny-Tcp $addr 9) { return 0 }
  foreach ($n in $ports) { if (Deny-Tcp $addr $n) { return $n } }
  return 0
}
# the gateway's reasons, once it has recorded that many refusals of sandbox to there after the record
# of that number (a disk used again has those of earlier runs)
function Deny-Why([string]$addr, [int]$port, [int]$count, [string]$after) {
  for ($i = 0; $i -lt 20; $i++) {
    $why = (Rec "denied sandbox ${addr}:$port $after").Trim()
    if ($why.StartsWith("$count x ")) { break }
    Start-Sleep -Milliseconds 500
  }
  return $why
}

$denyAll = @(Get-NetIPConfiguration -ErrorAction SilentlyContinue | Where-Object { $_.IPv4DefaultGateway -and $_.NetAdapter.Status -eq 'Up' })
if ($denyAll.Count -eq 0) {
  Row 'zones.deny.host' 'FAIL' 'not checked: no network with a default gateway on this machine'
  Row 'zones.deny.lan' 'FAIL' 'not checked: no network with a default gateway on this machine'
} else {
  $denyCfg = $denyAll[0]
  # not its name, which may be a person's or a company's
  $nic = "the first of $($denyAll.Count) adapters with a default gateway, a $(if ($denyCfg.NetAdapter.HardwareInterface) { 'physical' } else { 'virtual' }) one"
  $denyHost = [string]($denyCfg.IPv4Address | Select-Object -First 1).IPAddress
  $denyLan = [string]($denyCfg.IPv4DefaultGateway | Select-Object -First 1).NextHop
  $Masks.AddRange(@('-mask', "$denyHost=<host-lan>", '-mask', "$denyLan=<lan-gateway>"))

  $n = Deny-Port $denyHost @(445, 135)
  if ($n -eq 0) {
    Row 'zones.deny.host' 'FAIL' "not checked ($nic): the gw VM reaches neither port 445 nor 135 of this machine's LAN address, or also port 9, so no answer in sandbox would prove nothing"
  } else {
    $mark = (Rec 'newest sandbox').Trim()
    # by address, and under the allowed name
    $p1 = Zn "get $SB http://${denyHost}:$n/" 30
    $p2 = Zn "get $SB https://${AllowHost}:$n/ ${AllowHost}:${n}:$denyHost" 30
    $p3 = Zn "get $SB http://${AllowHost}:$n/ ${AllowHost}:${n}:$denyHost" 30
    $why = Deny-Why $denyHost $n 3 $mark
    $ok = $p1 -match '^fail' -and $p2 -match '^fail' -and $p3 -match '^fail' -and $why -eq "3 x to a refused address $denyHost"
    Row 'zones.deny.host' $(if ($ok) { 'PASS' } else { 'FAIL' }) "this machine's LAN address ($nic), port ${n}: the gw VM connects to it (the control), sandbox gets no answer: by address: $p1; https to $AllowHost at that address: $p2; http: $p3; the gateway's reasons: $why"
  }

  $n = Deny-Port $denyLan @(80, 443, 53)
  if ($n -eq 0) {
    Row 'zones.deny.lan' 'INFO' "not checked ($nic): the gw VM reaches none of the ports 80, 443 and 53 of the LAN's gateway, or also port 9, so no answer in sandbox would prove nothing"
  } else {
    $mark = (Rec 'newest sandbox').Trim()
    $p1 = Zn "get $SB http://${denyLan}:$n/" 30
    $why = Deny-Why $denyLan $n 1 $mark
    Row 'zones.deny.lan' $(if ($p1 -match '^fail' -and $why -eq "1 x to a refused address $denyLan") { 'PASS' } else { 'FAIL' }) "the LAN's gateway ($nic), port ${n}: the gw VM connects to it (the control), sandbox gets no answer: $p1; the gateway's reason: $why"
  }
}
