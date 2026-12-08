<#
.SYNOPSIS
  Kept for existing scripts: builds the Dewako Storage Suite recovery media with
  Build-DewakoSuiteMedia.ps1, which replaced this script's own steps.

.DESCRIPTION
  -Iso PATH       writes the ISO to PATH (its folder and file name are passed on).
  -UsbDrive F:    the drive letter of a USB stick: its disk number is looked up and
                  passed on; the builder refuses non-USB disks and asks you to type
                  ERASE DISK N before it erases anything.
  Every other option of Build-DewakoSuiteMedia.ps1 can be given to that script directly.
#>
[CmdletBinding()]
param(
    [string]$Iso,
    [string]$UsbDrive,
    [string]$WorkDir,
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$args2 = @{}
if ($Iso) { $args2.OutputDir = Split-Path ([IO.Path]::GetFullPath($Iso)) -Parent; $args2.IsoName = Split-Path $Iso -Leaf }
if ($WorkDir) { $args2.WorkDir = $WorkDir }
if ($SkipBuild) { $args2.SkipBuild = $true }
if ($UsbDrive) {
    $letter = $UsbDrive.TrimEnd('\').TrimEnd(':').ToUpper()
    if ($letter -notmatch '^[A-Z]$') { throw 'Give the USB drive as a letter, like F:' }
    $args2.UsbDisk = (Get-Partition -DriveLetter $letter | Get-Disk).Number
}
& (Join-Path $PSScriptRoot 'Build-DewakoSuiteMedia.ps1') @args2
exit $LASTEXITCODE
