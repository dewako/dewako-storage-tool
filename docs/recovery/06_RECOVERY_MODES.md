# Recovery modes

## Basic (partly IMPLEMENTED)

| Capability | Status |
|---|---|
| Deleted files from metadata, NTFS / FAT32 / exFAT, names, paths, sizes | IMPLEMENTED |
| Selective recovery to another drive | IMPLEMENTED |
| Deleted folder reconstruction | IMPLEMENTED in part (FAT32: folders over one cluster may be incomplete; exFAT; NTFS paths of files, not empty folders) |
| Allocation-state analysis | TESTED (good, partly overwritten, overwritten, unverified, unknown, damaged, unsupported) |
| Recycle Bin, preview, timestamps, report | PLANNED |

## Medium (PLANNED; PhotoRec/TestDisk cover part of it externally)

Whole-volume and whole-device scan, lost partitions, damaged boot sectors, orphan MFT records and directories, signature carving with type filters, image files as sources, grouping, validation, duplicates, filtering.

## Advanced (PLANNED)

NTFS `$LogFile` and `$UsnJrnl` history; fragment reconstruction that scores candidates, records why each fragment was kept or rejected, never joins by proximity alone and keeps alternatives; per-format reconstruction; multi-pass imaging with a bad-sector map; explicitly supported RAID 0/1/5/6/10 with user confirmation; confidence with evidence; forensic report.

---

## Algorithms that exist today

### A1. NTFS deleted-file listing and copy — status: VERIFIED (45 files on a Windows-written volume)

1. **Purpose.** Get back deleted files with their names and folders.
2. **Problem.** Deleting clears a record's "in use" flag; the record and data may remain.
3. **Easy explanation.** NTFS keeps an index card per file. Deleting marks the card unused but does not wipe it. Dewako reads every card, shows the unused ones and follows the card to the data. *Example:* a deleted `report.docx` card says "2 MB, starting at cluster 81,000".
4. **Technical explanation.** Sequential MFT scan; fixups; `$FILE_NAME` and unnamed `$DATA`; signed delta run lists; parent reference and sequence for paths; `$Bitmap` for reuse.
5. **Required input.** A readable NTFS volume (today: a drive letter).
6. **Data structures.** `Run`, `Data`, `Record`, `Volume`, `Deleted`, `Listing`.
7. **Steps.** Boot sector → record 0 → all records (unreadable ones counted) → join extensions whose sequence matches → bitmap → list with warnings → copy selected.
8. **Pseudocode.**
   ```
   mft = runs(record 0)
   for each record in mft:
       apply fixups; skip if damaged
       if extension: remember (base, data)
       else if directory: dirs[n] = record
       else if not in_use and has name: deleted[n] = record
   attach extensions to deleted bases
   for each deleted record:
       path = follow parents while sequence matches, else "(folder unknown)"
       condition = share of its clusters marked used
   ```
