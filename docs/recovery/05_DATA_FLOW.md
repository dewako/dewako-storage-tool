# Data flow

## Today: undelete (IMPLEMENTED)

```mermaid
sequenceDiagram
  participant UI
  participant E as undelete.rs
  participant S as source volume (read)
  participant D as destination
  UI->>E: undelete_scan(disk, letter, folder)
  E->>S: boot sector, MFT or directories, bitmap
  E-->>UI: files [{id, folder, name, size, condition}] and warnings
  Note over E: run lists kept in memory (LAST)
  UI->>E: undelete_recover(ids, destination)
  E->>E: recovery::destination – other physical disk?
  E->>S: read runs, 1 MiB at a time
  E->>D: Dewako_undelete_<time>\original\folder\name
  E-->>UI: saved, failed, stopped
```

The desktop screen offers, as a separate button, a PhotoRec search for the types of the listed files.

## Today: imaging (IMPLEMENTED)

drive → 1 MiB buffer → `.img`; a failed chunk is re-read in 4 KiB blocks; failures become zeros plus a line "offset length" in `.img.log`.

## Planned: one pipeline for every mode

```mermaid
flowchart LR
  SRC["ReadSource: disk, volume or image"] --> PT["partitions and file systems"]
  PT --> META["metadata scanners"]
  PT --> CARVE["carver over chosen ranges"]
  META --> IDX["result index with evidence"]
  CARVE --> IDX
  IDX --> VAL["validators"]
  VAL --> UI["filter, preview, select"]
  UI --> OUT["destination writer + hashes"]
  OUT --> REP["report"]
```

Rules along the way:

* A read error marks a range as **unknown**. Entries that touch it say so; zeros are never presented as recovered content.
* Metadata and carving results for the same clusters are merged, keeping the name from metadata.
* Checkpoints (position, results so far, unreadable map) are written to the data folder on a disk that is not the source.

## File type filters

| Scan kind | What a type filter does (PLANNED) |
|---|---|
| Metadata | filters the list by extension and detected format; the scan reads the same records |
| Carving | only the chosen signatures are searched; unchosen formats are not found at all, so a second run is needed to get them |
