# A live backup and the snapshot's own storage

## The problem

A live backup of an NTFS volume reads a Windows shadow copy (VSS snapshot). Windows keeps the
snapshot's copy-on-write storage in files inside the same volume (`System Volume Information`,
named `{snapshot id}{3808876b-c176-4e48-b7ae-04046e6cc752}`, and one file named with only that
GUID). Read through the snapshot, those files are **not a stable picture**: Windows writes to
them while the snapshot exists. A byte-for-byte read-back therefore found a difference between
what was archived and what the snapshot showed later, intermittently ("Read-back found a
difference at byte N").

Evidence (virtual disks only; the saved test output is kept by the author with the review evidence, not in this repository):
`real_backup_and_restore` failed 4 of 7 runs before the change, on the current build and on
`490fbef` alike (20 alternating runs: 1 of 10 each); the failing piece always started where the
snapshot's storage file begins; the header GUID is written into the source volume by the
snapshot itself.

Windows 11 Pro (build 26300) cannot move the storage to another volume: `vssadmin add
shadowstorage` does not exist, `Win32_ShadowStorage.Create` returns 10 (provider refused),
`vssadmin resize` leaves it on the source, and `IVssDifferentialSoftwareSnapshotMgmt::AddDiffArea`
returns `E_NOTIMPL`. So an exclusion is needed.

## What a live backup of an NTFS volume now does

1. Reads the snapshot's file table (`undelete/shadow.rs`) and finds, **exactly**, every cluster
   of every file in `System Volume Information` whose name ends with that GUID.
2. Stores those clusters as **zeros** (a source that reads as zeros, `ZERO_SOURCE`), and lists
   each range in the manifest (`exclusions` on the partition: file, offset in the partition,
   length, reason), in the partition's consistency text, in the manifest's limitations and in the
   result of the backup (`verification.exclusions`, `verification.image`).
3. Reads everything else from the snapshot and compares it again at read-back, as read-back has
   always done: by the hash of each piece, so a changed byte anywhere in a piece fails it. The
   exclusion adds no skipped range. Read-back has two older limits that the exclusion does not
   change and that are **not** covered by "every byte": see "Limits of read-back" below.
4. **Fails closed.** If the exact extents cannot be proved the backup of that volume stops, with
   a message pointing to offline mode: the file table is not described by its first record, a
   record is unreadable or damaged, a storage file has a named data stream, an attribute list
   stored in clusters, compressed or encrypted data, a missing piece of its cluster list, a run
   outside the volume, or clusters that do not add up to its size.

## Boundaries

* Excluded: every cluster allocated to those files, merged into ranges. On a fresh volume that
  was 32 MiB (the default maximum of 10% of a 300 MB volume) plus 64 KiB; a volume that already
  has a restore point has one more file of the same size. The sizes depend on the volume.
* Not excluded: anything else, including the volume's other files in `System Volume Information`
  and every unused cluster that is not captured anyway.
* Checked: on 8 fresh runs, every cluster that a backup captures and that changed while the
  snapshot existed lay inside the exclusions (43 to 117 clusters changed per run; the ones outside
  were in free space, which is not captured).

## Is the result a full disk image?

**No, and it is labelled so.** A live backup of an NTFS volume is a crash-consistent snapshot in
which the snapshot's own storage is not captured. It is exact everywhere else. The label is in
the manifest (`exclusions`, the partition's consistency text, `limitations`) and in the backup's
result. An exact, sector-for-sector image needs offline mode (recovery environment), where there
is no snapshot and nothing is excluded.

## Limits and recovery implications

* **Restore points are not preserved.** A volume's storage file is shared by all of its shadow
  copies, so zeroing it drops any restore points that existed on the source. The image restores
  the files and the file system, not the restore points.
* **Restored volumes** were tested on virtual disks on Windows 11 Pro: they mount, every file
  reads back identically, `chkdsk` finds no problem, and Windows made and deleted shadow copies
  of the restored volume twice with the volume still clean (3 runs, and 3 more with an existing
  restore point on the source). A **bootable restored system volume** was not tested.
* **Not tested:** extension records and attribute lists on a real volume (covered by unit tests
  only); a volume with millions of file records (the whole file table is read once per backup, so
  a large volume takes longer to start); restoring such an archive onto a smaller disk; BitLocker
  and ReFS volumes (not supported for live backup anyway).
* **Older programs** that read this archive ignore the `exclusions` field and see the zeros
  as ordinary data. The archive format identity (`DSB 1.0`) is unchanged.
* **The recovery environment** is unaffected: it has no snapshot service and always backs up
  offline.

## Compatibility

* **Archive format:** the format identity stays `DSB 1.0`. `exclusions` is an optional field of a
  partition in the manifest (written only when there are exclusions). Archives made before this
  change have none and restore as before. A program that does not know the field ignores it, and
  restores the zeros as if they were data.
* **Restore:** the data path is unchanged: the excluded stretches are ordinary zero data in the
  archive, so a restore writes zeros there. What changed is that it says so. The restore plan,
  which the desktop app, `dsb restore` and the recovery window all show before anything is
  written, carries one warning for each partition that holds zeroed ranges and is being restored
  (a whole disk, a smaller disk that shrinks NTFS, or chosen partitions; not a layout-only
  restore, which writes no partition data). `dsb info` lists each range under its partition.
* **Resumed backups:** the plan hash covers each piece's offset, length and partition, **not**
  whether the piece comes from the disk or is stored as zeros. A backup begun by an older build
  and continued by this one would therefore be refused only because the exclusion splits the
  pieces differently (or, with a new snapshot, because the storage files lie elsewhere): that is
  likely, not guaranteed by the hash. If it were not refused, the resume re-reads every piece
  already written from the new plan's source and compares it, and stops on any difference, so a
  piece written as data where the new plan says zeros fails instead of being mixed in.
* **Behaviour change:** a live backup of an NTFS volume whose file table cannot be read completely
  now stops (it used to produce an archive that might fail read-back). The message names offline
  mode.
* **Names in the manifest:** each exclusion records the storage file's name, which contains a
  snapshot ID. It is a random ID that no longer exists once the backup ends.

## Limits of read-back

Read-back compares the hash of each piece, read again from the same snapshot or lock, with the
hash the archive recorded. It is a check of the archive against the source as read twice. It is
**not** a proof that every byte was compared in every case:

* **A piece that overlaps an unreadable range is not failed when it differs.** Ranges the source
  could not be read in are stored as zeros and listed in the results. A piece that overlaps one
  is exempt from the comparison as a whole, so a difference elsewhere in that piece is not found.
* **A piece that cannot be read again counts as verified.** If the second read fails, the piece
  is not compared and not counted as a failure, whether or not it was readable at backup time.
  The result does not list such pieces. This is how read-back behaved before the exclusion; it is
  a weakness, and changing it is a separate decision (a read failure would then fail the backup).
* **A stretch stored as zeros on purpose is compared with zeros**, which is what the archive was
  built to hold, not with the source. Read-back says nothing about the source there; that is the
  exclusion's point and why each range is listed.
* The second read may be served by the system's cache rather than the device.

So "strict byte-for-byte outside the excluded ranges" holds for pieces that were readable both
times and do not overlap an unreadable range. `BACKUP.md` and `DSB-FORMAT.md` describe the same
limits.

**The result reports what was compared.** The behaviour above is unchanged, but the result no
longer hides it. `verification.readback_coverage` holds the counts, in chunks and bytes: matched
the source; stored as zeros on purpose (compared with zeros); could not be read again, and of those
how many overlap no range listed as unreadable (the backup could read them, the read-back could
not); differed over a listed unreadable range; and, in file backups only, differed with no range
that can be named (below). Those five add up to the chunks read. The text in
`verification.readback` says "every chunk's content matched the source" only when none of the last
three is above zero; otherwise it starts "NOT every chunk was compared" and gives the numbers.
`verification.level` is the level reached, not the one asked for (`verification.requested`): a
read-back that did not compare every chunk reads "chunks (read-back incomplete)".

**File backups: a known defect in what read-back tolerates.** A chunk of a disk is recorded by its
place on the disk, and so are unreadable ranges. A chunk of a file is recorded by the file's
*number*, so the range of one bad sector (file number plus place in the chunk) also matches chunks
of other files. Such a chunk that differs is not failed, although its file may have had no read
error: **a real difference in a healthy file can pass read-back.** It needs a file backup, the
"skip" choice for read errors, and at least one unreadable sector. The result no longer blames an
unreadable range for it: the chunk is counted as differing with no range that can be named, the
text says the difference may be real, and the level is incomplete. The tolerance itself is older
than this document and is **not changed** here; changing it changes what passes and fails.

## Remaining validation gaps

Physical drives, card readers and PCs (all runs were on virtual disks on one Windows 11 Pro
machine); a bootable restored system volume; extension records and attribute lists on a real
volume; very large file tables; restoring onto a smaller disk; offline (recovery environment)
runs of this code (it does not apply there, but the recovery ISO was not rebuilt); an independent
review.

## Tests

Unit: the exact finder (found, not taken for another file, case, missing piece, extension records,
named stream, damaged record, outside the volume, not NTFS); range arithmetic (cut and intersect
add up to the original); a zero source; read-back passes when only the zeroed stretch differs
from the source and fails on any changed byte elsewhere (four positions), and fails if the archive
holds anything but zeros for the stretch; the warning and the listing for a partition with
exclusions, and the restore plans of every kind (whole disk, smaller disk, chosen partitions,
layout only) naming the right partition and no other. Ignored (virtual disks only, from `app/src-tauri`):
`real_vss_exclusion_covers_everything_that_changes`, `real_vss_backup_restore_validation`, and
`real_backup_and_restore` run 30 times in a row.
