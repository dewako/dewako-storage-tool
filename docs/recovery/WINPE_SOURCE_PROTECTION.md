# WinPE source protection: findings, fix and evidence (2026-12-17)

Branch `fix/winpe-source-protection` from `main` `8825c1f`. Opened as pull request #3 at `ffcbb44`. This update (code and ISO: `a384c0f`; later commits change only this file) is local until the owner approves a push. Nothing is merged. Phase 2 not started.

## The defect

Booting the recovery ISO built from `59531c7` changed NTFS volumes with the app never opened, under UEFI and BIOS, and destroyed two of three deleted test files. The writer is Windows PE's NTFS driver as it mounts the volume (`\$Extend\$RmMetadata\$Repair`, `\$LogFile`, `\$MFT`, `\$BitMap`, the root index). A boot image with no `wpeinit` and no launcher still wrote. `NoAutoMount=1` and `SanPolicy=3` each left the test disk byte-identical.

## What is fixed

1. The media build sets `SanPolicy=3` in the boot image and fails if it cannot: disks start offline.
2. The programs bring each disk online **write-protected**, and check that it says so.
3. Fail closed: a disk that cannot be confirmed write-protected is left offline; one that cannot be taken offline either has its volumes left out of every list and is shown as read-only, so nothing opens or offers to write to it.
4. Writing needs a confirmation (Disks page, log folder, recovery destination, `dsb allow-writing N`); it lasts until restart and is recorded for that device: the device object Windows made when it arrived, its media change count, serial and size. The person is asked about one device; if it was replaced meanwhile, the unlock is refused. Volumes are remounted and checked, and one that cannot be asked is not taken to be writable.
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
| Interrupted jobs (continue, exFAT rollback, "bring the disk online") | the allowance (`write_allowed`, added after the independent review below) and the kernel's read-only attribute | yes, round 4 (see `PHASE_1_CLOSURE.md`) |
| `dsb` | same start-up protection; `allow-writing` asks for typed ALLOW | no |
| Command prompt, BitLocker tools, bundled diagnostic tools | kernel read-only attribute only (see below) | no |

## Review of pull request #3 and what was done about it

| Finding | Result |
|---|---|
| P1: write permission could pass to replacement media (number reused, blank or equal serial) | **Confirmed and fixed.** On the test host three different virtual disks all came up as disk 5 with a blank serial and the same size, so the old key was identical. The allowance now names the device object (`\Device\Harddisk5\DR350`, a new one for every arrival, and it survives offline/online), the media change count (so a card swapped inside one reader differs), serial and size. A disk whose device or count cannot be read cannot be allowed. Unlocking is refused if the disk is no longer the one the person was asked about. In the Hyper-V VM every swap produced a new device object and the new disk arrived offline and read-only |
| P1: SET_DISK_ATTRIBUTES `Version` should follow the documentation | **Not applied: it would break protection.** Microsoft's page says `sizeof(GET_DISK_ATTRIBUTES)` (16). Windows 11 build 26300 rejects 16 with "The parameter is incorrect" (error 87) and accepts only 40, the size of the structure passed (also tried 0, 24, 32). `Version` stays 40; `real_disk_attributes` sets and clears both attributes on a virtual disk and records the rejection of 16. Not run on other Windows builds |
| P2: non-Windows `Scan` initializer lacked `hidden` | **Fixed.** The app cannot be built for Linux here (the Tauri crates need GTK), so the stub was compiled on Windows: it fails with "missing field `hidden`" without the fix and compiles with it |
| P2: the allowance file could lose updates | **Fixed.** One empty file per allowance, named by it; nothing is rewritten. Test: six processes and four threads write 501 allowances at once and none is lost; the old read-modify-write version fails it |
| P2: a failed volume query counted as writable | **Fixed**, with a separate answer for "no file system mounted" (RAW, BitLocker-locked). Also fixed the same mistake in the disk check: a failed writability query counted as "write-protected". Only the read-only attribute or error 19 confirms protection |
| Found while testing | A disk Windows had confirmed protected could still answer "writable" for a moment and was not labelled read-only; confirmed protection now counts, so the engine's read-only checks see it |

## Test results (code at `a384c0f`)

* `app` 261 passed, 37 ignored, plus the timing test; `winpe` 25 passed, 1 ignored; Node 37; front-end build; 9 wait tests. The suites ran with `TEMP` and `LOCALAPPDATA` pointed at a new folder, and new build folders.
* Windows integration: `real_disk_attributes` on a new virtual disk passed; `real_protect_disk` on the SD card passed again (protected, offline accepted, released, as before).
* `testing/undelete-check.ps1` (Windows-written volumes, read-only attach, the modified recovery writer): NTFS 45/45, exFAT 45/45, FAT32 40 "good" and 2 "unverified" correct, 1 fragmented file wrong and flagged, 2 not listed, 0 wrong marked "good".

VM runs with the final ISO. Source disk: GPT, FAT32 (3), exFAT (2), NTFS (2) with deleted files. "Identical" is the SHA-256 of the whole VHDX.

