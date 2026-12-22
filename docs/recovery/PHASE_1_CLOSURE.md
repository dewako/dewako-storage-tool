# Phase 1 closure report

> **Current status (2026-12-16): Phase 1 is merged but not yet closed.** [Pull request #1](https://github.com/dewako/dewako-storage-tool/pull/1) is **merged** into `main` as `5b0c076843fd078ef7b264a7dabe162297af3b79`; the post-merge CI [run 49801523616](https://github.com/dewako/dewako-storage-tool/actions/runs/49801523616) passed. The post-merge review found further defects. Their corrections are on branch `phase1-post-merge-fixes` (see [Post-merge corrections](#post-merge-corrections)) and await the owner's review and merge.
>
> **Phase 2 has not started and is not authorized. No physical-disk testing has been performed.**
>
> Everything between here and "Post-merge corrections" is the **historical record**, written in order as the work went on. Statements there that the pull request is open or unmerged, that the branch is not merged, or that Phase 1 is closed are out of date.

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

## Pull request and CI (historical)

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

## Review findings and second verification (supersedes the results above where they differ)

The review bot on the pull request raised three points; two WinPE wording flaws were already listed above.

| Point | What was done |
|---|---|
| A subfolder inside a deleted folder is skipped when its cluster is in use | The suggested change was **not** applied: searching such a folder would claim a cluster that a live folder uses and hide it again. |
| (related) a moved or renamed folder could read as "no longer recorded" | The warning now says that a moved or renamed folder is searched under its new place. |
| With an unreadable exFAT bitmap a live folder could be hidden by a deleted entry | All live folders are now searched before any deleted one. Test: `without_the_exfat_bitmap_a_live_folder_is_still_not_hidden_by_a_deleted_one`. |
| Reasons for more than 200 failures are not all listed | The message now says it lists the first 200, and mentions no failures when there are none. Test: `the_summary_only_promises_the_reasons_it_shows`. |
| Incomplete list shown as "That did not work" | Now shown as "Please note". |

Code commit `2e5bcb4`:

* Local: `app` 217 passed, 34 ignored, plus the timing test; `winpe` 20 passed, 1 ignored; Node 32 passed.
* `testing/undelete-check.ps1`: NTFS 45/45, exFAT 45/45, FAT32 40 "good" and 2 "unverified" correct, 1 fragmented wrong and flagged, 2 not listed (warned), **0 wrong marked "good"**.
* New ISO SHA-256 `0535e2852a5678114b5418cf809aa6e8000f1ad3bf09589256db649f9f7b26a5`, Secure Boot VM, same five virtual volumes: same files listed and recovered as above (8 of 10 identical; the 2 NTFS files that differ are labelled overwritten). The warning appears as "Please note"; a successful recovery no longer mentions failures.
* [CI run 49774736600](https://github.com/dewako/dewako-storage-tool/actions/runs/49774736600) on `2e5bcb4`: **success**.

Not exercised on screen: more than 200 failures, a moved folder, an unreadable exFAT bitmap (the last and the message rules are unit-tested; the moved-folder wording is not tested).

Remaining limitations are those listed above, except the two WinPE wording flaws. The review comments on the pull request have not been answered or resolved.

## Final review of the three comments

The whole diff against `main` was read at `d46cd30`: recovery fixes, their tests, WinPE messages and this report. No dependency, workflow or unrelated change, and no test removed.

### 1. Subfolder inside a deleted folder: suggestion rejected

The comment proposes checking for reused space only on entries that are themselves marked deleted. Windows removes a folder's contents first and may never write the "deleted" mark into a folder that is going away, so an entry inside a deleted folder can look live while its cluster now belongs to a live file. No live folder can really be inside a deleted one.

**Regression risk if applied:** that cluster is read as a folder and whatever its bytes look like is listed. `a_live_looking_entry_in_a_deleted_folder_is_not_read_from_reused_space` shows it: with the suggestion applied it lists `ghost.jpg`, which exists only as data inside another file.

**Correction:** an earlier note here said the suggestion would hide a live folder again. That was true before live folders were searched first (`2e5bcb4`) and is not true now; the risk is the false listing above.

**Accepted cost:** such an entry is counted in the "place used for something else" warning.

### 2. exFAT without a readable bitmap: fixed

All live folders are searched before any deleted one. `without_the_exfat_bitmap_a_live_folder_is_still_not_hidden_by_a_deleted_one` fails against the earlier walk (the file is listed under `Old` instead of `New`) and passes now. A cluster reused by a live **file** still cannot be recognised without the bitmap; the bitmap warning is shown and conditions read "unknown".

### 3. More than 200 failures: message fixed, and the log box too

The message says it lists the first 200 (`the_summary_only_promises_the_reasons_it_shows`). Review found that this could still be false: the WinPE log box stopped taking text at 30,000 characters without saying so (measured on a control with the same style: 59,600 appended, 30,000 kept). Its limit is now 4 MB.

### Noted, not changed

Deleted folder entries are now queued with their path before their start cluster is checked. A deliberately damaged volume with very many such entries, deeply nested, would use much more memory than before. Ordinary volumes have few deleted folders.

## Closure status (historical)

| Item | Result |
|---|---|
| Merge commit | `5b0c076` (parents `765a7bd` and `b983524`); its files are identical to `b983524` |
| CI on `b983524` (pull request) | success, run 49794646205 |
| CI on `5b0c076` (`main`) | success, run 49801523616 |
| Review bot check on `b983524` | completed; "3/5, review before merging" (advisory) |

### Last verification, at `b983524`

* Local: `app` 218 passed, 34 ignored; `winpe` 20 passed, 1 ignored.
* ISO SHA-256 `6baf75926259369467142987f57cb49f627043352d5f4d5c3a41aa77624c5f86` (`recovery\out\phase1-closure\`), Secure Boot VM, virtual disks: 230 deleted files with long names onto a full destination. 1 saved and identical, 229 failed with nothing left behind; the message says the first 200 reasons are listed, and the log runs from file 002 to 201.
* The five-volume scenario and `testing/undelete-check.ps1` were last run at `2e5bcb4`. Since then only the log box limit and one test changed.

### Review comments

| Comment | Outcome |
|---|---|
| Subfolder inside a deleted folder | Suggestion rejected with a regression test; replied; resolved |
| exFAT without a readable bitmap | Fixed; replied; resolved |
| More than 200 failures | Message and log box fixed; verified in WinPE; replied; resolved |
| All files fail: "open the saved files" with 0 saved (raised on `d46cd30`) | **Open.** Wording only |
| Stopped before any file: the same wording (raised on `d46cd30`) | **Open.** Wording only |
| A second deleted folder sharing a searched cluster is skipped silently (raised on `b983524`) | **Open.** The contents are already listed under the first folder, so no file is lost, but the folder name shown may be the older one. The behaviour predates Phase 1 |
| The 0-saved wording again (raised on `b983524`) | **Open.** Same as above |
| Backup jobs with caveats end as "Done" (raised on `b983524`) | **Open.** Predates this pull request and is outside recovery |

### Remaining limitations

* FAT32 cannot rebuild fragmented files; a deleted FAT32 folder over one cluster may list only part of its files (warned). A FAT32 file of several clusters is "unverified".
* On NTFS, once Windows reuses the records of deleted files, nothing remains to say they existed.
* Without a readable exFAT bitmap, a cluster reused by a live file is not recognised (warned, "unknown").
* A deliberately damaged volume with very many deleted folder entries could use much more memory than before.
* The flush was power-cut tested only with an NTFS destination on a virtual disk; a real flush failure was never provoked.
* Not tested: physical disks, BIOS boot of the last builds, a real PC, a PhotoRec run, FAT32 or exFAT destinations under power loss.
* The ISO in `recovery\out` itself predates Phase 1; the current one is in `recovery\out\phase1-closure\`.

## Post-merge corrections

Branch `phase1-post-merge-fixes`. Code verified: **`b92e5ea`** (later commits change only this report).

### What was wrong and what changed

| Defect | Correction |
|---|---|
| The WinPE summary said to open saved files when none were saved | It only invites opening files when some were saved; every ending has its own wording |
| Partial recovery was shown as plain success | 0x10 nothing recovered, 0x30 partial or stopped, 0x40 all recovered |
| A second folder entry for an already searched cluster was dropped silently | Searched once; both names are given in a warning |
| Without a complete exFAT bitmap, unknown was treated as free | The entries of live files and folders are the evidence. A folder they claim is not read; if the evidence is itself incomplete the folder is not read; a folder read anyway has everything in it marked "unknown" |
| Only a deleted exFAT folder's first cluster was checked for reuse | Every cluster read is checked |
| Bytes of files after a large deleted FAT32 folder were counted as deleted entries (seen on a Windows-written volume) | A guessed cluster must look like directory entries; East Asian short names are accepted |
| Deleted entries with no usable start or size were dropped silently | Counted and reported |
| "The lines below say why" (the reasons are above, in the log) | "The log says why" |

### Independent review

A separate AI agent, which did not write the code, reviewed the diff adversarially and ran its own experiments in a copy.

1. First pass: **request changes**, 10 findings (none critical, 5 important): the exFAT correction was incomplete in several ways (depth limit, broken or looping chains, data after an end marker, later unknown clusters), and absurd entries could stall the scan. All corrected.
2. Second pass: **approve**, 5 minor findings. All corrected.
3. Third pass: **request changes**, 1 important: the new FAT32 check rejected genuine East Asian short names. Corrected, confirmed, and its one narrow leftover corrected in `b92e5ea`. That last one-line change was tested but not sent back to the reviewer.

### Test results

| Suite, at `b92e5ea` | Result |
|---|---|
| `app` crate | 240 passed, 34 ignored, plus the timing test (1 passed) |
| `winpe` crate | 21 passed, 1 ignored |
| Node | 32 passed |
| Front-end build | passed (built at `1e80b93`; no front-end file changed) |
| `testing/undelete-check.ps1` (Windows-written volumes, read-only attach) | NTFS 45 of 45; exFAT 45 of 45; FAT32 40 "good" and 2 "unverified" correct, 1 fragmented file wrong and flagged, 2 not listed (warned); **0 wrong marked "good"** |

Of the new tests for the four reported defects, those that exercise a defect fail on `5b0c076`; one (duplicates of a live folder's cluster) guards behaviour that was already right.

### WinPE, Secure Boot VM, virtual disks only

ISO built from `b92e5ea`, SHA-256 `b42f5998af67adf2d379d8f7bdfd90982a9fb8ccf2ec33d145f3947ae6791e0d` (`recovery\out\phase1-post-merge\`).

| Case | Result |
|---|---|
| Live folder reusing a deleted folder's cluster | listed, recovered identical; "Please note" warning |
| Two deleted entries for one cluster | listed once; warning names `Photos` and `HOLDER\Copies`; recovered identical |
| Partial recovery (nearly full destination) | "2 saved, 1 could not be recovered", "Please note" |
| Full success (same files, empty destination) | 3 of 3 saved and identical, "Done" |
| Nothing saved | "No files were saved. 3 could not be recovered", "That did not work", nothing left behind |
| exFAT with its bitmap disabled | **not reachable in the app**: Windows does not mount such a volume, so it is not in the drive list ("G: is no longer on the chosen drive") |

The source disk file was byte-identical before and after the whole VM session.

The exFAT volume without a bitmap was then read by the engine directly (the ignored real-volume test, on the same Windows-made virtual disk): the folder whose cluster a live file had taken was not read and was reported; the untouched folder was read with a warning; its file was marked "unknown" and matched the original hash.

### What can and cannot be reconstructed

* **Two folder entries for one cluster:** the content is listed once, under the entry met first (live folders are walked before deleted ones found in them are searched). **That name can be the wrong one**: in the VM case the file had been in `HOLDER\Copies` and is listed under `Photos`. The warning names both. The folder's ".." entry could often settle it; that is not implemented.
* **exFAT without a complete bitmap:** a cluster claimed by a live entry is not read. An unclaimed one is read only if every live entry could be followed, and nothing in it is better than "unknown". Data written by a file that was later deleted cannot be detected at all.
* **FAT32 folders over one cluster:** the rest of the folder is guessed to follow on; files in parts stored elsewhere are not found (warned). A guessed cluster that does not look like directory entries is not read; file data that happens to look like entries would be.

### Remaining limitations and untested

* A volume Windows cannot mount cannot be chosen in either screen, and the message given is misleading (predates this work).
* Backup jobs that end with caveats still show "Done" (predates Phase 1, outside recovery).
* The reasons for more than 200 failures are not all listed (the message says so).
* The earlier limitations on FAT32 fragmentation, NTFS record reuse, flush testing and memory on damaged volumes still apply; queued folders now share their path.
* Not tested: physical disks, a real PC, BIOS boot of this build, a PhotoRec run, a volume written by an East Asian-locale Windows, the Stop button in the VM, the desktop screen after these changes (its code is unchanged).

### Two review bot findings on pull request #2, fixed in `16cae64`

| Finding | Correction |
|---|---|
| One recovered file read "1 files were saved" | "1 file was saved", and "Open it" / "the saved file"; test cases for 0, 1 and 3 files |
| `testing/undelete-check.ps1` waited a fixed time for the read-only volume | `testing/wait-volume.ps1` polls until the volume is readable, for up to 60 s, then fails with "Mount readiness:" and what was missing. `testing/wait-volume.tests.ps1` tests it with stand-in storage cmdlets (6 cases: ready, late, letter assigned after failures, and three time-outs). It is run by hand, not by CI |

Results at `16cae64`: `app` 240 passed, 34 ignored, plus the timing test (1); `winpe` 21 passed, 1 ignored; Node 32 passed; front-end build passed; the 6 wait tests passed. `testing/undelete-check.ps1` on read-only attached volumes: NTFS 45 of 45; exFAT 45 of 45; FAT32 40 "good" and 2 "unverified" correct, 1 fragmented file wrong and flagged, 2 not listed (warned); 0 wrong marked "good". [CI run 49823667689](https://github.com/dewako/dewako-storage-tool/actions/runs/49823667689) on `16cae64`: **success**.

**The ISO was not rebuilt.** The one in `recovery\out\phase1-post-merge\` is from `b92e5ea` and still reads "1 files were saved"; the new wording is unit-tested and has not been seen in WinPE. The counts in the confirmation dialog and the search summary ("Recover 1 deleted files?", "1 deleted files are still recorded") are unchanged.

### Remaining wording, fresh ISO and re-verification (supersedes the ISO note above)

* `93c18a5`: the search result, the count line above the list, the question before recovery and the progress texts use the singular for one file. Test `one_file_is_counted_in_the_singular_everywhere` (0, 1, 3).
* `047a4cd`: when the volume wait times out right after a drive letter was assigned, the message says so (seventh wait test). This was the bot's third comment on the pull request.
* All three review threads on pull request #2 are replied to and resolved.

Local results: `app` 240 passed, 34 ignored, plus the timing test; `winpe` 22 passed, 1 ignored; Node 32 passed; front-end build passed; 7 of 7 wait tests; `testing/undelete-check.ps1` NTFS 45/45, exFAT 45/45, FAT32 40 "good" and 2 "unverified" correct, 1 fragmented wrong and flagged, 2 not listed (warned), 0 wrong marked "good".

**New ISO from `93c18a5`** (later commits change only test scripts and this report), SHA-256 `f6873ee8eb998b8fa931f98c8c73ede30aa1ccd424461ae0344495820370d4ca`, in `recovery\out\phase1-post-merge\`. Secure Boot VM, virtual disks only:

| Case | Result |
|---|---|
| Exactly one file | "1 deleted file is still recorded", "Recover 1 deleted file?", "Recovering 1 file", "1 file was saved … Open it to check its content."; identical |
| Duplicate folder entries | warned with both names; 1 file, identical |
| Partial, full, nothing saved | "Please note" (2 saved, 1 failed); "Done" (3 identical); "That did not work" (nothing left behind) |
| exFAT without a bitmap | still not selectable in the app; the engine run directly on the same volume gave the expected skip, "unknown" file and matching hash |

The source disk file was byte-identical before and after the VM session.

**Still plural for one:** the engine's warnings ("1 deleted folders have had…", "1 folder entries point at…", "1 file records are damaged" and the like) and the desktop screen's counts.

### Third review round (supersedes the test results and ISO above)

The review bot's three comments on `20f486e`, fixed in `3a7ff9c`. These corrections are on pull request #2 only; none of them is in pull request #1 or on `main`.

| Finding | Correction |
|---|---|
| The line above the list read "1 matches" and "2 match" | "1 match", "0 matches", "2 matches"; unit tests for 0, 1 and several |
| The wait tests replaced `Test-Path`, so the drive-path check always passed | No replacement: the pretend volume takes a drive letter that exists, or one that does not. New case for a missing path; with the check removed from `wait-volume.ps1`, that case (only) fails |
| The late-volume case expected exactly 9 polls | It asserts the returned letter, that the volume was waited for, and the time limit |

Local results at `3a7ff9c`: `app` 240 passed, 34 ignored, plus the timing test; `winpe` 22 passed, 1 ignored; Node 32 passed; front-end build passed; 8 of 8 wait tests (still run by hand, not by CI); `testing/undelete-check.ps1` on read-only attached volumes: NTFS 45/45, exFAT 45/45, FAT32 40 "good" and 2 "unverified" correct, 1 fragmented wrong and flagged, 2 not listed (warned), 0 wrong marked "good". No recovery code and no source-volume handling changed.

**ISO from `3a7ff9c`**, SHA-256 `e0f347ed512a9b958c2e2c700beafbddb9e11b8d1fdeb77b2204c66343a3abc3`, in `recovery\out\phase1-post-merge\`. Secure Boot VM, virtual disks only: the line above the list read "1 deleted file is still recorded on C:, 1 match.", then on another volume "3 matches", "1 match" (filtered) and "0 matches" (filtered); recovering the three files ended "Done", 3 saved. The source disk file was byte-identical afterwards. The recovered files' contents were **not** compared in this session (the destination disk had no drive letter when reopened and was then deleted), and the other VM cases above were not repeated.

`main` has moved since this branch started (Windows app screens, `app/src` only; no file in common). The figures above are for the branch alone.

### Fourth review round (supersedes the test results and ISO above)

The review bot's finding on `3158138`: after an incomplete search that found nothing, the summary still said that no deleted files are recorded on the volume. The line above the list made the same claim ("0 deleted files are still recorded"). Fixed in `9637b6c` (summary, the owner's wording) and `780779a` (line above the list). Both are on pull request #2 only. A complete search that finds nothing reads as before.

Local results: at `9637b6c`, `app` 240 passed, 34 ignored, plus the timing test; Node 32 passed; front-end build passed; 8 of 8 wait tests; `testing/undelete-check.ps1` NTFS 45/45, exFAT 45/45, FAT32 40 "good" and 2 "unverified" correct, 1 fragmented wrong and flagged, 2 not listed (warned), 0 wrong marked "good". `780779a` changes only the WinPE crate: `winpe` 22 passed, 1 ignored.

**ISO from `780779a`**, SHA-256 `9f889cf64c5671d6c7ed70fc0391920e5578fef37d9a3229a9056a606a3ef1a6`, in `recovery\out\phase1-post-merge\`. Secure Boot VM, virtual disks only: a volume whose one deleted folder had its place reused read "No deleted files were found in the parts of this volume that could be searched." ("Please note") and "No deleted files found in the searched parts of C:."; an untouched volume read "No deleted files are still recorded on this volume." ("Done"). The source disk file was byte-identical afterwards. Recovery of files was not repeated in this VM session.

**Desktop screen, fixed afterwards** (`app/src/Undelete.tsx`): after an incomplete search that finds nothing it now reads "No deleted files were found in the parts of E: that could be searched.", with the warnings below; a complete one reads as before. Front-end build and Node 32 tests passed. Both messages were seen by rendering the real component in headless Chrome with a stand-in for the scan, unstyled; **not** in the running app against a disk. No automated test covers this line.

### Review of `cb267d6` and the message test

The review bot's review of `cb267d6` had one new finding (P2): "after a finished search the file list stays empty until the filter changes". **Not a defect, no change:** `finish()` calls `refresh_disks()`, which calls `files::fill()` and so `filter()`; the VM sessions above listed and recovered files straight after a search.

The desktop message moved to `app/src/undeleteMessage.ts`, with `app/tests/undeleteMessage.test.ts` testing the exact wording (incomplete and empty, complete and empty, files found). With the incomplete branch disabled the first test fails. Front-end build passed; Node 35 of 35. The four cases (complete or not, with or without files) were seen by rendering the screen in headless Chrome with a stand-in scan. No Rust or WinPE file changed, so the ISO was not rebuilt.

Scope of "incomplete": a search that reported at least one warning. When files are found, both screens give their count without saying how much was searched; the warnings are shown with it.

### The "file list stays empty" finding, and `main` merged in

The WinPE flow: `search` resets the results and starts a thread; the window's timer calls `files::tick`, which stores the files and calls `finish`; `finish` calls the recovery window's own `refresh_disks`, which calls `files::fill`, which ends with `filter()`. `filter()` rebuilds `matching` and the list, and `refresh_disks` has no early return. The finding is **a false positive**; the earlier note above did not show this path in full.

`fd1d658` adds `a_finished_search_fills_the_list_and_recover_all_takes_it_without_a_filter_change`, which drives `tick` on hidden controls. With the `files::fill()` call removed it fails (0 files listed, 2 expected). To allow it, the selection "Recover all" makes is now `to_recover`, and the result box is not shown under `cfg(test)`.

`main` (`0520049`) is merged into the branch (`b3a6a2f`). Local results at `fd1d658`: `app` 240 passed, 34 ignored, plus the timing test; `winpe` 23 passed, 1 ignored; Node 35; front-end build passed; 8 of 8 wait tests; `testing/undelete-check.ps1` NTFS 45/45, exFAT 45/45, FAT32 40 "good" and 2 "unverified" correct, 1 fragmented wrong and flagged, 2 not listed (warned), 0 wrong marked "good".

**ISO from `fd1d658`**, SHA-256 `d14eaab7fa42d46ffe608c2e9347ebcf324225a8cabce1574738358f7739bf63`, in `recovery\out\phase1-post-merge\`. Secure Boot VM, virtual disks only: a search listed 3 files and "Recover all listed" saved them with the filter box never touched; all 3 identical to the originals; source disk file byte-identical.

`main` moved again (`1748fe0`, desktop screens only) and was merged too (`51c03c2`).

The bot's two findings on `2d8bbb1`, fixed in `9b03a00`: one found file now reads "1 deleted file is recorded with its name" (tested); `Wait-BasicVolume` discards anything the drive-letter cmdlet writes (the real one writes nothing; the stand-in now does, and the test fails without the change). Front-end build, Node 35, 8 of 8 wait tests and `testing/undelete-check.ps1` (same figures) were run again. No Rust or WinPE file changed after `fd1d658`, so that ISO stands.

The bot's two findings on `ee01f41`:

* `warn()` (and so `ask()`) opens no box in a test build and answers "no"; `message()` already stayed quiet. A test with a 5 s limit failed before the change. Release behaviour is the same code path as before; the release build compiles. The launcher's own box is not covered: it was not part of the finding.
* `testing/wait-volume.tests.ps1` says it is Windows only and refuses another system by name (tested by passing the platform in; not run on Linux or macOS). It joins its path with `Join-Path` and takes the existing drive letter from the system folder.

Local results: `app` 240 passed, 34 ignored, plus the timing test; `winpe` 24 passed, 1 ignored; Node 35; front-end build passed; 9 of 9 wait tests. The virtual-volume check and the VM were not run again: `wait-volume.ps1` and the recovery code did not change. The ISO from `fd1d658` was **not** rebuilt.

## Source-disk protection: review round 3 and remaining limitations (pull request 3)

Code at `f70c67f`; ISO `0352dce1663e0c8ae3be2aace5134325bfc3fcededad8a69c9a69abf10bf5e3f` (built from that commit; the programs inside are listed in its `SHA256SUMS.txt`). Details: `WINPE_SOURCE_PROTECTION.md`; the owner's hardware procedure: `PHYSICAL_VALIDATION.md`.

**What changed in this round.** An independent read of every write path found three real gaps, all fixed: "Bring the disk online" could bring a disk that protection had left offline online writable; journal recovery and exFAT rollback wrote with only the kernel attribute standing in the way; and a disk that answered no query was dropped from the list, leaving its volumes open. Raw writes now need the per-device allowance, and unanswered disks close their volumes. Two helper scripts for physical tests were added under `testing/physical/` (`prepare-test-media.ps1`, `hash-disk.ps1`).

**Verified (virtual machines and the build host only).**
* `app` 263 passed (37 ignored) plus the timing test; `winpe` 25 passed (1 ignored); Node 37; front-end build; 9 of 9 wait tests. Folders the tests delete from were new and inside this run.
* Final ISO, source disk hash `2D06E9D8…E663` identical before and after: boot only and app open, UEFI with Secure Boot and BIOS.
* Earlier rounds on the previous ISO (same protection code before this round's gates): recoveries from all volumes (11 of 11 match), hot-swap refusal, test variant with writable arrival. **Not repeated on this ISO**: recovery sessions, hot-swap, clone, backup, restore, partition create.
* `hash-disk.ps1` agrees with PowerShell 7 and Python hashers on a virtual disk and runs inside WinPE; `prepare-test-media.ps1` refuses the system disk, an NVMe disk and a 2 TB USB disk (`-CheckOnly`) and works on a new virtual disk.

**Not verified.**
* Physical USB sticks and memory cards at WinPE boot. This is the main open question; no virtual machine can present them. Tests T1 to T7 in `PHYSICAL_VALIDATION.md` need the owner and disposable media.
* A physical PC, physical hot-swap, and that a new arrival always gets a new device name (observed only with virtual disks; undocumented).
* The new gates (online, journal recovery, exFAT rollback) are unit-tested through their decision functions only; no VM run tries to write through them.
* BitLocker, dirty or hibernated NTFS, dynamic disks, Storage Spaces, 4K sectors, `chkdsk` repair, interrupted-job resume, `dsb` under protection.

**Known limitations, not fixed.**
* The installed Windows app has no source protection: no offline policy, no read-only mount, no volume filter. It only refuses a recovery destination on the source disk and requires a writable, non-system target for restore, clone and partition changes. Backup does not refuse a destination on the source; the speed test, `defrag` ("optimize") and TestDisk can write to a chosen volume. Windows itself writes to mounted NTFS. Run recovery from the boot media.
* In the recovery environment the command prompt, bundled tools and `manage-bde` can still write to a disk that stays writable, and `diskpart` can clear the read-only attribute. Protection holds for the programs of this suite.
* The app's own disk id (serial, size, signature) can collide for blank equal-size disks; the stronger device identity is used only for the WinPE allowance.
* `is_winpe()` false (or `DEWAKO_WINPE=0`) turns filtering off. Smaller races between the letter mask and the scan, and the allowance being recorded just before the disk is made writable, are noted in the review table.
* Whether opening a volume with no access rights mounts it, and whether a lock on a source volume writes, are unknown; the VM runs found no change.
* Only my own independent reviews so far (code read by a subagent, run by me). The bot review of the pull request never ran (plan limit).

## Integration verification of the write gates (round 4)

Code and ISO commit `45dcd276620d0038fbde6275aa2f1d3a0f052735`; ISO SHA-256 `e809fb9bc172dd328aad180ec2eb95c5795c3be75984366e08a6a9f5aa4a0536`, built from a fresh clone of that commit (`git_uncommitted_changes: false`), with `npm ci` and `cargo --locked`. The five diagnostic programs are prebuilt and outside the repository; the builder accepts only the files listed in `recovery/desktop-tools.sha256` (a modified copy was refused). Their source is not verified. Virtual disks only.

The gate tests below ran in a VM booted from the previous ISO (`f70c67f`, `0352dce1…`) with a test binary built from the same product source as `45dcd27` (the two differ only in test code, the media builder and docs). They were not repeated on the new ISO.

**In the recovery environment** (Secure Boot VM, `gatecheck.rs` calling the real operations; "identical" is a whole-disk SHA-256 taken inside WinPE before and after):

| # | Scenario | Result |
|---|---|---|
| 1 | Bring an offline disk online without permission (both ID variants, and the Partitions page) | Refused; identical; still offline |
| 2 | The same after allowing writing | Passed, but see the defect below: the duplicate had to be taken offline by hand, and by then Windows had given it a new ID itself, so the "new ID" path was not exercised here |
| 3 | Resume an interrupted move (real kill mid-copy) | Refused and identical; after allowing, resumed; 300 files match, `chkdsk` clean |
| 4 | Restore entry after an interrupted format (real kill) | Refused and identical; after allowing, the partition returned |
| 5 | exFAT rollback after an interrupted resize (real kill) | Refused, identical, record kept; after allowing, rolled back to the pre-resize hash; 2000 files match, `chkdsk` clean. A first run was interrupted before any change, so it proved only the refusal |
| 6 | Verify and dismiss on a protected disk | Worked; identical. The record was edited back to "interrupted" to reach this state |
| 7 | Allow, replace the disk, retry | Refused for the move and the rollback with a byte copy of the disk, and for restore-entry with the same file re-attached. For online, only the never-allowed case was run |

**On installed Windows** (virtual disks; the gates do nothing there): `real_offline_copy` (new-ID path), `real_plan_engine`, `real_crash_during_move` and `real_exfat_rollback` passed. The offline copy had to be set offline by hand, and the rollback test needs a pending record (it passes with none); both were provided. These tests list all of the PC's disks, as the app does, and write only to the virtual disks.

**Boot checks on this ISO:** boot only and app open, Secure Boot and BIOS: the source disk took no writes (differencing disk unchanged). Recovery sessions were not repeated on this ISO.

**Suites at `45dcd27`:** `app` 263 passed (38 ignored) plus the timing test; `winpe` 25 (1 ignored); Node 37; 9 wait tests.

**Defect found, not fixed.** When two disks share an ID (a disk and its clone), start-up protection brings the second one online read-only, and Windows then presents it with no partitions; the app does not list it at all. No data is written. But the recovery environment cannot show or back up that copy, and "Bring the disk online" is unreachable for it. Taking it offline makes it appear again. A likely fix is to leave a duplicate offline; that is a code change and needs a decision.

**Also noted.** Allowing writing to a duplicate lets Windows rewrite its disk ID. A program running from a disk crashes if writing is allowed to that disk (seen with the test harness; the suite runs from the RAM disk).

**Still unverified:** boot protection of physical USB sticks and memory cards, any physical PC, physical hot-swap.

## Duplicate disks: defect fixed and integration repeated (round 5)

**This section supersedes round 4's "defect found, not fixed".** Product code and ISO: commit `7921a64bea3ca7391eca74baf04774b444c23eaf`, ISO SHA-256 `32d4e1773c4d3b7b2a837150406a1744ec5d1d6553cbd2473953c621bfcc11b0`, built from a fresh clone (`git_uncommitted_changes: false`, `npm ci`, `cargo --locked`, the five tools matching `recovery/desktop-tools.sha256`). Virtual disks only.

### Cause
Start-up protection brought every disk online write-protected. For the second of two disks with one disk ID (GPT GUID or MBR signature), Windows cannot write a new ID to a protected disk. It then answers the size and partition-table queries with error 19 ("write protected"), and the app took a failed size query to mean "no media" and dropped the disk. Reproduced in the VM with GPT and MBR pairs.

### Fix
* Of the disks sharing an ID, one comes online write-protected (the one already online, else the lowest number). The others stay offline and read-only, where they are listed with their partitions and the reason.
* Allowing writing to a held disk leaves it offline. Only "Bring the disk online" onlines it, giving it a new ID. Allowances stay per device.
* A clone or restore whose target ends with the ID of an online disk leaves the target offline, and a clone no longer onlines a source that was already offline.
* A disk already hidden this way is taken offline again at the next refresh.

### Duplicate workflow, through the application's own screens
| Step | Result | Disk hashes (whole disk, inside WinPE) |
|---|---|---|
| Listing, GPT and MBR pairs | Second disk listed `[OFFLINE: same ID as disk N]`, read-only | GPT `981E87CC…AC98` both, MBR `C4C5CCAB…D1F` both |
| Bring online before authorizing | Refused with the reason | unchanged |
| Allow writing to the held disk | Dialog names the twin; disk stays offline; the twin stays read-only | unchanged |
| Bring online | New ID, volume mounted | copy became `6AA4070B…6390`; original unchanged |
| Authorize, replace with another copy under the same number, then apply | Refused; new device, no permission | unchanged |
| Unplug the online disk, refresh | Held copy opens read-only | unchanged |
| Plug it back | It is now the one held | unchanged |

### The eight scenarios on the final ISO
The gate steps call the same operations as the screens (`gatecheck.rs`); the duplicate workflow above used the screens themselves.

| # | Scenario | Result |
|---|---|---|
| 1 | Bring online without permission | Refused, identical (`981E87CC…`) |
| 2 | Bring a held duplicate online after allowing | Passed with no step outside the application (`981E87CC…` to `5191D9B9…`) |
| 3 | Resume an interrupted move | Refused and identical (`2962EFEA…`), then resumed; 300 files match, `chkdsk` clean |
| 4 | Restore entry after an interrupted format | Refused and identical (`5A982738…`), then restored |
| 5 | exFAT rollback | Refused and identical on a half-resized disk (`06D580C8…`), then rolled back to `95F9A11E…`; 2000 files match, `chkdsk` clean |
| 6 | Verify and dismiss on a protected disk | Worked, identical (`A15BA4F7…`); the record was edited to reach this state |
| 7 | Allow, replace the disk, retry | Refused and identical for bring-online, move, restore entry and rollback |
| 8 | Existing tests on installed Windows | Offline copy, move, crash during move and exFAT rollback passed **with hand-made preconditions** (the copy set offline, a drive letter assigned, the pending record produced by the harness), so this is not a test of a user workflow |
| + | Exact clone keeping the source's ID | Target left offline; source identical (`A15BA4F7…`) |

Interrupted operations were made by killing the running process; disks were replaced by hot-removing and adding virtual disks.

### This ISO: boot and recovery
* Boot only and app open, Secure Boot and BIOS: the source took no writes.
* Recovery sessions, Secure Boot and BIOS: source unchanged; 14 files written, each matching an original, covering 11 of the 13 manifest entries (the other two: a file that was never deleted, and one made unrecoverable).

### Suites
`app` 269 passed (38 ignored) plus the timing test; `winpe` 25 (1 ignored); Node 37; front-end build; 9 wait tests; `real_disk_attributes` on a new virtual disk; `undelete-check` (copy without its final delete): NTFS 45/45, exFAT 45/45, FAT32 40 good, 2 unverified correct, 1 wrong and flagged, 2 not listed, 0 wrong marked "good".

### Commands
```powershell
cargo test --locked --manifest-path app/src-tauri/Cargo.toml -- --skip auto_keeps_threads_unless_overlapped_is_clearly_faster
cargo test --locked --manifest-path app/src-tauri/Cargo.toml --lib auto_keeps_threads_unless_overlapped_is_clearly_faster
cargo test --locked --manifest-path winpe/Cargo.toml
cd app; npm ci; npm run build; node --test tests/*.test.ts
pwsh -File testing/wait-volume.tests.ps1
git clone --no-hardlinks --branch fix/winpe-source-protection <repository> clean
.\recovery\Build-DewakoSuiteMedia.ps1 -ToolsDir <Desktop Tools> -OutputDir <new folder> -WorkDir <new folder>
```
Gate steps: `testing/gates/README.md`; the log of every step and hash is in the evidence folder.

### Limitations of duplicate handling
* Which of two copies is held depends on disk order, not on which is the original. To use the held one without writing to it, disconnect the other and press Refresh.
* While both are connected the held copy's volumes cannot be browsed or searched for deleted files. Backing up or imaging an offline disk was not tested.
* Not run in the VM: allowing writes to the online twin while another is held, restore onto a duplicate, three or more copies (unit-tested), recovering a disk that something else brought online and hid, the `dsb` message.
* On the Disks page the long explanation in a held disk's card is cut off; it is complete on the Partitions page.

**Still unverified:** boot protection of physical USB sticks and memory cards, any physical PC, physical hot-swap. CI has not run on the local commits.

## Backend authorization of writes (round 6)

**Product commits `382a7a5` and `2870874`, local until the owner approves a push.** No ISO was built from them: the runs below used test binaries of this code inside a VM booted from the round 5 ISO, so the screens and the launcher of this code have **not** been exercised.

### The defect
Clone, partition clone, restore and the partition changes judged a layout snapshot and then opened the disk **by number**, with no check of authorization on what they opened; the clone's overlapped writer opened a second write handle by number. Only Windows' read-only attribute protected a disk swapped in between.

How far it was exploitable, as measured: with the replacement arriving as this VM delivers it (offline **and** read-only), the old code did **not** modify it (six operations; Windows refused). With the replacement made writable and left offline, to stand for media that arrives writable, the old code wrote to it in all six (clone, clone with overlapped I/O, restore, partition clone, delete, format). That arrival state was produced by a test hook; it was not observed on real hardware, which is untested.

### The fix
Each write handle is checked against the device it is open on (`disks::authorize`); the other layers and what is only checked by name are listed in `WINPE_SOURCE_PROTECTION.md`.

### Swap tests
The operation starts on an allowed disk, pauses in the backend before opening it for writing, and the disk is replaced by a byte copy. The replacement's SHA-256 is taken on the host before it is attached and in WinPE after the operation.

| Operation | Read-only arrival | Writable arrival | Unauthorized (no swap) | Authorized |
|---|---|---|---|---|
| clone, restore, partial restore, partition clone, create, delete, format, grow, shrink, split | refused, identical | refused, identical | refused, identical | succeeded |
| clone with overlapped writer | refused, identical | refused, identical | refused, identical | not run |
| label, `chkdsk` repair, backup destination, recovery destination (checked by name) | refused because the volume was gone; identical | not run | refused, identical | succeeded |

Restore and partition clone unmount the target before opening it, which writes to the original; for them only the host baseline is meaningful, and the first runs without it were repeated. After authorized clone, restore, partial restore and partition clone, the 20 files matched and `chkdsk` was clean.

### Earlier scenarios, with the corrected code
Bring online (refused and accepted), resume a move, restore entry, exFAT rollback, verify, dismiss, same-ID clone and a whole uninterrupted move passed; refusals were identical. One interrupted-move step failed once with "Could not write the journal: Access is denied" and passed on a fresh disk; the likely cause, not proven, is the test reading the journal every millisecond while it was being renamed. The same could happen if another program reads a journal while it is saved; that code is unchanged.

The first commit of this round broke every partition move and resize resume (two table writes through a read-only handle). The unit tests did not see it; the VM and real-disk runs did.

### Other tests
`app` 270 passed (38 ignored) plus the timing test; `winpe` 25 (1 ignored); Node 37; front-end build; 9 wait tests. Real-disk tests on new virtual disks under installed Windows: move, crash during move, exFAT formats, resize, exFAT resize and clone passed. `real_partition_changes` and `real_native_changes` **failed**, the same way on the old code: the first found no file system on the new partition, the second needs a Recovery partition.

### Limitations
* Name-only tools (`chkdsk`, labels, destinations) are not bound to a device. (This line once listed `FormatEx`; it is not used in the recovery environment.)
* A disk allowed separately is authorized even if it is not the one the screen showed.
* Installed Windows has no backend authorization.
* The "smaller disk" restore allows its own temporary virtual disk; that path was not run in the recovery environment.
* The PowerShell paths are now refused there, so ReFS extension is not available in it.
* Physical USB sticks, memory cards, physical PCs and hot-swap remain **unverified**.
* No independent review of this round.

## Review findings 1 to 5 fixed (round 7)

Commits `9ce95ef`, `cd07bdc` and four test and document commits after them, pushed to pull request 3 with the owner's approval; head `15332f7`. The review that found them was the author's, not independent.

| # | Finding | Fix |
|---|---|---|
| 1 | The restore test failed in the recovery environment (the app's own virtual disk arrives offline and read-only) | The app makes its virtual disk writable after attaching it |
| 2 | A card swapped in the same reader could keep an authorized handle | Media change count checked before writes |
| 3 | Continuing a backup skipped the destination check | Checked before resuming |
| 4 | Unhiding volumes after a clone opened them by disk number only | The volume is asked which disk it is on, and that disk is authorized |
| 5 | The documents overstated what is bound to the handle | Corrected |

**Verified on an ISO built from a clean clone of `15332f7`** (SHA-256 `496009da9a9265d18f2b0a11d51029eecefd5b1b60f81ebb7c64f41b970596c2`), virtual disks: Secure Boot source disks (NTFS, FAT32, exFAT) byte-identical in all 9 boot, open and recover runs, 4 of 4 deleted files recovered on each; the shipped `dsb test`; with a test build inside that ISO, refusal until allowed, three disk-swap cases, four simulated media changes and a whole move. `app` 272 passed.

**Correction.** An earlier version of this section said `real_crash_during_move` failed on the host machine with "Files on Z: are open". It did not fail on its own: it uses the disk `real_plan_engine` leaves behind and reported "no partition at 1100 MB" after that test had stopped.

## Review findings reassessed by consequence (round 8)

A later review of `15332f7` found seven gaps; `REVIEW_FINDINGS.md` rates them by what an unintended write would cost and records the fixes: destructive tests are limited to small Windows virtual disks, the media check is made for each authorized handle and refuses when it cannot tell, the app's own writers are checked at every write, and the check is made again before Windows' formatter.

**Verified on virtual disks** (test build and `dsb` of this code inside a VM booted from the `15332f7` ISO; **no ISO was built from this code**):
* `app` 274 passed, 39 ignored, run one test at a time. Run in parallel, one disk-speed timing test failed once; alone it passed three times.
* Simulated media change: clone (both write modes), restore, partition clone, create, delete, format, shrink, split and grow refused, disk byte-identical. Restore test, smaller-disk restore, converting clone and resumed backup succeeded.
* Refusal until allowed, then success: bring online, resume a move, restore entry, exFAT rollback, resume backup. Same-ID clone and a whole move passed.
* `real_partition_changes` and `real_native_changes` passed. The guard refused every physical disk of the test host.
* `real_own_formats` on installed Windows failed once ("partition never mounted with a letter") and passed on the next run, as did the build from before these fixes. The cause of the failure is not known.

**Not run for this code:** the disk-swap cases, the Secure Boot source-protection runs, BIOS boot, `real_plan_engine`, `real_crash_during_move` and the other destructive tests (the host had too little scratch space, so no further disk-intensive tests were run).

**Phase 1 acceptance.** Criteria, their status and the plan for the final ISO validation are in `PHASE_1_ACCEPTANCE.md`; the remaining unchecked writes are classified in `WRITE_PATH_RISKS.md`; the ignored tests and a flaky timing test are described in `IGNORED_TESTS.md`. Phase 1 is **not complete**: the final ISO, BIOS boot, physical media and an independent review are outstanding.

## Final validation (round 9)

ISO built from a clean clone of `cea67c3`, SHA-256 `49bf34e5ff5bf9899a8aa57c932c02a7b3096bae6932b19ef962d8df89ad4bb4`, no test-hook strings in the shipped programs. Everything below used virtual disks only.

* **Boot matrix:** 18 runs (NTFS, FAT32, exFAT; UEFI with Secure Boot and BIOS; boot only, boot and open, boot and recover). Every source disk byte-identical, parent disks unchanged, 4 of 4 deleted files recovered byte-exact in each of the 6 recoveries.
* **Authorization and refusals** (test build of the same code inside that ISO): bring online, resume move, restore entry, exFAT rollback, resume backup, verify and dismiss refused until allowed, then succeeded; same-ID clone; whole move; a disk replaced by a writable copy during clone, restore and format refused with the replacement unchanged; simulated medium change refused in every write path tried; restore test, smaller-disk restore, converting clone and resumed backup succeeded; a long file write stopped within a second of the allowance being removed.
* **Destructive ignored tests:** see `IGNORED_TESTS.md`; 10 of the 22 ran; three needed installed Windows and passed there.
* **Unit tests:** 276 passed serially.
* **Not verified:** real card readers, USB sticks, physical PCs, an independent review, CI for the commits after `2b82050`.

Round 10 (destructive tests, one at a time, new virtual disks): `real_disk_clone`, `real_partition_clone`, `real_extend_over_recovery`, `real_shrink_volume` passed; `real_offline_copy` passed in the recovery VM after its offline precondition was recorded (it fails on a host whose disk policy brings new disks online); `real_refs_extend` is blocked; `real_backup_and_restore` failed intermittently (4 of 7 runs, also on `490fbef`) and the run stopped, leaving 5 tests unrun. Details: `IGNORED_TESTS.md`.

Criteria and status: `PHASE_1_ACCEPTANCE.md`. Phase 1 is **not complete**.

## The live-backup exclusion and the review of `6c11ab9` (round 11)

* **Cause of the `real_backup_and_restore` failure:** Windows writes to the snapshot's own storage files while the snapshot exists, so a second read of them differs. Windows 11 Pro cannot put that storage on another volume. `VSS_SNAPSHOT_STORAGE.md` has the evidence, the design and its limits.
* **Change:** a live backup of an NTFS volume finds those files' clusters exactly (an error if it cannot prove them), stores them as zeros, lists each range in the manifest and the result, and labels the image as not sector-for-sector. Results (virtual disks only): `real_backup_and_restore` 30 of 30 consecutive runs; restored volumes mount, files identical, `chkdsk` clean, two snapshot cycles clean (with and without an existing restore point on the source).
* **Review findings fixed after `6c11ab9`:** the restore plan (desktop app, `dsb restore`, recovery window) and `dsb info` now say which partitions hold zeroed ranges; the erase rule of the destructive tests and the model recorded for an archive's source read the model Windows reported, not the name a screen shows (main now lets a person rename a drive); the documents were corrected, in particular the limits of read-back (a piece overlapping an unreadable range is not failed, a piece that cannot be read again counts as verified, zeroed stretches are compared with zeros) and the plan hash (it does not cover whether a piece is stored as zeros).
* **Read-back result (after the review of `565e2ff`):** the backup result said that every chunk matched the source even when read-back had skipped some. It now counts what was compared (`verification.readback_coverage`: matched, stored as zeros on purpose, could not be read again, differed over a listed unreadable range) and claims a full match only when every chunk was compared. Read-back's pass and fail behaviour is unchanged.
* **File backups (final merge review of `136b7d7`):** unreadable ranges of a file backup are recorded by file number, so they also match other files' chunks and a difference there is tolerated. The result no longer gave an unreadable range as the reason, and reported the level reached.
* **File backups fixed (approved after that review):** each unreadable range of a file is also listed with the file's number and the place in that file, and read-back matches a file's chunk only against its own file's ranges. A difference that another file's bad sector used to excuse now fails. Disk backups are unchanged.
* **Not done:** read-back still does not fail on a piece it cannot read again, or on one that differs over an unreadable range of its own disk or file; the ISO was not rebuilt; no physical device, bootable restore or the five unrun destructive tests. Phase 1 is **not complete**.

## Decision for the owner

Review and, if accepted, merge the correction pull request. Phase 2 needs separate approval.
