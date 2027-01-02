# The ignored tests (39, then 41, 42, now 43) and the timing-test failure

Counted with `--list --ignored` at the head that carries this file. An ignored test does not
run in CI or in a plain `cargo test`; it needs `--ignored`, usually elevated, and many need a
disk number in an environment variable.

**Rule for the destructive ones:** they may only be run in a disposable VM, or on a new virtual
disk. Since the review of `15332f7` each takes its disk through `disks::require_disposable`,
which refuses any disk whose model, as Windows reported it, is not `Msft Virtual Disk`, that is
over 16 GB or is the system disk. The rule reads the layout entry's `windows_model`, never its
`model`: `model` is the name screens show and a person may change it, and an entry without
`windows_model` is refused. (A unit test covers both.) A small virtual disk that holds real data still passes. The guard was checked by
a unit test and by a read-only probe that refused every physical disk of the host.

## Destructive (22): erase or rewrite the disk they are given

| Test | Needs |
|---|---|
| `partition::real_partition_changes`, `real_native_changes`, `real_own_formats`, `real_resize`, `real_exfat_resize`, `real_windows_disk_path` | `DEWAKO_PART_DISK`; automatic mounting on; `real_native_changes` builds its own System, data and Recovery partitions on an empty disk |
| `partition::real_offline_copy` | `DEWAKO_PART_DISK` and `DEWAKO_TWIN` |
| `partition::real_refs_extend` | `DEWAKO_REFS_DISK` |
| `partition::real_exfat_rollback` | An undo record left by an interrupted resize |
| `partition::real_fast_clone`, `clone::real_disk_clone`, `clone::real_partition_clone` | `DEWAKO_CLONE_SOURCE`, `DEWAKO_CLONE_TARGET` |
| `storage::real_extend_over_recovery` | `DEWAKO_EXTEND_DISK` |
| `storage::real_plan_engine`, `real_crash_during_move`, `real_move_child` | `DEWAKO_PLAN_DISK`; `real_crash_during_move` runs on the disk `real_plan_engine` leaves and fails with "no partition at 1100 MB" if that test did not finish; `real_move_child` is a helper that does nothing without `DEWAKO_CHILD_MOVE` |
| `backup::real_backup_and_restore`, `real_benchmark` | `DEWAKO_BACKUP_DISK` (and `DEWAKO_BENCH_FOLDER`) |
| `backup::real_4kn_partitions_and_resume` | Makes its own virtual disks |
| `volresize::real_shrink_volume` | `DEWAKO_VOLUME`, `DEWAKO_MB`; the volume's disks must pass the guard |
| `iobench::real_clone_bench` | `DEWAKO_BENCH_SOURCE` (read only), `DEWAKO_BENCH_TARGET` |
| `gatecheck::step` | The integration harness: `GATE`, `GATE_DISK`, others; see `testing/gates/README.md`. Takes a disk by size and refuses non-disposable ones |

## Change disk attributes only (2)

`disks::real_disk_attributes` (virtual disk only, checks the model) and `disks::real_protect_disk`
(meant for physical media; sets and then undoes the offline and read-only attributes; the disk is
named by number and model).

## Read only or not destructive (15)

`backup::real_disk_plan`, `partition::real_check`, `overlapped::real_read_only`,
`speedtest::real_disk_read_only`, `iobench::real_read_bench`, `details::real_details`,
`tests::real_smart_all`, `disks::print_layout`, `probe_disk`, `time_disk_lists`,
`print_disposable`, `storage::analyze_all_disks`, `dump_ui_fixture`, `undelete::real_undelete_volume`,
`recovery::hidden_photorec_recovers_from_an_image` (runs the bundled tool against an image file).
They were not re-reviewed line by line in this round; they are intended to read only.

## Run in the final validation (round 9)

