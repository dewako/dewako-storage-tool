# Dewako Storage Suite

A Windows desktop app for checking drive health, recovering data and managing partitions. Built with Tauri 2, React/TypeScript and Rust. By Shuaib Hunzai.

[![Tests](https://github.com/dewako/dewako-storage-tool/actions/workflows/test.yml/badge.svg)](https://github.com/dewako/dewako-storage-tool/actions/workflows/test.yml)

![Drive health overview](docs/screenshots/overview.png)

| S.M.A.R.T. attributes | Partitions |
|---|---|
| ![S.M.A.R.T. table](docs/screenshots/smart.png) | ![Partition layout](docs/screenshots/partitions.png) |

## Features

- S.M.A.R.T. health, temperature and attributes for HDD, SSD and NVMe drives, with self-tests
- Drive speed test: sequential and random reads and writes at several queue depths, latency percentiles, read speed across the drive, with a live speedometer, saved results and a PDF report ([details](docs/SPEED-TEST.md))
- Surface scan and surface map, hex view, drive imaging
- Undelete by folder on NTFS, FAT32 and exFAT
- Deep recovery with PhotoRec and TestDisk
- Partition management: create, format, delete, resize, split, drive letters and labels
- Operation planner: queue changes, preview the resulting layout, check the whole plan, then apply it with a journal. Includes crash-safe partition moves for NTFS, FAT and exFAT that resume after power loss, plus GPT/MBR and file-system validation and a capability table that states what is not supported ([details, tests and measurements](docs/PARTITION-ENGINE.md))
- Disk and partition cloning: used space only for NTFS, exFAT and FAT, every sector, or update of an earlier clone; GPT and MBR conversion; BLAKE3 verify; asynchronous overlapped disk I/O (IOCP) where it measures faster ([details and measurements](docs/CLONING.md))
- Backup, archives and restore: DSB archives of disks, partitions or files, with live VSS snapshots (crash-consistent), LZ4/Zstandard compression, Argon2id + XChaCha20-Poly1305 encryption with a recovery key, split parts, verification up to read-back and a restore test in a disposable virtual disk, file browsing and extraction, and journalled, resumable backups and restores; a `dsb.exe` command line ([guide, tests and measurements](docs/BACKUP.md), [format](docs/DSB-FORMAT.md)). No scheduled backups.
- Printable drive report, light and dark themes
- Recovery environment (bootable prototype, tested in VMs): a WinPE x64 ISO or USB stick with the `dsb` console (offline backup, verify, restore, resume), a desktop launcher (driver loading, BitLocker unlock help, log folder, computer facts), a native storage window in the app's look (backup, restore, clone, partition changes, deleted files), Dewako PC Info and four Dewako hardware diagnostic tools. No boot repair. See [docs/WINPE.md](docs/WINPE.md) for the build and [the test report](docs/winpe/TEST-REPORT.md) for what was tested

## Warning

Partition operations can destroy data. They have not been tested on real drives, so try them on a spare disk first and keep a backup. Always save recovered files to a different drive from the one you are recovering.

## Requirements

- Windows (tested on Windows 11). Several features need administrator rights.
- [smartmontools](https://www.smartmontools.org/) 7.5, installed in its default location, for S.M.A.R.T. data
- [TestDisk & PhotoRec](https://www.cgsecurity.org/wiki/TestDisk_Download) 7.2 for deep recovery, extracted so that this file exists:
  `tools\testdisk\testdisk-7.2\photorec_win.exe`

TestDisk and PhotoRec are GPL software by CGSecurity and are not included in this repository.

## Build

You need Node.js, Rust and the [Tauri prerequisites](https://tauri.app/start/prerequisites/).

```powershell
cd app
npm install
npm run tauri dev
```

For a release build:

```powershell
npm run tauri build -- --no-bundle
```

The program is written to `app\src-tauri\target\release\app.exe`.

## Tests

From the `app` folder:

```powershell
node --test --experimental-strip-types tests/
```

```powershell
cargo test --release --lib --manifest-path src-tauri/Cargo.toml
```

## License

[MIT](LICENSE) © 2026 Shuaib Hunzai. TestDisk and PhotoRec are separate programs under the GPL.
