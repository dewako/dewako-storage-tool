# Read-only SHA-256 of a physical (or virtual) disk, for comparing before and after a boot.
# Works in Windows PowerShell 5.1, which is what the recovery environment has (no Get-Disk
# there, so this asks the disk driver directly). Nothing is ever written.
#   powershell -ExecutionPolicy Bypass -File hash-disk.ps1 -DiskNumber 2
#   ... -FirstMB 1024      hashes only the first 1024 MB and the last 1 MB (where file system
#                          and partition-table writes land) instead of the whole disk
param(
    [Parameter(Mandatory)][int]$DiskNumber,
    [int]$FirstMB = 0
)
$ErrorActionPreference = 'Stop'
Add-Type -Namespace Dw -Name Native -MemberDefinition @'
[DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
public static extern Microsoft.Win32.SafeHandles.SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr security, uint disposition, uint flags, IntPtr template);
[DllImport("kernel32.dll", SetLastError=true)]
public static extern bool DeviceIoControl(Microsoft.Win32.SafeHandles.SafeFileHandle h, uint code, byte[] input, uint inLen, byte[] output, uint outLen, out uint returned, IntPtr overlapped);
'@
function Ask($handle, [uint32]$code, [int]$length) {
    $out = New-Object byte[] $length; $got = [uint32]0
    if ([Dw.Native]::DeviceIoControl($handle, $code, $null, 0, $out, [uint32]$length, [ref]$got, [IntPtr]::Zero)) { $out } else { $null }
}
# GENERIC_READ, shared with everyone, OPEN_EXISTING: it cannot write.
$handle = [Dw.Native]::CreateFileW("\\.\PhysicalDrive$DiskNumber", [uint32]2147483648, 7, [IntPtr]::Zero, 3, 0, [IntPtr]::Zero)
if ($handle.IsInvalid) { throw "Disk $DiskNumber cannot be opened (error $([Runtime.InteropServices.Marshal]::GetLastWin32Error()))." }
$length = Ask $handle 0x0007405C 8          # IOCTL_DISK_GET_LENGTH_INFO
if (-not $length) { throw "Disk $DiskNumber did not report its size." }
$size = [BitConverter]::ToInt64($length, 0)
$attributes = Ask $handle 0x000700F0 16     # IOCTL_DISK_GET_DISK_ATTRIBUTES
$state = if ($attributes) { $a = [BitConverter]::ToUInt64($attributes, 8); "offline=$(($a -band 1) -ne 0) read-only=$(($a -band 2) -ne 0)" } else { 'attributes unavailable' }
$device = New-Object Text.StringBuilder 260
Add-Type -Namespace Dw -Name Dos -MemberDefinition '[DllImport("kernel32.dll", CharSet=CharSet.Unicode)] public static extern uint QueryDosDeviceW(string n, System.Text.StringBuilder t, uint l);'
[void][Dw.Dos]::QueryDosDeviceW("PhysicalDrive$DiskNumber", $device, 260)
Write-Host "Disk $DiskNumber  $($device.ToString())  $([math]::Round($size / 1MB)) MB  $state"
# Unbuffered: a 4 MB buffer read near the end of the disk would run past it.
$stream = New-Object IO.FileStream($handle, [IO.FileAccess]::Read, 1, $false)
$sha = [Security.Cryptography.SHA256]::Create()
$buffer = New-Object byte[] (4MB)
function Feed($from, $count) {
    $null = $stream.Seek($from, [IO.SeekOrigin]::Begin)
    while ($count -gt 0) {
        $n = $stream.Read($buffer, 0, [int][Math]::Min($count, $buffer.Length))
        if ($n -le 0) { throw "Short read at $($from + $total)." }
        $null = $sha.TransformBlock($buffer, 0, $n, $null, 0); $count -= $n
    }
}
if ($FirstMB -gt 0 -and [int64]$FirstMB * 1MB -lt $size - 1MB) {
    Feed 0 ([int64]$FirstMB * 1MB); Feed ($size - 1MB) 1MB
    $covered = "the first $FirstMB MB and the last 1 MB"
} else { Feed 0 $size; $covered = 'the whole disk' }
$null = $sha.TransformFinalBlock($buffer, 0, 0)
$stream.Dispose()
"SHA256 $(($sha.Hash | ForEach-Object { $_.ToString('X2') }) -join '')  ($covered)"
