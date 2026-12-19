# Physical validation of source-disk protection (for the owner to run)

The recovery environment (WinPE) was shown in virtual machines to leave a source disk byte-identical through boot, opening the app, searching and recovering. A virtual machine cannot present a **removable** disk (USB stick, memory card) or a real SATA/NVMe/USB disk being plugged in, and it cannot start from a real firmware. This procedure checks those cases on real hardware, with disposable media, and tells you what counts as a pass.

It is a procedure for a person to run. Nothing in it was run on a physical computer by the author. The two scripts it uses were tested on virtual disks only (see "What was and was not tested").

## 1. What you need

* **Two disposable USB sticks** (any size up to 64 GB, nothing on them you want) and, if you have one, **one disposable SD card** with a reader. Stick 1 is the *test stick* (it holds deleted files). Stick 2 is the *boot stick* (it holds the recovery ISO). The SD card is a second test medium.
* A Windows PC for preparing the media (administrator rights), called **PC A**.
* A computer to boot the recovery ISO on, called **PC B**. It can be PC A. Prefer a PC whose internal drives are backed up: the first run of any new boot environment on real hardware deserves that.
* The ISO `Dewako_Storage_Suite_WinPE_x64.iso` from the pull request's evidence, and its SHA-256 (the evidence folder lists it). Check it before use: `Get-FileHash <iso> -Algorithm SHA256`.
* A tool to write the ISO to the boot stick (Rufus, or Windows' "Create bootable USB" with the ISO's contents copied onto a FAT32 stick). Use UEFI and Secure Boot if PC B supports them; repeat in BIOS/CSM mode if it also supports that.
* The two scripts in `testing/physical/` of the repository: `prepare-test-media.ps1` and `hash-disk.ps1`. Copy `hash-disk.ps1` onto the **boot stick** (its root), so the recovery environment can run it.

## 2. Rules that keep this safe

1. **Only disposable media may be erased.** `prepare-test-media.ps1` erases a whole disk. It refuses the boot or system disk, anything over 64 GB, and anything that is not removable or USB, and makes you type `ERASE DISK <n>`. It still cannot know which stick you value. Remove every other USB stick, card and external drive from PC A while you run it.
2. **Disk numbers change.** Windows renumbers disks when media is plugged in or out. Read the number from the script's own summary (model, size, what is on it) each time, never from memory. `-CheckOnly` shows the same summary and changes nothing.
3. **Never plug the test stick or card into any Windows PC after it has been prepared and before the test.** Windows would mount it and, on NTFS, write to it. That is the very thing being tested. The script takes the disk offline before it hashes it, so its baseline is the disk at rest.
4. **If anything looks wrong, stop.** Do not continue on PC B if a screen shows an internal disk as `[NOT write-protected]` that you did not expect, or if the computer asks to format something.

## 3. Prepare the media (on PC A)

1. Plug in **only the test stick**. In an administrator PowerShell, in the folder with the scripts:
   `powershell -ExecutionPolicy Bypass -File prepare-test-media.ps1 -DiskNumber <n> -CheckOnly`
   Check the model, size and the partitions it lists. It must say it would accept the disk.
2. Run it for real (drop `-CheckOnly`): type `ERASE DISK <n>` when asked. It makes one 512 MB NTFS volume labelled `DEWAKOTEST`, writes 23 files that it then deletes (so there are deleted files to lose) and 1 that it keeps, saves a manifest (names, sizes, SHA-256) in `Documents\Dewako-physical-test`, takes the disk **offline**, and prints a baseline line like:
   `SHA256 <64 hex digits>  (the first 1024 MB and the last 1 MB)`
   Write that line down against the stick's label. This is the stick's state at rest.
3. Unplug the stick. Do not plug it in anywhere else.
4. Repeat 1 to 3 for the SD card (another baseline line).
5. Write the ISO to the boot stick and copy `hash-disk.ps1` onto it.

## 4. The tests (on PC B)

For every test: note the PC model, firmware mode (UEFI/Secure Boot or BIOS), the stick's brand, and take a photo or screenshot of each screen mentioned.

