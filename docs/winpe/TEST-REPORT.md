# WinPE recovery environment – test report

## Release status: BOOTABLE PROTOTYPE

The ISO boots on UEFI with Secure Boot on and on BIOS, in Hyper-V virtual machines. The
launcher, logging, the `dsb` console (backup, verify, restore) and three of the five
diagnostic tools work there. **The graphical storage app does not run in WinPE** (below),
so clone and partition operations are not available in the recovery environment. It
has not been tested on physical hardware. It is not production-ready.

> **Newer build, 2026-12-13.** The native storage window now has the planner, file recovery and
> the desktop app's look. Results: [below](#build-of-2026-12-13). The table that follows is the
> build of 2026-12-08; lines 5 and 5b and "Not tested" on partition operations are outdated.

## Build tested (2026-12-08)

| Item | Value |
|---|---|
| ISO | `Dewako_Storage_Suite_WinPE_x64.iso`, 570,765,312 bytes |
| ISO SHA-256 | `e987c49474df995f65d41639666a027672be41877385abad243b292e87cfaf70` |
| boot.wim | 513,397,374 bytes, `94a34f91dde3fa9be622ad418ad559fb2e6cfa85175d0674cc58e27b7fb7d09a` |
| DewakoStorageSuite.exe | `7edbb2aa78fc75113ac1c069be087eab6a6047673ea6c875b6462e3217d8ee72` |
| dsb.exe | `44a1fbabdd8f5c6c92792aade0c94b481b2344363bdc5ad2bff286f7d1134cdc` |
| DewakoLauncher.exe | `cb2f0ad726f9edfcc6e10549b60b87552cb75d055ca5933633f8d35e23859322` |
| Diagnostic tools | byte-identical to `Desktop Tools\` (hashes in `build-info.json`) |
| ADK / WinPE add-on | 10.1.28000.3481; WinPE build 28000.1 |
| Optional components | WMI, NetFx, Scripting, PowerShell, StorageWMI, SecureStartup, EnhancedStorage |
| WebView2 on the media | none (it cannot run in WinPE) |
| UEFI boot | 2011-signed boot manager, no "press any key" prompt |
| Source | commit after `570db4a` (this report's commit) |

The first ISO of the day (1.5 GB, with WebView2, with the boot prompt) was also booted:
results below marked *first ISO*.

## Test machines

Hyper-V on the build PC. Only virtual disks, created for the test and deleted afterwards:

* `DewakoSuite-Test-UEFI`: Generation 2, Secure Boot on (Microsoft Windows template),
  4 GB RAM, 2 CPUs, no network. Disks: TestSource (8 GB GPT: NTFS with 200 random files
  and a 2.5 GB random file, exFAT), TestTarget (10 GB, blank), TestData (16 GB NTFS, logs
  and archives).
* `DewakoSuite-Test-BIOS`: Generation 1 (BIOS), 4 GB RAM, no disks.

## Results

| # | Test | Result |
|---|---|---|
| 1 | UEFI + Secure Boot boot | **passed**. First ISO: only with a key pressed at "Press any key to boot from CD or DVD"; without it the firmware reported "The boot loader failed". Current ISO boots by itself |
| 2 | BIOS boot (Gen 1) | **passed** (key pressed at the BIOS CD prompt, which etfsboot always shows) |
| 3 | Launcher starts by itself, facts | passed: UEFI/BIOS, Secure Boot on/unknown, 4094 MB, the three virtual disks, no Windows found |
| 4 | Log folder: choose E:, write test, `session-start` and `launch` lines in `E:\DewakoSuite\logs\dewako-2026-12-08.jsonl` | passed; after reboots the folder was found again by itself (its letter had changed to G:) |
| 5 | Storage app (WebView2 GUI) | **failed** (first ISO, with the WebView2 runtime on the media): exits with code 255 and no window. WebView2's browser process starts, creates its Crashpad folder and exits. WinPE lacks `dxgi.dll`, `d3d11.dll`, `dcomp.dll`, `d2d1.dll` and other DLLs it loads. Current ISO: the launcher explains this and points to the console |
| 5a | Storage app with Windows graphics DLLs added (experiment, not on the ISO) | **failed**. 13 DLLs copied from the build PC into the running WinPE (dxgi, d3d11, d3d12, dcomp, d2d1, d3d10warp, dxcore, …), profile folders and `APPDATA`/`LOCALAPPDATA` set: the app still fails with `0x80080005` ("Server execution failed"). A Process Monitor trace shows WebView2's browser process (Edge WebView2 158.0.4370.61) exiting with status **1002** about 0.1 s after start, before it loads `msedge.dll`, with no failed file or registry access that explains it. Also tried, without change: `SystemSetupInProgress` set to 0, `--no-sandbox`, Edge's `msProcessIntegrity*` and `msEnableParentProcessExitedCheck` features disabled. The check that ends the process is inside Edge and undocumented |
| 5b | Native storage window `DewakoRecovery.exe` (current ISO) | **opens** from the launcher in the UEFI VM, finds the log folder (G:\DewakoSuite) and lists all three disks with partitions, labels and free space. Backup, restore, clone and partition operations through this window are **not yet tested** in WinPE (the same engine calls were tested through `dsb`, 7–13) |
| 6 | `dsb disks` | passed; blank disk now shown as "not initialized" (was "MBR") |
| 7 | `dsb backup --disk 0` offline: both volumes locked, every chunk verified | passed: 71 MB read, 37 MB stored, 23 chunks |
| 8 | `dsb verify --chunks` | passed |
| 9 | `dsb restore` to the blank disk after typing `ERASE DISK 1` | passed: read back and matched, table and file systems valid |
| 10 | Every-sector backup (8 GB) and restore | passed |
| 11 | Restore of the 2.5 GB archive; files compared on the host | passed: **201 of 201 files match their original SHA-256** |
| 12 | Power cut during a backup (verification), during a restore at ~98% | journals survived on the data disk; `dsb resume` listed all three |
| 13 | Resume of the interrupted restore | first try: **failed** with "The destination disk changed" because the interrupted restore had already rewritten the partition table ID. **Fixed** (`resumable_destination`, unit-tested). Second try: correctly **refused**: data at byte 16,777,216 (the NTFS boot sector) differed, because WinPE had mounted the half-restored volume during two reboots and NTFS wrote to it. A fresh restore then passed (11) |
| 14 | Screen Test | passed (info screen 1024×768 64 Hz, patterns, Esc quits) |
| 15 | Keyboard Test | passed (keys registered) |
| 16 | Battery Test | passed (reads Hyper-V's virtual battery through WMI) |
| 17 | Camera Test | NOT SUPPORTED warning shown; started anyway it runs and reports no camera (the VM has none, and WinPE has no camera stack) |
| 18 | Sound Test | NOT SUPPORTED warning shown; started anyway it closes without a window (needs WebView2 and Windows Audio) |
| 19 | Unit tests | 174 passed (`cargo test --release --lib`), 32 frontend, tsc clean |

## Not tested

* Physical hardware (USB stick, real NVMe/RAID controllers, laptops' batteries).
* Driver loading, BitLocker unlock.
* Clone and partition operations in WinPE: only in the graphical app, which does not run there.
* RAM use after start was not measured.
* `-SecureBoot2023`: this ADK has no `bootx64_EX.efi`.

## Findings to act on

1. **No graphical storage app in WinPE.** Adding Windows graphics components was tried
   (5a) and is not enough: WebView2 itself refuses to start in WinPE. The workable path is
   a native (non-WebView2) GUI for the recovery environment. Until then WinPE offers
   backup/verify/restore/resume through `dsb` only.
2. **WinPE mounts internal disks**, so an interrupted restore's half-written volume can be
   changed by a reboot, and then cannot be resumed (it is refused safely). Setting the
   SAN policy to keep disks offline in WinPE would prevent this; not done yet.
3. The Screen Test note in the launcher is slightly cut ("Colour and gradient").

## Build of 2026-12-13

UEFI VM with Secure Boot on (Generation 2, 4 GB RAM, 1024x768). Disks: a 10 GB virtual disk laid
out like a laptop (EFI, MSR, 4 GB NTFS "Windows" with a stand-in `ntoskrnl.exe` and 120 random
files, a 523 MB recovery partition right after it with 30 files, 5.4 GB free; 12 files deleted
from `Users\Ann\Pictures`), and the data disk with the log folder. Everything was done with
mouse and keyboard in the windows. The results were compared on the host.

| # | Test | Result |
|---|---|---|
| 1 | Start, log folder found again, all disks drawn with their partitions | passed |
| 2 | Recover files: find, save to the same disk | passed: 12 found, the same disk refused |
| 3 | Recover files: save to the other disk | passed: 9 of 9 files marked "good" are identical; the 3 marked overwritten or partly overwritten differ |
| 4 | Plan changes: extend C: over the recovery partition; power cut during the plan | passed: the cut came after the copy, before the check. After the restart the window reported it by itself; Continue verified the move |
| 5 | The rest of that plan, then the files compared | passed: C: 4.0 to 9.4 GB, 120 of 120 and 30 of 30 files identical, chkdsk clean |
| 6 | The same plan in one go, confirmed in the warning popup | passed |
| 7 | Check the file system (read-only) of the extended C: | passed, clean |
| 8 | Light and dark theme, all pages, drop-down lists, popups | passed |

Not covered: a power cut in the middle of the copy was tested only on the host
(`real_crash_during_move`); moving a real Windows installation and starting it; hibernated Windows
(unit-tested); repairing a damaged file system; a real PC.

## Dewako PC Info added (2026-12-13, later build)

ISO 569,978,880 bytes, SHA-256 `8467a2e9159b150536707e2db469448fd2ba12accac918eab4d970f36b3a2f08`. `DewakoRecovery.exe` and `dsb.exe` are
byte-identical to the build above; only the launcher changed and `Tools\DewakoPCInfo.exe` is new.
UEFI VM with Secure Boot on (Generation 2, 4 GB RAM, 1024x768), one 1 GB data disk.

| # | Test | Result |
|---|---|---|
| 1 | The disc boots, the launcher starts with the new button "All details (PC Info)" | passed |
| 2 | PC Info opens from it in the launcher's light and dark theme, launch logged | passed |
| 3 | Save a report to the data disk, read on the host | passed |
| 4 | The storage window still opens and lists the disk | passed |

Not covered: BIOS boot of this build (PC Info itself was tested in plain WinPE on BIOS and UEFI), a PC
with a TPM, a real PC.

### Rebuild of 2026-12-15 (new About window)

ISO 569,708,544 bytes, SHA-256 `4c84ac591fcf945dc01b7676829bb5df99973f2c6200fd2ef22fc5e9e2b17a94`. Only
`Tools\DewakoPCInfo.exe` changed (About window like Dewako Audio Test's: logo card, WhatsApp and website
lines, animated logo). UEFI VM, Secure Boot on, 4 GB RAM, 1024x768.

| # | Test | Result |
|---|---|---|
| 1 | Launcher button "All details (PC Info)" opens PC Info | passed |
| 2 | About opens in WinPE (software drawing): logo card, address, WhatsApp and website lines, Close | passed |
| 3 | The logo animates there ("SOLUTIONS" typed letter by letter, the k's stem blinks) | passed |

Not covered: clicking the WhatsApp or website line (WinPE has no browser; the number or address is
copied instead - not tried), BIOS boot of this build, a real PC.

## Build of 2026-12-15: About page, PC Info under the diagnostics, no planner, no camera test

ISO 567,363,584 bytes, SHA-256 `2fea560e5203c3bbbce637252925f47c23a11d4e079ec704cd85bcc1a90e7c17`. UEFI VM,
Secure Boot on, 4 GB RAM, 1024x768.

| # | Test | Result |
|---|---|---|
| 1 | Start screen: Hardware diagnostics lists Screen, Keyboard, Battery and Sound tests and PC Info; no Camera test | passed |
| 2 | PC Info opens Dewako PC Info | passed |
| 3 | Storage window: seven tabs, no Plan changes; About (replaced later the same day by the About window, below) | passed |
| 4 | Recover files still lists deleted files | passed |

### Later the same day: About window, new Sound test

ISO 567,343,104 bytes, SHA-256 `a5bdfee30b119f9980b32a7f9cc7f91385561ca52a6d8639536bd6429bd08101`.

| # | Test | Result |
|---|---|---|
| 1 | The last tab, About, opens the About window over the dimmed storage window: logo card, version, Dewako IT Solutions, address, WhatsApp, website, Close | passed |
| 2 | The logo animates in WinPE ("SOLUTIONS" typed, the k's stem blinks) | passed |
| 3 | The sidebar ends with Refresh; no credit lines | passed |
| 4 | The start screen finds the new `Dewako Audio Test.exe` and marks it DRIVER UNAVAILABLE (no sound driver in this WinPE) | passed |

Not covered: the WhatsApp and website lines in WinPE (they copy the number or address; not tried), a real PC.

### Start screen: PC Info first, About last

ISO 567,422,976 bytes, SHA-256 `7df95b783503efa8a806c9a1f9f57012eb22b231dbe10aefb1151cf319335d6e`, with `Tools\Dewako Audio Test.exe` byte-identical to
`dewako-audio-test\dist` (SHA-256 starting `2bd63a9c`).

| # | Test | Result |
|---|---|---|
| 1 | Hardware diagnostics: PC Info first, then Screen, Keyboard, Battery and Sound tests, then About | passed |
| 2 | About opens the About window (as in the storage window) | passed |
| 3 | Sound test: warning (DRIVER UNAVAILABLE), then Dewako Audio Test opens and says no sound output was found | passed |


### Restored Windows did not start; restore stopped on a LITEON SSD

Field report (2026-12-15, a Lenovo PC with a Samsung SATA SSD, logs from the Ventoy stick): a whole-disk
backup and restore in WinPE finished and verified, but Windows then went to the Recovery screen. The log
showed `"new_identity": true` (the WinPE default then). The cause: with new identifiers every GPT
partition gets a new GUID, while Windows' boot settings (the BCD store on the EFI system partition) still
name the old disk and partition GUIDs, so Windows Boot Manager cannot find Windows (0xc000000e).
A restore onto a LITEON LCH-256V2S then stopped twice at about 3.1 GB with `os error 433` (the drive was
removed by Windows mid-write, at nearly the same place both times): a drive or connection fault.

Changes: the BCD stores on the disk's FAT partitions are rewritten to the new IDs after a restore or
clone that gives new identifiers (`bootfix.rs`), the restore check expects those clusters to change,
WinPE's restore and clone keep the original identifiers by default, and a write error from a drive that
dropped off now says so in plain words.

Test on virtual disks (Hyper-V, Generation 2, Secure Boot off): `BootTest.vhdx` (GPT: MSR, FAT32 EFI
partition, NTFS) with this ISO's WinPE applied by DISM and boot files from `bcdboot /nofirmwaresync`,
backed up with `dsb backup`, restored with `dsb restore` (new identifiers) onto an empty 3 GB VHDX, and a
VM booted from that copy alone.

| # | Test | Result |
|---|---|---|
| 1 | Old build (the previous ISO's `dsb.exe`): the copy stops at Windows Boot Manager, 0xc000000e, `\Windows\system32\winload.efi` | reproduced |
| 2 | New build: restore verified, "Boot settings (\EFI\Microsoft\Boot\BCD) on the partition at 16 MB now point at the new disk and partition IDs (8 references)" | passed |
| 3 | New build: the copy boots (WinPE from the disk, the Dewako start screen) | passed |
| 4 | Unit tests: references rewritten in a store spread over two clusters and under a long file name, nothing else changed; same IDs change nothing; small files are left alone | passed |

Not covered: a full Windows 10/11 installation started from a copy with new identifiers (its own
drive-letter records name the old partition GUIDs, so keeping the identifiers is still the safer
choice); BitLocker (changed boot settings may make it ask for the recovery key once); the clone path
on a real disk (same function, unit-tested only); the LITEON fault itself.

ISO 567,762,944 bytes, SHA-256 `e57e7484c68d14841e8ea4b7b013a2ff7f28f543457c7a1807d4e29fa3d7e4a7`: in the VM, Restore and Clone show
"new identifiers" unticked by default (passed).

### Restore onto a smaller disk

Field report: restoring `backup2.dsb` (a 256 GB Samsung, GPT, about 6.4 GB stored) onto a 128 GB Micron
C300 was refused: "smaller than the backed-up partitions need (244198 MB)". Now the largest NTFS partition
is shrunk to fit (in a temporary VHDX next to the archive, by NTFS itself) and the partitions after it
move up, keeping the disk and partition GUIDs.

Test disk `FitSource.vhdx` (20 GB, GPT): EFI system partition (FAT32, this ISO's boot files from
`bcdboot /nofirmwaresync`), MSR, NTFS 18,000 MB with WinPE applied and a 2 GB file at about 13.9 GB
into the partition (six earlier 2 GB files written and deleted, so the shrink has to move it), and a
Recovery-type NTFS partition of 2.3 GB at the end. Backed up with `dsb backup`.

| # | Test | Result |
|---|---|---|
| 1 | Engine test: plan for a smaller in-memory disk (NTFS shrinks, FAT32 and exFAT keep their sizes and move to the end), table entries at the new places with the original GUIDs, moved file systems valid with their new starts; a disk too small for the other partitions is refused | passed |
| 2 | `dsb restore --keep-id` onto an empty 8 GB VHDX (Windows 11 host): plan "partition 3 ... from 18000 MB to 5712 MB", NTFS moved the far file, 3,743 MB copied and read back, Recovery partition moved from 19,100 MB to 5,928 MB, verification passed | passed |
| 3 | The far 2 GB file on the restored disk: SHA-256 identical; `chkdsk` (read-only) found no problems | passed |
| 4 | A VM started from the 8 GB copy alone (Dewako start screen from the disk) | passed |
| 5 | In WinPE (this ISO, the storage window): Restore, archive on the data disk, an empty 8.6 GB disk, Check plan shows the shrink, the warning, Overwrite and restore: "Restored data read back and matched"; the temporary VHDX was deleted from the data disk | passed |
| 6 | A VM started from the disk restored in WinPE | passed |

Not covered: a full Windows 10/11 restored this way on a real PC (the GUIDs are kept, so its boot
settings and drive-letter records stay valid; not tried), BitLocker partitions (they cannot be shrunk:
only NTFS can), MBR backups (refused with the reason), the user's 128 GB disk.

ISO 567,597,056 bytes, SHA-256 `4ab662052c3a2cf2e1d4d1973c0c488f6746452316391a8997dde79ceeab79b8` (the tested build plus the plan's byte count and the Done message naming the shrink).

### Restore onto a smaller disk in one pass

The restore now makes the NTFS partition smaller while it writes (`backup/ntfsfit.rs`): clusters past
the new end are mapped into free space below it and the file table, bitmap, bad-cluster file and boot
sectors are rewritten; the temporary-VHDX shrink above is kept only as the automatic fallback.
All on virtual disks (Windows 11 host, `dsb restore --keep-id`).

| # | Test | Result |
|---|---|---|
| 1 | Engine tests: mapping pairs encode and decode back; clusters past the end follow their moves; a record takes longer mapping pairs, or says it has no room; bitmap ranges | passed |
| 2 | `FitSource.vhdx` (above) onto an empty 8 GB VHDX: "made smaller while restoring ... 2048 MB moved below the new end", verification passed, 28 s (the temporary-VHDX way took several minutes on the same disks) | passed |
| 3 | Its far 2 GB file: SHA-256 identical; `chkdsk` (read-only) found no problems | passed |
| 4 | A VM started from that 8 GB copy alone (Dewako start screen, Windows partition 6.0 GB) | passed |
| 5 | `FitHard.vhdx` (8 GB, NTFS 6,500 MB): 4,000 small files and two files of 600 interleaved writes (53 fragments) past the new end, onto 4 GB: 395 MB of 4,005 files moved, verification passed, 14 s; all 4,002 files SHA-256 identical; `chkdsk` found no problems | passed |
| 6 | The same onto 3 GB: refused before writing, "Use a disk of at least 3245 MB" | passed |
| 7 | One of the far files NTFS-compressed (`compact /c`): the job log says why it cannot be mapped, NTFS shrinks a temporary copy instead; all 4,002 files identical, `chkdsk` clean, the temporary VHDX deleted | passed |

Not covered: a full Windows 10/11 restored this way on a real PC, a file table that has grown past one
record (it falls back), the WinPE window with this build (the engine and `dsb` are the same code).


ISO 567,646,208 bytes, SHA-256 `fefe035a8ed4411014a82de2ff55a8a6113acdf226f4c5e95c4d6b89937cd5e4` (built from this change; not booted in a VM).

### Wordmark header and times on progress bars

The sidebar/header brand (desktop app, WinPE launcher, WinPE storage window) is now the Dewako wordmark
in the top-left corner (white letters, `#A974F5` chevron) with "Storage Suite" in larger type beneath it,
replacing the disk emoji and one-line title. The WinPE windows fill the wordmark themselves from polygons
(`recovery/make_logo.py` turns the SVG into `winpe/src/logo_data.rs`), anti-aliased, so no image files
or extra libraries are needed in WinPE.

