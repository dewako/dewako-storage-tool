# Phase 1 closure report

2026-12-16. Phase 2 has **not** been started. Sections 1 to 5 describe the state before the pull request; the last sections give the final results.

## 1. CI results for `765a7bd`

[Run 49755653494](https://github.com/dewako/dewako-storage-tool/actions/runs/49755653494), workflow "Tests", push to `main`: **success**, 08:40:33 to 08:46:58 UTC.

The workflow has one job, `test`. The WinPE tests are a step in it, not a separate job.

| Step | Result |
|---|---|
| `npm ci`, `npm run build` | success |
| Node tests | success |
| `app` crate tests | success |
| timing test, run alone | success |
| **`winpe` crate tests** | success (08:44:34 to 08:46:52) |

The test counts in the log need a signed-in GitHub session; the results above are the step conclusions from GitHub's public API.

This run does not cover the closure changes below. The workflow runs on pushes to `main` and on pull requests, so **no CI has run on the closure branch**.

## 2. Branch and push history

Yes: Phase 1 was committed and pushed **directly to `main`**: `fa2b955`, `5ed5dcc`, `7f5f7f5`, `765a7bd` (and the Phase 0 documents, `b4e25e6`).

A dedicated feature branch was not used. The approval this session received read "Approve Phase 1" and carried no branch requirement; the project's standing instruction was to push finished work. If a feature branch was required, that requirement did not reach this session. Either way, a branch would have been the safer choice for changes of this size.

History on `main` has not been rewritten. Closure changes are on `phase1-closure` and are **not merged**. Phase 2 work will use its own branch and will not reach `main` without approval.

## 3. Desktop Recovery screen click-through

A release build of the branch (plus a debugging port set by a build-time option, used to drive it), run as administrator. Source and destination were temporary virtual disks; no physical disk was scanned or written by a recovery action.

| # | Step | Result |
|---|---|---|
| 1 | Open Recovery for the virtual source disk | source named with its letters; Recover and PhotoRec disabled |
| 2 | FAT32 volume whose deleted folder had been overwritten | first attempt: **no warning** (defect, below). After the fix: "No deleted files are still recorded" plus the warning |
| 3 | NTFS volume, two deleted files | listed under their folder, selectable |
| 4 | Destination on the source disk | refused: "G: is on the drive being recovered" |
| 5 | "Choose folder…" (the real Windows dialog) | the chosen folder appears in the destination field |
| 6 | Recover | "Saved 2 of 2 files"; both identical to the originals by SHA-256 |
| 7 | Listing files, then the PhotoRec button | no PhotoRec start on listing; on pressing the button: "photorec_win.exe was not found" (it is not on this PC, so a PhotoRec scan was **not** exercised) |
| 8 | Recover onto a nearly full destination | "Saved 1 of 2 files", `photo.jpg: There is not enough space on the disk`; no partial file left |

Not covered: a PhotoRec run, the Stop button, a folder-limited scan, large lists, dark theme.

### Two defects found by this click-through (fixed on the branch)

In the FAT32 and exFAT walk, a folder's first cluster was marked as visited whether the folder was live or deleted:

* a deleted folder whose cluster a **live** folder had taken was skipped with no warning;
* in the other order, the deleted entry claimed the cluster and the **live folder was never searched**, so its deleted files were missing. This existed before Phase 1.

Test: `a_live_folder_that_took_a_deleted_folders_place_is_still_searched` (both orders).

On NTFS, when Windows reuses the file records of deleted files, nothing remains to say they existed, so "none recorded" carries no warning. That is a limit of the file system records, not fixed.

## 4. Changed files

### On `main` (`b4e25e6..765a7bd`)

| File | Change |
|---|---|
| `app/src-tauri/src/undelete.rs` | R1–R4: bitmap-aware conditions, sequence-checked extension records, gap-aware run lists, bounds against the volume, warnings; flush per file; ignored real-volume test |
| `app/src-tauri/src/undelete/fat.rs` | R5–R8: "unverified", long-name checksum, exFAT chains and deleted folders, folder warnings |
| `app/src-tauri/src/lib.rs` | WinPE interface returns files and warnings |
| `app/src/Undelete.tsx` | shows warnings, explains the conditions, PhotoRec is a button |
| `winpe/src/recovery_files.rs` | shows warnings |
| `.github/workflows/test.yml` | runs the `winpe` tests |
| `testing/undelete-check.ps1` | new: undelete check on Windows-written virtual volumes |
| `docs/recovery/` 00, 01, 02, 05, 06, 32, 37, 40, `DEVELOPMENT_PROGRESS.md`, `docs/winpe/TEST-REPORT.md` | updated for Phase 1 |

### On `phase1-closure` (not merged)

| File | Change |
|---|---|
| `app/src-tauri/src/undelete.rs` | copy-and-flush made testable; a flush failure says so; if the unfinished file cannot be removed, its path is reported; two tests |
| `app/src-tauri/src/undelete/fat.rs` | the two folder-walk defects above; one test |
| `winpe/src/recovery_files.rs` | summary no longer says "could not be read" for files that could not be written |
| `docs/recovery/PHASE_1_CLOSURE.md` | this report |

## 5. Durability of recovered files

Confirmed. `write_out` copies the file and then calls `File::sync_all` (Windows `FlushFileBuffers`). A file is counted as saved only if both succeed. On a failure the unfinished file is removed and the file is listed as failed with the reason; if removal also fails, the message gives the path of the incomplete file.

| Evidence | Covers |
|---|---|
| `a_write_the_destination_does_not_confirm_is_a_failure` (test double whose flush fails) | a flush failure is returned as an error that says so |
| `a_file_that_was_not_saved_whole_is_removed` | removal after a failed copy (the same path a flush failure takes) |
| Click-through step 8 | a real write failure shown to the user |
| WinPE VM, power cut after "saved" | before the fix a small file was zeros; after it, three of three identical |

Limits: the power-cut test used an NTFS destination on a virtual disk only. A real flush failure was not provoked. Folder entries are not flushed separately. FAT32 and exFAT destinations, and drives that ignore flush requests, are untested.

## Tests on the closure branch

`app` crate 216 passed, 34 ignored, plus the timing test; `winpe` 19 passed, 1 ignored; Node 32 passed. `testing/undelete-check.ps1` gave the same figures as before: NTFS 45/45, exFAT 45/45, FAT32 40 "good" and 2 "unverified" correct, 1 fragmented file wrong and flagged, 2 not listed (warned), **0 wrong marked "good"**.

The closure changes were then verified in a fresh WinPE ISO (below).

## Final verification: fresh ISO from `bf421da`, Secure Boot

Built by `recovery/Build-DewakoSuiteMedia.ps1` from a clean checkout of `bf421da` (no tracked changes; the build records "uncommitted changes" only because the untracked `Desktop Tools` programs were copied in). Output: `recovery\out\phase1-closure\`, not committed.

ISO SHA-256 `16bbad8c1796b64c6fa506ae235506d86e4e9fd0161e64aa46acef6773ffe845` (567,615,488 bytes).

Hyper-V generation 2, Secure Boot on (Microsoft Windows template; the launcher reports "Secure Boot: on"), 4 GB, no network. Virtual disks only: five source volumes and an empty NTFS destination. FAT32 scenarios were set up with Windows itself and their directory entries checked on the raw disk before booting.

| Volume | Situation | Result in WinPE |
|---|---|---|
| FAT32 "FATLIVE" | a live folder reuses the deleted folder's cluster; the deleted entry comes first | the live folder's deleted file listed, recovered, identical; overwritten-folder warning shown (hidden before the fix) |
| FAT32 "FATEMPTY" | a file grew over the deleted folder's cluster | "No deleted files are still recorded" with the warning |
| FAT32 "FATOK" | deleted folder, three files | listed under their folders (1 "good", 2 "unverified"); 3 of 3 identical |
| NTFS | deleted folder, three files | listed; the "good" one identical; the "overwritten" and "partly overwritten" ones differ |
| exFAT | deleted folder, three files | 3 of 3 "good" and identical |

No file marked "good" differed from its original.

## Pull request and CI

[Pull request #1](https://github.com/dewako/dewako-storage-tool/pull/1), `phase1-closure` into `main`. Open, **not merged**.

[CI run 49767738716](https://github.com/dewako/dewako-storage-tool/actions/runs/49767738716) (`pull_request`, head `7fce033`): **success**, 09:47:47 to 09:53:32 UTC. All steps of the `test` job passed: front-end build, Node tests, `app` crate tests, the timing test and the `winpe` crate tests.

`7fce033` is `bf421da` plus a change to this report only, so the code tested by CI, by the local runs and in the VM is the same. Commits after `7fce033` also change only this report.

## Limitations

* WinPE shows the "incomplete" warning in a dialog titled "That did not work" with a red cross, although the search succeeded. Cosmetic; not changed, so that the verified build matches `bf421da`.
* After a fully successful recovery WinPE still says "0 could not be recovered (the lines below say why)".
* The overwritten NTFS files were not re-examined on the raw disk in this run. The same pattern in an earlier run was checked there: the file records pointed to the right place and some clusters had been overwritten.
* FAT32 cannot rebuild fragmented files, and a deleted FAT32 folder over one cluster may list only part of its files (warned).
* On NTFS, once Windows reuses the records of deleted files, nothing remains to say they existed.
* Not tested: physical disks, BIOS boot, a real PC, a PhotoRec run, FAT32 or exFAT destinations under power loss.

## Decisions for the owner

1. Approve merging pull request #1.
2. Accept Phase 1 and authorize Phase 2 on a new feature branch.
