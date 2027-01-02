# Backup, archives and restore

The Backup, Archives and Restore tabs make and use **DSB archives**: versioned,
checksummed, optionally encrypted images of a disk, chosen partitions, or files and
folders. The format is specified in [DSB-FORMAT.md](DSB-FORMAT.md). The same engine is
available from the command line as `dsb.exe`, which is also what the recovery
environment runs.

Backups run when you start them. **There are no scheduled backups**; a configuration
can be saved under a name and loaded again.

## Using it

### Backup (10 steps)

Basic mode shows Source, Encryption, Destination, Verification and Review, and uses
automatic choices for the rest. Advanced mode shows all ten steps.

1. **Source** — a disk (whole, with partitions left out by clicking them on the map) or
   chosen partitions, or files and folders. The disk list shows model, size, GPT/MBR,
   bus, logical and physical sector size and serial.
2. **Capture method** — automatic, intelligent (used space only), or sector by sector;
   whether partitions with an unreadable file system may be captured sector by sector.
3. **File systems** — what will be captured from each partition and how, with the
   capability table below.
4. **Live or offline** — VSS snapshot for NTFS (crash-consistent, see below), volume
   locks for the others, or offline (lock everything). Volumes held open by other
   programs make the lock fail with their names; an explicit, unsaved option unmounts
   them anyway, with the warning that their open files stop working.
5. **Compression** — none, LZ4, Zstandard (level 1–22 in Advanced) or Zstandard high
   (level 19). Chunks that look random are stored as they are; zero chunks are not
   stored at all.
6. **Encryption** — password (at least 8 characters, strength meter, typed twice) and
   an optional recovery key that must be saved or copied before going on. Turning
   encryption off shows a warning, and the review repeats it.
7. **Destination** — folder and name (default `Dewako_Backup_YYYY-MM-DD.dsb`), split
   size, description and tags. The engine checks: the folder exists, no archive of that
   name exists (archives never replace files), free space against the bytes to read, the
   file system (FAT32 needs parts under 4 GB), and whether the destination is on the
   disk being backed up (warning) or on a volume that would be locked (refused).
8. **Performance** — automatic, maximum, balanced, low impact (background priority) or
   custom (chunk size, workers, readers, window), what to do with unreadable sectors, and
   a benchmark that measures this computer (see Benchmarks).
9. **Verification** — none, structure, every chunk, or read-back; optionally a
   restore test into a disposable virtual disk. None of these is described as
   "bootable". A disk or partition backup made with none or structure cannot be
   restored to a disk until **Check every chunk** has passed (see Which archives can
   be restored). The archive gets its final name only after the chosen check and
   restore test have passed.
10. **Review** — every choice, every warning, and the remaining problems; Start is
    enabled only with no problems and the confirmation box ticked.

Progress (stage, bytes, rate, elapsed time, log) comes from the engine's real counts.
Cancel stops at the next chunk; the partial archive and its journal stay, and the
backup appears under **Interrupted backups**, where it can be continued (the source's
plan hash must still match), forgotten, or forgotten with its partial files deleted.
The same applies to a backup whose verification or restore test failed: it has no trailer,
so it is never offered for restore, and can be continued or salvaged. Its files end in
`.unverified`, which earlier versions cannot continue.

### Archives

Open an archive (or a `.partial` or `.unverified` file, or any part file) to see whether it is complete,
incomplete or missing parts (by number), its format version, id, size, parts,
encryption and key slots. Unlock with the password or the recovery key to read the
manifest: source disk, partitions, capture method, compression, consistency of each
volume, timings and unreadable ranges. From there:

- **Check structure** / **Check every chunk** (see Verification levels);
- **Restore test** into a temporary virtual disk (files: a temporary folder);
- **Export metadata** as JSON;
- file archives: list, filter, select and **extract** (never outside the chosen folder;
  existing files are kept unless "Replace" is ticked);
- image archives: **Browse files** of an NTFS/FAT/exFAT partition — it is restored into
  a temporary VHDX, attached read-only with a free drive letter, browsed in the app, and
  files are copied out; Close detaches and deletes it;
