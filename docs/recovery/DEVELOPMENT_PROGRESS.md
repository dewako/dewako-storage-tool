# Development progress – Dewako Recovery Engine

## 2026-12-16 – Phase 0: audit and documentation foundation

**Inspected:** repository layout, both Cargo manifests, CI workflow, `undelete.rs`, `undelete/fat.rs`, `recovery.rs`, `imaging.rs`, `lib.rs`, `storage/device.rs`, `storage/mod.rs`, the file-system and table readers (main functions), the NTFS parsers in `volresize.rs` and `backup/ntfsfit.rs` (parsing parts), `Recovery.tsx`, `Undelete.tsx`, `winpe/src/recovery_files.rs`, the WinPE test report. Other modules (partition, clone, backup engine, planner) were outlined only; they are not recovery code.

**Implemented:** nothing. No program code changed.

**Files changed:** new `docs/recovery/00`–`06`, `32`, `37`, `40` and this file.

**Algorithms implemented (already present):** NTFS undelete, FAT32/exFAT undelete, raw imaging. **Pending:** everything else in the [roadmap](37_DEVELOPMENT_ROADMAP.md).

**Tests run** (Windows 11, debug build, same commands as CI plus the `winpe` crate):

| Suite | Result |
|---|---|
| Node (`app/tests`) | 32 passed, 0 failed |
| `app` crate | 203 passed (202 + the timing test run alone), 0 failed, 33 ignored (need real or virtual disks, administrator rights or PhotoRec) |
| `winpe` crate | 19 passed (9 launcher, 10 recovery window), 0 failed, 1 ignored |
| Audit probes (scratch crate, synthetic images) | 8 of 8 reproduced a defect (R1–R8) |

Not run: the ignored tests, the ISO build, any VM boot, PhotoRec/TestDisk (no copy on this PC), anything on a physical disk. The front end was not rebuilt (`dist/` already existed) or opened.

**Bugs found:** R1–R8 and the list of problems found by reading, in the [audit](00_EXISTING_IMPLEMENTATION_AUDIT.md).

**Limitations of this audit:** defects reproduced on hand-built images, not on volumes written by Windows; how often R5 and R7 occur on real cards is unmeasured; format references were not re-checked against the specifications; crate licences not audited; no performance measurements.

**Blockers:** the owner's approval of the architecture and order of work.

**Decisions for the owner:**

1. New `recovery-core` crate with parsers moved into it gradually ([architecture](03_SYSTEM_ARCHITECTURE.md)). Recommended.
2. One `recovery-windows` adapter for Windows and WinPE, instead of a separate `recovery-winpe` crate. Recommended.
3. Fix R1–R8 in the current code before building the new core. Recommended.
4. Whether TestDisk/PhotoRec stay as optional external tools (recommended), and whether they should ever go on the WinPE media (GPL obligations).

**Next steps (after approval):** Phase 1 of the roadmap.

## 2026-12-16 – Phase 1: undelete defects fixed

The owner approved Phase 1.

**Implemented:** R1–R8 fixed; "unverified", "unknown" and "damaged" conditions; warnings for anything unread or incomplete; flush after each recovered file; PhotoRec only on request; `winpe` tests in CI; `testing/undelete-check.ps1`.

**Files changed:** `app/src-tauri/src/undelete.rs`, `undelete/fat.rs`, `lib.rs`, `app/src/Undelete.tsx`, `winpe/src/recovery_files.rs`, `.github/workflows/test.yml`, `testing/undelete-check.ps1`, these documents, `docs/winpe/TEST-REPORT.md`.

**Algorithms changed:** extension-record joining, run-list gap handling, condition analysis, FAT long-name matching, exFAT chain following and deleted-folder reading.

**Existing tests changed:** the NTFS test volume now states its size and the FAT32 long-name entry carries its checksum, as real volumes do; one expectation changed from "good" to "unverified" (a two-cluster FAT32 file).

**Tests run:** `app` crate 213 passed, 34 ignored (before the flush change; the 19 undelete tests were rerun after it), plus the timing test; `winpe` 19 passed, 1 ignored; Node 32 passed; the eight audit probes no longer show the defects; front end type-checks and builds.

| Volume written by Windows (virtual disk) | Deleted | Right, "good" | Right, "unverified" | Wrong, flagged | Wrong, "good" | Not listed |
|---|---|---|---|---|---|---|
| NTFS (large file in 4 pieces) | 45 | 45 | 0 | 0 | 0 | 0 |
| FAT32 (large file in 65 pieces) | 45 | 40 | 2 | 1 | 0 | 2 (warned) |
| exFAT (large file in 65 pieces) | 45 | 45 | 0 | 0 | 0 | 0 |

WinPE: see the [test report](../winpe/TEST-REPORT.md).

**Not done:** the desktop screen was not clicked through (built and type-checked only); no physical disk; no BIOS boot; PhotoRec not available on this PC.

**Next step:** Phase 2 (`recovery-core`).
