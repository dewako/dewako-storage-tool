# Dewako Storage Suite – recovery environment (WinPE x64)

A bootable ISO (or USB stick) built from Microsoft Windows PE, carrying the storage app,
the `dsb` console, a WinPE desktop launcher, and the Dewako hardware diagnostic tools (Screen, Keyboard, Battery, Sound) with Dewako PC Info.
It is the "offline" side of the suite: it runs from RAM, so the computer's own Windows
disk is not in use and can be backed up, restored, cloned or repartitioned.

Status and test results: [`docs/winpe/TEST-REPORT.md`](winpe/TEST-REPORT.md). Status: **bootable prototype**, tested in Hyper-V VMs only.

> **In WinPE the storage app is a native window, `DewakoRecovery.exe`.** The desktop
> app's WebView2 window cannot run there: WinPE lacks the graphics components it needs,
> and even with those DLLs added WebView2's browser process quits at once (exit status
> 1002, test report 5a). The native window drives the same engine: disks, backup,
> restore, archive verification, whole-disk clone, partition changes, deleted files,
> interrupted jobs and About. The `dsb` console remains for scripts.
Baseline before this work: [`docs/winpe/BASELINE.md`](winpe/BASELINE.md).

## Architecture

```
ISO / USB (label DEWAKO_SUITE_X64)
├── bootmgr, boot\        BIOS boot (etfsboot.com on the ISO)
├── efi\boot\bootx64.efi  UEFI boot (efisys.bin on the ISO; Microsoft-signed, Secure Boot)
├── sources\boot.wim      WinPE x64, loaded into RAM as X:
│   ├── Windows\System32\startnet.cmd      wpeinit, then the launcher
│   └── DewakoSuite\
│       ├── DewakoLauncher.exe       native Win32 desktop (no WebView2, no .NET)
│       ├── DewakoRecovery.exe       native Win32 storage window over the app's engine
│       ├── dsb.exe                  DSB command line (backup, verify, restore, resume)
│       ├── Tools\                   Dewako PC Info and four diagnostic tools, byte-identical originals
│       ├── Unattend.xml             wpeinit settings (network off by default)
│       └── README-RECOVERY.txt
└── DewakoSuite\
    ├── media.id     build information; also marks this disk as the boot medium
    └── WebView2\    WebView2 runtime, only with -WebView2Runtime (it does not run in plain WinPE)
```

### Two separate builds

| | Desktop app | Recovery environment (WinPE) |
|---|---|---|
| Package | `app/src-tauri` (Tauri, WebView2) | `winpe/` (its own `Cargo.toml`, lock file and `target/`) |
| Programs | `app.exe`, `dsb.exe` | `DewakoLauncher.exe`, `DewakoRecovery.exe`, `dsb.exe` |
| Built by | `npm run tauri build` | `recovery/Build-DewakoSuiteMedia.ps1` (`cargo build --release` in `winpe/`, static C runtime) |
| Ships as | the Windows app | the ISO / USB stick only |

Neither build contains the other's programs: the desktop app is not on the media, and
the launcher and recovery window are not in the desktop app. What they share is the
storage engine library (`app_lib`), so both run the same tested disk code, and the
source of the `dsb` console tool.

One engine: WinPE is Windows, so the app's existing backend (disk and volume IOCTLs,
VHDX, DSB, NTFS resize, partition tables) runs unchanged. What differs in WinPE is decided
in [`environment.rs`](../app/src-tauri/src/environment.rs):

| Concern | Installed Windows | WinPE |
|---|---|---|
| Detection | – | `HKLM\SYSTEM\CurrentControlSet\Control\MiniNT` exists (`DEWAKO_WINPE=1` forces it for tests) |
| Data folder (journals, logs, operation records) | `%LOCALAPPDATA%\Dewako Storage Tool` (legacy name kept so existing journals are found) | `DEWAKO_DATA_DIR`, chosen in the launcher on a real disk. X: (RAM) is refused. Clones, partition changes, backups and restores refuse to start without it |
| Which disks are "system" (locked against writes) | the disks holding Windows and its boot partitions | only the disk(s) the recovery environment booted from (EFI system partition of the boot disk, or the `DewakoSuite\media.id` marker). The PC's internal Windows disk is offline and may be worked on, still behind every confirmation |
| Live backup mode `auto` | VSS snapshot for NTFS | offline lock (nothing is running from the disk). VSS is refused: WinPE has no VSS service |
| File backup snapshot `auto` | VSS | none (volumes are not in use) |
| Notifications, "Open folder" | Windows toasts, Explorer | not shown (WinPE has neither) |

