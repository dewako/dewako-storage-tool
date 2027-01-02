# Write paths in the recovery environment and their residual risk

Status at the head that carries this file. "Consequence" is what the write would cost if it
reached a medium that was never authorized; it ranks the risk, not how often it could happen.
Nothing here was tested on a real card reader, USB stick or physical PC.

| Class | Meaning |
|---|---|
| **A** | The handle is authorized for one device and medium, and checked again before every write |
| **B** | Authorized, checked once just before one Windows call that then does the work |
| **C** | Opened by name or drive letter; checked just before; Windows enforcement is the only barrier after |
| **D** | Not controlled by this program |

## Inventory

| # | Write path | Class | Consequence | Residual risk and what stands behind it |
|---|---|---|---|---|
| 1 | Clone (both write modes), partition clone, restore, exFAT and fast-clone moves, journal recovery | A | Overwrites a disk | A swap during one write call is not seen. Windows' read-only attribute and the allowance by device and medium. **Low**, untested on a real reader |
| 2 | The app's own file-system writer (create and format), table conversion, finishing a clone, boot-settings updates | A | Overwrites a disk | As row 1 |
| 3 | Partition table write, partition grow (one Windows call each) | B | Overwrites a table | The call is atomic and checked immediately before. **Low** |
| 4 | NTFS shrink and extend (volume handle) | B | Moves files, changes a volume | Windows does many writes after one check. The medium is checked again when the call returns and the operation reports a change. A removed medium failing the volume handle is not verified. **Medium** |
| 5 | Windows' formatter (`FormatEx`): only to format a logical MBR partition where it is | none in the recovery environment | Erases a volume | Refused there (`protect::formatter_offered`). NTFS, exFAT and FAT32 are written by the app's own writer (rows 2 and 3). An earlier version of this file wrongly listed NTFS create and format here. Not refused on installed Windows |
| 6 | `chkdsk /f /x` repair | C | Rewrites file-system metadata | Authorized by letter just before it starts. **Medium** |
| 7 | Volume label | C | Changes one label | **Low** |
| 8 | Unhiding volumes after a converting clone | C | Changes volume attributes | For every volume on every pass (about once a second) the disk is found from the volume and authorized by number, which includes its medium count. **Low** |
| 9 | Destination files: backup, restore test folder, imaging, recovered files, speed-test file | C | Creates or overwrites files on a disk | A destination on the source disk is refused and every destination is authorized by name just before. While running, backup archives and images are re-checked about every 5 seconds and recovered files before each file; the restore-test and benchmark files and the speed-test file (seconds long) are not. A swap between checks is stopped only by Windows enforcement. **Medium** |
| 10 | Operation journals, undo records, logs on the RAM disk | none | none | Not on any medium |
| 11 | Disk attributes at start (offline, read-only) and "bring online" for duplicate IDs | A | The disk's ID | Attributes are kept by the running system, not on the medium (sources byte-identical in every boot run). Bringing online is gated by the allowance |
| 12 | Windows PE mounting a volume (the original defect) | D | Changes file-system metadata | Prevented by the boot policy that keeps every disk offline. Verified in VMs only; **not on physical media** |
| 13 | Command prompt, `diskpart` and other tools in the image | D | Anything | `diskpart` can clear the protection. Not controlled |
| 14 | PowerShell storage-service changes | none | none | Refused in the recovery environment |
| 15 | Third-party recovery programs started from the app | D | Possibly writes to their source | Destination checks apply; their own writes are not controlled. Not re-reviewed in this round |
| 16 | The desktop edition on installed Windows | D | Any disk | By design there is no source protection there; screens and confirmations only |
| 17 | Verification record `NAME.dsb.verify` and the two files beside it: written for a check, restore test, restore or backup; `.failed` also when a backup that has a record does not open, whatever it was opened for | C | Creates or replaces small files next to the archive: the record through a temporary file, a lock file that Windows removes on close, and the failure marker; before allowing a restore it also creates and removes an empty probe file there | The destination is authorized by name just before. A refusal (protected source disk, read-only media) means the check does not run and the archive is not restored; a failure to open that cannot be marked there is reported instead. **Low** |
| 18 | Salvage output: a new `SALVAGED-UNVERIFIED` folder chosen by the user | C | Creates files on a disk | Authorized by name before the folder is made; only new files are created, never an existing one and never a raw disk. The medium is not re-checked while a long salvage runs. **Medium** |

## Classification of what is left

* **Blocking for any claim about physical media:** row 12 and the row 1 and 2 assumption that
  Windows counts a card swap inside a reader. All need a real reader and disposable media
  (`PHYSICAL_VALIDATION.md`).
* **Open, accepted for virtual-disk validation:** rows 4, 6, 9.
* **Added with the B-1 fix, not yet reviewed by the owner:** rows 17 (low) and 18 (medium).
* **Closed or low:** rows 1 to 3, 5, 7, 8, 10, 11, 14.
* **Out of the program's control:** rows 13, 15, 16. They stay documented limitations.

## Hardening done after the review of `2b82050`

* Row 5: Windows' formatter is refused in the recovery environment.
* Row 9: backup archives and images are re-checked while they are written, recovered files before each file. A gate step writes a file in a loop and removes the allowance after 2 seconds: the write stopped within a second (virtual disk, final ISO).
* Row 4: the medium is checked again after a shrink or extend.
* Row 8: no change; it was already re-authorized on every pass.

## Still proposed, not done

* Row 6: refuse `chkdsk /f` in the recovery environment, as the other repair tools are.
* Rows 4 and 9: nothing more can be bound with these Windows interfaces.
