# Runs the clone engine's end-to-end test on two throwaway virtual disks, never on a real one.
# Creates an 800 MB source (GPT or MBR) and a 1000 MB GPT target as fixed VHDX files in a
# temporary folder, runs the ignored test real_fast_clone against them, then deletes them.
# Run as administrator, from anywhere:
#   .\testing\clone-engine.ps1              GPT source: Smart, Update, Exact, then converted to MBR
#   .\testing\clone-engine.ps1 -style mbr   MBR source: the same, then converted to GPT
#   .\testing\clone-engine.ps1 -bench       also prints BENCH lines: old and new engine compared
param([ValidateSet('gpt', 'mbr')][string]$style = 'gpt', [switch]$bench)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:TEMP "dewako-clone-test"
New-Item -ItemType Directory -Force $dir | Out-Null
Set-Location (Join-Path $PSScriptRoot '..\app\src-tauri')
$n = @{}
foreach ($pair in @(@('src', 800, $style), @('dst', 1000, 'gpt'))) {
    $vhd = "$dir\en-$($pair[0]).vhdx"
    if (Test-Path $vhd) { Dismount-DiskImage -ImagePath $vhd -ErrorAction SilentlyContinue | Out-Null; Remove-Item $vhd -Force }
    "create vdisk file=`"$vhd`" maximum=$($pair[1]) type=fixed`nattach vdisk`nconvert $($pair[2])" | Set-Content "$dir\dp.txt" -Encoding ascii
    diskpart /s "$dir\dp.txt" | Out-Null
    $n[$pair[0]] = (Get-DiskImage -ImagePath $vhd | Get-Disk).Number
}
"source disk $($n.src) ($style), target disk $($n.dst)"
try {
    $env:DEWAKO_CLONE_SOURCE = "$($n.src)"; $env:DEWAKO_CLONE_TARGET = "$($n.dst)"
    $env:DEWAKO_JOURNAL_DIR = "$dir\journal"
    if ($bench) { $env:DEWAKO_BENCH = '1' } else { Remove-Item Env:DEWAKO_BENCH -ErrorAction SilentlyContinue }
    cargo test --release --lib real_fast_clone -- --ignored --nocapture --test-threads 1
} finally {
    foreach ($name in 'src', 'dst') {
        Dismount-DiskImage -ImagePath "$dir\en-$name.vhdx" | Out-Null
        Remove-Item "$dir\en-$name.vhdx" -Force
    }
}
