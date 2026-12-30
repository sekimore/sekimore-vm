# What cutting a file does on NTFS while another handle, which does not append, writes it (OpenVMM's --com1 file=)
Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public static class K { [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] public static extern uint GetCompressedFileSizeW(string n, out uint high); }'
function Size($what, $p) { $h = 0u; $l = [K]::GetCompressedFileSizeW($p, [ref]$h); '{0,-46} size {1}, on disk {2}' -f $what, (Get-Item $p).Length, ($h * 4294967296 + $l) }
$b = [byte[]]::new(64MB); [Array]::Fill($b, [byte]97); $new = [byte[]](110, 101, 119)
foreach ($sparse in $false, $true) {
  $p = Join-Path $PWD "cut-$sparse.log"
  $w = [IO.FileStream]::new($p, 'Create', 'Write', 'ReadWrite,Delete', 1)
  if ($sparse) { fsutil sparse setflag $p }
  $w.Write($b); $w.Flush($true)
  Size "64 MiB, sparse flag $sparse" $p
  $c = [IO.FileStream]::new($p, 'Open', 'Write', 'ReadWrite,Delete', 1); $c.SetLength(0); $c.Dispose()
  $w.Write($new); $w.Flush($true)
  Size '  cut to 0, 3 bytes more' $p
  $w.Write($b); $w.Flush($true)
  if ($sparse) { fsutil sparse setrange $p 1048576 100663296; $w.Write($new); $w.Flush($true); Size '  96 MiB of it zeroed, 3 bytes more' $p }
  $w.Dispose()
}