- **Salvage…** writes what can still be read into a new folder (see Salvage);
- **Restore…** opens the Restore tab with this archive.

### Restore

1. **Archive** — must be complete, unlocked and checked (see Which archives can be
   restored); file archives are extracted from the Archives tab instead.
2. **What to restore** — the whole disk (table, partitions, boot areas, same offsets),
   partitions into existing partitions of the destination, or the partition layout
   only. In the desktop app a new disk identity (signature/GUIDs) is the default so the
   copy can sit next to the original; in WinPE, where a restore usually replaces the
   original disk, the default keeps the archived identity. With a new identity, Windows'
   boot settings (the BCD store on the disk's FAT partitions: `\EFI\Microsoft\Boot\BCD`
   and `\Boot\BCD`) are rewritten to the new disk and partition GUIDs (or MBR signature)
   in place; without that, Windows Boot Manager stops with 0xc000000e (the "Recovery"
   screen). The result lists each store updated.

   **A smaller destination.** When the disk is smaller than the original layout (a 256 GB
   disk with 16 GB of data onto a 128 GB disk), a GPT whole-disk restore fits it by making
   the largest NTFS partition smaller, the way imaging tools do: while restoring
   (`backup/ntfsfit.rs`). Before anything is written, the partition's file table and
   cluster bitmap are read from the archive; every used cluster past the new end gets a
   free cluster below it, and every file-table record that points at a moved cluster
   gets new mapping pairs. The archive is then read once, front to back, each piece going
   to its own or its new place, and last the changed records (and the file table's
   mirror), the smaller cluster bitmap, the bad-cluster file's length and both boot
   sectors are written. It takes about as long as a same-size restore.
   Layouts this does not map with certainty are done the slower way, automatically: the
   partition is restored into a temporary dynamic VHDX next to the archive (about its data
   plus 1 GB free needed there), shrunk by NTFS itself (`volresize::shrink`) and its used
   clusters copied over. That happens for compressed or encrypted files past the new end,
   a file table spread over several records, a record with no room for its longer
   mapping pairs, a volume not shut down cleanly, recorded bad clusters, or used clusters
   no file claims; the job log names the reason.
   The partitions after it keep their sizes and move up to end before the backup table;
   their boot sectors are updated for their new places. The GPT entries get the new
   places with the original disk and partition GUIDs, so Windows' boot settings still
   find Windows. The plan says what shrinks and moves before anything is written; it is
   refused, with the smallest disk that would do, when the data plus room for NTFS (10%,
   at least 1 GB) does not fit. MBR backups and layout-only restores still need a disk
   the original's size. An interrupted restore of this kind is started again rather than
   continued.
3. **Destination** — disks that hold Windows, hold the archive, are read-only or not
   responding are listed but cannot be picked. For partitions, each archived partition
   is mapped to a destination partition at least as large as its file system.
   Options: verify after restoring, assign drive letters.
4. **Plan and confirm** — the engine's plan: the exact disk (model, size, sector size,
   serial), everything that will be overwritten, bytes, table handling, boot-sector
   updates, warnings. **Restore now** opens a warning that lists what will be overwritten; only its
   red button starts the restore. The engine
   re-checks the disk's identity and every rule again just before writing.

The result names the verification level reached: chunks read back and compared, the
partition table compared, each file system validated.

### Command line (`dsb.exe`)

```text
dsb disks
dsb info    <archive>
dsb verify  <archive> [--chunks]
dsb salvage <archive> --to <folder>
dsb restore <archive> --disk N [--keep-id] [--no-verify] [--letters]
dsb test    <archive> --folder <folder>
dsb backup  --disk N --to <file.dsb> [--parts OFFSET,...] [--every-sector]
            [--encrypt] [--split MB] [--zstd|--lz4|--store] [--force-dismount]
dsb resume  [ID]
```

Passwords are read without echo. `restore` shows the plan and asks to type
`ERASE DISK n` (whole disk, layout) or `OVERWRITE DISK n` (partitions). `backup` from the command line is offline (volumes locked).
`restore` refuses an archive that has not passed `verify --chunks`; there is no option to
override this.

