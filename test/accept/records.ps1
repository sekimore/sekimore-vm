# sekimore-gw's API and its records in the gw VM (Issue #93), dot-sourced by accept-gw.ps1.
# Records-Rows: once traffic has passed. Records-Kept: after the gw VM restarted.

function Rec([string]$cmd) { return (Ex 'gw' "bash $Guest/records.sh $cmd" 20).Out }

function Records-Rows {
  $script:RecMark = 'none: records.sh did not get into the gw VM'
  $e = Push-File (Join-Path $VmHome 'run\gw.sock') (Join-Path $Here 'guest\records.sh') "$Guest/records.sh" '0755'
  if ($e) { Row 'gw.records' 'FAIL' "records.sh did not get into the gw VM: $e"; return }
  $v = Rec 'api'
  Row 'gw.api.version' $(if ($v -match '"approval_schema"' -and $v -match '"rules_schema"') { 'PASS' } else { 'FAIL' }) "GET /v1/version on the unix socket in the gw VM: $v"
  $c = Rec 'change'
  Row 'gw.api.standalone' $(if ($c -match '^\{"error":.* 409$') { 'PASS' } else { 'FAIL' }) "gateway.yml is standalone: a change over the API is refused: $c"
  $s = Rec "seen sandbox $AllowHost $DeniedHost"
  $ok = (Kv $s 'allowed-dns') -eq '1' -and (Kv $s 'allowed-tls') -eq '1' -and [int](Kv $s 'refused') -ge 1
  $st = Rec 'state'
  Row 'gw.records' $(if ($ok -and $st -match '"state": "ok"') { 'PASS' } else { 'FAIL' }) "sandbox's records have $AllowHost as allowed (asked for and connected to) and $DeniedHost as refused: $s; $st"
  $r = Rec 'room'
  $fits = $r -match '^limit=\d+ used=\d+ free=\d+$' -and [int](Kv $r 'limit') -gt 0 -and [int](Kv $r 'free') -ge 512 + [int](Kv $r 'limit') - [int](Kv $r 'used')
  Row 'gw.records.room' $(if ($fits) { 'PASS' } else { 'FAIL' }) "the records at their bound leave the gw VM's disk 512 MiB or more (MiB): $r"
  $script:RecMark = Rec 'mark'
}

function Records-Kept {
  $m = Rec 'mark'
  Row 'gw.records.restart' $(if ($m -match '^manage=\w{16} first=\w{16} dns=\w{16} conn=\w{16} source=tenant/sandbox\.\w+$' -and $m -eq $script:RecMark) { 'PASS' } else { 'FAIL' }) "after the gw VM restarted, the first records are the same, sandbox's under the same source: $($script:RecMark) -> $m; $(Rec 'state')"
}
