# Benchmarks the clone engine's disk I/O, thread pipeline against overlapped, on real drives.
# Run as administrator. Sources are only read. Each write target is a fixed VHDX created for
# the run in a folder on another physical drive, and deleted afterwards; the benchmark
# refuses to write to any disk that is not a virtual disk.
#
#   .\testing\io-bench.ps1 -read 0,1,2                     read-only, raw, on disks 0, 1 and 2
#        (set DEWAKO_BENCH_RING=1 to also measure I/O rings)
#   .\testing\io-bench.ps1 -source 1 -hostDir C:\bench -mb 4096
#        copy 4 GB of disk 1's data partition onto a VHDX in C:\bench (on another drive)
param([int[]]$read, [int]$source = -1, [string]$hostDir, [int]$mb = 4096, [string]$log)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..\app\src-tauri')
try {
function Run-Bench($name) {
    $out = cargo test --release --lib $name -- --ignored --nocapture --test-threads 1 2>&1 |
        Select-String '^BENCH|panicked|test result|error'
    $out | ForEach-Object { $_.Line }
    if ($log) { $out | ForEach-Object { $_.Line } | Add-Content $log }
}
if ($read) {
    $env:DEWAKO_BENCH_DISKS = ($read -join ',')
    Run-Bench 'real_read_bench'
}
if ($source -ge 0) {
    if (-not $hostDir) { throw 'Give -hostDir, a folder on a different drive from the source.' }
    $hostDrive = (Get-Partition -DriveLetter $hostDir[0]).DiskNumber
    if ($hostDrive -eq $source) { throw "The VHDX folder is on disk $source, the source itself." }
    New-Item -ItemType Directory -Force $hostDir | Out-Null
    $vhd = Join-Path $hostDir "dewako-io-bench.vhdx"
    if (Test-Path $vhd) { Dismount-DiskImage -ImagePath $vhd -ErrorAction SilentlyContinue | Out-Null; Remove-Item $vhd -Force }
    "create vdisk file=`"$vhd`" maximum=$($mb + 16) type=fixed`nattach vdisk" | Set-Content "$env:TEMP\dewako-io-bench.txt" -Encoding ascii
    diskpart /s "$env:TEMP\dewako-io-bench.txt" | Out-Null
    try {
        $target = (Get-DiskImage -ImagePath $vhd | Get-Disk).Number
        "source disk $source, target virtual disk $target on disk $hostDrive ($vhd)"
        $env:DEWAKO_BENCH_SOURCE = "$source"; $env:DEWAKO_BENCH_TARGET = "$target"; $env:DEWAKO_BENCH_MB = "$mb"
        Run-Bench 'real_clone_bench'
    } finally {
        Dismount-DiskImage -ImagePath $vhd | Out-Null
        Remove-Item $vhd -Force
    }
}
} finally { Pop-Location }