## What was reused from the existing app

| Existing code | Used for |
|---|---|
| `disks.rs` (`layout`, `list`, `lock_volume`, `set_offline`, `reread`, `sys::ioctl`, mount points) | disk lists, volume locks, taking a whole-disk destination offline, assigning letters |
| `storage::engine` (`geometry`, `open_read`, `open_write`) and `storage::device` | raw disk I/O for capture and restore |
| `storage::table` | reading GPT/MBR (and logical partitions); the test disk builders |
| `storage::fs` (detection, NTFS/FAT/exFAT validation, `patch_start`) | capture of used clusters, restored-file-system validation, boot-sector start updates |
| `volresize` (NTFS record fix-ups) | NTFS validation on 4K-sector disks |
| `clone.rs` (`Table`, `finish`, `random_guid`) | rebuilding the partition table on a destination of another size, new identities |
| `journal.rs` | time stamps; the same write-ahead discipline as the partition engine |

## Architecture

New module `app/src-tauri/src/backup/`:

| File | Role |
|---|---|
| `format.rs` | DSB binary layout: header, key slots, records, prelude, index, trailer, part names |
| `crypto.rs` | Argon2id, XChaCha20-Poly1305, key derivation, recovery-key text, password strength |
| `codec.rs` | LZ4/Zstandard per chunk, random-data detection, zero chunks |
| `archive.rs` | writing (buffered, split, `.unverified` then rename, first part last) and reading (part discovery, completeness, validation) |
| `capability.rs` | the capability registry shown in the wizard |
| `source.rs` | what to capture from a disk: table areas, used clusters or every sector |
| `capture.rs` | the parallel pipeline: readers → compress/seal workers → ordered writer; stats |
| `files.rs` | file archives: collecting, extents, safe extraction |
| `manifest.rs` | manifest and results JSON |
| `restore.rs` | restore planning (clear regions, late writes), execution, resume check, verification |
| `vss.rs` | VSS snapshots via WMI, the snapshot device with extended DASD access |
| `vhd.rs` | disposable VHDX files (virtdisk.dll) for restore tests and browsing |
| `engine.rs` | jobs, journals, the Tauri commands, the benchmark |
| `tests.rs` | in-memory end-to-end tests |

Frontend: `Backup.tsx`, `Archives.tsx`, `Restore.tsx`, shared `backupShared.tsx` and
the pure wizard logic `backupPlan.ts` (tested in `tests/backupPlan.test.ts`).
Command line: `src/bin/dsb.rs`.

## Capabilities

| File system | Detect | Validate | Used-space capture | VSS | Backup | Restore | Resize on restore | Verify | Summary |
|---|---|---|---|---|---|---|---|---|---|
| NTFS | yes | yes | yes ($Bitmap) | crash-consistent | yes | yes | no (extend afterwards) | yes | fully supported |
| FAT12/16/32 | yes | yes | yes (FAT) | no → locked | yes | yes | no | yes | fully supported |
| exFAT | yes | yes | yes (bitmap) | no → locked | yes | yes | no | yes | fully supported |
| BitLocker | yes | no | no | no | every sector | sector by sector, same size | no | chunk hashes only | raw backup only |
| Other (ReFS, ext4, LDM, Storage Spaces…) | named | no | no | no | every sector or excluded | sector by sector | no | chunk hashes only | raw backup only |

The app shows the same table with a reason in every cell (`capability.rs`).

### Disk and partition configurations

- Partition tables: GPT and MBR, including MBR logical partitions; disks without a
  table are captured sector by sector.
- Logical sectors of 512 and 4096 bytes. A whole-disk restore needs the same logical
  sector size as the source; partitions can be restored onto either if the offsets
  align.
- Whole-disk restore onto a larger disk (extra space stays free, the backup GPT is
  moved to the end) or a smaller one if every partition fits; partitions are never
  shrunk.