| Run | Firmware | Source disk | Files |
|---|---|---|---|
| boot only | UEFI + Secure Boot | identical | |
| boot only | BIOS | identical | |
| app open, nothing confirmed | UEFI + Secure Boot | identical | |
| app open, nothing confirmed | BIOS | identical | |
| test variant: disks arrive online and writable (`SanPolicy=1`, automount off) | UEFI | identical; app made them read-only | |
| decline, then recoveries from all volumes | UEFI + Secure Boot | identical | 11 of 11 match |
| decline, then recoveries from all volumes | BIOS | identical | 11 of 11 match |
| disk unlocked, then replaced by a different disk of the same size, twice; and replaced while the question was open | UEFI + Secure Boot | identical; the replacement came up read-only each time; the unlock was refused when asked about another disk | the three swapped-in disks have the same whole-disk SHA-256 before and after |

Clone, backup, restore and partition creation were exercised on the previous ISO (`5741ef63`) and not repeated on this one; the code they use was not changed by this round.

SHA-256:

| Item | Value |
|---|---|
| ISO (`a384c0f`) | `ba3ca1bdc04542add9ddcf2c343cb01e0646f8099853e3fafc8ecdfc863bbea0` |
| earlier ISO (`5741ef63`), kept | `0b9f738e17f3b7370b69f52d854b90a3984f4480c0ee34ea30c125af1d0a6aa8` |
| swapped-in disk A / C (blank) | `D4DC75E156580BFE73BA5B3B02427D23BDCFD50D6BEDFCFF7D36D67469377382` |
| swapped-in disk B (data) | `D081AE2F7814C60A6E4A243AE074487120090B257F3EECB0713B0957DA5F5BF3` |
| source disk, before and after every run above | `2D06E9D82B538093200636CDE4001BCF7A98A401134C942B1393F501423AE663` |

## Removable card (real hardware, on the installed Windows 11, not WinPE)

A 16 GB SDHC card in a Realtek reader, with the owner's permission. It was not formatted.

* The protection code (`real_protect_disk`) returned `Protected`; Windows accepted read-only **and** offline on this card; a file write was then refused ("The media is write protected"); release restored it.
* The owner's one file has the same SHA-256 before and after. The whole-card hash was taken before only.
* One 1-byte file of mine, `E:\DewakoTest-write.txt`, remains on the card: a first probe refused to run (wrong model name), so the write test found no protection.

## Defects found and fixed in the previous round

1. After "allow writing", NTFS kept the volume mounted read-only, so saving still failed.
2. Two blank disks of one size shared an ID: allowing one allowed both.
3. The unlock was tied to the partition table's ID, which a clone or restore rewrites: a refresh could re-protect the target.

An earlier version of this file said Windows' SAN policy does not cover removable media. I had no source for that; Microsoft's WinPE SAN policy page does not mention removable media either way.

## What remains unsafe or unverified

