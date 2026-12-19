<#
.SYNOPSIS
  Builds the Dewako Storage Suite recovery environment: a bootable WinPE (x64) ISO, or a
  bootable USB stick, with the storage app, the dsb console, the WinPE desktop launcher
  Dewako PC Info and the four hardware diagnostic tools.

.DESCRIPTION
  Needs the Windows ADK (Deployment Tools) and its WinPE add-on, both free from
  Microsoft. The script installs nothing and changes no system setting; if they are
  missing it stops and says what to install.

  Steps (each is logged to OUTPUT\build-<time>.log):
    1. check prerequisites (administrator, ADK, WinPE add-on, oscdimg, DISM);
    2. build DewakoRecovery.exe (the native storage window), dsb.exe and DewakoLauncher.exe;
    3. copype amd64 into a work folder;
    4. mount boot.wim; add the optional components the suite needs; add the selected
       drivers after checking each .inf; copy the suite and the diagnostic tools; write
       startnet.cmd, the network setting and the wallpaper; check every program's DLL
       imports against the image;
    5. unmount, export boot.wim with the chosen compression;
    6. put the media marker, build information and (if given) the WebView2 runtime on the
       media; write the ISO with the volume label DEWAKO_SUITE_X64;
    7. check the ISO (structure, files, boot files, label) and write SHA-256 hashes.

  Nothing in the image starts a disk operation by itself. Writing a USB stick ERASES the
  chosen disk: the script refuses non-USB disks and the Windows disk, and asks you to type
  a confirmation first. It never picks a USB device on its own.

.PARAMETER OutputDir
  Where the ISO, build information, hashes and log go. A previous ISO of the same name is
  kept, renamed with its time, never overwritten.
.PARAMETER DriverPath
  Folders with storage driver packages (.inf + .sys + .cat) to add, e.g. Intel RST/VMD
  (iaStorVD), RAID controllers. Each .inf is checked (x64, signed catalog present,
  duplicates) and listed in build-info.json. Nothing is downloaded or added on its own.
.PARAMETER HostStorageDrivers
  Also add the storage controller drivers this PC itself uses (classes SCSIAdapter and
  HDC: Intel RST/VMD, AMD RAID, vendor NVMe and RAID drivers), exported from the running
  Windows with dism /Online /Export-Driver. Only third-party drivers are exported; WinPE already
  has Windows' own. They go through the same checks as -DriverPath. Useful when the media
  is for this PC or identical ones.
.PARAMETER WebView2Runtime
  Folder of a fixed-version WebView2 runtime (the folder holding msedgewebview2.exe). It
  goes on the media, not into RAM. Without it the graphical storage app and the Sound test
  do not start in WinPE; the launcher says so and offers the dsb console.
.PARAMETER NoDiagnostics
  Leave Dewako PC Info and the four diagnostic tools out.
.PARAMETER Network
  Start networking in WinPE. Off by default: the suite needs no network.
.PARAMETER DebugLog
  Keep a verbose wpeinit log and a launcher console.
.PARAMETER Compression
  boot.wim compression: max (smallest, default), fast, none.
.PARAMETER SecureBoot2023
  Use the boot manager signed by "Windows UEFI CA 2023" (needed on PCs that revoked the
  2011 certificate, KB5025885). Default: the 2011-signed boot manager, which more PCs
  accept today.
.PARAMETER BootPrompt
  Keep the ISO's "Press any key to boot from CD or DVD" prompt on UEFI. Default: the ISO
  boots without it. (BIOS boot of the ISO always asks, as etfsboot.com does.)
.PARAMETER UsbDisk
  Disk NUMBER of a USB stick to write instead of an ISO. Erases it after confirmation.
.EXAMPLE
  .\Build-DewakoSuiteMedia.ps1 -WebView2Runtime 'D:\WebView2Fixed\Microsoft.WebView2.FixedVersionRuntime.131.0.2903.112.x64'
.EXAMPLE
  .\Build-DewakoSuiteMedia.ps1 -DriverPath D:\Drivers\IntelRST\VMD
