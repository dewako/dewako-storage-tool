# Final review findings, reassessed by consequence

Review of `15332f7` by its author (not independent). Severity is what an unintended write would
cost if the gap were hit, not how likely it is. Written before any code was changed for it.

* **Critical:** can wipe a disk the person never meant to touch.
* **High:** can write to a medium or volume that was not authorized; files can be lost.
* **Medium:** can change partition or volume metadata that was not authorized.
* **Low:** writes nothing by itself; misleads a reader.

Numbers are those of the review.

## 7. Destructive tests are not isolated from real disks: Critical (was Low)

**Affected operations:** ignored tests that erase the disk or volume named in an environment
variable. `real_partition_changes`, `real_native_changes`, `real_offline_copy`,
`real_windows_disk_path`, `real_own_formats`, `real_resize`, `real_disk_clone`,
`real_partition_clone` and `real_shrink_volume` check nothing. The others only check that the
model contains "Virtual Disk", which a large virtual disk holding real data also passes. The
review named only the first; the gap is wider.

**Remediation:** one guard, called before the first write, that accepts only a disk whose model
is `Msft Virtual Disk`, is at most 16 GB and is not the system disk; for a volume, every disk
it is on. The older model-only checks may stay; the guard is the stricter one.

**Acceptance:** every destructive ignored test takes its disk or volume through the guard; unit
tests show a physical disk, the system disk, a large virtual disk and a storage space are
refused; a read-only probe on a machine with physical disks accepts none.

## 1. Some writes are checked for a changed medium only once, or not at all after a step: High

**Affected operations:** the app's own file-system writer (create, format), partition-table
conversion after a clone, finishing a clone, boot-settings updates.

**Remediation:** give those writers a wrapper that checks before every write.

**Acceptance:** those four paths write only through a per-write check; with a simulated change
create and format are refused and the disk is unchanged.

## 4. The recorded media count belongs to the device, not to the handle: High

**Affected operations:** every raw write. Allowing a new card while an older operation still
holds its handle replaces the record, and the older operation would write to the new card.

**Remediation:** record device and count for each authorized handle, and copy the record only
when the app duplicates that handle.

**Acceptance:** a unit or device test shows an old handle is still refused after another handle
on the same device records a newer count.

## 5. The media check lets a write through when it cannot tell: High

**Affected operations:** every raw write. A handle with no record, or whose device name Windows
will not give, is written to.

**Remediation:** in the recovery environment refuse unless the handle has a record and device
and count both match. Handles that write must therefore be authorized handles, including those
to the app's own temporary virtual disks.

**Acceptance:** unit tests for each missing value; every write operation still succeeds on an
allowed disk in the recovery environment.

## 3. The documents say every write path is checked: High (the gap behind the text)

**Affected operations:** `chkdsk /f`, volume labels and files written to destination folders; they
open by name. The review also named Windows' `FormatEx` for NTFS create and format, which was
wrong: the app writes NTFS itself. `FormatEx` is reached only to format a logical MBR partition
where it is.

**Remediation:** check the disk handle's medium immediately before `FormatEx` (done), then do not use
`FormatEx` in the recovery environment at all; re-check file destinations while they are
written; correct the text. The rest cannot be bound with these Windows interfaces and stays a
stated limitation.

**Acceptance:** the text names what is not checked. The remaining window is reported as open.

## 6. Unhiding volumes is authorized by disk number: Medium (was Low)

**Affected operations:** the step after a converting clone that changes volume attributes.

**Remediation:** correct the text. The volume handle is asked which disk it is on and that disk
is authorized by number; it is not proof against a replacement in between. No code change.

**Acceptance:** the documents no longer call this bound to the handle.

## 2. The closure document is out of date: Low

**Affected operations:** none directly; a reader may rely on wrong statements, including that
`real_crash_during_move` failed on the host machine. It did not fail on its own: it needs the
disk `real_plan_engine` leaves, and reported "no partition at 1100 MB".

**Remediation and acceptance:** the closure document and PR description state the head, the
tests actually run on it, and separate observations from guesses.

## Observations and hypotheses

| Observed | Not established |
|---|---|
| A test run that keeps many test disks can fill the host's system drive. The scripts used for these checks now stop before a step when free space is low | |
| `real_plan_engine` passed in the morning of one test day and failed later that day on one host without a restart, also with a build from before these fixes; it passed in a clean VM. Locking the just-shrunk NTFS test volume failed ("Files on Z: are open"). `real_crash_during_move` needs the disk that test leaves and stopped at "no partition at 1100 MB" | What holds the volume open. A scanner or indexer is a guess. A follow-up is to retry the lock briefly and report which program holds it |

## Results

| # | Changed | Evidence against the acceptance line | Still open |
|---|---|---|---|
| 7 | One guard (`disks::require_disposable`) in front of every destructive ignored test found | Unit test of the rule; probe refused four physical disks; accepted disks used in a VM and on the host | A small virtual disk holding real data passes. Scripts in `testing/` have their own guards and were not changed |
| 1 | `disks::Checked` around the file-system writer, conversion, clone finishing and boot settings | Create and format refused with a simulated change, disk identical | The other two paths were not provoked |
| 4, 5 | Record per handle (`protect::Records`), refuses anything unknown; duplicates copy it | Unit tests for both; all write operations above still succeed when allowed | A swap between the check and the write is not seen. Real readers untested |
| 3 | `FormatEx` refused in the recovery environment; destinations re-checked while written; text corrected (the earlier text wrongly put NTFS create and format on `FormatEx`) | Unit tests | `chkdsk /f`, labels and file destinations are still opened by name |
| 6 | Text only | | Unhiding is authorized by disk number |
| 2 | Closure document and PR description | | |

While fixing 5, the temporary disk used to browse a backup turned out not to be made writable in the recovery environment (the same defect as round 7 number 1). It is now; browsing was not run there.