Every progress display now says how long the task has run, and how long is left where the amount is known
("6 s so far", "about 2 min left in this step"; at the end "took 12 s"): backup/restore/verify jobs,
clone and imaging, partition changes and plans, the speed test and the drive self-test (desktop app), and
the WinPE progress line for all of them.

| # | Test | Result |
|---|---|---|
| 1 | Unit test: the wordmark fills its box, the chevron is its own colour, the D's hole stays empty | passed |
| 2 | WinPE launcher and storage window in a VM (this ISO): wordmark top-left, "Storage Suite" beneath, sidebar drives moved down to fit | passed (screenshots) |
| 3 | A backup in WinPE: progress line "... 100.0% (2.8 GB of 2.8 GB, 481 MB/s) · 6 s so far"; the finished message "... (took 12 s)" | passed |
| 4 | Desktop header rendered in a browser against the front end alone (no Tauri backend), and `tsc` clean | passed; the desktop times were not exercised against a live job |

ISO 567,603,200 bytes, SHA-256 `778ac6f9969fb824ab43e66f3112230ea12a10e5bc2be5ac8e5ca21fbe005a9e` (the build the screenshots above are from).

## Build of 2026-12-16: undelete fixes

ISO from commit `7f5f7f5`, SHA-256 `d38836acada0aed055724ce50e2133db2756d1fcdb42e836c07aa6b67cdb9fbb`, built into a temporary
folder (not `recovery\out`). UEFI VM with Secure Boot, 4 GB, virtual disks only: a source with NTFS,
FAT32 and exFAT volumes, three files deleted on each, and an empty NTFS destination. Files compared on
the host by SHA-256.

| # | Test | Result |
|---|---|---|
| 1 | Boot, launcher, storage window, Recover files | passed |
| 2 | NTFS (previous build of the same day) | the file marked "good" identical; the 2 marked overwritten / partly overwritten differ (5 of 150 and 13 of 768 clusters had been overwritten before the VM started) |
| 3 | FAT32 (previous build) | 3 of 3 identical (1 "good", 2 "unverified") |
| 4 | exFAT, then power cut about 6 s after "saved" | before the flush fix: a 300-byte file was zeros. With this ISO: 3 of 3 identical |
| 5 | FAT32 folder overwritten by Windows before boot (earlier source disk) | nothing listed and no explanation; a warning was added and unit-tested, not seen on screen |

Tests 2 and 3 used the ISO from `5ed5dcc`, which differs from this one only by the flush. Not covered:
BIOS boot, a real PC.
