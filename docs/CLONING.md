# Cloning engine

The Clone tab copies a whole disk, or one partition, onto another. The engine is Rust code inside the app's own backend (`app/src-tauri/src`), so it needs no separate program and no development server.

| File | What it does |
|---|---|
| `clone.rs` | Runs a clone: checks, offline/online, copy, verify, finish, progress for the screen |
| `fastcopy.rs` | Maps used space per file system; the pipelined copy, update and BLAKE3 verify |
| `migrate.rs` | Reads a partition table and rewrites it as GPT or MBR |
| `journal.rs` | Journal of the clone running now, and baselines of finished clones |
| `native.rs` | After the copy: shows the copy's volumes and grows the last partition |

## Modes

**Smart** (default) copies only the space the file systems use, plus everything the engine cannot map. Used space is read from:

| File system | Source of the map |
|---|---|
| NTFS | `$Bitmap` (MFT record 6) |
| exFAT | Allocation bitmap in the root directory |
| FAT32 | The FAT |
| FAT16, FAT12 | The FAT, plus the fixed root directory |

Any other partition is copied whole, every sector. ReFS, APFS, HFS+, XFS, ext2/3/4, F2FS and Btrfs are recognized and named in the result, but copied whole too: the engine does not read their allocation maps. A file system that fails its own consistency checks is also copied whole. The partition table and the gaps between partitions are always copied.

With new IDs, Windows' boot settings (the BCD store on the copy's EFI system partition) are rewritten to the copy's new disk and partition GUIDs, so Windows Boot Manager still finds Windows on the copy.

**Exact** copies every sector, so the copy has the same disk and partition IDs as the original. The app warns that Windows keeps one of two disks with the same IDs offline while both are connected.

**Update** brings a target that already holds an earlier clone of the same source up to date. It reads both disks and writes only the 8 MB pieces that differ. It is allowed only when the app's records show that this target holds that clone: a finished clone with the same source identity, target serial and size, and an unchanged target partition table; or a clone between the two disks that was interrupted. Update keeps the target's own disk and partition IDs. It is offered for whole disks only.

## Partition tables

In Smart mode on a whole disk, the copy's table can be kept or converted:

- **GPT to MBR**: at most four partitions, all within 2 TiB. The Microsoft reserved partition is dropped. EFI system, recovery and Linux partitions get their MBR types.
- **MBR to GPT**: logical partitions are included. The target needs room for the GPT structures before the first partition and after the last one.

Both get new disk and partition IDs. A conversion is planned before anything is written, and refused with the reason when it is not possible.

Converting changes only the table. Boot code and boot configuration are not migrated: a converted Windows system disk will not start. The app warns before such a conversion.

**Grow** extends the last partition into the free space on a larger target, after the copy. Only NTFS can grow.

## Safety

- The source and target must be different disks, the target must not be the Windows disk, and its ID is checked again right before writing. The person types a confirmation.
- The target must hold the source's partitions (Smart and Update) or the whole source (Exact), with the same sector size.
- During the copy the target is offline, so nothing else writes to it. The source's volumes are flushed and, unless it is the Windows disk, it is taken offline too.
- Unreadable source areas are retried in small pieces. What still cannot be read is written as zeros and reported.
- Cancel stops between pieces. The target is then incomplete, and the result says to run Update to finish it.
- A journal (`%LOCALAPPDATA%\Dewako Storage Tool\clone-journal.json`) records the clone every 2 seconds. If the app or the computer stopped during a clone, the Clone tab says so the next time.
- The app does not close while a clone runs.
- Verify (on by default) reads every written piece back and compares its BLAKE3 hash with the source's. If the table was rewritten (new IDs, conversion or a different size), the table areas are checked by listing the partitions on both disks instead.

## Disk I/O

Copy, Update and verify run on one of two backends, chosen in the Clone tab under **Disk I/O** (Automatic by default). The live progress line names the one in use, and the result says what was chosen and why.

