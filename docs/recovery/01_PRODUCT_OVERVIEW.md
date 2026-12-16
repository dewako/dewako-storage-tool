# Dewako Recovery Engine – product overview

## Goal

One tested Rust recovery core used by two programs: the Windows app and the WinPE recovery environment. It should find deleted and lost files, rebuild what the evidence allows, say how sure it is and why, and never write to the drive being recovered.

## What exists today (2026-12-16)

| You can | Status |
|---|---|
| List deleted files with names and folders on NTFS, FAT32, exFAT and copy them elsewhere | IMPLEMENTED, with [known defects](00_EXISTING_IMPLEMENTATION_AUDIT.md#defects-reproduced-on-synthetic-images) |
| Run PhotoRec (by file type) or TestDisk from the Windows app, if you supply them | IMPLEMENTED (external programs) |
| Make a raw image of a drive | IMPLEMENTED (basic) |
| Everything else in this document set | PLANNED |

## Planned recovery levels

See [06_RECOVERY_MODES.md](06_RECOVERY_MODES.md). **Basic** uses the file system's own records. **Medium** also searches the whole drive for lost partitions, records and file signatures. **Advanced** adds history journals, fragment reconstruction, multi-pass imaging and supported RAID layouts.

## What Dewako will not claim

* Data erased by TRIM on an SSD, or overwritten on any drive, cannot be brought back.
* A file found by its signature alone has no original name or folder.
* Not every fragmented file can be rebuilt. Ambiguous results are kept as alternatives, not guessed.
* Journals hold recent changes only, not a full history.
* A recognised header does not mean a file is recoverable.
* AI, if ever used, may explain or rank; deterministic checks decide.

## Status words used in these documents

| Label | Meaning |
|---|---|
| PLANNED | designed or listed only; no code |
| IN DEVELOPMENT | code exists but is incomplete |
| IMPLEMENTED | usable code exists; testing absent or partial |
| TESTED | automated tests on synthetic data pass |
| VERIFIED | recovered bytes compared with known originals on a volume written by a real file-system driver |
| BLOCKED | cannot proceed until something external changes |
| UNSUPPORTED | deliberately not done |

## Status words the program will show for a file (PLANNED)

Metadata recovered · Carved · Partially recovered · Structurally validated · Content verified · Damaged · Unknown · Not recoverable. Free clusters alone never earn a green mark.
