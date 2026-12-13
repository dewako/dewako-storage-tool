# Partition engine: analysis, planner, moves and recovery

This covers the partition engine under `app/src-tauri/src/storage/` and its screen in `app/src/Planner.tsx`.
It describes what the engine does, the tests behind each claim, and what it does **not** do.

On the Partitions tab, the button on each disk **Analyse and plan changes…** opens the planner. The
existing one-step operations on that tab are unchanged; each one now also has **Add to plan instead**.

## Layers

| Module | Job | Writes to disk? |
|---|---|---|
| `device.rs` | Block device trait; a real disk opened write-through; in-memory and power-loss devices for tests | Only through `Disk` |
| `table.rs` | Reads MBR (with the EBR chain of logical partitions) and GPT (both headers, both entry arrays, CRC32s), then checks bounds, overlap, alignment and the MBR limits | No |
| `fs.rs` | Detects and validates NTFS, FAT12/16/32, exFAT and BitLocker. Reads allocation and estimates the smallest size | No |
| `capability.rs` | Registry of what is supported per file system and how. The planner offers nothing that is not marked supported here | No |
| `planner.rs` | Virtual layout: each queued operation is checked against the layout the earlier ones leave | No |
| `relocate.rs` | Crash-safe sector move with a persisted boundary, read-back of every chunk and a final BLAKE3 pass | Yes |
| `opjournal.rs` | Operation journal: one JSON record per operation, written atomically. Decides what is safe after an interruption | Its own files only |
| `engine.rs` | Windows side: analysis, running a plan, recovery, Tauri commands | Yes |

Pending changes exist only in the screen's queue, saved per disk in local storage. Nothing touches the disk
until **Apply**. Apply then does the following:
1. Analyses the disk again and re-checks the whole plan against it.
2. Refuses if the disk changed identity or has an open journal record.
3. Shows every exact target and consequence and asks for confirmation. A protected partition needs a
   second, explicit acknowledgement.

## Unallocated space and offline disks

- **Unallocated regions.** The layout lists every gap of 8 MiB or more, in disk order, starting on a 1 MiB
  boundary and rounded down to whole MiB (`disks.rs`, `free`). Space inside an MBR extended container is
  not offered. The Partitions tab draws each gap as a hatched **Unallocated** block between the partitions,
  and the WinPE window lists it as an `Unallocated` row. **Create** goes in the gap selected, at its start,
  with all of it or the size typed; the engine checks the gap again against a fresh layout before writing.
  With no gap selected, Create uses the largest one. A disk with no gap says how to make room
  (Create partition here / Split, Resize or Delete).
- **Offline disks.** The layout reports `offline` (from `IOCTL_DISK_GET_DISK_ATTRIBUTES`) and
  `duplicate_of`, another connected disk with the same GPT disk GUID or MBR signature. Windows keeps an exact
  copy of a disk offline while its original is connected: a partition created on it is written, but it gets
  no volume and no drive letter. So on an offline disk only **Bring the disk online** and **Delete** are
  offered. Bring online, for a copy, first gives the disk a new disk GUID and each partition a new unique
  GUID (MBR: a new signature), keeping offsets, lengths, types, names and files; then it clears the offline
  state and gives data volumes without a letter one. Anything that found the disk by its old ID, such as a
  boot entry, no longer does. The Windows disk stays locked.
- Tested: `every_unallocated_gap_is_listed_in_disk_order_on_mib_boundaries`,
  `create_goes_in_the_unallocated_region_chosen_and_no_bigger`,
  `an_offline_copy_is_brought_online_with_a_new_id_before_anything_else`, `a_new_disk_id_changes_only_the_ids`;
  on virtual disks, `real_offline_copy`: a copy of a 1 GB VHDX attached next to its original was refused for
  Create, brought online with a new ID, its NTFS partition mounted with its file, and two partitions were
  created in the two unallocated regions chosen. In that test Windows left both copies online, so the copy was
  taken offline with `Set-Disk -IsOffline` first; the collision itself was seen on a real USB disk.

## The Windows disk

