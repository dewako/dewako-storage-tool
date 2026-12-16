# Checks undelete against volumes Windows itself writes: NTFS, FAT32 and exFAT on a
# temporary virtual disk, with whole and fragmented files deleted, then recovered and
# compared by SHA-256. Run from an administrator PowerShell. Needs Hyper-V's PowerShell
# module. Only the virtual disk it creates is written to; no physical disk is touched.
param([string]$Work = (Join-Path $env:TEMP "dewako-undelete-check"))
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
if (Test-Path $Work) { throw "$Work already exists. Delete it or pass -Work." }
New-Item -ItemType Directory $Work | Out-Null
$random = [Random]::new(1)

function New-RandomFile($path, $bytes) {
    $data = [byte[]]::new($bytes); $random.NextBytes($data)
    [IO.File]::WriteAllBytes($path, $data)
}

$summary = @()
foreach ($fs in 'NTFS', 'FAT32', 'exFAT') {
    $vhd = Join-Path $Work "$fs.vhdx"
    # Fixed, not dynamic: a thin disk is told to discard deleted blocks, like an SSD.
    New-VHD -Path $vhd -SizeBytes 300MB -Fixed | Out-Null
    try {
        $disk = Mount-VHD -Path $vhd -Passthru | Get-Disk
        if ($disk.BusType -ne 'File Backed Virtual') { throw "Disk $($disk.Number) is not the virtual disk." }
        Initialize-Disk -Number $disk.Number -PartitionStyle GPT
        $part = New-Partition -DiskNumber $disk.Number -UseMaximumSize -AssignDriveLetter
        $letter = $part.DriveLetter
        Format-Volume -DriveLetter $letter -FileSystem $fs -AllocationUnitSize 4096 -Confirm:$false | Out-Null
        $root = "${letter}:\"

        # Small files, every second one removed again, leave holes; a large file written
        # after the free space behind them is used up has to go into those holes.
        $holes = New-Item -ItemType Directory "${root}holes"
        1..200 | ForEach-Object { New-RandomFile "$holes\h$_.bin" 64KB }
        New-RandomFile "${root}filler.bin" ((Get-Volume -DriveLetter $letter).SizeRemaining - 4MB)
        1..200 | Where-Object { $_ % 2 } | ForEach-Object { Remove-Item "$holes\h$_.bin" }
        New-RandomFile "${root}fragmented-large-file.bin" 8MB
        Remove-Item "${root}filler.bin"

        $photos = New-Item -ItemType Directory "${root}Photos\Holiday 2026"
        New-RandomFile "$photos\a small note.txt" 300
        New-RandomFile "$photos\one cluster.dat" 4000
        New-RandomFile "$photos\a longer picture name.jpg" 600KB
        New-RandomFile "$photos\video clip.mp4" 3MB
        1..40 | ForEach-Object { New-RandomFile "$photos\many files number $_.bin" 1KB }

        $originals = @{}
        $doomed = @(Get-ChildItem $photos -File) + (Get-Item "${root}fragmented-large-file.bin")
        foreach ($f in $doomed) {
            $originals[$f.FullName.Substring(3)] = (Get-FileHash $f.FullName).Hash
        }
        Write-VolumeCache -DriveLetter $letter
        # Without real fragments the check would prove nothing about them.
        $pieces = @(fsutil file queryextents "${root}fragmented-large-file.bin" | Select-String 'LCN:').Count
        Write-Host "$fs large file is stored in $pieces pieces"
        Remove-Item "${root}fragmented-large-file.bin"
        Remove-Item "${root}Photos" -Recurse
        Write-VolumeCache -DriveLetter $letter

        # Recover with the disk attached read-only: this shows recovery needs no write
        # access. (A read-only disk cannot change, so the hashes only guard the setup;
        # that the tool only reads is by how it opens the volume.)
        Dismount-VHD -Path $vhd
        $before = (Get-FileHash $vhd).Hash
        $disk = Mount-VHD -Path $vhd -ReadOnly -Passthru | Get-Disk
        Start-Sleep 3
        $part = Get-Partition -DiskNumber $disk.Number | Where-Object Type -eq 'Basic'
        if (-not [char]::IsLetter($part.DriveLetter)) {
            $part | Add-PartitionAccessPath -AssignDriveLetter
            Start-Sleep 2
            $part = Get-Partition -DiskNumber $disk.Number -PartitionNumber $part.PartitionNumber
        }
        $letter = $part.DriveLetter
        if (-not [char]::IsLetter($letter)) { throw "No drive letter for the read-only $fs volume." }

        $out = New-Item -ItemType Directory (Join-Path $Work "$fs-out")
        $env:DEWAKO_CHECK_VOLUME = "$letter"
        $env:DEWAKO_CHECK_OUT = $out.FullName
        cargo test --quiet --locked --manifest-path "$repo\app\src-tauri\Cargo.toml" --lib real_undelete_volume -- --ignored
        if ($LASTEXITCODE) { throw "The recovery run failed on $fs." }
        Dismount-VHD -Path $vhd
        if ((Get-FileHash $vhd).Hash -ne $before) { throw "The $fs source disk changed during the recovery." }
        Write-Host "$fs recovered from a read-only disk"

        $count = @{ Correct = 0; CorrectUnverified = 0; WrongButGood = 0; WrongFlagged = 0 }
        $found = @{}
        foreach ($line in Get-Content "$out\report.tsv") {
            $c = $line -split "`t"
            if ($c[0] -eq 'warning') { Write-Host "$fs warning: $($c[1])"; continue }
            $id, $folder, $name, $condition, $saved = $c[1..5]
            $key = if ($folder) { "$folder\$name" } else { $name }
            if (-not $originals.ContainsKey($key)) { continue }
            $copy = Join-Path (Join-Path $out $id) $key
            $same = $saved -eq 'true' -and (Get-FileHash -LiteralPath $copy).Hash -eq $originals[$key]
            $found[$key] = $true
            if ($same) { if ($condition -eq 'good') { $count.Correct++ } else { $count.CorrectUnverified++ } }
            elseif ($condition -eq 'good') { $count.WrongButGood++; Write-Host "$fs WRONG but good: $key" }
            else { $count.WrongFlagged++; Write-Host "$fs differs, marked ${condition}: $key" }
        }
        $missing = @($originals.Keys | Where-Object { -not $found[$_] })
        $missing | ForEach-Object { Write-Host "$fs not listed with its name: $_" }
        $summary += [pscustomobject]@{ FileSystem = $fs; Deleted = $originals.Count; CorrectGood = $count.Correct
            CorrectNotGood = $count.CorrectUnverified; DiffersFlagged = $count.WrongFlagged
            WrongButGood = $count.WrongButGood; NotListed = $missing.Count }
    }
    finally {
        Dismount-VHD -Path $vhd -ErrorAction SilentlyContinue
    }
}
$summary | Format-Table -AutoSize
Remove-Item $Work -Recurse -Force