9. **Rust.** [`undelete.rs`](../../app/src-tauri/src/undelete.rs): `boot`, `parse_record`, `runs`, `list`, `condition`, `path_of`, `copy_data`, `restore`.
10. **Example input.** The test volume built by `tests::image()`: folder `Photos` with `note.txt`, `big.bin`, `reused.bin`, and an orphan.
11. **Example output.** `Photos\note.txt 5 good`, `Photos\big.bin 5000 good`, `Photos\reused.bin 100 overwritten`, `(folder unknown)\orphan.txt 1 good`.
12. **Failure conditions.** Damaged boot sector or record 0; compressed or encrypted data; a record that claims more than the volume holds; a missing piece of the run list; read error during copy.
13. **Limitations.** No `$ATTRIBUTE_LIST` (the attribute itself), ADS, timestamps, `$I30`; sparse files larger than the volume are refused. "good" means all clusters are free, not that the content was checked.
14. **Performance / memory.** One sequential MFT pass, 1 MiB buffers; memory grows with the number of folders and deleted files; bitmap up to 512 MiB. Not benchmarked.
15. **Security.** Read-only; names sanitised (`safe_name`); existing files never replaced (`create_unique`); record sizes and clusters limited to the volume; each recovered file is flushed to the destination before it counts as saved.
16. **Unit tests.** `run_lists_allow_gaps_and_backward_jumps`, `deleted_files_are_listed_with_their_folder_and_condition`, `restored_files_match_and_nothing_is_overwritten`, `names_from_the_disk_cannot_escape_the_output_folder`, `a_chosen_folder_includes_its_subfolders_only`, `other_file_systems_are_refused`, and the Phase 1 tests listed in the [audit](00_EXISTING_IMPLEMENTATION_AUDIT.md#phase-1-fixes).
17. **Integration tests.** [`testing/undelete-check.ps1`](../../testing/undelete-check.ps1) (virtual disk, administrator); manual WinPE VM run.
18. **Sources.** Microsoft [MS-FSCC]; Linux-NTFS project documentation; B. Carrier, *File System Forensic Analysis*. (References for the format; the code was not re-checked against them in this audit.)
19. **Current status.** VERIFIED on a small set.

### A2. FAT32 / exFAT deleted-file listing — status: VERIFIED (45 files each on Windows-written volumes)

1. **Purpose.** Undelete on memory cards and USB sticks.
2. **Problem.** Deletion keeps the directory entry but the allocation information is cleared or marked free.
3. **Easy explanation.** The entry still says where the file began and how long it was. Dewako takes that many blocks in a row. *Example:* "starts at block 500, 3 blocks" → 500, 501, 502. If the file really was in 500, 501, 900, the third block is wrong.
4. **Technical explanation.** Directory tree walk; FAT32 8.3 + long-name entries tied by checksum; exFAT entry sets (0x85/0xC0/0xC1 with the in-use bit cleared). Places: exFAT uses a complete chain still in the FAT, or the no-chain flag; otherwise one run is assumed and several clusters are reported "unverified".
5. **Required input.** A FAT32 or exFAT volume with a readable boot sector, FAT and root folder.
6. **Data structures.** `Fs`, `Entry`, `Walk`.
7. **Steps.** Boot sector → FAT → root → allocation bits → recursive walk → record deleted files.
8. **Pseudocode.**
   ```
   visit(folder, inside_deleted):
     for entry in decode(folder):
       deleted = entry.deleted or inside_deleted
       if folder entry, not seen, depth < 64: visit(read(entry), deleted)
       else if deleted:
           n = ceil(size / cluster)
           runs = intact FAT chain (exFAT) else run(entry.first, n)
           if assumed and n > 1 and bitmap free: condition = unverified
   ```
9. **Rust.** [`undelete/fat.rs`](../../app/src-tauri/src/undelete/fat.rs): `open`, `fat32_entries`, `exfat_entries`, `Fs::directory`, `bitmap`, `Walk::visit`, `list`.
10. **Example input.** Test image: folder `PHOTOS` holding deleted `holiday.jpg` (700 bytes) and a deleted short-name note.
11. **Example output.** `PHOTOS\holiday.jpg unverified`, `PHOTOS\_OTE.TXT overwritten`.
12. **Failure conditions.** Damaged boot sector, unreadable root, start cluster gone.
13. **Limitations.** Fragmented FAT32 files cannot be rebuilt from the file system; a deleted FAT32 folder over one cluster may be incomplete (warned); the FAT32 high word of a start cluster is not repaired; exFAT entry-set checksum not verified; FAT12/16 refused.
14. **Performance / memory.** Whole FAT in memory (twice during loading; up to about 2 GiB at the accepted maximum cluster count). Folders capped at 16 MiB, depth 64.
15. **Security.** Loop protection by `seen` set; sizes checked against the cluster count.
16. **Unit tests.** `fat32_deleted_files_come_back_with_folder_and_name`, `exfat_deleted_files_come_back`, and the Phase 1 tests listed in the [audit](00_EXISTING_IMPLEMENTATION_AUDIT.md#phase-1-fixes).
17. **Integration tests.** [`testing/undelete-check.ps1`](../../testing/undelete-check.ps1): FAT32 40 correct "good", 2 correct "unverified", 1 fragmented file wrong and "unverified", 2 not listed (warned); exFAT 45 of 45, including a file in 65 pieces.
18. **Sources.** Microsoft FAT specification; Microsoft exFAT file system specification.
19. **Current status.** VERIFIED on a small set, with the limits above.

### A3. Raw drive imaging — status: TESTED

1. **Purpose.** A copy to work on instead of a weak drive.
2. **Problem.** One bad sector must not stop the copy.
3. **Easy explanation.** Copy in big pieces; if a piece fails, try it again in small ones and note what stays unreadable.
4. **Technical explanation.** 1 MiB sequential reads; 4 KiB fallback; zero fill; side log.
5. **Required input.** Physical drive number, destination folder on another drive.
6. **Data structures.** `Progress`.
7. **Steps.** Check destination and space → read → retry → write → `sync_all`.
8. **Pseudocode.** `for chunk: if read fails: for block: if read fails: zero; log(offset)` then `write(chunk)`.
9. **Rust.** [`imaging.rs`](../../app/src-tauri/src/imaging.rs): `copy_image`, `start_image`.
10. **Example input.** A drive with one unreadable block at 4096.
11. **Example output.** Full-length image, zeros at 4096–8191, log line `4096 4096`.
12. **Failure conditions.** Destination full or unplugged; cancel.
13. **Limitations.** No resume, passes, timeout or hash; a disconnected drive ends as "Finished" with a zero tail.
14. **Performance / memory.** 1 MiB buffer, one request at a time.
15. **Security.** Source opened read-only; never overwrites an image (`create_new`). The image holds everything on the drive, unencrypted.
16. **Unit tests.** `a_bad_block_is_zeroed_and_everything_else_is_copied`, `cancelling_stops_the_copy`, `too_little_space_is_refused`.
17. **Integration tests.** None for imaging.
18. **Sources.** –
19. **Current status.** TESTED.
