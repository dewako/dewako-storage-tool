# Phase 1 acceptance criteria and the final validation plan

The repository had no single written list of Phase 1 acceptance criteria. This one is drawn from
what the owner required during Phase 1 (read-only sources, no write to an unauthorized disk,
fail closed, nothing claimed that was not tested, virtual disks for destructive tests, physical
media left to the owner). It is a proposal until the owner accepts it. **Phase 1 is complete
only when every row below is Met with evidence recorded against the final commit.**

Statuses: **Met** (evidence exists for the commit named), **Pending** (not yet shown for the
final commit), **Owner** (needs the owner's hardware or decision).

## Criteria

| # | Criterion | Status at `15332f7` + local fixes |
|---|---|---|
| A1 | Booting the recovery image, opening the app and recovering files leave NTFS, FAT32 and exFAT source disks byte-identical, with Secure Boot, in UEFI and in BIOS mode | Met for `15332f7`, UEFI with Secure Boot, virtual disks. **Pending** for BIOS and for the final ISO |
| A2 | Every raw or table write needs an allowance for that exact device and medium; a refused attempt leaves the disk byte-identical; a replacement disk does not inherit the allowance | Met for `15332f7` with a test build in a VM. **Pending** with the final code and ISO |
| A3 | A medium changed in the same reader stops writes | Simulated only. **Owner** (real reader) |
| A4 | Every remaining write path is listed and classified (`WRITE_PATH_RISKS.md`), and nothing is described as covered that is not | Met by that file; **Pending** its review by someone else |
| B1 | Deleted files are recovered byte-exact, and writing the destination asks first | Met for `15332f7` on three file systems, virtual disks |
| C1 | Destructive tests cannot be pointed at a physical, large or system disk | Met by the rule and its unit test and a read-only probe; **Pending** one run of every destructive test through it |
| D1 | All unit tests pass, CI passes, the integration scenarios (refusals, resumes, swaps, media change, moves) pass | Unit tests and CI Met at `15332f7`. Unit tests Met serially for the fixes; CI **Pending** the push. Scenarios Met in part (see `PHASE_1_CLOSURE.md`); **Pending** in full on the final ISO |
| E1 | The ISO is built from a clean clone of the final commit with locked dependencies; its SHA-256 is recorded; test hooks are absent from the shipped programs | Met for `15332f7` (`496009da9a9265d18f2b0a11d51029eecefd5b1b60f81ebb7c64f41b970596c2`). **Pending** for the final commit |
| F1 | A USB stick and a memory card in a real reader, disposable media only, boot and survive unchanged (`PHYSICAL_VALIDATION.md`) | **Owner** |
| G1 | Someone other than the author reviews the final code | **Owner** |
| H1 | The documents and the pull request description match what was run | Corrected in this round; **Pending** a final check after the last validation |
| I1 | No destructive test ran on a physical disk or on existing user data | Observed throughout |

**Current verdict: not complete.** Pending or Owner rows: A1 (BIOS, final ISO), A2 and E1 (final
ISO), A3, C1, D1, F1, G1, H1.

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
