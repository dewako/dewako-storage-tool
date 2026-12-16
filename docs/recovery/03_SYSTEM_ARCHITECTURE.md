# System architecture

## Today (IMPLEMENTED)

```mermaid
flowchart TD
  UI1["React screens: Recovery.tsx, Undelete.tsx"] -->|Tauri commands| APP
  UI2["WinPE window: winpe/recovery_files.rs"] -->|app_lib::ops| APP
  subgraph APP["crate app (app/src-tauri)"]
    U["undelete.rs + undelete/fat.rs"]
    R["recovery.rs"]
    I["imaging.rs"]
    S["storage/, backup/, disks.rs, environment.rs"]
  end
  U --> V["\\.\E: (mounted volume, read)"]
  R --> P["PhotoRec / TestDisk processes"]
  I --> D["\\.\PhysicalDriveN (read)"]
```

Recovery logic sits inside the Tauri crate, next to the code that formats and resizes disks, and reads volumes through ordinary file handles.

## Proposed (PLANNED – needs the owner's approval)

```mermaid
flowchart TD
  W["Windows app (React)"] --> A["app: thin Tauri commands"]
  P["WinPE window (Win32)"] --> B["winpe: thin glue"]
  A --> RW["recovery-windows: open devices read-only, list disks, destination checks"]
  B --> RW
  RW --> C["recovery-core: no Tauri, no Win32"]
  A --> C
  B --> C
```

```
recovery-core/            new top-level crate
  src/source/             ReadSource trait: length, sector size, read_at. No write method.
  src/partition/          MBR/GPT (moved from storage/table.rs)
  src/fs/{ntfs,fat,exfat} one parser per file system (merging the three NTFS ones)
  src/model/              RecoveryEntry, evidence, statuses
  src/job/                progress, cancel, pause, checkpoints, log events
  src/recover/            destination writer: safe names, no overwrite, hashes
  src/{carve,formats,validate,acquire,report,raid}/   added only when each phase starts
recovery-windows/         device adapter for Windows and WinPE
```

### Why each part exists

| Part | Reason |
|---|---|
| `ReadSource` without write | the source cannot be written by construction, not by discipline |
| core without OS calls | every parser runs on byte images in tests and fuzzers, on any machine |
| one adapter crate | Windows and WinPE use the same Win32 device calls; `environment::is_winpe` already covers the differences. A separate `recovery-winpe` crate would be nearly empty, so it is a module until it has content (driver detection, missing-driver warnings) |
| model | both UIs and the report show the same facts, and nothing is invented per screen |
| job | long scans need progress, cancel and resume in one place |

### Differences from the requested layout

`device`, `acquisition`, `filesystem`, `metadata`, `directory`, `fragmentation`, `reconstruction`, `reporting` are all covered, but folders are created only when they get code. The existing `storage/`, `backup/` and screens stay where they are; they use the moved parsers through re-exports, so no feature is removed.

### Rules

* Algorithms only in Rust. UIs never decide whether data is good.
* Untrusted numbers from disk: checked arithmetic, limits tied to the device size, bounded allocations. No panics (release builds use `panic = "abort"`, so a panic closes the app).
* Never load a whole disk or a whole large file into memory; 1–4 MiB buffers, a bounded number in flight.
* Indexes of results are compact and can spill to the data folder, never to `X:` in WinPE.
* Every skipped or unreadable range is recorded and shown.

### Alternatives considered

1. **Keep recovery inside `app`.** Less work now; keeps Tauri in the WinPE build and keeps parsers next to disk-writing code. Not recommended.
2. **Rewrite everything into one new engine.** Discards tested partition and backup code. Not recommended.
3. **Proposed:** new core, move parsers gradually, keep old commands until the new path passes the old tests and new ones.

## Safety boundaries

| Boundary | Today | Planned |
|---|---|---|
| Source opened read-only | yes (undelete, imaging) | enforced by type |
| Destination on another physical disk | `recovery::destination` | plus mount points, network shares, free space |
| Log of what happened | none for recovery | every job, with source and destination identity |
| TestDisk can write | warning dialog | stays outside the core |
