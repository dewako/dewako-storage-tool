<#
.SYNOPSIS
  Builds the Dewako recovery environment: a WinPE image that starts the dsb command-line
  tool, so a disk can be restored (or backed up offline) when Windows will not start.

.DESCRIPTION
  Needs the Windows ADK and its WinPE add-on (free from Microsoft). The script installs
  nothing and changes no system setting; it stops with instructions if they are missing.

  Steps:
    1. builds dsb.exe with the C runtime linked in (WinPE has no Visual C++ runtime);
    2. copype amd64 into a working folder;
    3. mounts boot.wim, copies dsb.exe and a startnet.cmd that starts it, unmounts;
    4. writes an ISO (default), or a bootable USB stick when -UsbDrive is given.

  Writing a USB stick ERASES it. The script asks you to type the drive letter again
  before it does, and refuses the system drive.

.EXAMPLE
  .\make-recovery-media.ps1 -Iso D:\DewakoRecovery.iso
.EXAMPLE
  .\make-recovery-media.ps1 -UsbDrive F:
.NOTES
  Run from an elevated PowerShell (DISM and MakeWinPEMedia need administrator rights).
  Status: the build steps are written to the ADK's documented commands; booting the
  result has NOT been tested on this project's development PC (no ADK installed there).
  See docs/BACKUP.md, "Recovery environment".
