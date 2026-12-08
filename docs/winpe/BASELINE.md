# Baseline before the WinPE edition (2026-12-08)

Recorded before any change for the Dewako Storage Suite WinPE work.

## Repository

| Item | State |
|---|---|
| Commit | `97dc063` "Back up the Windows disk live, EFI partition included" on `main`, equal to `origin/main` |
| Working tree | clean except two untracked items the user added: `Desktop Tools/` (5 programs) and `testing/JMS_578_speed_2026-12-06.pdf` |
| Tracked files | 175 |
| Structure | `app/` (Tauri 2 + React 19 + TypeScript frontend; `src-tauri/` Rust 2024 backend), `docs/`, `recovery/make-recovery-media.ps1`, `testing/`, `.github/workflows/test.yml` |

## Build and test status at the baseline

| Check | Result |
|---|---|
| `cargo test --release --lib` | 169 passed, 0 failed, 24 ignored (real-device tests, VHD only) |
| `node --test --experimental-strip-types tests/` | 32 passed |
| `npx tsc --noEmit` | clean |
| `npm run tauri build -- --no-bundle` | builds `app.exe` |

## Executables

| File | Size | Imports (load time) |
|---|---:|---|
| `app.exe` (Tauri app) | 8,243,200 | kernel32, advapi32, user32, gdi32, shell32, ole32, oleaut32, combase, comctl32, shlwapi, dwmapi, imm32, msimg32, bcrypt, bcryptprimitives, ntdll, VirtDisk, UCRT API sets; WebView2 loader linked in; **needs the WebView2 runtime** |
| `dsb.exe` (console) | 2,061,824 | kernel32, advapi32, VirtDisk, UCRT API sets (static C runtime build for WinPE) |

## Existing recovery media

`recovery/make-recovery-media.ps1` (152 lines): copype, adds `dsb.exe` and a
`startnet.cmd` to boot.wim, MakeWinPEMedia ISO/UFD. Never run: no ADK was installed.

## Branding locations (before)

Window title (`tauri.conf.json`), `index.html` title ("Tauri + React + Typescript"),
`App.tsx` (brand heading, credit, test notification), `report.ts` and its test, PDF
report header (`pdfreport.rs`), recovery-key file text (`Backup.tsx`), the `TOOL` string
written into DSB archives' metadata (`backup/mod.rs`), a version message in
`backup/format.rs`, README, `docs/DSB-FORMAT.md`, the start-up text of the old recovery
script. Internal: `%LOCALAPPDATA%\Dewako Storage Tool` journal folders, the temp folder,
crate and binary name `app`, identifier `com.dewako.storagetool`.

## Desktop Tools (inspected without running them)

| Tool | File | Size | Format | Needs |
|---|---|---:|---|---|
| Camera Test | `DewakoCameraTest.exe` | 2,215,424 | .NET Framework 4 (CLR v4.0.30319), WinForms, IL-only AnyCPU | .NET 4, WMI (`Win32_PnPEntity`, `Win32_PnPSignedDriver`), DirectShow (`ICaptureGraphBuilder`), camera driver; also opens the microphone (waveIn) |
| Keyboard Test | `Dewako Keyboard Test1.exe` | 60,416 | .NET Framework 4, WinForms, AnyCPU | .NET 4, keyboard hook, winmm (sound) |
| Battery Test | `DewakoBatteryInfo-1.2.0.exe` | 125,440 | .NET Framework 4, WinForms, AnyCPU | .NET 4, WMI (`Win32_Battery`, `root\wmi` `BatteryStatus`, `BatteryStaticData`, `MSAcpi_ThermalZoneTemperature`), `GetSystemPowerStatus` |
| Sound Test | `DewakoAudioTest.exe` | 1,130,496 | .NET Framework 4.8 x64, WinForms + **WebView2** (UI in `web/index.html`) | .NET 4.8, WebView2 runtime, Windows Core Audio (`IMMDeviceEnumerator`) |
| Screen Test | `DewakoScreenTester.exe` | 598,528 | native x64 Win32 | user32, gdi32, shell32, msimg32, kernel32 only |

Each is one self-contained file: no installer, no configuration files, no side DLLs.
"AnyCPU" means the three x86-marked .NET programs run as 64-bit programs on x64 WinPE
(which has no 32-bit subsystem).

## Windows-only and portable backend components

See `docs/BACKUP.md` and the assessment of 2026-12-08: 8,903 lines are portable (DSB
format, archive, codec, crypto, manifest, restore planner, partition planner, table,
journals, FAT/exFAT formatter, fastcopy); 13,781 lines call Windows directly (disk and
volume IOCTLs, NTFS resize through the NTFS driver, VSS, VHDX, the backup orchestrator).
WinPE is Windows, so all of it is reused; no second engine is introduced.