On the disk Windows runs from (installed Windows, not the recovery environment):
- The partition Windows runs from (C:) can be resized (shrunk or extended), split ("Create partition
  here") and relabelled. It cannot be formatted, deleted or given another drive letter.
- Its System (EFI), Reserved (MSR), Recovery and any other non-data partition, and an MBR active
  partition, are locked for every change, whatever is typed.
- Other data partitions and unallocated space on it can be changed as on any disk.
- Every change on it goes through Windows' storage service (`New-Partition`, `Resize-Partition`,
  `Format-Volume`, `Remove-Partition`, `Set-Partition`), not through the direct table writes used on other
  disks, which make Windows take a volume away and add it back. The script rechecks the partition with
  `Get-Partition` (System, Active, Reserved, Recovery, Boot) just before acting.
- In the recovery environment the protected disk is the recovery media itself, and it stays fully locked.
- Tested: `on_the_windows_disk_only_the_windows_partition_and_its_boot_partitions_are_held_back`; on a
  virtual disk treated as the Windows disk (`real_windows_disk_path`): create in a chosen region, shrink,
  split, label, format and delete through the storage service. Not tested on a real Windows disk.

## How each operation is done

- **Create, format, delete, label, drive letter:** through the existing Windows-native code (`native.rs`).
  The planner asks for an exact start offset when creating.
- **NTFS shrink:** done by the NTFS driver itself, not by editing the table:
  1. `FSCTL_SHRINK_VOLUME` prepares the shrink.
  2. Files in the way are relocated with `FSCTL_MOVE_FILE`.
  3. The shrink is committed only if the space is empty.
  4. Then the partition entry is shortened.
- **NTFS grow:** the entry is lengthened into free space directly after it, then `FSCTL_EXTEND_VOLUME`.
- **exFAT shrink and grow** (`exfatresize.rs`; Windows cannot resize exFAT at all). Offline, through
  `\\.\PhysicalDriveN`. Resize, "Create partition here" and Extend all use it:
  1. Read the whole file system: both boot regions and their checksums, the FAT, the allocation bitmap,
     the up-case table and every directory, following each file's chain (or its contiguous run when the
     NoFatChain flag is set). The resize is refused on a dirty volume, TexFAT (two FATs), vendor
     allocation entries, an unknown critical entry, or any cluster that is claimed twice, marked bad,
     used but not in the bitmap, or past the end.
  2. Plan the new geometry. A smaller volume keeps every cluster below the new end and gives the others
     free clusters lower down. A larger volume gets a FAT for the new cluster count; when that FAT no
     longer fits before the cluster heap, the heap start moves up and every cluster is renumbered (its
     bytes stay where they are). The bitmap is resized, file chains are rewritten (NoFatChain is kept
     only for runs that are still contiguous) and each changed file entry set gets its checksum again.
  3. Take the volume offline: dismount and lock it.
  4. Copy the clusters that move, only into clusters that are free in both the old and the new layout,
     then read each one back and compare. Until here the old file system is untouched.
  5. Save an undo record (`exfat-undo` in the app's data folder): the current bytes of every sector about
     to change.
  6. Make both boot sectors unmountable (`RESIZING`), then write the FAT, the directories, the bitmap and
     finally both boot regions. Remove the undo record.
  7. Change the partition entry, after the file system in both directions: a grown file system is written
     into the free space after the partition first. So Windows never re-adds the volume half-way, and an
     interrupted resize leaves either the old file system in the old partition (with its undo record) or the
     new one waiting only for its table entry. Running the same resize again finishes it.
  8. Bring the volume back. Windows brings a re-added volume back offline after a table rewrite (seen every
     time on the test VHDs, for NTFS as well), so it is put online and given its drive letter again, or a
     free one if another volume took that letter in the meantime.

  If a write fails after the undo record is saved, the saved sectors are written straight back. If that
  fails too, the Partitions screen (desktop) and **Interrupted jobs** (recovery media) list the record and
  offer **Roll back**, which checks that it is the same disk first. On the Windows disk, exFAT is not
  resized: changes there go only through Windows' storage service, which cannot resize exFAT.
- **Move (NTFS, FAT12/16/32, exFAT):**
  1. Lock the volume (`FSCTL_LOCK_VOLUME`). This fails if any file is open, and then nothing has changed.
  2. Dismount the volume.
  3. Save the raw partition entry in the journal, then remove the entry from the table, so Windows cannot
     mount a half-moved volume (not even after a restart).
  4. Copy the sectors through `\\.\PhysicalDriveN` with write-through. The copy direction is chosen so that
     no source sector is overwritten before it is copied, and with overlap a chunk is never larger than the
     distance moved. Every chunk is read back and compared. The copied boundary is written to the journal
     only after a device flush. Chunks adapt toward 250 ms each (1–64 MiB), and a reader thread reads ahead.
  5. Run a final BLAKE3 verification pass.
  6. Update the boot sector's record of the partition start: NTFS/FAT hidden sectors (and the backup
     boot sectors), or exFAT PartitionOffset with both boot checksums resealed.
  7. Re-insert the original entry, with the same type, GUID, name and attributes, at the new offset.
  8. Remount the drive letters.
  9. Validate the file system again.