#>
[CmdletBinding()]
param(
    [string]$Iso = (Join-Path $PSScriptRoot 'DewakoRecovery.iso'),
    [string]$UsbDrive,
    [string]$WorkDir = (Join-Path $env:TEMP 'DewakoWinPE'),
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$tauri = Join-Path $repo 'app\src-tauri'

function Fail($msg) { Write-Host "`n$msg`n" -ForegroundColor Red; exit 1 }

# --- prerequisites -----------------------------------------------------------------
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { Fail 'Run this from an elevated PowerShell (Run as administrator).' }

$kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Assessment and Deployment Kit'
$deploy = Join-Path $kits 'Deployment Tools\DandISetEnv.bat'
$winpe = Join-Path $kits 'Windows Preinstallation Environment'
if (-not (Test-Path $deploy) -or -not (Test-Path (Join-Path $winpe 'copype.cmd'))) {
    Fail @"
The Windows ADK and its WinPE add-on are needed and were not found in
  $kits
Install both from https://learn.microsoft.com/windows-hardware/get-started/adk-install
(choose "Deployment Tools" in the ADK, then install the "Windows PE add-on"), and run
this script again. Nothing was changed.
"@
}

if ($UsbDrive) {
    $UsbDrive = $UsbDrive.TrimEnd('\').ToUpper()
    if ($UsbDrive -notmatch '^[A-Z]:$') { Fail 'Give the USB drive as a letter, like F:' }
    if ($UsbDrive -eq $env:SystemDrive.ToUpper()) { Fail 'That is the Windows drive.' }
    $vol = Get-Volume -DriveLetter $UsbDrive[0] -ErrorAction SilentlyContinue
    if (-not $vol) { Fail "No volume $UsbDrive." }
    $disk = Get-Partition -DriveLetter $UsbDrive[0] | Get-Disk
    if ($disk.IsBoot -or $disk.IsSystem) { Fail "$UsbDrive is on the disk Windows runs from." }
    if ($disk.BusType -ne 'USB') { Fail "$UsbDrive is not on a USB disk (bus: $($disk.BusType)). Refusing." }
    Write-Host "`n$UsbDrive is on disk $($disk.Number): $($disk.FriendlyName), $([math]::Round($disk.Size/1GB,1)) GB." -ForegroundColor Yellow
    Write-Host 'EVERYTHING on that USB stick will be erased.' -ForegroundColor Yellow
    $again = Read-Host "Type the drive letter again ($UsbDrive) to continue"
    if ($again.TrimEnd('\').ToUpper() -ne $UsbDrive) { Fail 'Not confirmed. Nothing was changed.' }
}

# --- 1. dsb.exe with the static C runtime --------------------------------------------
$dsb = Join-Path $tauri 'target-recovery\release\dsb.exe'
if (-not $SkipBuild) {
    Write-Host 'Building dsb.exe (static C runtime)…'
    Push-Location $tauri
    try {
        $env:RUSTFLAGS = '-C target-feature=+crt-static'
        cargo build --release --bin dsb --target-dir target-recovery
        if ($LASTEXITCODE -ne 0) { Fail 'cargo build failed.' }
    } finally { Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue; Pop-Location }
}
if (-not (Test-Path $dsb)) { Fail "dsb.exe not found at $dsb" }

# --- 2. copype -----------------------------------------------------------------------
if (Test-Path $WorkDir) {
    if (Test-Path (Join-Path $WorkDir 'mount\Windows')) { Fail "$WorkDir\mount still holds a mounted image. Run: dism /Unmount-Image /MountDir:`"$WorkDir\mount`" /Discard" }
    Remove-Item $WorkDir -Recurse -Force
}
Write-Host "Copying WinPE files to $WorkDir…"
cmd /c "`"$deploy`" && copype amd64 `"$WorkDir`"" | Out-Host
if ($LASTEXITCODE -ne 0) { Fail 'copype failed.' }

# --- 3. add dsb.exe and the start script ------------------------------------------------
$mount = Join-Path $WorkDir 'mount'
$wim = Join-Path $WorkDir 'media\sources\boot.wim'
dism /Mount-Image /ImageFile:"$wim" /Index:1 /MountDir:"$mount" | Out-Host
if ($LASTEXITCODE -ne 0) { Fail 'Mounting boot.wim failed.' }
$ok = $false
try {
    $tools = Join-Path $mount 'Dewako'
    New-Item -ItemType Directory -Force $tools | Out-Null
    Copy-Item $dsb $tools
    Copy-Item (Join-Path $repo 'docs\BACKUP.md') $tools -ErrorAction SilentlyContinue
    $startnet = @'
@echo off
wpeinit
cd /d X:\Dewako
cls
echo.
echo  Dewako Storage Tool - recovery environment
echo  ------------------------------------------
echo  Archives on other disks get drive letters when WinPE starts; run "dsb disks"
echo  and "dir C:\" "dir D:\" ... to find them.
echo.
echo    dsb disks                         list disks
echo    dsb info  ARCHIVE.dsb             show an archive (asks for its password)
echo    dsb verify ARCHIVE.dsb --chunks   check every chunk
echo    dsb restore ARCHIVE.dsb --disk N  restore to disk N (asks you to type a confirmation)
echo    dsb backup --disk N --to F:\x.dsb back up disk N offline
echo    dsb resume                        continue an interrupted backup or restore
echo.
echo  WinPE forgets everything on X: when it restarts. So that an interrupted job can
echo  be continued after a restart, keep its journal on a real disk first, e.g.:
echo    set DEWAKO_JOURNAL_DIR=F:\dewako-jobs
echo.
echo  Type "wpeutil reboot" to restart, "wpeutil shutdown" to turn off.
echo.
X:\Dewako\dsb.exe disks
'@
    Set-Content -Path (Join-Path $mount 'Windows\System32\startnet.cmd') -Value $startnet -Encoding ASCII
    $ok = $true
} finally {
    $mode = if ($ok) { '/Commit' } else { '/Discard' }
    dism /Unmount-Image /MountDir:"$mount" $mode | Out-Host
}
if ($LASTEXITCODE -ne 0) { Fail 'Unmounting boot.wim failed.' }

# --- 4. media ---------------------------------------------------------------------------
if ($UsbDrive) {
    cmd /c "`"$deploy`" && MakeWinPEMedia /UFD /F `"$WorkDir`" $UsbDrive" | Out-Host
    if ($LASTEXITCODE -ne 0) { Fail 'MakeWinPEMedia failed.' }
    Write-Host "`nRecovery USB stick written to $UsbDrive." -ForegroundColor Green
} else {
    if (Test-Path $Iso) { Fail "$Iso already exists. Choose another name with -Iso." }
    cmd /c "`"$deploy`" && MakeWinPEMedia /ISO `"$WorkDir`" `"$Iso`"" | Out-Host
    if ($LASTEXITCODE -ne 0) { Fail 'MakeWinPEMedia failed.' }
    Write-Host "`nRecovery ISO written: $Iso" -ForegroundColor Green
}
Write-Host 'Test it in a virtual machine before relying on it.'