### Recovery log

Every session writes JSON lines to `<data folder>\logs\dewako-YYYY-MM-DD.jsonl`, flushed per
line so a power cut loses at most the line being written:

`session-start` (product, version, edition, OS build, firmware UEFI/BIOS, Secure Boot,
RAM, disk identities), `operation-start` / `operation-end` for backups, restores, verifies,
clones, partition changes and storage engine operations (status, error, seconds), and
`driver-load` from the launcher. Keys that look like secrets (password, recovery key,
passphrase, key-encryption keys) are removed before anything is written; this is tested
(`secrets_never_reach_the_log`).

### The launcher

`DewakoLauncher.exe` (`winpe/src/bin/dewako-launcher.rs`) is a plain Win32 window
so that something always works even when WebView2 or .NET do not:

* **Open Dewako Storage Suite** – in WinPE it starts the native storage window
  (below); on installed Windows, the normal app.
* **Storage console (dsb)**, **Command prompt**.
* **Load storage driver** – pick an `.inf`, loaded with `drvload` (Intel RST/VMD, RAID,
  NVMe controllers WinPE does not know). Logged.
* **Drivers folder** – at start, in WinPE, every `.inf` in the media's `Drivers` folder (and its
  subfolders) is loaded with `drvload`, into memory only. The result of each is listed under
  "Drivers loaded from the media at start" and logged.
* **Storage controllers without a driver** – "This computer" lists every present PCI mass storage
  controller (PCI class 01: SATA/AHCI, RAID, NVMe, SCSI, SAS) that has no working driver, with its
  hardware ID, read through SetupAPI and the configuration manager. Its disks cannot be seen
  until its driver is loaded.
* **Unlock BitLocker volume** – opens a console with `manage-bde -unlock` instructions.
  The password or recovery key is typed into manage-bde, never into Dewako code.
* **Log folder** – lists real volumes, creates `<X>:\DewakoSuite\logs`, tests that it can
  write there, then sets `DEWAKO_DATA_DIR` for everything it starts.
* **This computer** – read-only facts: firmware, Secure Boot, RAM, disks and partitions,
  installed Windows found on them, EFI system partitions.
* **PC Info** (first under Hardware diagnostics; **About** is the last) – opens Dewako PC Info (`Tools\DewakoPCInfo.exe`, a separate project) in
  the launcher's theme: processor, memory, graphics, motherboard, drives, PCI and USB devices by
  name, and a report to save. It only reads. It needs neither .NET nor Direct2D. Without graphics
  drivers it cannot show video memory, graphics load or temperature.
* **Hardware Diagnostics** – each tool is checked before it starts (below).
* **Restart / Shut down** (`wpeutil`), each after a confirmation.

Nothing starts a disk operation by itself, and nothing writes to a USB device because it
was connected.

### The storage window (`DewakoRecovery.exe`)

`winpe/src/bin/dewako-recovery.rs`: a plain Win32 window (user32/gdi32 only; comdlg32 is
loaded when present, for the file dialogs, and uxtheme for dark scroll bars).
It calls the engine directly (`app_lib::backup::engine`, `app_lib::ops`), so the request
checks are the app's own. Pages:

Every change is confirmed in a warning that names the disk or partition and says what is
lost; its default answer is No. Nothing has to be typed (the `dsb` console still asks for
the words, as it has no dialogs).