| # | Test | Steps | Pass if | What it shows |
|---|---|---|---|---|
| T1 | Stick present at boot, app never opened | Plug the test stick and the boot stick into PC B. Boot from the boot stick. At the launcher (first screen) **do nothing**. Open the command prompt button and run the hash command in section 5 for the test stick. | the hash equals the baseline | whether anything wrote to a removable disk **before** the launcher ran. This is the main open question |
| T2 | Stick present, app opened, nothing confirmed | As T1, then open the storage window and visit Disks and Recover files. Choose the test volume, Find deleted files. Do **not** press any button that asks to allow writing. Hash again | the hash equals the baseline; Disks page shows the stick as `[read-only]` | scanning and listing do not write to a removable disk |
| T3 | Stick plugged in after boot | Boot with only the boot stick. After the launcher is up, plug in the test stick, press Refresh on the Disks page. Hash | equals the baseline | hot-plug of a removable disk |
| T4 | SD card, same as T1 to T3 | Use the card (in the PC's own reader if it has one, otherwise a USB reader) | equals the card's baseline | the card reader path |
| T5 | Recovery works and still reads only | With the test stick present (as T2), recover the deleted files to the boot stick's second partition or an internal-disk folder you do not mind (the app asks to allow writing there; answer Yes only for that destination). Hash the test stick again | the test stick still equals its baseline; the recovered files match the manifest hashes | recovery from a protected removable disk |
| T6 | Allowing writing is per device | Allow writing to the test stick (Disks page, Allow writing, confirm). Copy a file to it. Unplug it, plug the **SD card** in the same port, Refresh | the card is shown `[read-only]`, not writable; a write to it is refused | the allowance does not pass to other media on a real hot-swap |
| T7 | A USB hard disk or SSD in an enclosure (if you have a disposable one) | Prepare it with the script (the script accepts USB disks up to 64 GB; larger disks are refused, so use a small one) and repeat T1 | equals baseline | a USB disk that is not flagged removable |

If you can only do some, do T1 first: it decides whether further work is needed.

## 5. Hashing inside the recovery environment

The recovery environment has Windows PowerShell 5.1 but not the `Get-Disk` command. In its command prompt (launcher, "Command prompt"), find the boot stick's drive letter and run, replacing `D:` and the number:

`powershell -ExecutionPolicy Bypass -File D:\hash-disk.ps1 -DiskNumber <n> -FirstMB 1024`

To learn which number is the test stick, run `diskpart`, then `list disk`; the test stick is the small one that shows 512 MB used; type `exit` afterwards. The script prints the disk's device name, size and whether it is offline or read-only, then `SHA256 <hex>  (the first 1024 MB and the last 1 MB)`. It only reads. Compare the hex with your baseline, character by character.

To also see the protection state, in `diskpart`: `select disk <n>`, then `attributes disk`. `Current Read-only State : Yes` means the protection is on.

## 6. Reading the results

* **All hashes equal, protection shown:** the protection works for that kind of media on that PC. Report the PC, firmware and media.
* **T1 hash differs:** the media was written before the launcher ran. Windows mounted it at arrival and the SAN policy did not hold it offline. That media type is **not** protected. Keep the media untouched and tell the author: which clusters changed can be found by comparing a full-disk image taken in a write-blocked way, and the next steps to try are the `StorageDevicePolicies\WriteProtect` registry value for USB storage and keeping removable disks offline from boot, both untested.
* **T1 equal, T3 differs:** the arrival of a removable disk after boot is the gap.
* **T6 shows the card as writable:** the allowance leaked. Stop and report; do not use the card.
* A hash that cannot be computed (access denied, "short read") is not a pass.

## 7. What was and was not tested

| Statement | Status |
|---|---|
| Boot, open and recovery leave a **virtual** fixed disk byte-identical (Secure Boot and BIOS) | **Verified** in Hyper-V virtual machines, many runs |
| A virtual disk hot-plugged after boot arrives offline and read-only, with a new device name | **Verified** (Hyper-V SCSI) |
| The protection code can set and clear read-only and offline on a **real SD card** under the installed Windows 11, and a write was then refused | **Verified**, not in WinPE |
| `prepare-test-media.ps1` refuses the system disk, an NVMe disk and a 2 TB USB disk (`-CheckOnly`), and works end to end on a virtual disk; its baseline hash equals a later read-only hash of the same disk | **Verified** on this PC with virtual disks; Windows PowerShell 5.1 |
| `hash-disk.ps1` agrees with two independent hashers (PowerShell 7 and Python) on a virtual disk, whole and partial | **Verified** on the installed Windows |
| `hash-disk.ps1` runs inside WinPE's PowerShell and agrees with the host baseline of the same disk (`5CA2F083…611C`; the disk showed `read-only=True`) | **Verified** in a BIOS VM with the final ISO (screenshot in the evidence folder) |
| WinPE keeps a **USB stick or memory card** offline or read-only from boot | **Not verified.** Microsoft's SAN policy page does not say either way. This is what T1 to T4 test |
| A physical hot-swap gives the new disk a new device name | **Assumption**, observed only with virtual disks |
| Media with a hardware write-lock switch | Not tested; the lock would make T1 meaningless, so leave the switch **off** during the tests and **on** only when hashing on PC A |