- **Threads**: the original pipeline. A reader thread reads 8 MB pieces with blocking `ReadFile` while the caller hashes and writes the previous one; one read and one write in flight.
- **Overlapped**: native asynchronous I/O (`src-tauri/src/overlapped.rs`). Both disks are opened a second time with `CreateFileW(..., FILE_FLAG_OVERLAPPED)` and tied to one I/O completion port (`CreateIoCompletionPort`). Up to *depth* pieces are in flight at once, each in its own page-aligned buffer from `VirtualAlloc`; completions are collected with `GetQueuedCompletionStatusEx` and checked with `GetOverlappedResult`. A buffer is reused only after its request has completed and been handled. Writes may finish out of order, but each lands at its own offset, and hashes are kept per piece, so ordering does not affect the result. Defaults: 8 requests of 2 MB; `DEWAKO_IO_DEPTH` and `DEWAKO_IO_PIECE` (in MB) override them.
  - Copy: read source, hash, write target. Update: read both, write only if the hashes differ. Verify: read the target and compare with the hash taken when copying; on a mismatch the source is read again to count the bytes that differ.
  - A failed read is retried on an ordinary handle, whole and then 4 KB at a time; blocks that still fail are written as zeros and counted, as in the thread pipeline. A failed write stops the clone with an error.
  - Cancel and errors: `CancelIoEx` on both handles, then every outstanding request is waited for before any buffer is freed. This also runs if the code panics.
- **Automatic**: under 2 GB of work, or work that is not sector-aligned, uses threads. Otherwise the real job's first pieces are copied as trials: 2 rounds of 128 MB with each of threads, 8 MB×4, 2 MB×8 and 1 MB×32 overlapped. Overlapped is chosen only if its best trial is at least 5% faster than threads; the rest of the job runs on the winner. The trials are part of the copy, not extra work.

I/O rings (`CreateIoRing`, Windows 11) were evaluated separately, see the measurements.

## Limits