- Partitions into existing, equal-or-larger partitions at other offsets; NTFS, FAT and
  exFAT boot sectors get their new start written (exFAT checksums resealed).
- Not supported: restoring the running Windows disk from Windows (use the recovery
  environment), dynamic disks and Storage Spaces beyond raw sectors, shrinking.

### Consistency

- NTFS volumes in live mode: **crash-consistent** VSS snapshots (WMI
  `Win32_ShadowCopy`, context ClientAccessible). No VSS writers are involved, so open
  databases are as after a power cut. Application-consistent snapshots would need the
  VSS requester COM interface, which is not implemented.
- The snapshot's own storage files (`System Volume Information\{id}{3808876b-…}`) are not stable
  while the snapshot exists, so a live backup stores their clusters as zeros, found exactly from
  the snapshot's file table (an error if that cannot be proved), lists them in the manifest and the
  result, and labels the image "not a sector-for-sector image". Details and limits:
  [recovery/VSS_SNAPSHOT_STORAGE.md](recovery/VSS_SNAPSHOT_STORAGE.md).
- Other mounted volumes are locked for the whole capture ("consistent: nothing could
  write to it"); a BitLocker system volume cannot be captured live.
- The Windows boot partition (the EFI system partition, FAT32) can be neither
  snapshotted nor locked while Windows runs, so it is read without a lock and marked
  "not locked". Windows writes it only when boot settings or boot files change; Review
  asks for read-back verification, which reads it again and fails the backup if it
  changed. With this, the whole Windows disk can be backed up live: EFI read as is, C:
  through VSS, and the reserved and recovery partitions unmounted.
- Each volume's consistency is stored in the archive and shown.

## Compression and encryption

- Compression per chunk (default 4 MiB): none, LZ4, Zstandard 1–22; chunks with
  entropy above 7.95 bits/byte in four samples are stored raw; all-zero chunks are
  stored as nothing.
- Encryption: a random 256-bit data key; records sealed with XChaCha20-Poly1305 with
  the archive id, record kind and sequence number as associated data; header and
  trailer MAC'd with keyed BLAKE3. Password slot: Argon2id, 256 MiB, 3 passes, 4 lanes
  (520 ms per unlock measured). Recovery-key slot: 256 random bits shown as 56
  characters with a checksum that catches typos.
- Secrets: requests strip the password before they are journalled; keys live in
  zeroizing buffers; nothing secret is logged. Saved wizard configurations never hold
  passwords or keys.

## Journals and resume

Journals are JSON files in `%LOCALAPPDATA%\Dewako Storage Tool\backup-jobs`
(`DEWAKO_JOURNAL_DIR` overrides it). In WinPE they go to the log folder chosen in the
launcher (`DEWAKO_DATA_DIR`), which must be on a real disk; backups and restores refuse
to start there without one. In WinPE every backup is offline: `auto` means a lock, and
VSS is refused ([WINPE.md](WINPE.md)).

- **Backup**: the request (no secrets), the partial archive, the plan hash and the
  pieces written. Continuing re-reads the source plan and refuses if its hash differs;
  it then reopens the partial archive, checks its records, and appends after the last
  chunk. An index, results or trailer left by an interrupted finish are written again.
- **Restore**: the request, a digest of the plan, the new disk identity, and chunks
  written. Before writing, a restore zeroes the old partition table areas (whole disk)
  or the first sectors of each target partition, and writes the chunks that make the
  disk or partition recognisable last — so an interrupted restore leaves nothing that
  Windows would mount half-written. Continuing recomputes the plan, refuses if the digest
  changed, reads back every chunk already written and compares it, and only then writes
  the rest. It never replays layout changes blindly.

## Verification levels

| Level | Checks |
|---|---|
| Structure | header hash, part headers, record header CRCs and payload hashes, sequence, records root, trailer; MACs when unlocked |
| Every chunk | plus every chunk authenticated, decompressed and BLAKE3-matched |
| Read-back | plus every chunk's hash compared with the source read again while the snapshot or lock still holds (limits below) |
| Restore test | restored into a disposable VHDX; partition table and file systems validated; the VHDX deleted |
| After a restore | every written chunk read back and compared; table compared; file systems validated |

**Limits of read-back.** It compares each piece by its hash, so it is not a proof that every byte
was compared in every case: a piece that overlaps a range that could not be read when backing up
is not failed when it differs, a piece that cannot be read again is not compared and does not fail
the backup, a stretch stored as zeros on purpose (see Consistency) is compared with zeros and not with
the source, and the second read may come from the system's cache. The result counts each of these
cases (`verification.readback_coverage`) and says that every chunk matched only when every chunk
was compared. In a file backup a range that could not be read excuses only the file it is in.
Details:
[recovery/VSS_SNAPSHOT_STORAGE.md](recovery/VSS_SNAPSHOT_STORAGE.md).

Booting is never tested, and no result says "bootable".

## Which archives can be restored

A disk or partition is written from an archive only when all of this holds. The engine
enforces it, so the app, `dsb` and the recovery environment behave alike, and there is no
override.

1. The archive is complete: final name, valid trailer, no missing part.
2. **Every chunk** passed, and no later check or restore test of this archive failed or was
   left unfinished. A later full check that passes clears an earlier failed check; a
   failed restore test is cleared only by a restore test that passes.
3. Just before writing, the whole archive is read again (record checksums, payload
   hashes, records root, trailer). This costs one extra read of the archive.

The result is kept in `NAME.dsb.verify` beside the archive. "Started" is written there, flushed
and read back before a check looks at anything, so a failure can never leave an older pass
in place: at worst the record goes on saying that a check was started, which blocks. The archive itself is never
changed by a check. The record names the archive (identifier, header hash, trailer hash),
so it does not carry over to a different or changed archive, and for an encrypted archive
it is authenticated with the archive's key. Without encryption it protects against damage
and mistakes, not against someone who can write to the folder. Keep the record with the
archive when copying it; without it, run **Check every chunk** again (this also applies
to archives made by earlier versions).

**Where the record cannot be saved, nothing is checked and nothing is restored to a disk**
(read-only media or files, a full destination, a write-protected disk in the recovery
environment). There is no result kept in memory instead. Copy the archive to a folder that
can be written and check it there; in the recovery environment, allowing writing to the
disk that holds the archive also works. Opening, browsing, extracting and salvage do not
need the record.

**A backup that does not open.** If a finished archive cannot be opened, or not whole (a
part or the trailer missing or unreadable, a header that does not decode or authenticate, a
manifest or index that cannot be read for a restore), `NAME.dsb.verify.failed` is written
beside the record and the archive is not restorable until **Check every chunk** passes
again, even if it opens normally the next time. Only the start of such a check removes the
file, so one already running cannot cover it. Keep it with the record when copying. Two
things are not recorded: a failed unlock, which cannot be told from a mistyped password,
and a failure on a folder that cannot be written, which the message then says; nothing is
restored from there while it stays unwritable, but check every chunk before restoring once
it can be written.

**One program at a time.** The app and `dsb` can be pointed at the same archive. A check, a
restore test and the read before writing hold `NAME.dsb.verify.lock` from before they look
at anything until their result is written; a second one is refused ("Another program is
checking or restoring this backup"), so no result is written over one its writer did not
see. Windows removes that file when it is closed, however the program ends. This relies on
Windows share modes: a network server that does not keep them has not been tested and should
not be trusted to keep two computers apart.

### What earlier versions do

Versions before these rules do not know the record. Nothing written now can stop them
where they rely on the archive alone:

* They restore any archive that has a valid trailer, **including one that failed a later
  check or restore test here**, and one that was never checked. Do not restore such an
  archive with an earlier version.
* They refuse an archive that did not pass when it was made: it has no trailer.
* They cannot continue a backup this version started or has begun to continue (its files
  end in `.unverified`). Their list of interrupted backups shows it as "partial archive
  missing", and deleting it there forgets the job but leaves the files.
* They can still continue a `.partial` backup that they left and this version has not
  touched, and doing so can leave a trailer on an archive that never passed. Continue such
  a backup with this version, or delete it.
* A backup an earlier version left as `.partial` is continued here as usual; its parts are
  renamed to `.unverified` before anything else is done.

File archives are extracted, not restored to a disk, and extraction checks every chunk it
reads.

## Salvage

**Salvage…** (Archives tab, the Restore page of the recovery environment, or
`dsb salvage`) is for archives that cannot be restored: incomplete, failed, damaged or
with parts missing. It never writes to a disk. It writes into a new
`SALVAGED-UNVERIFIED …` folder: for a disk or partition archive a sparse `disk.img` with
what was read at its place (the rest is zero), for a file archive the files, with
`.INCOMPLETE` added to the name of a file with missing data, and `SALVAGE-REPORT.txt`
saying what was read, what was damaged and, when the index can be read, how much is
missing. Two names that Windows takes as one (they differ only in case) are written as two
files, the second with a number, and the report says so. Where the drive holding the archive
will not give back a sector, salvage goes on past it: what touches that sector is lost and
the report says that not everything could be read. Each chunk written was opened and
matched its own content hash; the set as a whole is unverified. `disk.img` is as large as the source disk but takes only the space of
what was recovered where the destination supports sparse files (NTFS); elsewhere it can
need room up to the disk's size. If that room is not there, the image stays shorter and the report says so. An encrypted archive needs its password or recovery key, and its
header and at least one key slot must be intact.

## Tests

### Unit and in-memory tests (`cargo test --release --lib`)

`backup/tests.rs`, all on in-memory disks with real NTFS/FAT32/exFAT made by the app's
formatter:

| Test | What it proves |
|---|---|
| `full_gpt_disk_backup_and_restore_to_a_larger_disk` | GPT disk → archive → larger disk; backup GPT moved; every file system valid |
| `mbr_disk_sector_by_sector_with_encryption_and_split_parts` | MBR, every sector, encrypted, 16 MiB parts, random data |
| `selected_partitions_into_other_partitions` | partitions to other offsets; boot sectors updated; valid |
| `smaller_destination_and_different_sector_sizes` | smaller disk when partitions fit; refusal when not; refusal of a sector-size change; 4K-sector disks |
| `interrupted_restore_resumes_only_onto_an_unchanged_destination` | resume after a stop; refusal if the destination changed |
| `interrupted_backup_resumes_after_checking_the_source` | reader failure mid-backup; resume; refusal when the source changed |
| `damage_and_tampering_are_detected` | flipped bits in header, records, chunks, trailer; swapped/reordered records; wrong password |
| `missing_and_misplaced_parts` | missing part named by number; parts from another archive refused |
| `malformed_archives_never_crash` | truncation, bit flips, random bytes, oversized lengths |
| `large_index_and_random_access` | 200,000-chunk index |
| `file_archives_back_up_and_extract_safely` | file archive; extraction cannot escape the folder (`..`, absolute, device names) |
| `layout_only_restore_rebuilds_the_table` | layout-only restore |
| `sealed_records_are_bound_to_their_place` | a sealed record will not open under another sequence number, kind, archive or key |

Plus format, crypto (recovery-key typos, strength), codec, capture and capability unit
tests, and `tests/backupPlan.test.ts` (12 tests of the wizard's request building and step
checks, including that saved configurations hold no secrets).

### Security tests

Tampering and damage (above); wrong password; records swapped, relabelled or moved
between archives (`sealed_records_are_bound_to_their_place`); oversized lengths in every structure (fuzz test); path
traversal in file names on extraction and copy-out; restore target checks (identity
changed, system disk, archive's own disk, read-only); secrets absent from journals
(`BackupRequest` skips them when serialized).

### Real backups and restores on a disposable virtual disk

Run as administrator, only against a VHD (the tests refuse any disk whose model is not
"Virtual Disk"). The test disk was a 4 GB VHDX with NTFS (Z:), exFAT (Y:), FAT32 (X:)
and exFAT (W:) volumes. Logs: `testing/backup-real-run4.log`,
`testing/backup-real-4kn.log`, `testing/backup-benchmark.log`.

| Test | Result |
|---|---|
| Live backup of the whole disk: VSS for NTFS, locks for the rest, encrypted with a recovery key, read-back verification, restore test | passed: 877,568,000 bytes read, 469 MB stored, 293 chunks; 12.3 s in total (capture 1.5 s; the rest is the snapshot, read-back and restore test) |
| Validate every chunk with the recovery key | passed in 1.34 s: 296 records, 293 chunks authenticated and hash-matched |
| Restore through the restore path into a new VHDX, letters assigned | passed in 2.6 s; table and all four file systems valid; volumes mounted with their labels and files |
| Browse-mount of the NTFS partition | passed in 1.7 s; root listed |
| Files backup through VSS, restore test | passed: 15 files |
| 4K-sector VHDX: every sector, LZ4, split in two parts | passed: 1.2 s, 257 chunks verified |
| 4K: partitions restored to new offsets, cancelled mid-way, resumed | passed: 39 chunks read back and matched, then completed and verified |

### Recovery environment

`recovery/Build-DewakoSuiteMedia.ps1` builds the WinPE ISO or USB stick with the storage
app, `dsb.exe` (static C runtime), a launcher and the diagnostic tools ([WINPE.md](WINPE.md)).
It boots in Hyper-V VMs (UEFI with Secure Boot, and BIOS); there `dsb` backed up,
verified and restored virtual disks, and 201 of 201 restored files matched their original
hashes. Not tested on physical hardware: see [the test report](winpe/TEST-REPORT.md).

## Benchmarks

Measured on the development PC (Intel Core i7-10750H, 6 cores / 12 threads, 32 GB),
from `testing/backup-benchmark.log`. Reads came from the 4 GB test VHD (which the host
caches, so its read figure is not a disk speed); the area read was empty, so compression
was measured on the benchmark's mixed sample (half text-like, half random).

| Measurement | MB/s | Size reduction |
|---|---|---|
| Read from the test VHD (cached) | 4,862 | |
| LZ4, one thread / 12 threads | 967 / 4,213 | 1.44× |
| Zstandard 1, one / 12 | 483 / 1,964 | 1.77× |
| Zstandard 3, one / 12 | 644 / 2,509 | 1.80× |
| Zstandard 9, one / 12 | 98 / 377 | 1.81× |
| Zstandard 19, one / 12 (16 MiB) | 3 / 6 | 1.85× |
| XChaCha20-Poly1305, one thread | 699 | |
| BLAKE3, one thread | 2,879 | |
| Write to W: on the test VHD, flushed | 948 | |
| Argon2id unlock | 520 ms | |

Real backup throughput (above): 877 MB captured in 1.5 s from the VHD. Speeds on
physical disks depend on the disk; run the benchmark in the wizard on your own disk.

## Known limitations

- VSS snapshots are crash-consistent only; no application writers.
- No scheduled backups (by design), no incremental or differential backups.
- No shrinking on restore; resizing only by extending NTFS afterwards.
- BitLocker, ReFS, ext4, LDM and Storage Spaces: raw sectors only, not validated.
- The running Windows disk cannot be restored from Windows; that needs the recovery
  environment, which is untested (above).
- A whole-disk restore needs the source's logical sector size.
- Restored systems are not boot-tested.

## Build and test

```powershell
cd app
npm install
npx tsc --noEmit
node --test --experimental-strip-types tests/
cd src-tauri
cargo test --release --lib
cd ..
npm run tauri build -- --no-bundle
```

Real tests (administrator, a disposable VHD attached as disk N):

```powershell
$env:DEWAKO_BACKUP_DISK = "N"; cargo test --release --lib real_ -- --ignored --nocapture --test-threads=1
```

The benchmark test also needs `DEWAKO_BENCH_FOLDER` set to a folder on that VHD.
Recovery `dsb.exe` (built by the separate WinPE package, `winpe/`, with the other WinPE programs):

```powershell
cd winpe; $env:RUSTFLAGS = "-C target-feature=+crt-static"; cargo build --release
```