## Capability registry and the tests behind it

`✓` means offered. "Offline" means the volume is unmounted while the operation runs. You can see the same
table in the app with **What can be done with each file system**.

| | Detect | Validate | Allocation | Shrink | Expand | Move | Metadata kept | Verify | Recovery |
|---|---|---|---|---|---|---|---|---|---|
| NTFS | ✓ | ✓ | ✓ | ✓ online | ✓ online | ✓ offline | ✓ | ✓ | ✓ |
| FAT12/16/32 | ✓ | ✓ | ✓ | ✗ | ✗ | ✓ offline | ✓ | ✓ | ✓ |
| exFAT | ✓ | ✓ | ✓ | ✓ offline | ✓ offline | ✓ offline | ✓ | ✓ | ✓ |
| BitLocker | ✓ | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ | ✗ |
| Unknown | ✗ (only delete and format are offered) | | | | | | | | |

These are the tests behind each claim. Rust unit tests run with `cargo test --release --lib`. The `real_*`
tests are `#[ignore]` and refuse any disk whose model is not "Virtual Disk".

| Claim | Tests |
|---|---|
| GPT both copies, CRCs, a damaged or different backup | `table::a_clean_gpt_reads_back_with_both_copies`, `damaged_gpt_copies_are_reported`, `a_backup_that_differs_is_an_error` |
| MBR and logical partitions, stale GPT header, blank disk, 4K sectors | `table::mbr_with_logical_partitions`, `a_valid_mbr_wins_over_a_leftover_gpt_header`, `a_blank_disk_is_raw`, `four_k_sectors` |
| Bounds, overlap, alignment | `table::overlap_bounds_and_alignment`, `gaps_are_mib_aligned` |
| NTFS, FAT and exFAT validation and allocation | `fs::ntfs_from_the_app_formatter_is_valid_and_mapped`, `ntfs_damage_is_found`, `exfat_checksum_and_backup_are_checked`, `bitlocker_and_unknown`, `used_from_estimates` |
| Only implemented operations are offered | `capability::only_implemented_operations_are_supported`, `planner::unsupported_and_unsafe_operations_are_refused` |
| Plan validation | `planner::a_plan_builds_on_its_own_earlier_steps`, `order_matters_and_bad_orders_are_invalid`, `deleted_partitions_cannot_be_used_later`, `protected_locked_encrypted_and_system`, `mbr_limits`, `a_failed_step_leaves_the_layout_unchanged` |
| Move copy, both directions, with overlap | `relocate::moves_in_both_directions_with_and_without_overlap`, `misaligned_or_too_far_is_refused` |
| Power loss at **every** write, with 0, 1 or 3 unflushed writes surviving (torn cache) | `relocate::power_loss_at_any_point_resumes_to_an_intact_volume` |
| Pause and resume | `relocate::pause_then_resume` |
| Journal: atomic records, decisions after interruption | `opjournal::records_are_written_atomically_and_reloaded`, `interrupted_moves`, `interrupted_resizes_formats_and_others` |
| Whole engine on a real (virtual) disk | `engine::real_plan_engine`, run on a 4 GB VHDX (details below) |
| Process killed mid-move, then resumed by a new process | `engine::real_crash_during_move` |
| exFAT shrink (files moved down), grow past the FAT's room (heap moved, every cluster renumbered), refusals (too small, dirty, TexFAT, foreign), an interrupted resize undone byte for byte | `exfatresize::a_volume_with_files_at_the_end_shrinks_and_keeps_every_byte`, `growing_past_the_fats_room_moves_the_heap_and_renumbers_everything`, `too_small_is_refused_before_anything_is_written`, `dirty_texfat_and_foreign_volumes_are_refused`, `an_interrupted_resize_is_undone_exactly` |
| exFAT resize and split on a real (virtual) disk | `partition::real_exfat_resize` on a 1 GB VHDX, volume formatted by Windows with 4, 32, 64 and 128 KB clusters: 300 long-named files in one folder (several clusters), nested folders, a volume filled then every other file freed, a 40 MB file written into the holes (fragmented, FAT chain). Shrink to 40 MB above the used space, grow to 900 MB (with 4 KB and 32 KB clusters the FAT outgrew its room and the heap moved), then split off 100 MB as NTFS. After each step `chkdsk` exits 0 and all 450–475 files are byte-identical; no undo record is left |
| Rolling back an interrupted exFAT resize on a real (virtual) disk | `partition::real_exfat_rollback`: run after a grow that failed during development (see below); Windows mounted it again as the 280 MB exFAT it was before, listing all 475 files (their contents were not compared, and `chkdsk` stopped early because the partition was still the grown size and its last sector held an old NTFS backup boot sector; the redesigned order below no longer leaves a partition larger than its file system) |