.NOTES
  Run from an elevated PowerShell 7 (DISM needs administrator rights).
  See docs/WINPE.md.
#>
[CmdletBinding()]
param(
    [string]$OutputDir = (Join-Path $PSScriptRoot 'out'),
    [string]$IsoName = 'Dewako_Storage_Suite_WinPE_x64.iso',
    [ValidateSet('amd64')][string]$Architecture = 'amd64',
    [string[]]$DriverPath = @(),
    [switch]$HostStorageDrivers,
    [string]$WebView2Runtime,
    [switch]$NoDiagnostics,
    # Where the prebuilt diagnostic programs are; each must match desktop-tools.sha256.
    [string]$ToolsDir,
    [switch]$Network,
    [switch]$DebugLog,
    [ValidateSet('max', 'fast', 'none')][string]$Compression = 'max',
    [switch]$SecureBoot2023,
    [switch]$BootPrompt,
    [int]$UsbDisk = -1,
    [string]$WorkDir = (Join-Path $env:TEMP 'DewakoSuiteWinPE'),
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$winpe = Join-Path $repo 'winpe'
$product = 'Dewako Storage Suite'
$label = 'DEWAKO_SUITE_X64'
$version = (Select-String -Path (Join-Path $winpe 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
New-Item -ItemType Directory -Force $OutputDir | Out-Null
$log = Join-Path $OutputDir "build-$stamp.log"
Start-Transcript -Path $log | Out-Null

function Fail($msg) { Write-Host "`n$msg`n" -ForegroundColor Red; Stop-Transcript | Out-Null; exit 1 }
function Step($msg) { Write-Host "`n== $msg" -ForegroundColor Cyan }
function Run([string]$exe, [string[]]$arguments) {
    & $exe @arguments | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "$exe $($arguments -join ' ') failed with exit code $LASTEXITCODE" }
}

# ============================================================ 1. prerequisites
Step "$product $version - recovery media builder ($Architecture)"
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { Fail 'Run this from an elevated PowerShell (Run as administrator): DISM needs it.' }

$kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Assessment and Deployment Kit'
$deployEnv = Join-Path $kits 'Deployment Tools\DandISetEnv.bat'
$peRoot = Join-Path $kits 'Windows Preinstallation Environment'
$ocs = Join-Path $peRoot "$Architecture\WinPE_OCs"
$oscdimg = Join-Path $kits "Deployment Tools\$Architecture\Oscdimg\oscdimg.exe"
$fw = Join-Path $kits "Deployment Tools\$Architecture\Oscdimg"
$missing = @()
if (-not (Test-Path $deployEnv)) { $missing += 'Windows ADK - Deployment Tools' }
if (-not (Test-Path (Join-Path $peRoot 'copype.cmd'))) { $missing += 'Windows ADK WinPE add-on' }
if (-not (Test-Path $oscdimg)) { $missing += 'oscdimg (part of Deployment Tools)' }
if ($missing) {
    Fail @"
Missing: $($missing -join ', ')
Install from https://learn.microsoft.com/windows-hardware/get-started/adk-install :
  1. Windows ADK, with the "Deployment Tools" feature
     (winget install --id Microsoft.WindowsADK -e)
  2. Windows PE add-on for the ADK, same version
     (winget install --id Microsoft.WindowsADK.WinPEAddon -e)
then run this script again. Nothing was changed.
"@
}
$adkVersion = (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue | Where-Object DisplayName -eq 'Windows Assessment and Deployment Kit' | Select-Object -First 1).DisplayVersion
$peVersion = (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue | Where-Object DisplayName -match 'Preinstallation Environment' | Select-Object -First 1).DisplayVersion
Write-Host "ADK $adkVersion, WinPE add-on $peVersion"
if ($WebView2Runtime -and -not (Test-Path (Join-Path $WebView2Runtime 'msedgewebview2.exe'))) { Fail "$WebView2Runtime holds no msedgewebview2.exe: give the folder of a fixed-version WebView2 runtime." }

# USB target: checked and confirmed before anything is built.
$usbLetter = $null
if ($UsbDisk -ge 0) {
    $d = Get-Disk -Number $UsbDisk -ErrorAction SilentlyContinue
    if (-not $d) { Fail "There is no disk $UsbDisk." }
    if ($d.IsBoot -or $d.IsSystem) { Fail "Disk $UsbDisk holds the running Windows. Refusing." }
    if ($d.BusType -ne 'USB') { Fail "Disk $UsbDisk is not a USB disk (bus: $($d.BusType)). Refusing." }
    Write-Host "`nDisk $UsbDisk : $($d.FriendlyName), $([math]::Round($d.Size/1GB,1)) GB, serial $($d.SerialNumber)" -ForegroundColor Yellow
    Get-Partition -DiskNumber $UsbDisk -ErrorAction SilentlyContinue | ForEach-Object { Write-Host "  partition $($_.PartitionNumber) $($_.DriveLetter): $([math]::Round($_.Size/1GB,1)) GB" -ForegroundColor Yellow }
    Write-Host "EVERYTHING on disk $UsbDisk will be erased." -ForegroundColor Yellow
    $typed = Read-Host "Type ERASE DISK $UsbDisk to continue"
    if ($typed -cne "ERASE DISK $UsbDisk") { Fail 'Not confirmed. Nothing was changed.' }
}

# ============================================================ 2. programs
# The recovery environment is its own build (winpe/), separate from the desktop app: the
# desktop app is neither built nor put on the media.
$static = Join-Path $winpe 'target\release'
if (-not $SkipBuild) {
    Step 'Building the WinPE programs: DewakoRecovery.exe, dsb.exe, DewakoLauncher.exe (C runtime linked in: WinPE has no Visual C++ runtime)'
    Push-Location $winpe
    try {
        $env:RUSTFLAGS = '-C target-feature=+crt-static'
        # --locked: exactly the dependency versions committed in Cargo.lock.
        Run 'cargo' @('build', '--release', '--locked')
    } finally { Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue; Pop-Location }
}
$programs = [ordered]@{
    'DewakoRecovery.exe'     = Join-Path $static 'dewako-recovery.exe'
    'dsb.exe'                = Join-Path $static 'dsb.exe'
    'DewakoLauncher.exe'     = Join-Path $static 'dewako-launcher.exe'
}
foreach ($p in $programs.GetEnumerator()) { if (-not (Test-Path $p.Value)) { Fail "$($p.Value) is missing: build it first (or leave out -SkipBuild)." } }

if (-not $ToolsDir) { $ToolsDir = Join-Path $repo 'Desktop Tools' }
$tools = [ordered]@{
    'PC Info'       = 'DewakoPCInfo.exe'
    'Screen Test'   = 'DewakoScreenTester.exe'
    'Keyboard Test' = 'Dewako Keyboard Test1.exe'
    'Battery Test'  = 'DewakoBatteryInfo-1.2.0.exe'
    'Sound Test'    = 'Dewako Audio Test.exe'
}
if (-not $NoDiagnostics) {
    # These are prebuilt and not in the repository, so only the exact files listed there go in.
    $pinned = @{}
    foreach ($line in Get-Content (Join-Path $PSScriptRoot 'desktop-tools.sha256')) {
        if ($line -match '^([0-9A-Fa-f]{64})  (.+)$') { $pinned[$Matches[2]] = $Matches[1] }
    }
    foreach ($t in $tools.GetEnumerator()) {
        $file = Join-Path $ToolsDir $t.Value
        if (-not (Test-Path $file)) { Fail "$file ($($t.Key)) is missing." }
        if (-not $pinned[$t.Value]) { Fail "$($t.Value) has no hash in recovery\desktop-tools.sha256." }
        if ((Get-FileHash $file -Algorithm SHA256).Hash -ne $pinned[$t.Value]) { Fail "$file is not the program listed in recovery\desktop-tools.sha256." }
    }
}

# ============================================================ 3. copype
Step "Copying WinPE to $WorkDir"
$mount = Join-Path $WorkDir 'mount'
if (Test-Path (Join-Path $mount 'Windows')) { Fail "$mount still holds a mounted image. Run: dism /Unmount-Image /MountDir:`"$mount`" /Discard" }
if (Test-Path $WorkDir) { Remove-Item $WorkDir -Recurse -Force }
cmd /c "`"$deployEnv`" && copype $Architecture `"$WorkDir`"" | Out-Host
if ($LASTEXITCODE -ne 0) { Fail 'copype failed.' }
$media = Join-Path $WorkDir 'media'
$wim = Join-Path $media 'sources\boot.wim'

# ============================================================ 4. the image
Step 'Mounting boot.wim'
Run 'dism.exe' @('/Mount-Image', "/ImageFile:$wim", '/Index:1', "/MountDir:$mount")
$committed = $false
$drivers = @()
$components = @()
try {
    # --- optional components, in dependency order, each with its language pack:
    #   WMI            BitLocker tools, Battery test (WMI queries), storage cmdlets
    #   NetFx          the four .NET diagnostic tools; also required by PowerShell
    #   Scripting, PowerShell, StorageWMI
    #                  the storage app's partition creation and volume tools, which use
    #                  Windows' storage cmdlets
    #   SecureStartup, EnhancedStorage
    #                  BitLocker unlock (manage-bde) with a password or recovery key
    # Networking, multimedia and fonts are not added: nothing here needs them.
    $want = @('WinPE-WMI', 'WinPE-NetFx', 'WinPE-Scripting', 'WinPE-PowerShell', 'WinPE-StorageWMI', 'WinPE-SecureStartup', 'WinPE-EnhancedStorage')
    foreach ($c in $want) {
        Step "Adding $c"
        $cab = Join-Path $ocs "$c.cab"
        if (-not (Test-Path $cab)) { throw "$cab is missing from the WinPE add-on." }
        Run 'dism.exe' @("/Image:$mount", '/Add-Package', "/PackagePath:$cab")
        $lang = Join-Path $ocs "en-us\$($c)_en-us.cab"
        if (Test-Path $lang) { Run 'dism.exe' @("/Image:$mount", '/Add-Package', "/PackagePath:$lang") }
        $components += $c
    }

    # --- drivers, each .inf checked first
    if ($HostStorageDrivers) {
        # Export-WindowsDriver only reads the running Windows' driver store into a work folder.
        $export = Join-Path $WorkDir 'HostDrivers'
        New-Item -ItemType Directory -Force $export | Out-Null
        Write-Host 'Exporting this PC''s third-party drivers to pick the storage controller ones'
        Run 'dism.exe' @('/Online', '/Export-Driver', "/Destination:$export")
        $storage = @(Get-ChildItem $export -Recurse -Filter *.inf | Where-Object {
            # By class name, or by class GUID (SCSIAdapter 4d36e97b, HDC 4d36e96a).
            (Get-Content $_.FullName -Raw) -match '(?im)^\s*(Class\s*=\s*"?(SCSIAdapter|HDC)"?|ClassGuid\s*=\s*\{(4d36e97b|4d36e96a)-e325-11ce-bfc1-08002be10318\})\s*$'
        })
        foreach ($inf in $storage) { Write-Host "  host storage driver: $($inf.Directory.Name)" }
        if ($storage.Count -eq 0) { Write-Host '  This PC uses no third-party storage controller driver: WinPE''s own drivers cover it.' }
        $DriverPath += @($storage | ForEach-Object { $_.DirectoryName } | Select-Object -Unique)
    }
    $seen = @{}
    foreach ($dir in $DriverPath) {
        if (-not (Test-Path $dir)) { throw "Driver folder $dir does not exist." }
        foreach ($inf in Get-ChildItem $dir -Recurse -Filter *.inf) {
            $text = Get-Content $inf.FullName -Raw
            $entry = [ordered]@{ inf = $inf.FullName; status = 'added'; problems = @() }
            $class = [regex]::Match($text, '(?im)^\s*Class\s*=\s*(.+)$').Groups[1].Value.Trim()
            $ver = [regex]::Match($text, '(?im)^\s*DriverVer\s*=\s*(.+)$').Groups[1].Value.Trim()
            $cat = [regex]::Match($text, '(?im)^\s*CatalogFile(?:\.NTamd64)?\s*=\s*(.+)$').Groups[1].Value.Trim()
            $entry.class = $class; $entry.version = $ver
            if (-not $cat) { $entry.problems += 'no CatalogFile: unsigned package' }
            elseif (-not (Test-Path (Join-Path $inf.DirectoryName $cat))) { $entry.problems += "catalog $cat is missing" }
            $decorated = [regex]::IsMatch($text, '(?i)\.NT(amd64|x86|arm64|arm)\b')
            if ($decorated -and -not [regex]::IsMatch($text, '(?i)\.NTamd64\b')) { $entry.problems += 'no x64 (NTamd64) section' }
            $key = "$($inf.Name.ToLower())|$ver"
            if ($seen.ContainsKey($key)) { $entry.status = 'skipped'; $entry.problems += "duplicate of $($seen[$key])" }
            elseif ($entry.problems.Count -gt 0) { $entry.status = 'skipped' }
            else {
                $seen[$key] = $inf.FullName
                Run 'dism.exe' @("/Image:$mount", '/Add-Driver', "/Driver:$($inf.FullName)")
            }
            if ($entry.status -eq 'skipped') { Write-Host "Skipped $($inf.FullName): $($entry.problems -join '; ')" -ForegroundColor Yellow }
            $drivers += $entry
        }
    }

    # --- the suite
    Step 'Copying Dewako Storage Suite'
    $suite = Join-Path $mount 'DewakoSuite'
    New-Item -ItemType Directory -Force $suite | Out-Null
    foreach ($p in $programs.GetEnumerator()) { Copy-Item $p.Value (Join-Path $suite $p.Key) }
    if (-not $NoDiagnostics) {
        $td = New-Item -ItemType Directory -Force (Join-Path $suite 'Tools')
        foreach ($t in $tools.GetEnumerator()) {
            $src = Join-Path $ToolsDir $t.Value
            $dst = Join-Path $td $t.Value
            Copy-Item $src $dst
            if ((Get-FileHash $src).Hash -ne (Get-FileHash $dst).Hash) { throw "$($t.Value) changed while copying." }
        }
    }
    Copy-Item (Join-Path $PSScriptRoot 'winpe\README-RECOVERY.txt') $suite

    # --- start-up: wpeinit (network off unless asked), then the desktop launcher; the
    # console stays open as the fallback.
    $unattend = Join-Path $suite 'Unattend.xml'
    $net = if ($Network) { 'true' } else { 'false' }
    (Get-Content (Join-Path $PSScriptRoot 'winpe\Unattend.xml') -Raw).Replace('{{NETWORK}}', $net) | Set-Content $unattend -Encoding UTF8
    $startnet = (Get-Content (Join-Path $PSScriptRoot 'winpe\startnet.cmd') -Raw).Replace("`r`n", "`n").Replace("`n", "`r`n").Replace('{{VERSION}}', $version).Replace('{{DEBUG}}', $(if ($DebugLog) { '1' } else { '0' }))
    Set-Content -Path (Join-Path $mount 'Windows\System32\startnet.cmd') -Value $startnet -Encoding ASCII

    # --- source protection: Windows PE mounts every NTFS volume read-write at start and
    # NTFS then writes its own records into free space, destroying deleted files. With the
    # SAN policy "offline all" the disks stay offline until the suite brings each one
    # online write protected. Removable media (USB sticks, cards) are not covered by it.
    Step 'Setting the disk policy: every disk starts offline'
    reg.exe load HKLM\DewakoPE (Join-Path $mount 'Windows\System32\config\SYSTEM') | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'The image registry could not be opened.' }
    try {
        $key = 'HKLM\DewakoPE\ControlSet001\Services\partmgr\Parameters'
        reg.exe add $key /v SanPolicy /t REG_DWORD /d 3 /f | Out-Null
        if ($LASTEXITCODE -ne 0 -or -not ((reg.exe query $key /v SanPolicy) -match '0x3')) { throw 'The disk policy was not set.' }
    } finally {
        [gc]::Collect(); Start-Sleep -Seconds 1
        reg.exe unload HKLM\DewakoPE | Out-Null
    }
    if ($LASTEXITCODE -ne 0) { throw 'The image registry could not be closed.' }

    # --- wallpaper
    $wall = Join-Path $mount 'Windows\System32\winpe.jpg'
    if (Test-Path $wall) {
        takeown /f "$wall" | Out-Null
        icacls "$wall" /grant '*S-1-5-32-544:F' | Out-Null
        & (Join-Path $PSScriptRoot 'winpe\New-Wallpaper.ps1') -Path $wall -Product $product -Version $version
    }

    # --- every program's DLLs must exist in the image (api-ms-win-* are API sets).
    # Some DLLs live only in WinSxS (comctl32 v6 in WinPE); the loader finds them there
    # when the program's manifest names their assembly, so that counts as found.
    Step 'Checking program dependencies against the image'
    $sxs = @{ 'comctl32.dll' = 'Microsoft.Windows.Common-Controls'; 'gdiplus.dll' = 'Microsoft.Windows.GdiPlus' }
    $check = Get-ChildItem $suite -Recurse -Filter *.exe
    $problems = @()
    foreach ($exe in $check) {
        $bytes = $null
        foreach ($dll in (& (Join-Path $PSScriptRoot 'winpe\Get-PeImports.ps1') -Path $exe.FullName)) {
            if ($dll -match '^(api|ext)-ms-') { continue }
            if (Test-Path (Join-Path $mount "Windows\System32\$dll")) { continue }
            $assembly = $sxs[$dll.ToLower()]
            if ($assembly) {
                if (-not $bytes) { $bytes = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe.FullName)) }
                $folder = 'amd64_' + $assembly.ToLower() + '_*'
                $inSxs = Get-ChildItem (Join-Path $mount 'Windows\WinSxS') -Directory -Filter $folder -ErrorAction SilentlyContinue |
                    Where-Object { Test-Path (Join-Path $_.FullName $dll) }
                if ($bytes.Contains("name=`"$assembly`"") -and $inSxs) { Write-Host "$($exe.Name): $dll from WinSxS ($assembly, named in its manifest)"; continue }
            }
            $problems += "$($exe.Name) needs $dll"
        }
    }
    if ($problems) { Write-Host ($problems -join "`n") -ForegroundColor Yellow; throw 'Programs need DLLs the image does not have (listed above).' }
    Write-Host "All $($check.Count) programs find their DLLs in the image."
    $committed = $true
} finally {
    Step 'Unmounting boot.wim'
    $mode = if ($committed) { '/Commit' } else { '/Discard' }
    dism.exe /Unmount-Image /MountDir:"$mount" $mode | Out-Host
}
if ($LASTEXITCODE -ne 0) { Fail 'Unmounting boot.wim failed.' }

# Exporting also drops the space that adding packages left behind.
Step "Exporting boot.wim ($Compression compression)"
$tmp = Join-Path $WorkDir 'boot-export.wim'
Run 'dism.exe' @('/Export-Image', "/SourceImageFile:$wim", '/SourceIndex:1', "/DestinationImageFile:$tmp", "/Compress:$Compression")
Move-Item $tmp $wim -Force

# ============================================================ 6. media
Step 'Writing the media files'
$mediaSuite = New-Item -ItemType Directory -Force (Join-Path $media 'DewakoSuite')
# Drivers copied here later (on a USB stick) are loaded by the launcher when WinPE starts.
$mediaDrivers = New-Item -ItemType Directory -Force (Join-Path $media 'Drivers')
Set-Content (Join-Path $mediaDrivers 'README.txt') -Encoding utf8 -Value @(
    'Storage controller drivers for Dewako Storage Suite recovery media.',
    '',
    'Copy a driver package (its .inf, .sys and .cat files, in a folder of its own) here.',
    'When the recovery environment starts, the launcher loads every .inf in this folder',
    'and its subfolders into memory with drvload. Nothing is installed on any disk.',
    'Use x64 drivers for Windows 10/11, such as Intel RST/VMD (iaStorVD) or a RAID',
    'controller''s driver, from the PC or controller maker.',
    '',
    'The launcher''s "This computer" panel lists storage controllers that still have no driver.'
)
if ($WebView2Runtime) {
    Write-Host "Copying the WebView2 runtime from $WebView2Runtime"
    Copy-Item $WebView2Runtime (Join-Path $mediaSuite 'WebView2') -Recurse
}
$hashes = [ordered]@{}
foreach ($p in $programs.GetEnumerator()) { $hashes[$p.Key] = (Get-FileHash $p.Value -Algorithm SHA256).Hash }
if (-not $NoDiagnostics) { foreach ($t in $tools.GetEnumerator()) { $hashes["Tools\$($t.Value)"] = (Get-FileHash (Join-Path $ToolsDir $t.Value) -Algorithm SHA256).Hash } }
$git = (git -C $repo rev-parse --short HEAD 2>$null)
$dirty = [bool](git -C $repo status --porcelain 2>$null)
$info = [ordered]@{
    product = $product; version = $version; built = (Get-Date).ToString('o'); git_commit = $git; git_uncommitted_changes = $dirty
    architecture = $Architecture; adk = $adkVersion; winpe_addon = $peVersion; optional_components = $components
    drivers = $drivers; diagnostics = -not $NoDiagnostics; network = [bool]$Network; compression = $Compression
    secure_boot_ca = $(if ($SecureBoot2023) { 'Windows UEFI CA 2023' } else { 'Microsoft Windows Production PCA 2011' })
    webview2_runtime = $(if ($WebView2Runtime) { (Get-Item (Join-Path $WebView2Runtime 'msedgewebview2.exe')).VersionInfo.ProductVersion } else { $null })
    uefi_boot_prompt = [bool]$BootPrompt; volume_label = $label; files_sha256 = $hashes
}
$info | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $mediaSuite 'media.id') -Encoding UTF8

if ($UsbDisk -ge 0) {
    Step "Writing disk $UsbDisk"
    # UEFI and BIOS: one active FAT32 partition (boot.wim stays well under 4 GB).
    Clear-Disk -Number $UsbDisk -RemoveData -RemoveOEM -Confirm:$false
    Initialize-Disk -Number $UsbDisk -PartitionStyle MBR
    $part = New-Partition -DiskNumber $UsbDisk -UseMaximumSize -IsActive -AssignDriveLetter
    Format-Volume -Partition $part -FileSystem FAT32 -NewFileSystemLabel 'DEWAKOSUITE' -Confirm:$false | Out-Null
    $usbLetter = "$($part.DriveLetter):"
    robocopy.exe $media "$usbLetter\" /E /NFL /NDL /NJH /NJS | Out-Host
    if ($LASTEXITCODE -ge 8) { Fail 'Copying the media to the USB stick failed.' }
    # BIOS boot code; UEFI firmware boots \EFI\Boot\bootx64.efi from the FAT32 partition.
    & (Join-Path $kits "Deployment Tools\$Architecture\BCDBoot\bootsect.exe") /nt60 $usbLetter /force /mbr | Out-Host
    if ($LASTEXITCODE -ne 0) { Fail 'bootsect failed: the stick may boot on UEFI only.' }
    Write-Host "`nRecovery USB stick written: disk $UsbDisk ($usbLetter)." -ForegroundColor Green
    Stop-Transcript | Out-Null
    exit 0
}

# ============================================================ 7. ISO
$iso = Join-Path $OutputDir $IsoName
if (Test-Path $iso) {
    $kept = Join-Path $OutputDir ("{0}.previous-{1}.iso" -f [IO.Path]::GetFileNameWithoutExtension($IsoName), $stamp)
    Move-Item $iso $kept
    Write-Host "The previous ISO was kept as $kept"
}
# UEFI boot image: without "Press any key to boot from CD or DVD" by default, so the ISO
# starts by itself (in a VM the prompt is easily missed and firmware then gives up).
# -BootPrompt keeps the prompt, so a disc left in the drive does not start the suite.
$efiName = 'efisys' + $(if ($BootPrompt) { '' } else { '_noprompt' }) + $(if ($SecureBoot2023) { '_EX' } else { '' }) + '.bin'
$efiBin = Join-Path $fw $efiName
if ($SecureBoot2023) {
    # The 2023-signed boot managers replace the 2011-signed ones on the media.
    $exBoot = Join-Path $peRoot "$Architecture\Media\EFI\Boot\bootx64_EX.efi"
    $exMgr = Join-Path $peRoot "$Architecture\Media\bootmgr_EX.efi"
    foreach ($f in @($efiBin, $exBoot)) { if (-not (Test-Path $f)) { Fail "$f is missing: this ADK has no 2023-signed boot files. Update the ADK or leave out -SecureBoot2023." } }
    Copy-Item $exBoot (Join-Path $media 'EFI\Boot\bootx64.efi') -Force
    if (Test-Path $exMgr) { Copy-Item $exMgr (Join-Path $media 'bootmgr.efi') -Force }
}
Step "Writing $iso"
Run $oscdimg @('-m', '-o', '-u2', '-udfver102', "-l$label", "-bootdata:2#p0,e,b$(Join-Path $fw 'etfsboot.com')#pEF,e,b$efiBin", $media, $iso)

Step 'Checking the ISO'
$img = Mount-DiskImage -ImagePath $iso -PassThru
try {
    $vol = $img | Get-Volume
    $root = "$($vol.DriveLetter):\"
    $need = @('bootmgr', 'boot\bcd', 'boot\boot.sdi', 'efi\boot\bootx64.efi', 'efi\microsoft\boot\bcd', 'sources\boot.wim', 'DewakoSuite\media.id')
    $absent = $need | Where-Object { -not (Test-Path (Join-Path $root $_)) }
    if ($absent) { throw "The ISO lacks: $($absent -join ', ')" }
    if ($vol.FileSystemLabel -ne $label) { throw "The ISO label is '$($vol.FileSystemLabel)', not $label." }
    $wimInfo = dism.exe /Get-WimInfo /WimFile:"$(Join-Path $root 'sources\boot.wim')" /Index:1 | Out-String
    if ($wimInfo -notmatch 'Architecture : x64') { throw 'boot.wim is not x64.' }
    Write-Host "ISO structure checked: label $label, BIOS and UEFI boot files, x64 boot.wim, suite marker."
} finally { Dismount-DiskImage -ImagePath $iso | Out-Null }

$sums = @()
$sums += "$((Get-FileHash $iso -Algorithm SHA256).Hash.ToLower())  $IsoName"
foreach ($p in $programs.GetEnumerator()) { $sums += "$((Get-FileHash $p.Value -Algorithm SHA256).Hash.ToLower())  DewakoSuite\$($p.Key)" }
$sums += "$((Get-FileHash $wim -Algorithm SHA256).Hash.ToLower())  boot.wim"
$sums | Set-Content (Join-Path $OutputDir 'SHA256SUMS.txt') -Encoding ASCII
$info.iso = @{ name = $IsoName; size = (Get-Item $iso).Length; sha256 = (Get-FileHash $iso -Algorithm SHA256).Hash }
$info.boot_wim_size = (Get-Item $wim).Length
$info | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $OutputDir 'build-info.json') -Encoding UTF8
Write-Host "`nISO written: $iso ($([math]::Round((Get-Item $iso).Length/1MB)) MB)" -ForegroundColor Green
Write-Host 'Boot it in a virtual machine before relying on it (docs/WINPE.md, "Testing").'
Stop-Transcript | Out-Null
