# WinPE source protection: findings, fix and evidence (2026-12-17)

Branch `fix/winpe-source-protection` from `main` `8825c1f`. Code and ISO: commit `a5abba0`. Local only: not pushed or merged. Phase 2 not started.

## The defect

Booting the recovery ISO (built from `59531c7`) changed NTFS volumes with the app never opened, under UEFI and BIOS. 32 clusters of a 300 MB test volume were written, and two of three deleted files were lost.

Owners of the changed clusters (`fsutil volume querycluster` on the booted copy, attached read-only):

| Clusters | Owner |
|---|---|
| 9 | `\$Extend\$RmMetadata\$Repair:$Verify` |
| 9 | `\$Extend\$RmMetadata\$Repair:$Corrupt` |
| 7 | `\$LogFile` |
| 5 | `\$MFT` |
| 1 | `\$BitMap` |
| 1 | root directory index |

So the writer is the NTFS driver of Windows PE as it mounts the volume. A boot image whose `startnet.cmd` ran neither `wpeinit` nor the launcher still changed the volume.

| Boot image variant | Test disk after boot |
|---|---|
| stock, no `wpeinit`, no launcher | NTFS partition changed |
| `mountmgr\NoAutoMount=1` | byte-identical (launcher listing only; anything that opens a volume would still mount it) |
| `partmgr\Parameters\SanPolicy=3` | byte-identical, disks offline and read-only |

## The fix

1. The media build sets `SanPolicy=3` (offline all) in the boot image and fails if it cannot.
2. The launcher, the storage window and `dsb` bring each offline disk online **write-protected** (non-persistent disk attributes). A disk that cannot be protected stays offline.
3. Writing needs a confirmation: "Allow writing..." on the Disks page, the log-folder prompt, the recovery destination question, or `dsb allow-writing N`. It lasts until restart. Restore, clone, partition and backup-destination actions refuse a protected disk and say where to allow it.
4. A saved file from reused space is no longer reported as recovered; files the drive's records cannot vouch for are counted; each copy is read back and compared, and removed if it differs.
5. A volume Windows cannot read is listed as "CANNOT BE SEARCHED" with the reason, cannot be searched or saved to.

## Results

Test disk: GPT, FAT32 (3), exFAT (2, one without a bitmap), NTFS (2), each with deleted files; destination disk with two NTFS volumes. "Identical" is the SHA-256 of the whole VHDX before and after; it covers all file-system metadata and deleted content.

| Run | Firmware | Source disk |
|---|---|---|
| boot only | UEFI + Secure Boot | identical |
| boot only | BIOS | identical |
| app open, nothing confirmed | UEFI + Secure Boot | identical |
| app open, nothing confirmed | BIOS | identical |
| every volume searched and recovered | UEFI + Secure Boot | identical; 11 of 11 files match their originals |
| both prompts declined, then searches and recoveries | BIOS | identical; 7 of 7 files match |
| whole-disk backup of the source to the other disk, chunk-verified | UEFI + Secure Boot | identical |
| recovery from the disk the old ISO had damaged | UEFI + Secure Boot | unchanged; "2 of them came from reused space and are probably not the original" |

SHA-256:

| Item | Value |
|---|---|
| ISO | `d7d60d8a903be8543741ca20cdae29ff6f7f51a99897704c617215e3681194d1` |
| source disk, UEFI runs | `2D06E9D82B538093200636CDE4001BCF7A98A401134C942B1393F501423AE663` |
| source disk, BIOS recovery run | `E89589033055C7C4EA3BFE05C818868836BB4DB318B6230EBC373BE33900711A` |

Tests at `a5abba0`: `app` 247 passed, 35 ignored, plus the timing test; `winpe` 25 passed, 1 ignored; Node 37; front-end build passed. The 9 wait tests passed, and `testing/undelete-check.ps1` on Windows-written volumes gave: NTFS 45/45, exFAT 45/45, FAT32 40 "good" and 2 "unverified" correct, 1 fragmented file wrong and flagged, 2 not listed, 0 wrong marked "good".

## Commands

Scripts, logs, screenshots and the ISO are in `recovery\out\fix-source-protection\` (not in git).

```powershell
.\recovery\Build-DewakoSuiteMedia.ps1 -OutputDir <dir> -WorkDir <dir>
pwsh -File make-test-disks.ps1                  # in an empty folder with nobitmap.py
pwsh -File flow.ps1 -Name boot-uefi             # add -Generation 1 for BIOS, -Open, -Keep
pwsh -File dump.ps1 <vhdx> 7 ntfs.bin; python diff.py before.bin after.bin changed.txt
fsutil volume querycluster X: <cluster> ...
cargo test --locked --manifest-path winpe/Cargo.toml
cargo test --locked --manifest-path app/src-tauri/Cargo.toml -- --skip auto_keeps_threads_unless_overlapped_is_clearly_faster
node --test tests/*.test.ts                     # in app/
```

The scripts hold the paths of the session that ran them; adjust before reuse.

## Limits and remaining risks

* **Removable media are not protected.** Windows' SAN policy does not apply to USB sticks and memory cards, so NTFS or other volumes on them can still be written at boot. Hyper-V cannot present removable disks, so this was not tested. Treat it as open.
* A volume mounted write-protected that was not cleanly shut down, or a hibernated Windows, may fail to mount; it is then shown as unreadable. Not tested.
* Not tested: physical hardware, hot-plugged disks, a USB boot stick, restore, clone, partition changes, `chkdsk` repair, BitLocker unlock, Storage Spaces and dynamic disks, `dsb` in the VM.
* The read-back comparison can be served from Windows' cache, so it does not prove the destination medium holds the bytes.
* "good" still comes from the drive's records, not from knowing the original content.
* The launcher no longer reuses a log folder from an earlier session by itself on a protected disk.
* The desktop app on installed Windows is not protected by this: the running Windows mounts and writes its own disks.
* `recovery/winpe/README-RECOVERY.txt` does not yet describe write protection.
