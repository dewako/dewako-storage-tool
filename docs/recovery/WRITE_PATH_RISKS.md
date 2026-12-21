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
| 4 | NTFS shrink and extend (volume handle) | B | Moves files, changes a volume | Windows does many writes after one check; the volume belongs to the authorized disk, and a removed medium would make the volume handle fail, which is not verified. **Medium** |
| 5 | Windows' formatter (`FormatEx`) for NTFS create and format | C | Erases a volume | Opens by letter; the disk handle is checked just before. If a card were swapped in that gap and mounted under the same letter, the new card could be formatted. **High consequence, low likelihood; open** |
| 6 | `chkdsk /f /x` repair | C | Rewrites file-system metadata | Authorized by letter just before it starts. **Medium** |
| 7 | Volume label | C | Changes one label | **Low** |
| 8 | Unhiding volumes after a converting clone | C | Changes volume attributes | The disk is found from the volume and authorized by number. **Medium** |
| 9 | Destination files: backup, restore test folder, imaging, recovered files, speed-test file | C | Creates or overwrites files on a disk | A destination on the source disk is refused and every destination is authorized by name just before. A swap in between is stopped only by Windows enforcement. **Medium** |
| 10 | Operation journals, undo records, logs on the RAM disk | none | none | Not on any medium |
| 11 | Disk attributes at start (offline, read-only) and "bring online" for duplicate IDs | A | The disk's ID | Attributes are kept by the running system, not on the medium (sources byte-identical in every boot run). Bringing online is gated by the allowance |
| 12 | Windows PE mounting a volume (the original defect) | D | Changes file-system metadata | Prevented by the boot policy that keeps every disk offline. Verified in VMs only; **not on physical media** |
| 13 | Command prompt, `diskpart` and other tools in the image | D | Anything | `diskpart` can clear the protection. Not controlled |
| 14 | PowerShell storage-service changes | none | none | Refused in the recovery environment |
| 15 | Third-party recovery programs started from the app | D | Possibly writes to their source | Destination checks apply; their own writes are not controlled. Not re-reviewed in this round |
| 16 | The desktop edition on installed Windows | D | Any disk | By design there is no source protection there; screens and confirmations only |

## Classification of what is left

* **Blocking for any claim about physical media:** rows 5, 12 and the row 1 and 2 assumption that
  Windows counts a card swap inside a reader. All need a real reader and disposable media
  (`PHYSICAL_VALIDATION.md`).
* **Open, accepted for virtual-disk validation:** rows 4, 6, 8, 9.
* **Closed or low:** rows 1 to 3, 7, 10, 11, 14.
* **Out of the program's control:** rows 13, 15, 16. They stay documented limitations.

## Proposed hardening, not done

* Row 5: format through the app's own writer for every file system, so the per-write check
  applies to NTFS too.
* Row 6: refuse the repair in the recovery environment, as the other repair tools are.
* Rows 4 and 9: re-check the medium when the call returns and report if it changed.
