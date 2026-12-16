# Beginner guide

For readers who know PC hardware and Windows but not how file systems work inside.

## Why deleted files can often come back

A drive is a long row of numbered blocks. A file system keeps two things apart: the **contents** of your files, and a **catalogue** saying where each file is. Deleting usually changes only the catalogue ("this entry and these blocks are free"). The contents stay until something else is written there.

*Example.* You delete `holiday.jpg` (2 MB) from a memory card. The card's catalogue marks the entry unused. The 2 MB of picture are still in place. If you keep taking photos, the camera will sooner or later use those blocks.

## The first rules

1. Stop using the drive.
2. Never save recovered files onto it.
3. On SSDs, expect little: Windows tells the SSD which blocks are free (TRIM), and the drive may erase them on its own.
4. A drive that clicks or keeps disappearing should be imaged first, or given to a lab.

## What you can do with Dewako today

1. Open the Recovery tab (or "Recover files" in the WinPE storage window).
2. Choose the source drive and a destination on a **different physical drive**.
3. List deleted files, tick what you want, recover.
4. **Open every recovered file.** "good" only means its space has not been given to another file. "unverified" means the drive no longer says where the pieces were, which is common for large files on FAT32 memory cards. "unknown" means reuse could not be checked. Read any warning shown with the list: it says when the list is incomplete.

## Two ways of finding files

| | By catalogue (metadata) | By content (carving) |
|---|---|---|
| Looks at | file-system records | every block, for patterns such as "a JPEG starts here" |
| Names and folders | usually kept | lost |
| Works after formatting | sometimes | often |
| Fragmented files | location known on NTFS | hard: the pieces are scattered |
| Today | Dewako | PhotoRec only |

## Small glossary

| Word | Meaning |
|---|---|
| Sector / cluster | smallest block of a drive / of a file system (often 512 B / 4 KB) |
| Partition table (MBR, GPT) | the list of partitions at the start of a drive |
| Boot sector | a partition's first sector: sizes and where the catalogue is |
| MFT | NTFS's catalogue: one record per file |
| FAT | FAT32's table saying which cluster follows which |
| Bitmap | one bit per cluster: used or free |
| Fragmented | a file stored in several separate pieces |
| Image file | a copy of a whole drive or partition in one file |
| Signature | fixed bytes that start (sometimes end) a file format |
| Hash | a fingerprint of data, used to prove two copies are identical |
