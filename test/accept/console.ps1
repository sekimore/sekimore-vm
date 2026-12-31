<#
The bound of a VM's console on the PC's disk (Issue #160), for accept.ps1 and accept-gw.ps1, which
dot-source this after lib.ps1: Console-Rows on the running VMs. The rows are console.sh's. ASCII only.
#>

# Con-Read: a file the daemon is writing
function Con-Read([string]$path) {
  if (-not (Test-Path $path)) { return '' }
  $f = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite, Delete')
  try { return (New-Object IO.StreamReader($f)).ReadToEnd() } finally { $f.Dispose() }
}
function Con-Cpu([int[]]$ids) {
  $t = 0.0
  foreach ($p in @(Get-Process -Id $ids -ErrorAction SilentlyContinue)) { $t += $p.TotalProcessorTime.TotalSeconds }
  return $t
}
# The zone VM writes on its console without end: the files stay small, the VM answers, the start of
# its boot stays, and what it says afterwards is on the disk within a second or so.
# It writes to ttyS0, the port OpenVMM's COM1 is, not to /dev/console: that is the kernel's last
# console=, which need not be the serial port
function Console-Rows {
  $files = @('', '-old', '-new' | ForEach-Object { Join-Path $VmHome "log\zone-com1$_.log" })
  $st = Get-Status
  $dpid = [int]$st.daemon.pid; $vpid = [int](Vm-Of $st 'zone').pid
  # the VM runs in a worker of openvmm's
  $vm = @($vpid) + @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$vpid" -ErrorAction SilentlyContinue | ForEach-Object { [int]$_.ProcessId })
  # what is there before the writer starts, up to 400 characters: it may be fewer than a few lines
  $start = Con-Read $files[0]; $start = $start.Substring(0, [Math]::Min(400, $start.Length))
  $head = { (Con-Read $files[0]).StartsWith($start, [StringComparison]::Ordinal) }
  $r = Ex 'zone' "systemd-run --quiet --collect --unit=accept-console sh -c 'exec yes a-console-without-end > /dev/ttyS0' && echo started"
  if ($r.Out -notmatch 'started') { Row 'console.bound' 'FAIL' "could not start the writer: $($r.Out)"; return }
  $c0 = Con-Cpu @($dpid); $v0 = Con-Cpu $vm; $t0 = Get-Date
  Start-Sleep -Seconds 20
  $dt = ((Get-Date) - $t0).TotalSeconds
  $cd = 100 * ((Con-Cpu @($dpid)) - $c0) / $dt; $cv = 100 * ((Con-Cpu $vm) - $v0) / $dt
  $t = Get-Date; $a = Ex 'zone' 'systemctl is-active accept-console; echo answers' 15; $ans = ((Get-Date) - $t).TotalSeconds
  $each = @($files | ForEach-Object { if (Test-Path $_) { (Get-Item $_).Length } else { 0 } })
  $sum = ($each | Measure-Object -Sum).Sum
  $mark = "accept-console-$PID-end"
  Ex 'zone' "systemctl stop accept-console; { echo; echo $mark; } > /dev/ttyS0" 30 | Out-Null
  $t = Get-Date; $says = -1.0
  while (((Get-Date) - $t).TotalSeconds -lt 5) {
    if ((Con-Read $files[0]).Contains($mark) -or (Con-Read $files[2]).Contains($mark)) { $says = ((Get-Date) - $t).TotalSeconds; break }
    Start-Sleep -Milliseconds 100
  }
  # a serial port is slow (some 10 to 100 KB/s): 20 s of it need not fill the first file
  $pass = $sum -le 5300000 -and $a.Out -match '^active' -and $a.Out -match 'answers' -and $start -and (& $head) -and $says -ge 0 -and $says -lt 1.5
  Row 'console.bound' $(if ($pass) { 'PASS' } else { 'FAIL' }) ('the zone VM writes on its console without end for {0:N0}s: its files have {1} bytes ({2}), at most 5 MiB; it answers in {3:N1}s; the start of the boot stays: {4}; a line after it is on the disk after {5:N1}s (-1: not); CPU: the daemon that reads {6:N0}%, openvmm {7:N0}%' -f $dt, $sum, ($each -join ' '), $ans, (& $head), $says, $cd, $cv)
}
