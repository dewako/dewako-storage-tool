# Tests Wait-BasicVolume with stand-ins for the storage cmdlets; no disk is touched.
# Windows only: the function being tested is about Windows disks and drive letters.
# Test-Path is deliberately not replaced: the pretend volume gets the letter of a drive
# that really exists, or of one that does not, and the real check decides.
#   pwsh -NoProfile -File testing/wait-volume.tests.ps1
$ErrorActionPreference = 'Stop'
function Assert-WindowsHost([PlatformID]$Platform = [Environment]::OSVersion.Platform) {
    if ($Platform -ne [PlatformID]::Win32NT) { throw "These tests run only on Windows (this is $Platform)." }
}
Assert-WindowsHost
. (Join-Path $PSScriptRoot 'wait-volume.ps1')

# What the pretend machine does, set by each test.
$script:world = @{}
$present = [IO.Path]::GetPathRoot([Environment]::SystemDirectory)[0]
$used = [IO.DriveInfo]::GetDrives().Name + (Get-PSDrive -PSProvider FileSystem).Name | ForEach-Object { $_[0] }
$absent = [char[]](90..68) | Where-Object { $_ -notin $used } | Select-Object -First 1
if (-not $absent) { throw 'Every drive letter is in use; the missing-path test needs a free one.' }
function Get-Partition {
    param($DiskNumber)
    $script:world.lookups++
    if ($script:world.lookups -le $script:world.partitionAfter) { return }
    [pscustomobject]@{ Type = 'Basic'; DriveLetter = $script:world.letter }
}
function Add-PartitionAccessPath {
    [CmdletBinding()]
    param([Parameter(ValueFromPipeline)]$Partition, [switch]$AssignDriveLetter)
    process {
        $script:world.assignments++
        if ($script:world.assignments -le $script:world.assignFailures) { throw 'the disk is busy' }
        if (-not $script:world.letterNeverShows) { $script:world.letter = $present }
        'output the caller must not receive'
    }
}
function Get-Volume {
    param($DriveLetter)
    $script:world.volumeLookups++
    if ($script:world.volumeLookups -le $script:world.volumeAfter) { return }
    [pscustomobject]@{ FileSystem = $script:world.fileSystem }
}

function Start-World($changes) {
    $script:world = @{ lookups = 0; partitionAfter = 0; letter = $present; assignments = 0; assignFailures = 0
        volumeLookups = 0; volumeAfter = 0; fileSystem = 'NTFS'; letterNeverShows = $false }
    foreach ($k in $changes.Keys) { $script:world[$k] = $changes[$k] }
}
$script:failed = 0
function Test-Case($name, [scriptblock]$body) {
    try { & $body; Write-Host "ok    $name" }
    catch { $script:failed++; Write-Host "FAIL  $name : $($_.Exception.Message)" }
}
function Assert($condition, $what) { if (-not $condition) { throw $what } }
function Get-Failure([scriptblock]$body) { try { & $body | Out-Null; '' } catch { $_.Exception.Message } }

Test-Case 'another operating system is refused, by name' {
    $message = Get-Failure { Assert-WindowsHost -Platform ([PlatformID]::Unix) }
    Assert ($message -like '*only on Windows*Unix*') "message: $message"
    Assert-WindowsHost -Platform ([PlatformID]::Win32NT)
}
Test-Case 'a ready volume is returned at once' {
    Start-World @{}
    Assert ((Wait-BasicVolume -DiskNumber 9 -PollMilliseconds 10) -eq $present) 'wrong letter'
    Assert ($script:world.lookups -eq 1) "looked $($script:world.lookups) times"
}
Test-Case 'a partition and volume that appear late are waited for' {
    Start-World @{ partitionAfter = 5; volumeAfter = 3 }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    Assert ((Wait-BasicVolume -DiskNumber 9 -TimeoutSeconds 30 -PollMilliseconds 10) -eq $present) 'wrong letter'
    Assert ($script:world.lookups -gt 5 -and $script:world.volumeLookups -gt 3) 'returned before the volume was there'
    Assert ($watch.Elapsed.TotalSeconds -lt 30) "took $($watch.Elapsed.TotalSeconds) s"
}
Test-Case 'a missing drive letter is assigned, retrying after a failure' {
    Start-World @{ letter = [char]0; assignFailures = 2 }
    $got = @(Wait-BasicVolume -DiskNumber 9 -PollMilliseconds 10)
    Assert ($got.Count -eq 1 -and $got[0] -eq $present) "returned: $($got -join ', ')"
    Assert ($script:world.assignments -eq 3) "assigned $($script:world.assignments) times"
}
foreach ($case in @(
        @{ name = 'no partition'; world = @{ partitionAfter = 1000000 }; says = 'no basic partition yet' },
        @{ name = 'no drive letter'; world = @{ letter = [char]0; assignFailures = 1000000 }; says = 'the disk is busy' },
        @{ name = 'no file system'; world = @{ fileSystem = '' }; says = "drive ${present}: is not readable yet" },
        @{ name = 'a missing drive path'; world = @{ letter = $absent }; says = "drive ${absent}: is not readable yet" },
        @{ name = 'an assigned letter that never shows'; world = @{ letter = [char]0; letterNeverShows = $true }; says = 'a drive letter was assigned but does not show yet' })) {
    Test-Case "$($case.name) ends in a mount-readiness failure within the time limit" {
        Start-World $case.world
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $message = Get-Failure { Wait-BasicVolume -DiskNumber 9 -TimeoutSeconds 1 -PollMilliseconds 50 }
        Assert ($message -like "Mount readiness:*not ready within 1 s*$($case.says)*") "message: $message"
        Assert ($watch.Elapsed.TotalSeconds -ge 1 -and $watch.Elapsed.TotalSeconds -lt 5) "took $($watch.Elapsed.TotalSeconds) s"
    }
}
if ($script:failed) { throw "$($script:failed) test(s) failed." }
Write-Host 'All passed.'
