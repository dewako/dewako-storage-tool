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

## Limits

- No boot migration, as above.
- The Windows disk cannot be taken offline, so cloning it copies a disk in use. Smart mode copies its NTFS volumes whole instead of by bitmap, since files can change during the copy.
- Source and target must have the same logical sector size.
- Partitions are never shrunk: the target must be large enough for the source's partitions as they are.
- Update reads both disks in full; only the writes are saved.
- I/O is a reader thread and a writer working on 8 MB pieces. Overlapped I/O completion ports and I/O rings were not adopted; see the measurements below.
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
