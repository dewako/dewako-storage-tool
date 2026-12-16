# Module responsibilities

## Current modules

| Module | Responsible for | Not responsible for | Status |
|---|---|---|---|
| `app/src-tauri/src/undelete.rs` | NTFS deleted-file list and copy; safe names; command entry points | carving, images, logging | IMPLEMENTED |
| `app/src-tauri/src/undelete/fat.rs` | FAT32/exFAT directory walk and contiguous reconstruction | fragmented files | IMPLEMENTED |
| `app/src-tauri/src/recovery.rs` | starting PhotoRec/TestDisk, tool hash check, destination check, scan status | any recovery algorithm | IMPLEMENTED |
| `app/src-tauri/src/imaging.rs` | raw image, sector read, surface map | resume, verification | IMPLEMENTED |
| `winpe/src/recovery_files.rs` | WinPE page: lists, filter, progress, confirmation | recovery logic | IMPLEMENTED |
| `app/src/Recovery.tsx`, `Undelete.tsx` | desktop screens | recovery logic | IMPLEMENTED |

## Planned modules

| Module | Responsible for | Interface (sketch) | Phase |
|---|---|---|---|
| `source` | reading devices, partitions, image files | `trait ReadSource { len, sector, read_at }` | 2 |
| `partition` | tables, lost-partition candidates | `scan(source) -> Vec<Volume>` | 2, 4 |
| `fs::ntfs/fat/exfat` | parse one file system | `scan(volume, job) -> entries`, `read(entry, sink)` | 3 |
| `model` | `RecoveryEntry` and evidence | plain data, `serde` | 2 |
| `job` | progress, cancel, checkpoints, log | `Job { progress(), cancelled(), event() }` | 2 |
| `recover` | writing results | `Destination::create(entry)` | 2 |
| `carve`, `formats`, `validate` | signatures and per-format structure | `trait Format { probe, measure, validate }` | 4–5 |
| `acquire` | multi-pass imaging with a map | `image(source, sink, map)` | 2 (minimal), 6 |
| `report` | export what was done and found | `write(job) -> HTML/JSON` | 3 |
| `raid` | detect and present arrays, user confirms | `ReadSource` over members | 6 |

## RecoveryEntry (PLANNED)

Optional values stay absent; nothing is filled in by guesswork.

| Field | Meaning |
|---|---|
| `id` | stable within one scan |
| `parent_id` | folder entry, if known |
| `name` | original name; absent for carved files (a generated name is shown separately) |
| `original_path` | only when proven by records |
| `size` | size the evidence says, in bytes |
| `extension` | from the name |
| `detected_format` | from content, may disagree with `extension` |
| `category` | image, video, audio, document, archive, program, database, virtual disk, other |
| `source_method` | NTFS record, FAT entry, carving, journal, external tool |
| `filesystem` | NTFS, FAT32, exFAT, none |
| `source_offset` | where the record or first byte was found |
| `allocation_status` | free, partly reused, reused, resident, unknown |
| `content_status` | the display words in the overview |
| `fragmentation_status` | contiguous, runs known, assumed contiguous, reconstructed, unknown |
| `confidence` | level plus a list of evidence lines ("sequence matches", "bitmap unreadable") |
| `validation` | which checks ran and their results |

## Format handler contract (PLANNED)

Each handler states: versions supported, how the length is determined (never an assumed footer), what "validated" checks, known limits, and its tests. A format without a handler is UNSUPPORTED natively.