Through the guard, on new virtual disks: `real_partition_changes`, `real_native_changes`, `real_own_formats`, `real_resize`, `real_plan_engine`, `real_crash_during_move` (in a VM booted from the final ISO, test build, `DEWAKO_WINPE=0`); `real_exfat_resize`, `real_windows_disk_path` and `real_fast_clone` on installed Windows, because they use PowerShell storage commands that the recovery environment does not have (all three failed in the VM for that reason and passed on the host); `gatecheck::step` for every integration step. **Not run:** `real_disk_clone`, `real_partition_clone`, `real_extend_over_recovery`, `real_offline_copy`, `real_refs_extend`, `real_shrink_volume`, `real_backup_and_restore`, `real_benchmark`, `real_4kn_partitions_and_resume`, `real_clone_bench`, `real_exfat_rollback`, `real_move_child` (helper). That is 12 of the 22.

## Round 10: the remaining destructive tests

Each on new virtual disks, one at a time, stopping at the first failure.

| Test | Result |
|---|---|
| `real_disk_clone`, `real_partition_clone`, `real_extend_over_recovery` | Pass (installed Windows) |
| `real_offline_copy` | Failed on installed Windows at its starting check: the copy came up **online** because that host's disk policy is online-all, and the test expects it offline. Not changed. **Passed in the recovery VM** (see below) |
| `real_refs_extend` | **Blocked, not run:** Windows would not make a small ReFS volume ("The specified file system is not supported"); the test's own note asks for a Dev Drive of 50 GB or more, which is over the 16 GB limit of the guard |
| `real_shrink_volume` | Pass. The test prints the result instead of asserting it; the printed result was `Ok(())` |
| `real_backup_and_restore` | **Failed, intermittently:** "Read-back found a difference at byte N of the source" in 4 of 7 runs, including a build from before these fixes (`490fbef`); 3 runs passed. Stopped here. Cause found and fixed afterwards: see round 11 |
| `real_benchmark`, `real_4kn_partitions_and_resume`, `real_clone_bench`, `real_exfat_rollback`, `real_move_child` | **Not run**, because the run stopped at the failure above |

`real_offline_copy` in the recovery VM (final ISO, Secure Boot, new virtual disks): before it ran, the state was recorded: disk 1 (the original) online and write-protected, disk 2 (the copy) **offline**, write-protected, reported as a duplicate of disk 1. The app's own "allow writing" call then cleared the copy's write protection and left it offline. The test passed: creating was refused with the same-ID message, "bring online" gave the copy a new disk ID, its partition mounted with its file, and two partitions were created in the free regions. Nothing was forced: the host's disk policy was not changed. A test-only gate step (`offline-prep`) checks the precondition and refuses to start if it is not met.

## Round 11: `real_backup_and_restore`

The failure was the snapshot's own storage files, which Windows writes to while the snapshot
exists, so a second read of that region differs (`VSS_SNAPSHOT_STORAGE.md`). A live backup now stores
that region as zeros, found exactly and listed. With that change the test passed **30 of 30**
consecutive runs, each on a new virtual disk (it had failed 4 of 7 runs before, and about 1 in
10 on the builds compared). The five tests that the failure stopped (`real_benchmark`,
`real_4kn_partitions_and_resume`, `real_clone_bench`, `real_exfat_rollback`, `real_move_child`)
are **still not run**, and `real_refs_extend` is still blocked.

Two of the host runs of `real_backup_and_restore` also showed that the test must be run from `app/src-tauri` (it reads `src\backup` by a relative path).

## Not exercised at `15332f7` (older note)

Run on a virtual disk for the head `15332f7` or its fixes: the partition tests, the format and
resize tests, `real_plan_engine` (in a clean VM only), `real_crash_during_move` (clean VM),
`real_fast_clone`, the integration harness. **Not run for the fixes after `15332f7`:**
`real_plan_engine`, `real_crash_during_move`, `real_resize`, `real_exfat_resize`,
`real_fast_clone`, the clone tests, the backup tests, `real_refs_extend`, `real_shrink_volume`,
`real_extend_over_recovery`, `real_offline_copy`, `real_windows_disk_path`, the benchmarks.
The final validation plan (`PHASE_1_ACCEPTANCE.md`) runs them.

