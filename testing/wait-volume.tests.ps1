# Tests Wait-BasicVolume with stand-ins for the storage cmdlets; no disk is touched.
#   pwsh -NoProfile -File testing/wait-volume.tests.ps1
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\wait-volume.ps1"

# What the pretend machine does, set by each test.
$script:world = @{}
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
        if (-not $script:world.letterNeverShows) { $script:world.letter = [char]'Q' }
    }
}
function Get-Volume {
    param($DriveLetter)
    $script:world.volumeLookups++
    if ($script:world.volumeLookups -le $script:world.volumeAfter) { return }
    [pscustomobject]@{ FileSystem = $script:world.fileSystem }
}
function Test-Path { param($Path) $true }

function Start-World($changes) {
    $script:world = @{ lookups = 0; partitionAfter = 0; letter = [char]'Q'; assignments = 0; assignFailures = 0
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

Test-Case 'a ready volume is returned at once' {
    Start-World @{}
    Assert ((Wait-BasicVolume -DiskNumber 9 -PollMilliseconds 10) -eq 'Q') 'wrong letter'
    Assert ($script:world.lookups -eq 1) "looked $($script:world.lookups) times"
}
Test-Case 'a partition and volume that appear late are waited for' {
    Start-World @{ partitionAfter = 5; volumeAfter = 3 }
    Assert ((Wait-BasicVolume -DiskNumber 9 -PollMilliseconds 10) -eq 'Q') 'wrong letter'
    Assert ($script:world.lookups -eq 9) "looked $($script:world.lookups) times"
}
Test-Case 'a missing drive letter is assigned, retrying after a failure' {
    Start-World @{ letter = [char]0; assignFailures = 2 }
    Assert ((Wait-BasicVolume -DiskNumber 9 -PollMilliseconds 10) -eq 'Q') 'wrong letter'
    Assert ($script:world.assignments -eq 3) "assigned $($script:world.assignments) times"
}
foreach ($case in @(
        @{ name = 'no partition'; world = @{ partitionAfter = 1000000 }; says = 'no basic partition yet' },
        @{ name = 'no drive letter'; world = @{ letter = [char]0; assignFailures = 1000000 }; says = 'the disk is busy' },
        @{ name = 'no file system'; world = @{ fileSystem = '' }; says = 'drive Q: is not readable yet' },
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
