# Prepares DISPOSABLE removable media for the physical write-protection check: erases it,
# makes one small NTFS volume, writes known files, deletes some of them (so that there are
# deleted files to lose), takes the disk offline and prints a hash of it. Run from an
# administrator PowerShell on a normal Windows PC, never in the recovery environment.
#   powershell -ExecutionPolicy Bypass -File prepare-test-media.ps1 -DiskNumber 3
# Everything on the disk is DESTROYED. The script refuses the boot or system disk, anything
# larger than 64 GB, and anything that is not removable or USB, and makes you type the disk
# number again. -AllowVirtual lets it run on a virtual disk, which is how it was tested.
# -CheckOnly runs the safety checks and says what it would erase, then stops: nothing is
# asked and nothing is changed.
param(
    [Parameter(Mandatory)][int]$DiskNumber,
    [int]$VolumeMB = 512,
    [string]$ManifestFolder = (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'Dewako-physical-test'),
    [switch]$AllowVirtual,
    [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'
if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run this from an administrator PowerShell.' }
$disk = Get-Disk -Number $DiskNumber -ErrorAction Stop
$drive = Get-CimInstance Win32_DiskDrive -Filter "Index=$DiskNumber"
$removable = $drive.MediaType -eq 'Removable Media' -or $disk.BusType -eq 'USB'
$virtual = $AllowVirtual -and $disk.BusType -eq 'File Backed Virtual'
if ($disk.IsBoot -or $disk.IsSystem) { throw "Disk $DiskNumber is the boot or system disk. Refusing." }
if (-not ($removable -or $virtual)) { throw "Disk $DiskNumber is not removable or USB ($($disk.BusType), $($drive.MediaType)). Refusing." }
if ($disk.Size -gt 64GB) { throw "Disk $DiskNumber is $([math]::Round($disk.Size/1GB)) GB. Refusing anything over 64 GB: this is for small disposable media." }
Write-Host "`nDisk $DiskNumber : $($disk.FriendlyName), $([math]::Round($disk.Size/1GB,1)) GB, $($disk.BusType), $($drive.MediaType), serial '$("$($disk.SerialNumber)".Trim())'" -ForegroundColor Yellow
Get-Partition -DiskNumber $DiskNumber -ErrorAction SilentlyContinue | ForEach-Object {
    $v = if ($_.DriveLetter) { Get-Volume -DriveLetter $_.DriveLetter -ErrorAction SilentlyContinue }
    $used = if ($v -and $v.Size) { ", $([math]::Round(($v.Size - $v.SizeRemaining)/1GB,2)) GB in use, label '$($v.FileSystemLabel)', $($v.FileSystem)" } else { '' }
    Write-Host "  partition $($_.PartitionNumber) $($_.DriveLetter): $([math]::Round($_.Size/1MB)) MB$used" -ForegroundColor Yellow
}
Write-Host "EVERYTHING on this disk will be erased." -ForegroundColor Red
if ($CheckOnly) { Write-Host "CheckOnly: this disk would be accepted. Nothing was changed." -ForegroundColor Green; return }
if ((Read-Host "Type ERASE DISK $DiskNumber to continue") -cne "ERASE DISK $DiskNumber") { throw 'Not confirmed. Nothing was changed.' }
New-Item -ItemType Directory -Force $ManifestFolder | Out-Null
if ($disk.PartitionStyle -ne 'RAW') { Clear-Disk -Number $DiskNumber -RemoveData -RemoveOEM -Confirm:$false }
Initialize-Disk -Number $DiskNumber -PartitionStyle GPT
$part = New-Partition -DiskNumber $DiskNumber -Size ($VolumeMB * 1MB) -AssignDriveLetter
Format-Volume -DriveLetter $part.DriveLetter -FileSystem NTFS -AllocationUnitSize 4096 -NewFileSystemLabel DEWAKOTEST -Confirm:$false | Out-Null
$root = "$($part.DriveLetter):\"
if ((Get-Volume -DriveLetter $part.DriveLetter).FileSystemLabel -ne 'DEWAKOTEST') { throw 'The new volume is not the one just made. Stopping before any file is written or deleted.' }
$random = [Random]::new(7)
function New-File($path, $bytes) { $b = New-Object byte[] $bytes; $random.NextBytes($b); [IO.File]::WriteAllBytes($path, $b) }
$folder = New-Item -ItemType Directory (Join-Path $root 'Work\Reports')
$kept = New-Item -ItemType Directory (Join-Path $root 'Keep')
New-File "$folder\quarterly report.docx" 90KB; New-File "$folder\archive.zip" 2MB; New-File "$folder\a tiny resident note.txt" 200
1..20 | ForEach-Object { New-File "$folder\many $_.bin" 1KB }
New-File "$kept\photo.jpg" 600KB
$manifest = foreach ($f in Get-ChildItem $folder, $kept -File) { [pscustomobject]@{ Deleted = ($f.DirectoryName -like '*Work*'); Name = $f.Name; Bytes = $f.Length; SHA256 = (Get-FileHash $f.FullName).Hash } }
Write-VolumeCache -DriveLetter $part.DriveLetter
# Deleted only inside the volume made above, whose label was just checked.
if ($folder.FullName -notlike "$root*") { throw 'Unexpected path.' }
Remove-Item (Join-Path $root 'Work') -Recurse
Write-VolumeCache -DriveLetter $part.DriveLetter
Start-Sleep 3
Set-Disk -Number $DiskNumber -IsOffline $true     # dismounts it: nothing writes after the hash
$csv = Join-Path $ManifestFolder "disk-$($disk.FriendlyName -replace '[^A-Za-z0-9]','_')-$(Get-Date -Format yyyyMMdd-HHmmss).csv"
$manifest | Export-Csv $csv -NoTypeInformation
Write-Host "`nFiles written and manifest saved: $csv  ($(@($manifest | Where-Object Deleted).Count) deleted, $(@($manifest | Where-Object { -not $_.Deleted }).Count) kept)" -ForegroundColor Green
$hashScript = Join-Path $PSScriptRoot 'hash-disk.ps1'
Write-Host "Baseline (disk is offline now; copy this line):" -ForegroundColor Green
& $hashScript -DiskNumber $DiskNumber -FirstMB 1024
Write-Host "`nNow unplug it. Do NOT plug it into another Windows PC before the test: Windows would mount it and write to it." -ForegroundColor Yellow
