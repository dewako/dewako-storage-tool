# Audit of the existing recovery implementation

Audit date: 2026-12-16. Code audited: `main` at `7fc9db4`; the sections below describe that code.

> **Update, same day (Phase 1, commits `fa2b955`–`7f5f7f5`).** Defects R1–R8 are fixed, the automatic PhotoRec start is gone and CI runs the `winpe` tests. See [what changed](#phase-1-fixes).

How to read the evidence labels used here:

* **Reproduced** – shown by running the code on a synthetic image (see [probe results](#defects-reproduced-on-synthetic-images)).
* **By reading** – follows from the source; not run.
* **Tested** – an existing automated test or a recorded VM test covers it.

## Summary

Dewako already has a small, working, read-only undelete for NTFS, FAT32 and exFAT, a plain drive imager and a wrapper around PhotoRec and TestDisk. It has no native carving, no partition recovery of its own, no preview, no report, and no shared recovery library. The undelete lists files as "good" in several situations where the recovered bytes are wrong.

## Repository structure

| Path | What it is | Recovery role |
|---|---|---|
| `app/src` | React + TypeScript screens | `Recovery.tsx`, `Undelete.tsx`, `Imaging.tsx` |
| `app/src-tauri/src` | Rust crate `app`: Tauri commands and all engines (about 31,000 lines) | `undelete.rs`, `undelete/fat.rs`, `recovery.rs`, `imaging.rs` |
| `app/src-tauri/src/storage` | Partition engine: device trait, table and file-system readers | reusable parsers |
| `app/src-tauri/src/backup` | DSB backup and restore | reusable imaging, NTFS rewriting |
| `winpe/` | Crate `dewako-winpe`: native Win32 windows for WinPE; depends on `app` as a library | `recovery_files.rs` |
| `recovery/` | ISO build scripts | does not put PhotoRec or TestDisk on the media |
| `app/tests` | Node tests for front-end logic | none for recovery screens |
| `.github/workflows/test.yml` | CI | builds the front end, runs Node tests and the `app` crate tests; **does not run the `winpe` tests** |

There is no Cargo workspace; `app/src-tauri` and `winpe` each have their own lock file and target folder.

## Feature inventory

### 1. NTFS undelete — `app/src-tauri/src/undelete.rs`

* **What it does:** lists deleted files (not folders) that MFT records still name, with folder, name, size and a "condition"; copies selected ones into `Dewako_undelete_<time>` on another physical drive.
* **Algorithm:** `boot` reads the boot sector → record 0 gives the MFT's data runs → `list` reads the MFT in 1 MiB chunks → `parse_record` applies fixups and reads `$FILE_NAME` (0x30) and unnamed `$DATA` (0x80) → extension records are merged into their deleted base → `condition` checks each cluster against `$Bitmap` → `path_of` follows parent references and sequence numbers → `restore`/`copy_data` streams the runs in 1 MiB pieces.
* **On-disk structures read:** boot sector, FILE records, update sequence array, `$FILE_NAME`, `$DATA`, mapping pairs, `$Bitmap`.
* **Not read:** `$ATTRIBUTE_LIST`, `$MFTMirr`, `$STANDARD_INFORMATION` (so no timestamps), `$I30`, `$LogFile`, `$UsnJrnl`, alternate data streams.
* **Limitations:** compressed and encrypted files are refused (`copy_data`); one unreadable cluster discards the whole file; the list is held in one global (`LAST`); scanning cannot be cancelled and reports no progress; no log, hash or report.
* **Tested:** 6 unit tests, most on a hand-built image; NTFS recovery in a WinPE VM, 9 of 9 files marked "good" identical ([test report](../winpe/TEST-REPORT.md), build of 2026-12-13).
* **Decision: modify, then move into the core.** The structure is sound (read-only, streaming, safe names, no overwrite); the defects below need fixing.

### 2. FAT32 and exFAT undelete — `app/src-tauri/src/undelete/fat.rs`

* **What it does:** walks the directory tree, including deleted folders, and lists deleted files.
* **Algorithm:** `open` reads the boot sector and the whole FAT into memory → `directory` reads a folder → `fat32_entries` / `exfat_entries` decode entries → `bitmap` builds allocation state (FAT32: from the FAT; exFAT: from the bitmap file) → `Walk::visit` records every deleted file as **one contiguous run** starting at its first cluster.
* **Limitations:** fragmented files come back wrong; a FAT32 start cluster whose high 16 bits were cleared on deletion is not repaired; no checksum is verified (FAT32 long-name checksum, exFAT entry-set checksum); only orphaned data reachable from a directory entry is found; FAT12/16 are refused.
* **Tested:** 2 unit tests on hand-built images. No test against a volume formatted and written by Windows.
* **Decision: modify.** Keep the entry decoders; replace the contiguous-only reconstruction with a chain-aware one.

### 3. PhotoRec and TestDisk — `app/src-tauri/src/recovery.rs`

* **What it does:** `start_recovery` runs PhotoRec 7.2 hidden as a child process, or opens TestDisk 7.2 in its own elevated window. `verify` compares SHA-256 of every `.exe`/`.dll` in the tool folder with `tool_hashes.txt` before anything runs. `scan_status` counts files in the `recup.*` folders and shows the log tail.
* **Algorithm:** the carving and partition search are inside those programs; Dewako does none of it.
* **Limitations:** results have no Dewako metadata, validation or confidence; PhotoRec recovers allocated files as well as deleted ones (`wholespace`); TestDisk can write to the source drive (the UI warns); neither is in the WinPE media; the tools are not in the repository and **no copy was found on this PC**, so deep recovery could not be exercised in this audit.
* **Tested:** argument building, type whitelist, destination and hash checks. The one end-to-end test is `#[ignore]`d.
* **Decision: reuse** as an optional external "second opinion"; replace gradually with native carving. Keep the hash check.

### 4. Drive imaging, sector viewer, surface map — `app/src-tauri/src/imaging.rs`

* **What it does:** `start_image` copies a whole physical drive to a raw `.img`; `copy_image` retries a failed 1 MiB chunk in 4 KiB blocks, writes zeros for blocks that still fail and lists their offsets in `<image>.log`. `read_sector` shows one sector; `scan` times reads across 1000 cells.
* **Limitations:** no resume, no second pass, no timeouts, no persistent map, no hash of the image, partitions cannot be imaged alone. A drive that disconnects part-way is zero-filled to the end and reported as "Finished" (by reading: every later read fails, `copy_image` returns `Ok(true)`). The image cannot be scanned afterwards: undelete accepts only a drive letter.
* **Tested:** bad block, cancel, space check, surface classification.
* **Decision: replace** the imaging loop with the acquisition engine (Phase 6, a minimal version earlier); keep the surface map and hex view.

### 5. Recovery screens

| Screen | File | Notes |
|---|---|---|
| Recovery tab | `app/src/Recovery.tsx` | destination chooser, PhotoRec type groups, TestDisk warning, scan activity (2 s polling) |
| Deleted files by folder | `app/src/Undelete.tsx` | folder tree with tri-state ticks, 500 files shown per folder |
| WinPE "Recover files" | `winpe/src/recovery_files.rs` | same engine through `app_lib::ops::undelete_*`; text filter, progress, stop |

Missing on both: preview, file details, timestamps, sort/filter by type or size (desktop has no filter at all), report export, pause, scan cancel. "Scan this folder" is a filter over a whole-volume scan, not a faster scan.

`Undelete.tsx` `list()` also **starts PhotoRec automatically** after listing. When no deleted file is found the type list is empty, which `fileopt` turns into "every file type": a full deep scan starts that the user did not ask for (by reading).

### 6. Parsers elsewhere in the code that recovery can use

| Component | File | Offers | Reuse |
|---|---|---|---|
| Device trait, image/disk access | `storage/device.rs` (`Device`, `Disk`, `Memory`, `Unreliable`) | byte-offset I/O over disks and images, test doubles | reuse the read half; recovery must not receive `write_at` |
| MBR/GPT reader | `storage/table.rs` `read_table` | validated tables, both GPT copies, extended partitions | reuse as is |
| File-system detection/validation | `storage/fs.rs` `detect`, `analyze` | NTFS, FAT12/16/32, exFAT, BitLocker, foreign names, allocation maps | reuse |
| NTFS fixups, runs, record facts | `volresize.rs` `unfix`, `runs`, `facts`, `scan_mft` | second NTFS record parser | merge with undelete's |
| NTFS record/run rewriting | `backup/ntfsfit.rs` `attrs`, `attr_runs`, `plan` | third attribute walker; `Source` trait; dirty-flag check | share the parser, keep the writer where it is |
| exFAT model | `exfatresize.rs` `load` | strict full-volume model with checksums; refuses damage | borrow checksum and chain logic; too strict for damaged media |
| NTFS/exFAT/FAT32 formatters | `ntfs.rs`, `fsformat.rs` | create test volumes in memory | reuse for test fixtures |
| Robust block reading and verified archive | `backup/capture.rs` `read_robust` | halving retry down to a sector, bad-range list | basis for acquisition |
| Disposable VHDX | `backup/vhd.rs` | attach test disks without touching hardware | reuse for integration tests |
| Disk list | `disks.rs` `layout`, `bus_of` | disks, volumes, system disk, bus type | reuse |
| Log and environment | `environment.rs` `log`, `data_dir`, `is_winpe` | JSON-lines log, WinPE-safe data folder | reuse; **recovery, undelete and imaging log nothing today** |

So NTFS records are parsed by three separate pieces of code with different bounds checking.

### Not present at all

Recycle Bin recovery (files in `$Recycle.Bin` are still allocated, so undelete does not list them), lost-partition search of its own, native signature carving, fragment reconstruction, format validation, duplicate detection, grouping, preview, reports, RAID, scanning of image files, resume of any recovery job, FAT12/16, ReFS, ext, HFS+, APFS, XFS, Btrfs, ZFS.

## Defects reproduced on synthetic images

The two undelete source files were copied unchanged (except the Tauri attributes) into a scratch crate, and hand-built volumes were passed to `list` and `copy_data`. All eight behaved as described.

| ID | Severity | Where | Observed | Effect |
|---|---|---|---|---|
| R1 | High | `condition` | no readable `$Bitmap` → every file "good" | false confidence |
| R2 | High | extension merge in `list` | a stale extension record (old sequence number) was merged; size became 8192 instead of 4096 | wrong size and content, marked "good" |
| R3 | High | `copy_data` | a sparse run claiming 4 GiB on a 128 KiB volume wrote 4,294,967,296 bytes | a damaged record can fill the destination |
| R4 | High | `list` | MFT unreadable after record 0 → 0 files, no error | silent loss; looks like "nothing was deleted" |
| R5 | High | FAT32 `visit` | fragmented file: second cluster was another file's data, condition "good" | wrong content |
| R6 | Medium | `fat32_entries` | a long name whose checksum does not match was attached to the next entry | wrong name |
| R7 | High | exFAT `visit` | fragmented file with its FAT chain still on disk: chain ignored, wrong second cluster, "good" | recoverable file returned wrong |
| R8 | Medium | `Fs::directory` | deleted exFAT folder stored through the FAT (NoFatChain = 0) → nothing listed (it is tested for a "." entry, which exFAT folders do not have) | whole folders missed |

### Phase 1 fixes

| ID | Now | Regression test |
|---|---|---|
| R1 | condition "unknown" when the bitmap cannot be read; a warning says so | `without_a_bitmap_no_file_is_called_good` |
| R2 | extensions joined only with the matching sequence number; a missing piece stops the copy | `only_extensions_of_the_deleted_file_itself_are_joined`, `a_missing_middle_piece_stops_the_copy` |
| R3 | a record claiming more than the volume holds is "damaged" and nothing is written | `a_record_claiming_more_than_the_volume_holds_writes_nothing` |
| R4 | unreadable records are retried one by one, counted and shown as a warning; so are damaged records and a partly located MFT | `unreadable_and_damaged_file_records_are_reported` |
| R5 | a FAT32 deleted file of several clusters is "unverified", never "good" (the content still cannot be proven) | `a_deleted_fat32_file_of_several_clusters_is_never_called_good` |
| R6 | long names are used only when the checksum fits the short entry | `a_long_name_of_another_file_is_not_used` |
| R7 | a complete chain left in the FAT is followed; without one, "unverified" | `a_fragmented_exfat_file_follows_the_chain_left_in_the_fat` |
| R8 | deleted exFAT folders are read through their chain, or their first cluster | `a_deleted_exfat_folder_is_read_with_or_without_a_chain` |

New limits these fixes bring: a sparse file whose recorded size is larger than the volume is refused; a FAT32 file that was in one piece is also "unverified"; an exFAT chain left on disk is trusted when it is complete and its clusters are free, which cannot show that another file used and freed them in between.

**Found during Phase 1 and fixed:**

* A deleted folder whose cluster had been reused (seen in the WinPE check: Windows wrote its own file there) gave an empty list with no explanation. There is now a warning (`a_deleted_folder_whose_place_was_reused_is_reported`).
* Recovered files were not flushed, so a power cut right after "saved" left a 300-byte file as zeros. Each file is now flushed; the same cut then left all files identical.

**Found during Phase 1, not fixable:** a deleted FAT32 folder larger than one cluster loses the location of the rest of its entries, so some files are not listed. The program warns about it.

## Further problems found by reading (not yet reproduced)

* The MFT's own `$ATTRIBUTE_LIST` is not followed, so a heavily fragmented MFT is scanned only in part.
* Extension records' base reference and sequence are not checked for directories either; names held in extension records are ignored, so such files are skipped.
* A corrupt MFT size made `list` loop over unreadable chunks (Phase 1: the walk is now limited to the volume; scans still cannot be cancelled).
* `check_destination` compares drive letters; a destination folder that is a mount point of a volume on the source drive is not detected.
* Network destinations are refused (`check_destination`), although recovery to a network share is a goal.
* `LAST` is keyed by disk number and letter; a different card in the same reader keeps the old list.
* The UI word "good" means only "clusters not reallocated" — the text says so, but the label still reads as a verdict.

## Dependency analysis

Runtime crates of `app` (`app/src-tauri/Cargo.toml`): `tauri` and three plugins, `serde`, `serde_json`, `sha2`, `blake3`, `zstd`, `lz4_flex`, `argon2`, `chacha20poly1305`, `zeroize`. Recovery uses only `serde`, `serde_json` and `sha2`. Win32 is called through hand-written `extern` blocks, with no Windows binding crate. Because `winpe` depends on `app`, the WinPE build compiles Tauri although it uses none of it; a separate core crate removes that for recovery code. Licences of the crates were not audited.

External programs: PhotoRec/TestDisk 7.2 (GPL, separate processes, not redistributed), smartmontools (health only).

## Code reuse analysis

| Reuse as is | Modify | Replace | New |
|---|---|---|---|
| `storage/table.rs`, `storage/fs.rs`, `disks.rs`, `environment.rs`, `backup/vhd.rs`, safe-name and destination checks, PhotoRec hash check | `undelete.rs`, `undelete/fat.rs`, `storage/device.rs` (split read/write), NTFS parsing (merge three) | imaging copy loop, the "good" condition model | core crate, carving, validators, result model, reports, preview |

## Technical gaps

1. No result model: a file is `{id, folder, name, size, condition}`.
2. No allocation/content/fragmentation status, confidence or evidence.
3. Undelete works only on a mounted volume with a letter — not on whole disks, lost partitions or images.
4. No progress, cancel, pause or resume for scans.
5. No bad-sector handling during scan or copy.
6. No test images made by real Windows file-system drivers, no fuzzing, no property tests.

## Risk assessment

| Risk | Level | Note |
|---|---|---|
| Users trust a "good" file that is wrong (R1, R2, R5, R7) | High | fix first |
| Parsing untrusted disk data in a process running as administrator (`app.manifest`) | High | checked arithmetic, bounded allocations, fuzzing |
| TRIM/garbage collection leaves nothing to recover on SSDs | High, unfixable | state it plainly |
| Scope (about 70 formats, several file systems, RAID) | High | gates per format; unsupported stays unsupported |
| Testing without physical disks | Medium | VHDX and VMs; real-hardware behaviour stays unproven until the owner approves a spare device |
| WinPE has no WebView2, so two front ends | Medium | keep all logic in the core; UIs only display |
| BitLocker volumes | Medium | only readable when unlocked |

## Baseline test run

Recorded in [DEVELOPMENT_PROGRESS.md](DEVELOPMENT_PROGRESS.md).
