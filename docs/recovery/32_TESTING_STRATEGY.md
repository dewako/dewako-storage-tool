# Testing strategy

Compiling proves nothing about recovery. A feature counts when recovered bytes are compared with known originals.

## Today

Unit tests on hand-built images (undelete), mocked inputs (PhotoRec wrapper) and a faulty-reader double (imaging); manual WinPE VM checks. CI runs the `app` and `winpe` tests. [`testing/undelete-check.ps1`](../../testing/undelete-check.ps1) compares undelete results with known hashes on NTFS, FAT32 and exFAT volumes written by Windows on a temporary virtual disk (administrator, run by hand). Hand-built images share the code author's assumptions, which is how defects R5, R7 and R8 first passed.

## Test layers (PLANNED)

| Layer | Content | Runs |
|---|---|---|
| Unit | each parser function, including hostile values | every push |
| Fixtures from real drivers | VHDX formatted and filled by Windows, files deleted, exported as small compressed images with a manifest of SHA-256 hashes | every push (images), regenerate by script |
| Integration | full scan and recover against fixtures | every push |
| Property | random run lists, names, entry sets round-trip | every push |
| Fuzz | boot sectors, MFT records, directory data, format handlers | scheduled |
| Regression | one test per fixed defect (R1–R8 first) | every push |
| Performance | throughput and peak memory on stated hardware | per release |
| Windows / WinPE | in Hyper-V with virtual disks only | per release |

Fixture creation uses `backup/vhd.rs` or `diskpart` on virtual disks and needs administrator rights. **No physical disk is used for destructive tests.**

## Scenarios

Deleted files and folders; MFT record reuse; fragmentation on each file system; lost partition; damaged boot sector, MFT, FAT, bitmap; carving; fragmented JPEG and MP4; damaged ZIP; SQLite with WAL and freelist; unreadable sectors; interrupted and resumed scan; false-positive signatures; duplicates; corrupted output; destination full, removed, or on the source disk.

## Measures

| Measure | Definition |
|---|---|
| Correct | output hash equals the original |
| Partial | output is a proven prefix or validated part |
| Wrong | output differs but was presented as recovered — the number to drive to zero |
| False positive | a result with no corresponding original |
| Name / folder rate | share of files with the right name / path |
| Speed, peak memory | per scan kind, with hardware stated |

Existing tests are never weakened to make a change pass.