`real_plan_engine` on the VHDX covers these plans:
1. Create NTFS, exFAT, FAT32 and exFAT partitions.
2. A move while a file is open on the volume. The lock fails and the test confirms that nothing changed.
3. One plan that does all of these: moves FAT32 down, moves exFAT up, shrinks NTFS, moves NTFS up, grows
   NTFS and sets a label. Afterwards:
   - `chkdsk` reports every volume clean;
   - every test file is byte-identical;
   - every boot-sector start field is updated.
4. A 1.2 GB move paused part way and resumed from its journal record.

## Recovery

Every step writes its journal record **before** it changes anything, and updates it at each stage. The
records live in `%LOCALAPPDATA%\Dewako Storage Tool\operations`. At startup, and every few seconds, the
Partitions tab lists open records. For each one it compares the record with the disk as it is now and offers
only what is safe:

"Close record" only closes the record; it changes nothing on the disk. The table below follows `opjournal::assess`.

| Operation | Found now | Decision | Offered besides Close record |
|---|---|---|---|
| Any | Disk not connected | disk-missing | nothing; connect it first |
| Any | Different disk, or its partition table was replaced | disk-changed | nothing; the disk is left alone |
| Move | Entry at the new place, file system found there | verify | Verify |
| Move | Entry at the new place, no file system there | manual | nothing; recover files with the Recovery tab |
| Move | Entry still at the old place, step never started | nothing-changed | nothing needed |
| Move | Entry back at the old place after copying began (put there by something else) | manual | nothing |
| Move | Entry removed, another partition now in the moving span | manual | nothing |
| Move | Entry removed, copy finished, file system at the new place | resume | Resume (boot sector and table update) |
| Move | Entry removed, copy part way, file system's first sector where the record says | resume | Resume (from the last flushed boundary) |
| Move | Entry removed, and the first sector is not where the record says | manual | nothing; recover files with the Recovery tab |
| Shrink | NTFS shrunk, partition not yet made smaller | resume | Resume |
| Grow | Partition enlarged, NTFS not yet extended | resume | Resume |
| Shrink/grow | Partition at its new size | verify | Verify |
| Shrink/grow | Partition at its old size | nothing-changed | nothing needed |
| Create | Entry present | verify | Verify |
| Create | No entry | nothing-changed | nothing needed |
| Delete | Entry present / gone | nothing-changed / done | nothing needed |
| Format | New file system present | verify | Verify |
| Format | Entry present, new file system missing | manual | nothing; format it again |
| Format | Entry removed, its space still free | restore-entry | Restore the partition entry (the saved original, at the same place) |
| Format | Entry removed, its space now used by another partition | manual | nothing |
| Label, letter | Any | done | nothing needed |