- No boot migration, as above.
- The Windows disk cannot be taken offline, so cloning it copies a disk in use. Smart mode copies its NTFS volumes whole instead of by bitmap, since files can change during the copy.
- Source and target must have the same logical sector size.
- Partitions are never shrunk: the target must be large enough for the source's partitions as they are.
- Update reads both disks in full; only the writes are saved.
- Overlapped I/O needs pieces on sector boundaries at both ends; work that is not (rare: a partition clone between disks with odd offsets) uses the thread pipeline. I/O rings are not used; see [Disk I/O](#disk-io).
- **GPT to MBR is unreliable on the test computer**: Windows often left the copy's volumes hidden, and refused to clear that ("Incorrect function"), from the app and from diskpart alike. The copy is written and verified, but its files cannot be opened until Windows mounts it. The cause is not known. It is not automatic mounting (it happened with automount on and off), not the clone made just before, and not the MBR being written raw (it also happened when Windows wrote the MBR itself). The app warns before this conversion and says so in the result when it happens.

## Tests

Unit tests (`cargo test` in `app/src-tauri`) cover the used-space maps of each file system on built images, damaged and unknown file systems, gaps, unreadable areas, cancel, update and verify, table conversion both ways, and the journal rules.

`testing/clone-engine.ps1` runs the end-to-end test `real_fast_clone` on two throwaway VHDX disks, never on a real one; the test refuses disks that are not virtual. It creates exFAT, FAT16, FAT32 and NTFS partitions with files on the source, then runs Smart, Update after changing files, Exact, and a conversion with Grow, checking files and running chkdsk on the copy after each.

Results on 2026-12-05 and 2026-12-06, Windows 11 Pro 26300, on throwaway VHDX disks:

| Conversion | Runs | Mounted, files and chkdsk clean, grown | Volumes left hidden: `NOT CHECKED` |
|---|---|---|---|
| MBR to GPT | 4 | 4 | 0 |
| GPT to MBR | 13 | 2 | 11 |

Runs are counted from when the app began bringing a converted copy's volumes online; the way it does that changed between some runs. Smart, Update and Exact passed in every run, from both GPT and MBR sources. The GPT to MBR runs include two with automatic mounting of new volumes turned on (it is off on this computer) and one without the Exact clone before it; all three left the volumes hidden. A copy whose volumes were left hidden still passed the verify.

## Measurements

### Disk I/O backends (2026-12-06)

Measured with `testing/io-bench.ps1` (as administrator) on one computer: i7-10750H, 32 GB, Windows 11 Pro 26300. Drives: disk 0 Intel SSDPEKKF512G8L NVMe (the Windows disk, in use), disk 1 Samsung MZVKW512HMJP NVMe, disks 2 and 3 USB hard drives behind a JMS578 bridge. Raw output is in `testing/bench-2026-12-06/`. MB/s is 10^6 bytes per second.

**How:** Sources are real drives, opened read-only, and the data read is the used space of their largest partition. There was no spare physical disk, so every write target is a fixed VHDX created for the run on a *different* physical drive from the source, then deleted. The benchmark refuses a target that is not a virtual disk or is the source. Write numbers therefore include the VHDX layer of the drive that holds the file.

**Reads, raw, read-only** (2 GB on NVMe, 256 MB on USB; hashed with BLAKE3 as a copy does). The thread pipeline was run before and after the others; both runs are shown.

| Drive | Threads 8 MB | Overlapped 8×2 MB | Overlapped 32×1 MB | I/O ring 8×2 MB | I/O ring 32×1 MB |
|---|---|---|---|---|---|
| Intel NVMe (disk 0) | 971 / 1115 | 1374 | 1494 | 1383 | 1497 |
| Samsung NVMe (disk 1) | 1630 / 1615 | 3460 | 3444 | 3443 | 3432 |
| USB HDD (disk 2) | 143 / 106 | 145 | 139 | 139 | 144 |
| USB HDD (disk 3) | 136 / 137 | 138 | 138 | 138 | 138 |

- Queue depth on the Samsung, 2 MB pieces: 1 deep 1444, 2 deep 2970, 8 deep 3197 to 3460 MB/s. Depth 1 is the same as the thread pipeline; the gain comes from having several requests in flight.
- Latency, 8×2 MB: Samsung mean 4.2 ms, p99 5.1 ms; USB HDD mean 112 to 118 ms. Queue use was 7.8 to 8.0 of 8 throughout.
- CPU for 2 GB: about 0.6 s hashed and under 0.1 s unhashed, on every backend. Hashing is nearly all of the CPU.
- A first run (`read-run1.txt`) gave threads 602 MB/s on disk 0 and 89 MB/s on disk 2, against 966 to 1504 and 92 to 146 for overlapped. The thread runs went first there, so the table uses the second run.

**Copy and verify** (Exact copies a 4 GB window of the source's data partition, 1 GB into the partition; Smart copies the used space in that window; buffers: threads 40 MB, overlapped 8×2 MB 16 MB):

| Source → target (VHDX on) | Mode, size | Threads: copy / verify / both | Overlapped 8×2 MB: copy / verify / both | Best overlapped, both |
|---|---|---|---|---|
| Samsung → Intel (C:) | Exact 4096 MB | 1464 / 1595 / 763 | 1408 / 3110 / 969 | 988 (8 MB×4) |
| Samsung → Intel (C:) | Smart 351 MB | 1265 / 1496 / 685 | 1489 / 3025 / 998 | 998 |
| Intel → Samsung (D:, exFAT) | Exact 4096 MB | 1160 / 1614 / 675 | 1463 / 3399 / 1023 | 1056 (1 MB×16) |
| Intel → Samsung (D:, exFAT) | Smart 3888 MB | 1011 / 571 / 365 | 1340 / 2735 / 900 | 974 (1 MB×32) |
| Samsung → USB HDD (M:) | Exact 1024 MB | 107 / 110 / 54 | 107 / 109 / 54 | 54 |
| Samsung → USB HDD (M:) | Smart 351 MB | 105 / 110 / 54 | 103 / 108 / 53 | 54 |
| USB HDD → Intel (C:) | Exact 1024 MB | 126 / 1652 / 117 | 144 / 3082 / 137 | 137 |
| USB HDD → Intel (C:) | Smart 1024 MB | 100 / 1504 / 94 | 137 / 3044 / 131 | 136 (1 MB×32) |

Every verify found 0 differences.

- **Verify caution:** verify reads the target. With the VHDX on the Intel drive, verify ran at about 3,000 MB/s, twice what that drive reads raw (1,500). So part of it came from Windows' cache of the VHDX file. Those verify numbers compare the two methods on the same cache; they are not drive speeds. With the VHDX on the Samsung (3,400 MB/s raw), verify at 3,399 is plausible as a drive speed.
- **Writes alone, 2 GB of noise onto the VHDX:** threads 1,649 and overlapped 8×2 MB 1,631 MB/s onto the Samsung. Onto the Intel, 1,542 and 1,580 in one run. Onto the USB HDD, 86 and 107. In the first run onto the Intel, threads went first and gave 583 against overlapped's 1,389 to 1,549; that looks like a cold start and is not counted. Writes gain little or nothing.
- **Deep write queues can collapse.** Onto the Intel-hosted VHDX, 32 requests of 2 or 8 MB wrote at 261 to 269 MB/s. Smart copies with 16 or 32 requests of 1 MB ran at 168 to 173 MB/s, against 1,489 with 8×2 MB. The same settings were fine onto the Samsung. This is why Automatic measures several settings on the real disks instead of always using the deepest queue.
- **Automatic** chose 8×2 MB on both Exact runs between the NVMe drives: 1,355 and 1,450 MB/s overall, trials included. It chose 1 MB×32 on the Intel→Samsung Smart copy (1,392). It kept threads on the 1 GB runs, because they are under 2 GB.

**Which devices benefit**
- NVMe sources: reads were 2.1 times faster on the Samsung and 1.3 to 1.5 times on the Intel. Copies from the Intel were 1.3 to 1.46 times faster. Copies from the Samsung gained little or nothing (Exact 1464 vs 1453 MB/s), because writing to the target was the limit. Copy plus verify was 1.3 to 2.7 times faster between the two NVMe drives.
- Verify, wherever the target reads faster with several requests in flight.
- A USB HDD source onto NVMe: copy was 1.14 to 1.37 times faster. Automatic does not use overlapped for this below 2 GB.

**Which do not**
- USB hard drives, as source or target: within run-to-run noise.
- Writes alone, onto either NVMe-hosted VHDX.
- Deep queues (16 to 32) writing onto the Intel drive: much slower.

**I/O rings** (`CreateIoRing`, `BuildIoRingReadFile`, `SubmitIoRing`, `PopIoRingCompletion`, `BuildIoRingCancelRequest`; `src-tauri/src/ioring.rs`, tests only). They read within 1% of overlapped at the same depth on every drive, with the same CPU. They are not adopted: there is no measured gain, they need Windows 11, and their write path was not evaluated. Their error and cancel handling was only tested on a file: a failed read is reported, and cancel drains every request before the buffers are freed.

**Limits of these measurements**
- One computer, two NVMe drives and two USB HDDs.
- No spare physical disk, so writes go through a VHDX. The Intel is the running Windows disk, with other activity.
- Single runs; differences under about 10% are within noise (disk 2 thread reads: 89, 143 and 106 MB/s).
- Peak memory in the benchmark was 262 to 270 MB, because the grid includes 32×8 MB settings. The app's defaults use 16 to 40 MB of buffers.

### Copy methods (2026-12-05)

On two fixed VHDX files on the same physical drive, 800 MB source with 4 partitions and about 230 MB used, from `clone-engine.ps1 -bench`. Times include verifying. The VHDX files share one drive and Windows' file cache, so these numbers show the difference between methods, not the speed of real disks.

| Method | Time | Throughput | CPU |
|---|---|---|---|
| Old: every sector, then compare both disks | 2.81 s | 596 MB/s over 1600 MB | 0.27 s |
| New Exact: every sector, then hash verify | 2.34 s | 718 MB/s over 1600 MB | 1.28 s |
| New Smart: used space, then hash verify | 0.61 s | 430 MB read and written | 0.28 s |
| New Update, nothing changed | 0.29 s | 430 MB compared | 0.33 s |
| Mapping used space alone | under 10 ms | | |

Across three runs the old method took 2.69 to 2.81 s and the new Exact 2.34 to 2.80 s: about the same, because both are limited by the same drive. The gain comes from Smart copying only used space, here 4.6 times faster than the old method, and from Update writing only what changed. Peak memory was 43 MB in every case.

Piece size for a plain copy of every sector, same run: 1 MB 1.59 s, 4 MB 1.63 s, 8 MB 1.93 s, 16 MB 1.95 s (memory 71 MB). An earlier run gave 1.32, 1.49, 1.40 and 1.75 s. The differences are within run-to-run variation on this setup; 8 MB was kept because it lets verify hash large pieces and keeps memory at 43 MB.
