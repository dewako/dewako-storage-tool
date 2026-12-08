# WinPE recovery environment – test report

## Release status

**Built, not yet boot-tested.** The ISO was built and its structure checked. It has not
been started on any machine or VM yet, so it does not qualify as a BOOTABLE PROTOTYPE.
Nothing here is production-ready.

The VM tests are waiting for a Windows restart on the build PC, which activates Hyper-V
(enabled 2026-12-08).

## Build (2026-12-08, build PC: Windows 11 Pro 26300, x64)

| Item | Value |
|---|---|
| ISO | `recovery\out\Dewako_Storage_Suite_WinPE_x64.iso`, 1,578,172,416 bytes |
| ISO SHA-256 | `8a3d35d9f9d5f45ca0ee4d45cbed568113d5d0d39393055e176e4992205747c3` |
| boot.wim | 513,691,352 bytes, `36c497bbff1d9ab1204e870112eeb81ff5d90972d7fa107ca1221a29c906a84a` |
| ADK / WinPE add-on | 10.1.28000.3481 / 10.1.28000.3481 |
| Optional components | WMI, NetFx, Scripting, PowerShell, StorageWMI, SecureStartup, EnhancedStorage (+ en-US) |
| Drivers added | none |
| WebView2 runtime on the media | 158.0.4370.61 (the build PC's Evergreen runtime; for testing only. A release should use the fixed-version package) |
| Boot manager | 2011-signed (default). This ADK has `efisys_EX.bin` but no `bootx64_EX.efi`, so `-SecureBoot2023` stops with an explanation |
| Source | commit `97dc063` plus the uncommitted changes of this work (the commit after it contains them) |

Program hashes (SHA-256, as copied into `X:\DewakoSuite`):

| File | SHA-256 |
|---|---|
| DewakoStorageSuite.exe | `7743df7877756a71569d8420981a004cc185935f2ca4113436650d3e559673fc` |
| dsb.exe | `d733f7aabfdcafaa3e68ce8d153086071795dada6d57d561d95668f89e2bb92a` |
| DewakoLauncher.exe | `a773e7b038ab9e67f626c4f63f54204db69c96c931909feb1319f85bea9d9222` |
| Tools\DewakoScreenTester.exe | `055c0a224fad68d702dc375bc4310d12b5927ef41b32fcd71ee00e4a25368b70` |
| Tools\Dewako Keyboard Test1.exe | `83ffeb6d7813b2a18daf413f038321ee5696644ea1f395ee3ce2b4f6bd9e5e93` |
| Tools\DewakoBatteryInfo-1.2.0.exe | `9ae564b5f2b099f477093b49a55419343203552d74d2a57359fb0cd8697c85e9` |
| Tools\DewakoCameraTest.exe | `78be2e58e004a8ef4fb8e9f73a6c1b26790e519b08ca3ba008efaa96953c08f6` |
| Tools\DewakoAudioTest.exe | `afe9e7b21a858c8a384be46c8ae0f902fd1c1e87f57444f06906819f0d53b9fc` |

The tools' hashes equal the originals in `Desktop Tools\`. The originals were not changed.

## What was tested

| Test | Result |
|---|---|
| `cargo test --release --lib` | 172 passed, 0 failed, 24 ignored (169 at baseline; 3 new: data folder choice, secret filtering, dates) |
| `node --test --experimental-strip-types tests/` | 32 passed |
| `npx tsc --noEmit` | clean |
| Builder: prerequisites, copype, 7 optional components, image commit, export | passed |
| Builder: DLL imports of all 8 programs against the image | passed after a fix. The first build stopped because `comctl32.dll` exists only in WinPE's WinSxS. The app's manifest names Common-Controls 6.0, which the image has (6.0.28000.1), so the check now accepts manifest-named WinSxS assemblies |
| ISO check: label `DEWAKO_SUITE_X64`, `bootmgr`, `boot\bcd`, `efi\boot\bootx64.efi`, `efi\microsoft\boot\bcd`, x64 boot.wim, `DewakoSuite\media.id` | passed |
| Launcher on the build PC (installed Windows) | window opens, buttons and diagnostics verdicts shown; no disk operation started |
| Wallpaper generator, PE import reader | passed |

## Not yet tested (needs the VM)

Each of these is a planned step on a Hyper-V VM with disposable VHDX disks only:

1. UEFI boot (Gen 2) with Secure Boot on (Microsoft Windows template), and BIOS boot (Gen 1).
2. The launcher starts by itself; log folder on a VHDX; `session-start` log written.
3. The storage app opens with the WebView2 runtime from the media.
4. Disk list in WinPE: the VM's virtual disks are not marked as system disks, and the
   boot medium is.
5. `dsb` backup → verify → restore on VHDX; a GUI backup, clone and partition change on VHDX.
6. Interruption (VM turned off mid-operation), then resume after rebooting the ISO.
7. Each diagnostic tool's verdict and behaviour; RAM used after start.

Boot repair is not implemented. BitLocker unlock is documented, not tested.
