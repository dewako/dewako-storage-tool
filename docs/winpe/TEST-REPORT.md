# WinPE recovery environment – test report

## Release status: BOOTABLE PROTOTYPE

The ISO boots on UEFI with Secure Boot on and on BIOS, in Hyper-V virtual machines. The
launcher, logging, the `dsb` console (backup, verify, restore) and three of the five
diagnostic tools work there. **The graphical storage app does not run in WinPE** (below),
so clone and partition operations are not available in the recovery environment. It
has not been tested on physical hardware. It is not production-ready.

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
