# Waits until the volume of a freshly attached virtual disk can be used. Windows exposes
# the partition, its drive letter and its file system some time after the attach, and
# how long that takes depends on the machine. Returns the drive letter, or fails after
# the time limit saying what was still missing. Dot-source this file.
function Wait-BasicVolume {
    param(
        [Parameter(Mandatory)][int]$DiskNumber,
        [int]$TimeoutSeconds = 60,
        [int]$PollMilliseconds = 500
    )
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    $state = 'no basic partition yet'
    do {
        $part = Get-Partition -DiskNumber $DiskNumber -ErrorAction SilentlyContinue |
            Where-Object Type -eq 'Basic' | Select-Object -First 1
        if (-not $part) {
            $state = 'no basic partition yet'
        }
        elseif (-not [char]::IsLetter([char]$part.DriveLetter)) {
            $state = 'the partition has no drive letter'
            try {
                $part | Add-PartitionAccessPath -AssignDriveLetter -ErrorAction Stop | Out-Null
                $state = 'a drive letter was assigned but does not show yet'
            }
            catch { $state = "no drive letter could be assigned: $($_.Exception.Message)" }
        }
        else {
            $letter = [char]$part.DriveLetter
            $volume = Get-Volume -DriveLetter $letter -ErrorAction SilentlyContinue
            if ($volume -and $volume.FileSystem -and (Test-Path "${letter}:\")) { return $letter }
            $state = "drive ${letter}: is not readable yet"
        }
        Start-Sleep -Milliseconds $PollMilliseconds
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Mount readiness: the volume on disk $DiskNumber was not ready within $TimeoutSeconds s ($state)."
}