| Page | What it does | Confirmation |
|---|---|---|
| Disks | every disk and partition, protected disks marked | – |
| Back up | whole disk to a `.dsb` archive, volumes locked offline, Zstandard / LZ4 / none, optional password, every chunk verified afterwards | a summary to accept; unencrypted archives are named as such |
| Restore | open an archive, unlock (password or recovery key), check the plan (what is replaced, warnings), restore, verify the archive, or salvage files from one that cannot be restored. An archive is restored only after every chunk has passed a check ([BACKUP.md](BACKUP.md#which-archives-can-be-restored)). Checking and restoring need to write the check's record beside the archive, so allow writing to the disk that holds it first (salvage needs no record). The disk keeps the archived identifiers unless "new identifiers" is ticked (off by default); with new ones, Windows' boot settings on the disk are updated to match. A disk smaller than the original works when the data fits: the largest NTFS partition is made smaller while restoring (or, for layouts that cannot be mapped that way, in a temporary virtual disk next to the archive) and the partitions after it move up | a warning with the plan |
| Clone | whole disk, Smart (used space) or Exact, verify, new identifiers (off by default; Windows' boot settings on the copy are updated to match) | a warning |
| Partitions | initialize, create (in the `Unallocated` row selected), format, delete, drive letter, label, resize (NTFS, exFAT), split (NTFS, exFAT), bring an offline disk online (an exact copy gets a new disk ID), check a file system (chkdsk, read-only; there is no repair here, because chkdsk writes by drive letter and cannot be tied to the disk you allowed: repair in an installed Windows) | a warning; a stronger one for protected partitions |
| Recover files | lists deleted files that the file table of an NTFS, FAT32 or exFAT volume still names, filters them, and copies them to a volume on another disk. The source is only read; its own disk is refused as a destination | a question |
| Interrupted jobs | continue a backup or restore from its journal; continue, verify or close an interrupted partition change; an interrupted clone is reported | a question |
| About (the last tab) | opens About over the dimmed window, as in Dewako PC Info: the animated Dewako IT Solutions logo (drawn from `winpe/assets/logo.svg`, copied from that project), version, maker, address, WhatsApp and website (opened where Windows can, copied to the clipboard in WinPE) | – |

Progress, the engine's log lines and Cancel are at the bottom. The window cannot be
closed while an operation runs. Passwords are read into zeroized memory, cleared from
the window at once, and never logged. Partition-level clone and restore, the file
browser, the partition planner (moving partitions, queued changes), the deep scan by file type
(PhotoRec), speed and SMART screens are only in the desktop app. The planner was in this window
from 2026-12-13 to 2026-12-15 and was taken out at the owner's request; its engine stays, and an
interrupted planned change can still be continued from Interrupted jobs.

**Limits that apply here.** The partition holding the **log folder** cannot be formatted or
deleted, and a clone or restore onto the disk that holds it is refused: the journal must stay
readable. A volume whose Windows is **hibernated or was shut down with Fast Startup** is not
resized.

### The look

The launcher and the storage window look like the desktop app: its colours from `App.css`, the
sidebar with a card per drive in that drive's accent, tabs, rounded cards, disks drawn as rows
of partitions, light and dark themes, and warnings as popups over the dimmed window. WinPE has
no web engine, so this is drawn by `winpe/src/style.rs` (shapes with smooth edges into a
bitmap, text with GDI, standard controls subclassed or owner-drawn) and
`winpe/src/recovery_look.rs` (the window's own parts). What differs: no animations, icons in
one colour, and the layout, written for 1024x768, is scaled to the screen instead of reflowing.

![The storage window in WinPE](screenshots/winpe-disks.png)

WinPE ships Segoe UI without its regular weight, which made all text italic; the windows use
its Semilight there, and the launcher points message boxes and title bars at it too.

## Hardware Diagnostics in WinPE

The tools are copied unchanged (hash-checked during the build) from `Desktop Tools\`.
The launcher checks each tool's dependencies in the running image first and labels it:

| Tool | Needs | Expected in this WinPE | Label when missing |
|---|---|---|---|
| Screen Test | user32/gdi32 only | works (native x64) | – |
| Keyboard Test | .NET Framework 4 (WinPE-NetFx) | expected to work | NOT SUPPORTED |
| Battery Test | .NET 4, WMI (`Win32_Battery`, `root\wmi`) | expected to work on laptops; desktops/VMs report no battery | NOT SUPPORTED |
| Sound Test (`Dewako Audio Test.exe`, native) | Windows Audio (AudioSrv, MMDevAPI) and a sound driver | opens, but WinPE from the ADK has no sound driver, so it plays nothing | DRIVER UNAVAILABLE |

NOT SUPPORTED means the recovery environment lacks the software; it says nothing about the
hardware. The user may still start a tool after a warning. The camera and sound tests
work on installed Windows; making them work in WinPE would need Microsoft multimedia
components that WinPE does not offer as optional components.

## Building

Prerequisites (free, from Microsoft; the script installs nothing):

1. Windows ADK with **Deployment Tools** – `winget install --id Microsoft.WindowsADK -e`
2. **WinPE add-on** of the same version – `winget install --id Microsoft.WindowsADK.WinPEAddon -e`
3. Rust (MSVC). Node.js is not needed: the desktop app is not part of this build.
4. Not useful in plain WinPE (see the note at the top): a **fixed-version WebView2 runtime** (x64) from
   <https://developer.microsoft.com/microsoft-edge/webview2/> (“Fixed Version”), unpacked.
   The Evergreen runtime folder of an installed PC also works for testing, but a release
   should use the fixed-version package (it is the redistributable form).

From an elevated PowerShell:

```powershell
cd recovery
.\Build-DewakoSuiteMedia.ps1
```

Output in `recovery\out\`: `Dewako_Storage_Suite_WinPE_x64.iso`, `SHA256SUMS.txt`,
`build-info.json` (versions, optional components, drivers, file hashes, git commit),
`build-<time>.log`. An earlier ISO is kept under a new name, never overwritten.

Options: `-DriverPath <folders>` (storage drivers, each .inf checked: x64 section, catalog
present, duplicates), `-HostStorageDrivers` (also add the third-party storage controller
drivers this PC uses, exported with `dism /Online /Export-Driver` and kept if their class is
SCSIAdapter or HDC; same checks), `-NoDiagnostics`, `-Network`, `-DebugLog`,
`-Compression max|fast|none`, `-SecureBoot2023`, `-BootPrompt` (keep the UEFI "press any key" prompt; by default the ISO boots without it), `-UsbDisk <number>` (writes a stick
instead of an ISO: USB disks only, never the Windows disk, and only after you type
`ERASE DISK <n>`), `-SkipBuild`.

The old `recovery\make-recovery-media.ps1` still works and calls the new builder.

### Optional components added to WinPE

WinPE-WMI, WinPE-NetFx, WinPE-Scripting, WinPE-PowerShell, WinPE-StorageWMI,
WinPE-SecureStartup, WinPE-EnhancedStorage, each with its en-US language pack. Networking
stays off unless `-Network` is given.

### Drivers

WinPE includes Microsoft's inbox storage drivers (AHCI, NVMe, USB mass storage, UASP,
SD host). Intel VMD/RST "RAID" setups, some RAID controllers and some newer platforms need
the vendor's driver. Add it at build time with `-DriverPath` or `-HostStorageDrivers`, copy it
into the `Drivers` folder of a recovery USB stick (loaded at start), or load it at run time with
**Load storage driver**. No driver is downloaded or bundled by default.

`-HostStorageDrivers` was checked on the development PC: the export worked (148 packages) and
none was a storage controller driver, as that PC uses Windows' own NVMe driver. The class
filter matched test lines and the controller list read both NVMe controllers' class IDs
(`PCI\CC_0108`). Loading drivers from the `Drivers` folder at start has not been tried in a
booted WinPE yet.

## Secure Boot

The default media boots with Microsoft's 2011-signed boot manager, which Secure Boot PCs
accept today. PCs that have revoked it (KB5025885 mitigations) need `-SecureBoot2023`,
which uses the boot files signed by "Windows UEFI CA 2023" (`efisys_EX.bin`,
`bootx64_EX.efi` from the ADK). Dewako's own programs are not drivers or boot code, so
Secure Boot does not check them. They are not code-signed.

## Memory

boot.wim is loaded into RAM. Measured values are in the test report; plan for at least
2 GB RAM (WinPE's documented minimum is 512 MB; .NET tools need more). Tested with 4 GB.

## Limitations

* The desktop (WebView2) app does not run in WinPE; the native storage window covers
  whole-disk backup, restore, clone, partition changes and deleted files, not every screen of the app.
* WinPE mounts the computer's disks. A restore interrupted late can leave a mountable
  volume that a reboot into WinPE then changes; resuming is refused (safely) and the
  restore must be started again.
* Tested in Hyper-V virtual machines only, not on physical hardware.
* **Boot repair is not part of this version.** The launcher only reports what it finds
  (installed Windows, EFI system partitions). Use `bcdboot` from the command prompt
  manually if needed.
* BitLocker: locked volumes must be unlocked with manage-bde first; this path is
  documented, not yet tested on a real BitLocker volume.
* The Sound test is not supported in WinPE (no audio stack). The Camera test is not on the
  media (WinPE has no camera stack); it works on installed Windows.
* No network by default; no Explorer, no notifications.
* VSS (live) backups do not exist in WinPE; all backups there are offline.
* x64 UEFI and BIOS only; no ARM64 image.
* Only English (en-US) components.

## Licensing notes

WinPE may be used for deployment, troubleshooting and recovery, which is what this media
is for; it must not be used as a general-purpose operating system. The ADK and WinPE
files are Microsoft's and are not stored in this repository; each builder downloads the
ADK from Microsoft. The WebView2 fixed-version runtime is redistributable under
Microsoft's WebView2 terms. Check Microsoft's current license terms before distributing
built media to others.
