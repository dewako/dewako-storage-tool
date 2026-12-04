# Partition test checklist (virtual disk only)

Work only on the 2 GB disk (usually listed as "Msft Virtual Disk"). **Check the disk name and size before every confirmation.** Never test on another disk.

Open the app as administrator, go to Partitions and refresh. Mark each step Pass or Fail, and copy any error text.

| # | Action | Expected | Result |
|---|--------|----------|--------|
| 1 | Initialize the disk (GPT) | Disk shows as unallocated | |
| 2 | Create a 500 MB NTFS partition | Appears with a drive letter | |
| 3 | Change its label | New label shows | |
| 4 | Change its drive letter | New letter shows in File Explorer | |
| 5 | Copy a few files to it, then Check file system | No errors reported | |
| 6 | Optimize | Finishes without error | |
| 7 | Drag the right edge to grow to 1000 MB | Size grows, files still open | |
| 8 | Shrink to 700 MB | Size shrinks, files still open | |
| 9 | Right-click, Extend into free space | Fills the disk, files still open | |
| 10 | Shrink to 700 MB, create a second partition | Both appear | |
| 11 | Delete the second, then Merge free space into the first | One partition, files still open | |
| 12 | Shrink again, create an exFAT partition, try to resize it | App explains it cannot | |
| 13 | Format a partition | Empty, with the chosen file system | |
| 14 | Type something other than "yes" at a confirmation | Nothing happens | |
| 15 | Remove a drive letter | Letter disappears | |
| 16 | Delete all partitions | Disk is unallocated | |

When finished, detach the disk (in an administrator PowerShell, from the project folder):

```powershell
.\testing\test-disk.ps1 -Detach
```

You can then delete `testing\dewako-test.vhdx`.

Recovery and imaging tests are separate; use a spare USB stick for those.