* **USB sticks and memory cards at boot.** Whether WinPE's policy keeps them offline is not known: no VM can present a removable disk, and this ISO was not booted on a physical PC. If one is mounted before the launcher runs, NTFS on it can already have been written.
* A disk that stays writable can still be written by tools the person starts (command prompt, `manage-bde`, bundled diagnostics) if Windows has given its volume a letter.
* The kernel attribute is non-persistent and can be cleared by `diskpart`.
* **Disk identity relies on Windows giving every arrival a new device object name.** That is observed (device object numbers rose with every arrival on the test host and in every swap in the VM) but not documented. The media change count covers a card swapped inside one reader, and was checked to stay 0 across offline/online, but a physical hot-swap of a SATA or USB disk was not tested.
* Not tested: any physical PC, USB boot stick, USB drive enclosures, BitLocker, dynamic disks, Storage Spaces, dirty or hibernated NTFS, 4K-sector disks, `chkdsk`, `dsb` and interrupted-job resume under protection, PhotoRec.
* The read-back check can be served from cache.
* The desktop app on installed Windows is not covered.
* Only I have reviewed this code, and the bot's review of this pull request did not run (its monthly limit was used up); the five findings above came from a review the owner supplied.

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
pwsh -File testing\undelete-check.ps1 -Work <dir>   # its last line deletes <dir>, disks included
cargo test --locked --manifest-path winpe/Cargo.toml
cargo test --locked --manifest-path app/src-tauri/Cargo.toml -- --skip auto_keeps_threads_unless_overlapped_is_clearly_faster
$env:DEWAKO_TEST_DISK='2'; $env:DEWAKO_TEST_MODEL='CardReader'; cargo test --manifest-path app/src-tauri/Cargo.toml --lib real_protect_disk -- --ignored --nocapture
node --test tests/*.test.ts                     # in app/
```

## Independent review of the write paths (round 3)

A separate reviewer read the code (nothing was run). Each claim was checked against the code before acting.

| Finding | Result |
|---|---|
| P1: "Bring the disk online" (Partitions) brought an offline disk online writable | **Confirmed and fixed.** `native::bring_online` now requires the allowance for that device (`disks::write_allowed`). A disk that protection left offline is also shown read-only until allowed (`needs_allowance`), so the page refuses it first |
| P2: a disk whose query returned nothing was dropped and its volumes stayed open | **Confirmed and fixed.** `protect::closed_set` also closes any disk that volumes name but that is not in the list. Unit-tested |
| P2: journal recovery (`restore-entry`, `resume`) and exFAT rollback wrote with no gate beyond the kernel attribute; this document said "engine checks" | **Confirmed and fixed.** Both now need the allowance; "verify" and "dismiss" do not write. The old wording was unsupported |
| P2: the installed-Windows app has no source protection | **True, by design and not changed.** There is no SAN policy or read-only mount outside the recovery environment. See the limitations in `PHASE_1_CLOSURE.md` |
| P2: the app's own disk id (serial, size, signature) can collide for blank disks | **True, not changed.** WinPE uses the stronger device identity; the installed app does not |
| P3 items (`is_winpe()` false disables filtering; command prompt and `manage-bde` touch hidden volumes; races between letter mask and scan; allowance recorded before the disk is made writable) | **Noted, not changed.** Recorded as limitations |
| Open questions the reviewer could not answer from code | Whether opening a volume with access 0 mounts it, whether a lock on a source volume writes, and whether WinPE keeps removable media offline remain **unverified**; see `PHYSICAL_VALIDATION.md` |

Round 4 ran the new gates through real operations in a VM; see `PHASE_1_CLOSURE.md`, which also records a defect found there: a duplicate disk is not listed once protection has brought it online.

## Disks sharing a disk ID (round 5)

A disk and its copy cannot both be online. Brought online while write-protected, the second is shown by Windows with no size and no partitions (error 19), so protection keeps it **offline and read-only** instead; `protect::held_for_twin` decides by partition style and disk ID alone, never by serial or size. It becomes writable only after the person allows writing to that very device, and comes online only through "Bring the disk online", which gives it a new ID. This supersedes the round 4 note that a duplicate is not listed. Tests, results and limitations: `PHASE_1_CLOSURE.md`, round 5.

## Three different things that stop a write (round 6)

Earlier sections call several of these "guards" or "gates". They are not equally strong.

| Layer | What it is | What it is not |
|---|---|---|
| UI checks (`is_protected`, shown read-only, confirmations) | What the screens refuse to start | Not protection: they judge a listing taken earlier |
| Windows enforcement (SAN policy "offline all", the read-only attribute) | The kernel refuses writes to a disk that carries the attribute. In the Hyper-V VM a hot-plugged disk arrived offline **and** read-only | Not guaranteed for every medium. Offline alone does not stop raw writes. Unverified on physical USB sticks and cards |
| Backend authorization (`disks::authorize`) | Each handle that writes is checked, where it is opened, against the device that handle is on. A handle cannot move to a replacement | Does not bind tools that take only a name (below) |

Until round 6 the third layer did not exist for clone, restore or partition changes: they checked a layout snapshot and then opened the disk by number. Those paths relied on Windows enforcement alone.

**Bound to the handle:** the raw writes of clone (including the overlapped writer's second handle), partition clone and restore; partition table writes (create, delete, format, resize, split, bring online, journal recovery); exFAT resize and rollback; and NTFS shrink and extend (through the volume handle).

**Checked by name just before, not bound:** `chkdsk /f`, volume labels, and the destination folders of backup (start and continue), imaging, recovery and the speed test. Between the check and the tool opening the name a replacement is stopped only by Windows enforcement; backup archives and images are re-checked about every five seconds while they are written, and recovered files before each file. NTFS, exFAT and FAT32 are written by the app's own writer, which is bound; Windows' formatter (`FormatEx`) is not used in the recovery environment (a logical MBR partition cannot be formatted there). An earlier version of this section wrongly said `FormatEx` wrote NTFS on create and format.

**Refused in the recovery environment:** changes through Windows' PowerShell storage service (including ReFS extension) and the `partition_tool` defragment action.

**Not gated:** logs, journals and saved reports are ordinary file writes; the temporary virtual disk of a "smaller disk" restore is allowed by the app itself after it attaches it; installed Windows has no backend authorization.

A disk the person separately allowed is authorized: the gate answers "was this device allowed", not "is this the device the screen showed".

## Media changes and the app's own disks (round 7)

A memory card swapped inside one reader keeps the device, so an open, authorized handle stays. The app's own raw writes and volume resizes compare the drive's media change count with the one recorded for that handle and stop when it differs or cannot be read. `FormatEx` is checked just before it starts; `chkdsk /f`, volume labels, unhiding volumes (authorized by disk number) and files written to destination folders are not checked. This narrows the window but does not close it: a swap between the check and the write is not seen, and whether Windows counts a swap on real readers is **untested**. The runs simulated it by recording a different count.

The app's own temporary virtual disk (restore test, smaller-disk restore) arrives offline and read-only in the recovery environment like any disk. The app now makes it writable, only if Windows says it is a virtual disk.

