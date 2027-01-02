# Phase 1 acceptance criteria and the final validation plan

The repository had no single written list of Phase 1 acceptance criteria. This one is drawn from
what the owner required during Phase 1 (read-only sources, no write to an unauthorized disk,
fail closed, nothing claimed that was not tested, virtual disks for destructive tests, physical
media left to the owner). It is a proposal until the owner accepts it. **Phase 1 is complete
only when every row below is Met with evidence recorded against the final commit.**

Statuses: **Met** (evidence exists for the commit named), **Pending** (not yet shown for the
final commit), **Owner** (needs the owner's hardware or decision).

## Criteria

| # | Criterion | Status at `19bdf00` |
|---|---|---|
| A1 | Booting the recovery image, opening the app and recovering files leave NTFS, FAT32 and exFAT source disks byte-identical, with Secure Boot, in UEFI and in BIOS mode | **Met** for the ISO built from `19bdf00` (SHA-256 `9eb8623bfbf2b29cb1adde1b9c1934a8a3779c0f0b91dd6de90d2361b1d0daee`): 18 runs (3 file systems, UEFI with Secure Boot and BIOS, boot, open and recover) all identical; parent disks unchanged; 4 of 4 deleted files recovered byte-exact in each of the 6 recoveries. Virtual disks only |
| A2 | Every raw or table write needs an allowance for that exact device and medium; a refused attempt leaves the disk byte-identical; a replacement disk does not inherit the allowance | **Met** in a VM booted from that ISO, with a test build of the same commit (see "Final validation at `19bdf00`"). Byte-identical means no write by this program: Windows itself writes to a mounted NTFS volume on a disk that is allowed to be written |
| A3 | A medium changed in the same reader stops writes | Simulated only. **Owner** (real reader) |
| A4 | Every remaining write path is listed and classified (`WRITE_PATH_RISKS.md`), and nothing is described as covered that is not | Met by that file (corrected after the review of `2b82050`); its review by someone else is **Owner**, including rows 17 and 18 |
| B1 | Deleted files are recovered byte-exact, and writing the destination asks first | **Met**: all 6 recoveries from the ISO, each asking before it wrote the destination |
| C1 | Destructive tests cannot be pointed at a physical, large or system disk | Rule unit-tested (it reads the model Windows reported, never the name a screen shows; a unit test covers a nickname). **Partly**: of the 22 destructive tests, 21 passed through it at `19bdf00`; `real_refs_extend` is blocked (`IGNORED_TESTS.md`, round 12) |
| D1 | All unit tests pass, CI passes, the integration scenarios pass | **Met for `19bdf00`**: 359 passed, 43 ignored, plus the timing test alone on the development PC; 360 passed in the VM; CI passed (run 52978567186); the integration scenarios below. For any later commit read CI from the pull request |
| E1 | The ISO is built from a clean clone of the final commit with locked dependencies; its SHA-256 is recorded; test hooks are absent from the shipped programs | **Met for `19bdf00`**: clean clone, no uncommitted changes, locked dependencies, SHA-256 above, no `GATE_` or `DEWAKO_TEST` strings in the three programs. Later commits change documents only |
| F1 | A USB stick and a memory card in a real reader, disposable media only, boot and survive unchanged (`PHYSICAL_VALIDATION.md`) | **Owner** |
| G1 | Someone other than the author reviews the final code | **Owner**. The acceptance review of pull request #4 was made by its author and does not count |
| H1 | The documents and the pull request description match what was run | Met as of the commit that records this validation |
| I1 | No destructive test ran on a physical disk or on existing user data | Observed throughout |

**Current verdict: not complete, and not completable without the owner.** Met for `19bdf00`: A1, A2 (with the note in its row), A4 (as written), B1, D1, E1, H1, I1. Partly: C1 (one test blocked). Open for the owner: A3, F1 and G1. Blockers B-1 and U-1 below have a fix in pull request #4 that is not merged and not accepted.

## Blockers

Phase 1 is not complete while a blocker here is open, whatever the table above says. These labels
are separate from the criterion numbers: B-1 is not criterion B1.

### B-1: an archive that fails verification stays restorable (**Fix not yet accepted**)

As found at `e431838` (now confirmed by tests): the archive was written under its final name, with a
normal trailer, before it was verified, so a failed, cancelled or crashed verification left an
archive that opened as complete and was restored.

The fix is commit `8205daf` in pull request #4, **not merged and not reviewed by anyone else**. The three
conditions this document set, and what meets them (`backup/safety_tests.rs`):

| Condition | How |
|---|---|
| A failed or unfinished verification is recorded persistently; such an archive is never shown as verified | The trailer and the final name are written only after the chosen verification and restore test pass. Every check and restore test is recorded in `NAME.dsb.verify` |
| It is not restored to a disk by default, and the file name is not the only safeguard | One gate in the engine for planning, starting and continuing a restore, with no override: complete trailer, a record that every chunk passed, nothing failed or unfinished since, and the whole archive read again before the first write |
| Its data stays reachable without being treated as verified | **Salvage** (app, recovery window, `dsb salvage`): new files only, marked unverified, never a disk |

Old-reader limits, in `BACKUP.md` ("What earlier versions do"): earlier versions ignore the
record, so they restore an archive that failed a *later* check, and they can still continue a
`.partial` archive they left that this version has not touched.

### U-1: a backup interrupted after its index was written could not be resumed (**Fix not yet accepted**)

Confirmed in CI by the unchanged tests (5 passed, 6 failed on `e431838`). Continuing kept the old
index and results records, so the sequence numbers repeated; the final check failed and left a
trailer that restore accepted. Continuing now cuts back to the last chunk and writes them again.
An archive whose data is all written is renamed `.unverified`, which earlier versions cannot
continue. Covered for every stop point, plain, encrypted and split, including repeated failed and
cancelled continuations. Fixed in `8205daf`.

### Found on reviewing pull request #4 (2026-12-30), fixed, **not yet accepted**

| Found | Fix |
|---|---|
| A result that could not be saved was kept in memory only, so after a restart an older pass on disk allowed a restore of an archive that had since failed (reproduced by a test) | Nothing is kept in memory. "Started" is made durable before a check looks at anything; where that fails the check does not run, and a restore needs a record that could still be rewritten |
| A finished archive whose trailer no longer reads was not recorded as failed | It is |
| Publishing renamed the first part first and silently replaced a file with a later part's name | Nothing is replaced; the first part is renamed last |
| A part file left without its header by a power cut stopped every continuation | Removed (only if empty, shorter than a header, or all zeros) |
| A cut back that failed part way could leave a split backup unusable or change a read-only one | Every file is tried for writing first; parts are removed from the last |
| Earlier versions could continue a new interrupted backup | Parts end in `.unverified` from the start |

The test `an_interrupted_backup_is_refused_even_with_an_earlier_pass` had failed once. Cause:
without encryption two continuations of one archive can be byte for byte the same (only the
timings in the results differ, and they can coincide), and the earlier pass then rightly
applies. The test expected a refusal every time. It now expects one exactly when the bytes
differ.

### Tests of these fixes at `8205daf` (2026-12-29)

CI (`Tests`, pull request #4) passed every step. Also run locally on the development PC, without any physical disk and without the ignored tests:
front-end build passed; Node tests 50 passed; `app` 339 passed, 43 ignored, 1 filtered out (the
timing test, run alone: 1 passed); `winpe` 9 passed (1 ignored) and 16 passed. The safety fixes
without the B-1 and U-1 changes (`725d82f`): `app` 306 passed.

**Not run at `8205daf`:** the ignored destructive tests and any virtual machine scenario.

### Tests of these fixes at `f8c1c4e` (2026-12-31)

Locally, without any physical disk and without the ignored tests: front-end build passed; Node
tests 50 passed; `app` 356 passed, 43 ignored, 1 filtered out (the timing test, run alone: 1
passed); `winpe` 9 passed (1 ignored) and 16 passed; the 50 safety tests passed in 10 further
runs.

In a Windows 11 virtual machine with no network, on virtual disks made for the test, with release
builds of this commit, of `e431838` (the last released code) and of `5fdb3cd` (this pull
request's earlier head, never released):

| Area | What passed |
|---|---|
| Unit and real-disk tests | the `app` library suite (357 passed, 43 ignored); `real_vss_exclusion_covers_everything_that_changes`, `real_vss_backup_restore_validation`, `real_backup_and_restore` (10 runs), `real_4kn_partitions_and_resume`, `real_benchmark` |
| Backup, restore, continue | a checked backup restores and reads back; one with no record is refused until checked; killed while capturing and while checking, then continued; split archives on FAT32 and exFAT; encrypted and split; restore test into a temporary virtual disk |
| Damaged and failed archives | damaged header, data and end; truncated; a part missing or from another archive; record damaged, from another archive or removed; read-only backup disk or record; full volume; a failed check stays failed when the bytes are put back. Every refused restore left its destination byte-identical, and salvage wrote files only |
| Interrupted restore | killed and continued; refused when the archive failed a check in between or its record was gone |
| Restart and power cut | after a restart and after power cuts during capture, during the check and while a restore was writing: unfinished backups refused and then continued, a failed check still refused, interrupted restores continued, restored files matching the source |
| Earlier versions | this version restores their finished archives and continues their interrupted backups; `e431838` restores this version's finished archives and cannot continue or restore its unfinished ones; an archive `e431838` left under its final name with the check unfinished is refused here until checked |

The first full run had six failed sections and the focused rerun two, all traced to the test
script: it did not wait for a new
virtual disk to appear; it expected `e431838` to leave an unfinished name during its check (it
renames first); it expected `5fdb3cd` not to continue a `.unverified` backup (it knows that
suffix, and what it finished restored here); it attached the source in another order after the
restart (the refusal was correct, and is now tested on purpose); and Windows would not
reattach ("Access denied") a virtual disk that had been attached at a power cut (`diskpart`
does). No product code changed. The affected scenarios were then run again and passed.

Found, documented and not changed:

* `e431838` restores an archive that this version recorded as failed; with a damaged record in it,
  it stopped part way, after writing to the destination.
* Continuing is tied to the Windows disk number. After a restart that numbers the disks
  differently it is refused and nothing is changed. Tested for backups; a restore is continued
  by disk number too.

**Not run for these changes:** the gate scenarios (`gatecheck.rs`), the recovery environment and
an ISO build or boot, the screens (the Salvage buttons among them), physical disks and real card
readers. So D1, A1, A2 and E1 are **Pending** for any commit that contains them. A4: rows 17 and
18 of `WRITE_PATH_RISKS.md` are new and unreviewed. **Phase 1 is not complete.**

### Found in the acceptance review (2026-12-31), fixed in `19bdf00`

Each was shown by a test first.

| Found | Fix |
|---|---|
| Salvage wrote two files whose names differ only in case into one another, and reported no file incomplete | The second gets a number and the report says so |
| A file backup of two chosen folders whose names differ only in case listed both under one name | The second is numbered |
| One sector of the archive that its drive would not give back ended salvage with an error, or ended it early without saying so | Salvage goes on past it, loses only what touches it and says that not everything could be read |

## Final validation at `19bdf00` (2026-12-31 to 2027-01-02)

Virtual disks only; no physical disk was written.

**Full VM matrix, one run from a clean state** (Windows 11, no network; release builds of
`19bdf00`, `e431838` and `5fdb3cd`): every section passed, none failed, including the three power
cuts. Earlier versions behaved as listed under "Found, documented and not changed".

**Review of the test-script corrections** made after the first runs at `f8c1c4e`: each corrected
expectation matches the older version's code (`e431838` checks an archive after writing it under
its final name; `5fdb3cd` knows `.unverified`) or was replaced by a stronger check (continuing on
a renumbered disk is now expected to be refused, then to work with the right order). The reason
recorded for each refused restore and continuation fits its case. No correction hides a product
defect. One result is an observation, not a check: what `e431838` does with an archive this
version recorded as failed.

**Recovery ISO**: built from a clean clone; 18 of 18 boot, open and recover runs (A1, B1).

**Gate scenarios** in a VM booted from that ISO, test build of the same commit:

* Refused until allowed, then successful: bring online, continue an interrupted move, restore
  entry, exFAT rollback, continue a backup. After a swap, verify and dismiss ran with reads only.
* A disk swapped into the same place does not inherit the allowance; a disk with a duplicate ID
  is refused, allowed, then brought online with a new ID.
* A writable copy swapped in during clone, restore, format and the clone's second open: refused,
  the copy unchanged.
* Simulated medium change, 14 write paths: all refused; all left the disk byte-identical on the
  disks described below.
* Succeeded: same-ID clone, converting clone, interrupted and whole move (300 files match,
  `chkdsk` clean), exFAT rollback (2000 files match), restore onto a smaller disk with the shipped
  `dsb` (files match), shipped `dsb test`, and a long file write stopped when the allowance was
  removed.
* `real_offline_copy` passed.

**Two byte comparisons failed first, and why.**

* Medium change: 9 of 14 paths left a target with a mounted NTFS volume changed. Dismounting such a
  volume with `mountvol`, with none of this program involved, changes it too. A comparison with the
  pristine disk after a second such batch showed 63 changed 4 KB blocks, all held by NTFS's own
  system files (`$LogFile`, TxF log, `$Mft`, root index, `$BitMap`, `$UsnJrnl`, `$Repair`); the
  partition table, boot sector, free space and file data were unchanged. Repeated with no file
  system on the target, as the earlier passing run had for its clone and restore targets, all 9
  were byte-identical. The assertion was not changed.
* Same-ID clone: a source that had been allowed writing and was mounted changed. With a source
  that had not been allowed it was byte-identical. A clone flushes a writable source's volumes by
  design; the changed bytes in this case were not mapped.

**Ignored tests**: 41 of 43 ran and passed; see `IGNORED_TESTS.md`, round 12.

**Limitations found or confirmed**, none changed:

* Windows writes to a mounted volume on a disk that is allowed to be written, also while an
  operation is being refused. The medium check guards this program's own raw writes and resizes.
  What Windows does with cached data when a card is really swapped is untested (A3).
* Extracting with "replace" overwrites without saying so when two entries differ only in case
  (file archives made before `19bdf00`, or of case-sensitive folders).
* A restore test that fails for lack of temporary space is recorded as a failure, so the archive
  needs a new check.
* A backup that met bad sectors in pieces already written cannot be continued.
* Continuing a backup or restore is tied to the Windows disk number.
* Not exercised: SMART output (no smartmontools in the VM), PhotoRec, ReFS extend.

**Not run:** physical disks and real card readers; a review by anyone else.

## Final ISO validation plan (disposable virtual disks only)

Run after the last code change, in this order. Stop at the first failure and report it before
changing anything.

**0. Before starting**
* At least 15 GB free on the drive that will hold the scratch folder, and no other VM running.
  Check it again before each step; a step that would drop below 1 GB free does not start.
* Record `git rev-parse HEAD`, `git status`, the tool versions, the free space.
* Everything created for this run goes in one new folder, named in the notes. Nothing already on
  the machine is deleted, moved or written to.

**1. Build**
* Fresh clone of the pull request head from GitHub into a new folder; confirm its HEAD equals
  the commit under test and that it has no uncommitted changes.
* `npm ci` and `npm run build` in `app/`, then
  `recovery\Build-DewakoSuiteMedia.ps1 -ToolsDir <Desktop Tools> -OutputDir <new> -WorkDir <new>`
  with `cargo --locked`.
* Record the ISO SHA-256, `build-info.json` and the program hashes. Search the three shipped
  programs for the test-hook variable names (`GATE_`, `DEWAKO_TEST_`); expect none.

**2. Source protection, Secure Boot (A1, B1)**
* New differencing child disks of NTFS, FAT32 and exFAT sources, each with a manifest of files
  and four deleted files; a separate new destination disk.
* For each file system and each firmware mode (UEFI with Secure Boot, BIOS): boot only; boot
  and open the app; boot, find and recover the deleted files, accepting the destination prompt.
* Hash each source child before and after: expect identical. Recovered files: expect all four
  byte-exact. The parent disks must also be unchanged.

**3. Authorization (A2)**
Booted from that ISO with the test build of the same commit and new virtual disks:
refusal and then success for bring online, resume move, restore entry, exFAT rollback, verify and
dismiss, resume backup; a disk replaced by a writable copy during clone, restore and format
(replacement hash unchanged); a simulated medium change during each clone mode, restore,
partition clone, create, delete, format, shrink, split and grow; the converting clone; the
smaller-disk restore; the shipped `dsb test`; a whole uninterrupted move; a move interrupted and
resumed. Every refusal must leave the disk byte-identical.

**4. Destructive ignored tests (C1, D1)**
In a VM, one at a time on a new virtual disk each: every test in the destructive table of
`IGNORED_TESTS.md`. On the build host, only on new virtual disks and only with automatic
mounting on. Record which passed. A failure in a test that passed before is a regression until
shown otherwise.

**5. Wrap-up (H1)**
* Unit tests one at a time, then the parallel run; CI status for the exact commit.
* Update `PHASE_1_CLOSURE.md` and the pull request description with the commit, ISO hash, the
  results of steps 1 to 4, and what was not run. Do not describe a step as passed unless its
  output is saved.

**6. Left to the owner (F1, A3, G1)**
Physical media tests per `PHYSICAL_VALIDATION.md`, including a card swapped inside one reader,
and an independent review. Until then no statement about physical media is made.