**No automatic rollback is claimed.** A move is made resumable, not reversible. Once the copy has passed a
region, the old copy of that region may already be overwritten. If the evidence on the disk does not match
the record, the app does not guess: it says so and leaves the volume unmounted.

## Measurements

All of these were measured on this development PC. None are estimates.

**Read-only analysis:** the time from the app asking until the full analysis is shown.

| Disk | Partitions | Drive list | Table | File systems | Allocation | Total |
|---|---|---|---|---|---|---|
| Intel NVMe, system disk | 4 | 6.5 ms | 2.8 ms | 9 ms | 144 ms | 163 ms |
| Samsung NVMe, exFAT | 1 | | | | | 40 ms |
| USB JMS578 (2 TB) | 4 | | | | | ~585 ms |
| USB JMS578 (1 TB) | 6 | | 298 ms | 193 ms | 598 ms | 1102 ms |
| 4 GB VHDX | 4 | 15 ms | 4 ms | 10 ms | 2 ms | 31 ms |

**Move throughput:** copy, read-back of every chunk and the final BLAKE3 pass together. The VHDX file sits on
the Samsung NVMe, so this measures the engine plus the Windows VHD stack and its host cache. It is **not** the
speed of a physical USB or SATA drive.

| Move | Time | Throughput |
|---|---|---|
| 200 MB FAT32, down | 0.6 s | 348 MB/s |
| 200 MB exFAT, up | 0.5 s | 378 MB/s |
| 200 MB NTFS, up | 0.6 s | 311 MB/s |
| 872 MB remainder of a 1.2 GB move, resumed after the process was killed | 2.1 s | 425 MB/s |

No measurements on a physical disk are given, because no destructive test was run on one.

## Disk types and file systems recognised

- **4K-native (4Kn) disks.** Every offset is in bytes and every sector count uses the sector size the
  disk reports, so 512-byte, 512e and 4Kn disks follow the same code. On 4K-sector virtual disks (Hyper-V
  `New-VHD -LogicalSectorSizeBytes 4096`) `real_resize` (NTFS), `real_exfat_resize`, `real_plan_engine` and
  `real_crash_during_move` pass. FAT32 needs at least 65,525 clusters, so on 4K sectors its smallest volume is
  about 256 MB, and the engine test uses a 280 MB FAT32 partition.
- **File systems Windows does not read** are named from their public on-disk signatures, read-only
  (`storage/fs.rs`, `foreign_name`): ReFS, LUKS, APFS, XFS, HFS+/HFS, ext2/3/4 (told apart by their feature
  flags), F2FS, Btrfs, Linux swap, UDF and ISO 9660. The Partitions tab shows the name on the partition and in
  Properties ("Windows does not read it; it is only named here"). Nothing is offered for them but Delete.
- **Partition types** are named from the public GPT type GUID and MBR type code lists (about 45 GUIDs: Windows,
  Linux, Apple, FreeBSD, ChromeOS, Android, VMware and others; about 35 MBR codes). Properties shows the name.
- **Dynamic disks and Storage Spaces.** A disk with an LDM partition (MBR type 0x42, or the GPT LDM metadata or
  data GUID) is a dynamic disk: its volumes are described by Windows' Logical Disk Manager database, not by the
  partition table. A disk with a Storage Spaces partition (GPT e75caf8f-…) belongs to a pool. Both are listed
  and read, never changed: the layout carries `managed` with the reason, and `plan` and the Partitions tab
  refuse every change. A pool's own virtual disk (bus type "Storage Spaces") is an ordinary disk.