## Round 12: all ignored tests at `19bdf00` (2026-12-31 to 2027-01-02)

43 counted with `--list --ignored`; `usbdb::real_usb_database` (read only) was missing from the
lists above. **41 ran and passed; 2 did not.** Everything that writes ran on virtual disks in a VM.

| Where | Tests | Result |
|---|---|---|
| Full VM matrix | `real_vss_exclusion_covers_everything_that_changes`, `real_vss_backup_restore_validation`, `real_backup_and_restore` (10 runs), `real_4kn_partitions_and_resume`, `real_benchmark` | Passed (5) |
| VM, one at a time | `real_partition_changes`, `real_native_changes`, `real_own_formats`, `real_resize`, `real_exfat_resize`, `real_windows_disk_path`, `real_fast_clone`, `real_disk_clone`, `real_partition_clone`, `real_plan_engine`, `real_crash_during_move`, `real_move_child` (helper, nothing to do alone), `real_extend_over_recovery`, `real_exfat_rollback` (after a real interrupted resize), `real_shrink_volume` (prints its result: `Ok(())`), `real_clone_bench`, `real_disk_attributes`, `real_protect_disk` | Passed (18) |
| VM, read only | `real_disk_plan`, `real_check`, `overlapped::real_read_only`, `real_disk_read_only`, `real_read_bench`, `real_details`, `real_smart_all` (smartmontools not installed, so SMART output was not exercised), `print_layout`, `probe_disk`, `time_disk_lists`, `print_disposable`, `every_listed_disk_carries_its_windows_model`, `analyze_all_disks`, `dump_ui_fixture`, `real_undelete_volume` (4 of 4 files byte-exact) | Passed (15) |
| Development PC, read only | `real_usb_database` | Passed (1) |
| VM booted from the ISO | `gatecheck::step` (every gate scenario), `real_offline_copy` | Passed (2) |
| Not passed | `real_refs_extend`: **blocked**, Windows did not make a ReFS volume of a size the guard allows. `hidden_photorec_recovers_from_an_image`: **not run**, PhotoRec 7.2 was not present | 2 |

## The timing-test failure

`diskio::tests::auto_keeps_threads_unless_overlapped_is_clearly_faster` failed once, at its
first assertion, when the whole test run used parallel threads, and passed three times alone and
once in a serial run (274 passed).

* **What it does:** it feeds the copy-method chooser simulated trials that sleep for a fixed
  time, and expects the chooser to keep the thread method when every trial takes the same time.
* **Observed:** it failed once under parallel load and passed alone and serially.
* **Hypothesis, not proven:** the chooser measures wall time, so scheduler delay from other
  tests running in parallel can make one trial look slower and flip the choice. The test's own
  comment says jitter was already considered.
* **Impact:** a flaky test, not shown to be a product defect. Every earlier full run of the
  tests that the author made passed it in parallel. No product code involved changed in this round, so it is
  unlikely to be related to the fixes.
* **Proposed follow-up:** run it in a serial group or give the simulation a wider margin.
  Not done in this round.

## Added for the live-backup exclusion and its review (42 ignored tests now)

Both need `DEWAKO_BACKUP_DISK`, a new virtual disk with an NTFS, an exFAT and a FAT32 volume, and to be run from `app/src-tauri`; both take the disk through `disks::require_disposable`.

| Test | What it shows |
|---|---|
| `backup::real_vss_exclusion_covers_everything_that_changes` | Every captured cluster that changed while a snapshot existed lies inside the exclusions; no captured extent touches them |
| `backup::real_vss_backup_restore_validation` | A live backup lists its exclusions and labels the image; the restored volumes mount, their files match, `chkdsk` is clean, and two snapshot cycles on the restored NTFS volume leave it clean |

| `disks::every_listed_disk_carries_its_windows_model` | Reads only: every disk of the layout carries `windows_model`, and a disk that answers reports a non-empty one |

See `VSS_SNAPSHOT_STORAGE.md` for the results.
