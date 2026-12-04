# Creates and attaches a 2 GB virtual disk for testing partition actions.
# -Detach unplugs it. Nothing here touches a real drive. Needs administrator rights.
param([switch]$Detach)
$ErrorActionPreference = 'Stop'
$vhd = Join-Path $PSScriptRoot 'dewako-test.vhdx'
$commands = if ($Detach) {
    "select vdisk file=`"$vhd`"", 'detach vdisk'
} elseif (Test-Path -LiteralPath $vhd) {
    "select vdisk file=`"$vhd`"", 'attach vdisk'
} else {
    "create vdisk file=`"$vhd`" maximum=2048 type=expandable", 'attach vdisk'
}
$script = New-TemporaryFile
try {
    Set-Content -LiteralPath $script -Value $commands -Encoding Ascii
    diskpart /s $script.FullName | Tee-Object -FilePath (Join-Path $PSScriptRoot 'test-disk.log')
} finally {
    Remove-Item -LiteralPath $script
}
