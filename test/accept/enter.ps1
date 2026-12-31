<#
exec and shell (enter.*): the guest agent's source for the images of both VMs (image\zone\agent.sh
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
  $want = @('exec.sandbox', 'exec.trusted', 'exec.bytes', 'exec.arguments', 'exec.codes', 'exec.root', 'exec.killed', 'way-in', 'shell', 'shell.closed', 'shell.paste', 'ssh.sandbox', 'ssh.trusted', 'variables', 'ssh.editor', 'ssh.refused', 'ssh.plain', 'ssh.person', 'ssh.removed', 'time', 'build.fails', 'build.cancelled', 'build.made', 'build', 'build.ssh', 'build.path')
  $cargo = Get-Command cargo.exe -ErrorAction SilentlyContinue
  $o = 'no cargo.exe to build the test with'
  if ($cargo) {
    # a debug build: the running daemon holds target\release\sekimore-vm.exe
    $env:SEKIMORE_VM_EXE = $SekimoreVm
    # the control of enter.way-in: the VM's own sockets and processes of it
    $env:SVM_VM_SEES = (Ex 'zone' "grep -cE '[s]ekivm|[i]ncus' /proc/net/unix; ps -eo args | grep -cE '[s]ekivm|[i]ncus'").Out
    # enter.variables: the gateway's file for sandbox; without one, one of ours with quotes to lose.
    # No " in the command: Windows PowerShell 5.1 drops it from a program's arguments
    $env:SVM_GIT_SUM = "$((Ex 'zone' 'd=/run/sekivm/gateway; f=$d/sandbox.env; [ -e $f ] || { mkdir -p $d; echo R0lUX0NPTkZJR19QQVJBTUVURVJTPSd1c2VyLnN2bW9uZT1hIGInICd1c2VyLnN2bXR3bz0kKGlkKSAieCIgXCBgeWAgIycK | base64 -d > $f; touch /run/svm-env-of-test; }; sed -n s/^GIT_CONFIG_PARAMETERS=//p $f | tr -d ''\012'' | sha256sum | cut -c1-16').Out)".Trim()
    Push-Location $Repo
    try {
      $r = Native $cargo.Source @('test', '--locked', '-p', 'sekimore-vm', '--test', 'live', '--', '--ignored', '--nocapture', 'rows')
      # a build that waits is taken as the build says: at the next down and up. After it the image's own
      # sandbox again, in the VM
      $builtIn = 'incus stop sandbox --timeout 30; /usr/local/lib/sekivm/ct-start.sh sandbox'
      $null = Svm @('down'); $upAgain = Svm @('up'); if ($upAgain.Code -eq 0) { $null = Zn 'ready' 110 }
      $built = Native $cargo.Source @('test', '--locked', '-p', 'sekimore-vm', '--test', 'live', '--', '--ignored', '--nocapture', 'rebuilt')
      $null = Ex 'zone' "/usr/local/lib/sekivm/ct-make.sh sandbox sekivm-zone; $builtIn; for i in `$(seq 60); do incus exec sandbox -- docker info > /dev/null 2>&1 && break; sleep 2; done; incus exec sandbox -- rm -rf /work/svm-kept /home/dev/svm-kept /home/builder; incus exec sandbox -- docker image rm svm-build-base" 300
      # the image's own sandbox is a new container, without the rows' helpers that the rows after these use
      $pu = Zn 'push' 60
      if ($pu -ne 'ok') { Row 'enter.helpers' 'FAIL' "not copied into the containers again: $pu" }
    } finally { Pop-Location; $env:SEKIMORE_VM_EXE = $null }
    $null = Ex 'zone' '[ ! -e /run/svm-env-of-test ] || rm -f /run/sekivm/gateway/sandbox.env /run/svm-env-of-test'
    $o = "$($r.Out)`n$($built.Out)"
  }
  $seen = @()
  foreach ($l in ($o -split "`r?`n")) {
    if ($l -match 'ROW enter\.(\S+) (PASS|FAIL|INFO) (.*)$') { $seen += $Matches[1]; Row "enter.$($Matches[1])" $Matches[2] $Matches[3] }
  }
  foreach ($k in @($want | Where-Object { $seen -notcontains $_ })) {
    Row "enter.$k" 'FAIL' "not checked: $(Oneline $o.Substring([Math]::Max(0, $o.Length - 400)))"
  }
}
# Enter-Open, Enter-Closed: a session that runs while 'down' does, of a command that ignores the hang-up
# and the TERM. Enter-Closed <what down printed>. 'down' gives the VMs 60 s, then stops them by force.
# With it an operation that Incus keeps from a closed window: its shutdown would wait for that
function Enter-Open {
  $cargo = Get-Command cargo.exe -ErrorAction SilentlyContinue
  if ($cargo) {
    $env:SEKIMORE_VM_EXE = $SekimoreVm
    Push-Location $Repo
    try { $r = Native $cargo.Source @('test', '--locked', '-p', 'sekimore-vm', '--test', 'live', '--', '--ignored', 'leftover') } finally { Pop-Location; $env:SEKIMORE_VM_EXE = $null }
    [IO.File]::WriteAllText((Join-Path $ResDir 'enter-leftover.txt'), $r.Out)
  }
  $n = "$((Ex 'zone' 'incus operation list -f csv | grep -c ,RUNNING,').Out)".Trim()
  $script:DownKept = if ($n -match '^\d+$') { [int]$n } else { 0 }
  $script:DownExec = Start-Process -FilePath $SekimoreVm -ArgumentList 'exec sandbox -- sh -c "trap : HUP INT TERM; echo in; while :; do sleep 1; done"' -NoNewWindow -PassThru `
    -RedirectStandardOutput (Join-Path $ResDir 'enter-down.out') -RedirectStandardError (Join-Path $ResDir 'enter-down.err')
  $null = $script:DownExec.Handle  # keeps the exit code readable after the process ends
  Start-Sleep -Seconds 5
  $script:DownExecRan = -not $script:DownExec.HasExited -and "$(Get-Content -Raw (Join-Path $ResDir 'enter-down.out'))".Trim() -eq 'in'
  $script:DownExecAt = Get-Date
}
function Enter-Closed([string]$Printed) {
  $took = [int]((Get-Date) - $script:DownExecAt).TotalSeconds
  $ended = $script:DownExec.WaitForExit(15000)
  if (-not $ended) { $script:DownExec.Kill() }
  $code = if ($ended) { $script:DownExec.ExitCode } else { 'none' }
  $says = "$(Get-Content -Raw (Join-Path $ResDir 'enter-down.err'))".Trim()
  Row 'enter.down' $(if ($script:DownExecRan -and $code -eq 125 -and $says -and $took -lt 60 -and $script:DownKept -ge 1 -and $Printed -notmatch 'by force') { 'PASS' } else { 'FAIL' }) "operations left in Incus before: $($script:DownKept) (want some); exec ran in sandbox before down: $($script:DownExecRan); it ended with $code (want 125) and says: $says; the VMs were off after $took s (want under 60), down: $(Oneline $Printed)"
}