- **ReFS** can be extended, never shrunk (ReFS has no shrink). The extend is done by Windows' storage service
  (`Resize-Partition`), as on the Windows disk. Split is not offered for ReFS. Tested: `real_refs_extend` on a
  64 GB virtual disk holding a 52 GB ReFS Dev Drive (Windows 11 Pro creates ReFS only as a Dev Drive): a shrink
  was refused, the extend by 4 GB took 2.1 s, the file system grew with the partition, and a 3 MB file read
  back the same.

## Recovery partitions, Windows partitions and the journal

- **Recovery partitions** (GPT type de94bba4-…, MBR 0x27) can be moved, as protected partitions: the entry keeps
  its type, unique ID, name and attributes. EFI system and reserved partitions are not moved.
- `planner::extend_into_free` queues what "extend C:" usually needs: move every partition between it and the
  nearest free space to the far end of that space, then grow. `move_to_edge` moves to either end of a gap.
- A partition holding Windows or its startup files is refused for a move on an **MBR** disk (`move-windows-mbr`).
- NTFS whose `hiberfil.sys` starts with `HIBR` (hibernation, Fast Startup) is refused for resize and move.
- **Dynamic disks and Storage Spaces members** are refused by the planner too (`disk-managed`); before, only the
  single-change path checked it.
- A plan that would take away the volume its own journal is on is refused before it starts.
- Tested: the planner unit tests; `real_extend_over_recovery` on a 10 GB virtual disk laid out like a laptop
  (EFI, MSR, 4 GB "Windows", recovery right after it, free space), **with the journal on that same Windows
  volume**: the recovery partition moved, the volume grew to 9.4 GB, every file of both was byte-identical,
  the recovery entry kept its IDs and attributes, and chkdsk was clean.

## Not supported

- **No boot-time mode.** Operations that need the volume offline, such as moving the Windows volume or any
  volume with open files, are refused in Windows with an explanation; they are not scheduled for a restart.
  Start the computer from the recovery media to do them ([WINPE.md](WINPE.md), Plan changes).
- **FAT12/16/32 cannot shrink or grow.** That needs the FAT rebuilt. They can be moved.
- **exFAT with TexFAT (two FATs) or vendor allocation entries** is refused for resizing, as is a volume
  marked dirty. Check it with Windows first.
- **Logical MBR partitions cannot be moved or resized.** They are detected and validated, and the planner
  marks them.
- **BitLocker volumes:** detected only. Suspend or remove BitLocker in Windows first.
- **Converting a disk between GPT and MBR** is not in the planner. It remains available, separately, in
  cloning ([CLONING.md](CLONING.md)).
- **Moving a partition to another disk** is not supported. Use cloning for that.
- The NTFS minimum size shown in the planner is an estimate from the used clusters. NTFS decides the real
  minimum when it shrinks, and if it cannot reach the target, nothing changes.

## Found during development

These came from read-only analysis of the attached drives. Nothing was changed on them.

- **Disk 1 (Samsung, exFAT D:, MBR)** was first read as GPT, because a converted copy had left an old "EFI
  PART" header behind. The reader now follows the Windows/UEFI rule: a valid MBR without a protective 0xEE
  entry is MBR. The leftover header is reported for information only.
- **Disk 2 (USB JMS578):** its large NTFS partition (475.7 GB as the app shows it) has **no NTFS backup boot sector**. That copy was made
  by an older version of this app's clone. The current clone copies the backup boot sector. Re-clone that
  copy, or repair it with `chkdsk`, if you need it to be fully valid.

These came from the exFAT resize tests on virtual disks:

- **A re-added volume comes back offline.** After its partition entry is rewritten, Windows re-added the
  volume offline on every run (exFAT and NTFS alike), so it had no file system and no drive letter. Raw
  writes to an offline volume's sectors fail with "device not ready". The app now brings such a volume
  online and gives it its letter back after every table change, and before writing to it.
- **Growing exFAT with the table first** raced Windows re-adding the volume, and the writes failed. Grow now
  writes the file system first, into the free space after the partition, then the table.
- **Raw disk writes need an aligned buffer.** The first rollback failed with "the parameter is incorrect"
  because the saved bytes were written straight from the undo file's buffer, at an odd address. Each range
  is now copied into a buffer of its own first.
