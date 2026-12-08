<#
.SYNOPSIS
  Lists the DLLs a Windows program imports at load time (its import table), so the media
  builder can check that every one exists in the WinPE image. Delay-loaded DLLs are not
  listed: they are loaded only when used.
#>
param([Parameter(Mandatory)][string]$Path)
$d = [IO.File]::ReadAllBytes($Path)
$pe = [BitConverter]::ToInt32($d, 0x3c)
$sections = [BitConverter]::ToUInt16($d, $pe + 6)
$optSize = [BitConverter]::ToUInt16($d, $pe + 20)
$opt = $pe + 24
$magic = [BitConverter]::ToUInt16($d, $opt)
$dirs = $opt + $(if ($magic -eq 0x20b) { 112 } else { 96 })
$importRva = [BitConverter]::ToUInt32($d, $dirs + 8)
if ($importRva -eq 0) { return }
$table = $opt + $optSize
function Offset([uint32]$rva) {
    for ($i = 0; $i -lt $sections; $i++) {
        $s = $table + 40 * $i
        $va = [BitConverter]::ToUInt32($d, $s + 12); $vs = [BitConverter]::ToUInt32($d, $s + 8)
        $raw = [BitConverter]::ToUInt32($d, $s + 20); $rs = [BitConverter]::ToUInt32($d, $s + 16)
        if ($rva -ge $va -and $rva -lt $va + [Math]::Max($vs, $rs)) { return $rva - $va + $raw }
    }
    return -1
}
$o = Offset $importRva
while ($o -ge 0) {
    $name = [BitConverter]::ToUInt32($d, $o + 12)
    if ($name -eq 0) { break }
    $n = Offset $name
    $end = [Array]::IndexOf($d, [byte]0, [int]$n)
    [Text.Encoding]::ASCII.GetString($d, $n, $end - $n)
    $o += 20
}
