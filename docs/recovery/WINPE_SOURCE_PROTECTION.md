# WinPE source protection: findings, fix and evidence (2026-12-17)

Branch `fix/winpe-source-protection` from `main` `8825c1f` (unchanged when last checked). Code and ISO: commit `5741ef63`; later commits change only this file. Local only: not pushed or merged. Phase 2 not started.

## The defect

Booting the recovery ISO built from `59531c7` changed NTFS volumes with the app never opened, under UEFI and BIOS, and destroyed two of three deleted test files. The writer is Windows PE's NTFS driver as it mounts the volume (`\$Extend\$RmMetadata\$Repair`, `\$LogFile`, `\$MFT`, `\$BitMap`, the root index). A boot image with no `wpeinit` and no launcher still wrote. `NoAutoMount=1` and `SanPolicy=3` each left the test disk byte-identical.

## What is fixed

1. The media build sets `SanPolicy=3` in the boot image and fails if it cannot: disks start offline.
2. The programs bring each disk online **write-protected**, and check that it says so.
3. Fail closed: a disk that cannot be confirmed write-protected is left offline; one that cannot be taken offline either has its volumes left out of every list and is shown as read-only, so nothing opens or offers to write to it.
4. Writing needs a confirmation (Disks page, log folder, recovery destination, `dsb allow-writing N`); it lasts until restart and is recorded per disk (number, serial, size). Volumes are remounted and checked.
5. A file from reused space is not reported as recovered; unverifiable files are counted; each copy is read back.
6. A volume Windows cannot read is marked "CANNOT BE SEARCHED" with the reason.

## Audit of writing paths

| Path | Guard on a protected disk | Tested in the VM with the final ISO |
|---|---|---|
| Disk mounting | offline at boot, then online read-only | yes |
| Log folder and journals | confirmation; no automatic reuse (the write fails) | declined on the source and destination; accepted |
| Recovery to another disk | destination question includes the unlock; same disk refused | declined and accepted |
| Backup | destination must be writable; source only read and locked | accepted (chunk-verified) |
| Restore | refused until allowed; engine also refuses read-only | refused onto the source; accepted onto a spare disk |
| Clone | refused until allowed; engine also refuses read-only | refused; declined; accepted |
| Partition changes | refused until allowed; engine and planner refuse read-only | create: declined and accepted |
| `chkdsk` repair | refused until allowed | no |
| Interrupted jobs (continue) | engine checks and the kernel's read-only attribute | no |
| `dsb` | same start-up protection; `allow-writing` asks for typed ALLOW | no |
| Command prompt, BitLocker tools, bundled diagnostic tools | kernel read-only attribute only (see below) | no |

## Test results (commit `5741ef63`)

* `app` 253 passed, 36 ignored, plus the timing test; `winpe` 25 passed, 1 ignored; Node 37; front-end build; 9 wait tests.
* `testing/undelete-check.ps1` (Windows-written volumes, read-only attach, the modified recovery writer): NTFS 45/45, exFAT 45/45, FAT32 40 "good" and 2 "unverified" correct, 1 fragmented file wrong and flagged, 2 not listed, 0 wrong marked "good".

VM runs with the final ISO. Source disk: GPT, FAT32 (3), exFAT (2), NTFS (2) with deleted files. "Identical" is the SHA-256 of the whole VHDX.

| Run | Firmware | Source disk | Files |
|---|---|---|---|
| boot only | UEFI + Secure Boot | identical | |
| boot only | BIOS | identical | |
| app open, nothing confirmed | UEFI + Secure Boot | identical | |
| app open, nothing confirmed | BIOS | identical | |
| test variant: disks arrive online and writable (`SanPolicy=1`, automount off) | UEFI | identical; app made them read-only | |
| declines, recoveries, hot-plugged disk, clone, backup, restore, partition | UEFI + Secure Boot | identical | 11 of 11 match |
| decline, then recoveries | BIOS | identical | 11 of 11 match |

SHA-256:

| Item | Value |
|---|---|
| ISO (`5741ef63`) | `0b9f738e17f3b7370b69f52d854b90a3984f4480c0ee34ea30c125af1d0a6aa8` |
| source disk, before and after every run above | `2D06E9D82B538093200636CDE4001BCF7A98A401134C942B1393F501423AE663` |

## Removable card (real hardware, on the installed Windows 11, not WinPE)

A 16 GB SDHC card in a Realtek reader, with the owner's permission. It was not formatted.

* The protection code (`real_protect_disk`) returned `Protected`; Windows accepted read-only **and** offline on this card; a file write was then refused ("The media is write protected"); release restored it.
* The owner's one file has the same SHA-256 before and after. The whole-card hash was taken before only.
* One 1-byte file of mine, `E:\DewakoTest-write.txt`, remains on the card: a first probe refused to run (wrong model name), so the write test found no protection.

## Defects found and fixed during this round

1. After "allow writing", NTFS kept the volume mounted read-only, so saving still failed.
2. Two blank disks of one size shared an ID: allowing one allowed both.
3. The unlock was tied to the partition table's ID, which a clone or restore rewrites: a refresh could re-protect the target.

An earlier version of this file said Windows' SAN policy does not cover removable media. I had no source for that; Microsoft's WinPE SAN policy page does not mention removable media either way.

## What remains unsafe or unverified

* **USB sticks and memory cards at boot.** Whether WinPE's policy keeps them offline is not known: no VM can present a removable disk, and this ISO was not booted on a physical PC. If one is mounted before the launcher runs, NTFS on it can already have been written.
* A disk that stays writable can still be written by tools the person starts (command prompt, `manage-bde`, bundled diagnostics) if Windows has given its volume a letter.
* The kernel attribute is non-persistent and can be cleared by `diskpart`.
* Not tested: any physical PC, USB boot stick, USB drive enclosures, BitLocker, dynamic disks, Storage Spaces, dirty or hibernated NTFS, 4K-sector disks, `chkdsk`, `dsb` and interrupted-job resume under protection, PhotoRec.
* The read-back check can be served from cache.
* The desktop app on installed Windows is not covered.
* Only I have reviewed this code.

## Noticed, not changed

* A "Smart" clone copies used space only, so deleted files are not on the clone.
* A restore whose verification fails shows the raw result as JSON (seen with the deliberately damaged exFAT volume; no data mismatches).
* The archive description on the Restore page is clipped.
* `recovery/winpe/README-RECOVERY.txt` does not describe write protection.

## Commands

Scripts, logs, screenshots and the ISO are in `recovery\out\fix-source-protection\` (not in git). The scripts hold the paths of the session that ran them.

```powershell
.\recovery\Build-DewakoSuiteMedia.ps1 -OutputDir <dir> -WorkDir <dir>
pwsh -File make-test-disks.ps1
pwsh -File flow.ps1 -Name boot-uefi             # -Generation 1 for BIOS; -Open; -Keep
pwsh -File variant.ps1 -Name uncovered -SanPolicy 1 -NoAutoMount   # test-only ISO
pwsh -File testing\undelete-check.ps1 -Work <dir>
cargo test --locked --manifest-path winpe/Cargo.toml
cargo test --locked --manifest-path app/src-tauri/Cargo.toml -- --skip auto_keeps_threads_unless_overlapped_is_clearly_faster
$env:DEWAKO_TEST_DISK='2'; $env:DEWAKO_TEST_MODEL='CardReader'; cargo test --manifest-path app/src-tauri/Cargo.toml --lib real_protect_disk -- --ignored --nocapture
node --test tests/*.test.ts                     # in app/
```
