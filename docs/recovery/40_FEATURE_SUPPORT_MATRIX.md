# Feature support matrix

State on 2026-12-16. Labels are defined in [01_PRODUCT_OVERVIEW.md](01_PRODUCT_OVERVIEW.md#status-words-used-in-these-documents).

## File systems (native)

| | Detect | Undelete | Lost-volume / damaged recovery |
|---|---|---|---|
| NTFS | TESTED | TESTED, VERIFIED on a small WinPE set; defects open | PLANNED |
| FAT32 | TESTED | TESTED (synthetic); defects open | PLANNED |
| exFAT | TESTED | TESTED (synthetic); defects open | PLANNED |
| FAT12/16 | TESTED | PLANNED | PLANNED |
| BitLocker (locked) | TESTED | UNSUPPORTED until unlocked | – |
| ReFS, ext2/3/4, HFS+, APFS, XFS, Btrfs, ZFS | by name at most | PLANNED, not supported | PLANNED |

## Sources

| Source | Undelete | Imaging | PhotoRec |
|---|---|---|---|
| Mounted volume with a letter | IMPLEMENTED | PLANNED | IMPLEMENTED |
| Volume without letter, lost partition | PLANNED | PLANNED | by whole-drive scan |
| Whole physical drive | PLANNED | TESTED | IMPLEMENTED |
| Image file | PLANNED | – | not offered in the app |
| RAID set built by Dewako | PLANNED | PLANNED | PLANNED |

## Editions

| Feature | Windows | WinPE |
|---|---|---|
| Deleted files (metadata) | IMPLEMENTED | TESTED in VM |
| PhotoRec / TestDisk | IMPLEMENTED, user supplies tools | UNSUPPORTED today (not on the media) |
| Raw imaging, hex view, surface map | TESTED | PLANNED (not in the WinPE window) |
| Preview, report, pause, resume | PLANNED | PLANNED |

## File formats

No format has a native handler: for every format, native carving, validation and reconstruction are **PLANNED**. Undelete copies any file type from metadata without looking at its content.

PhotoRec families offered by the desktop screen (external, not validated by Dewako): jpg, gif, png, bmp, tif (incl. CR2/NEF/DNG), psd, raf, orf, rw2, x3f, crw, mov (incl. MP4), mkv, riff (AVI/WAV), mpg, flv, asf, mp3, flac, ogg, doc, zip, pdf, txt, rar, 7z, gz, tar, pst, sqlite.

| Planned native group | Formats | Status |
|---|---|---|
| Images | JPG PNG GIF BMP TIFF WebP HEIC PSD CR2 CR3 NEF ARW DNG RAF ORF | PLANNED |
| Video | MP4 MOV AVI MKV 3GP MTS M2TS MXF WebM | PLANNED |
| Audio | MP3 WAV FLAC AAC M4A OGG WMA AIFF | PLANNED |
| Documents | PDF DOC(X) XLS(X) PPT(X) TXT RTF ODT CSV HTML XML JSON | PLANNED |
| Archives | ZIP RAR 7Z TAR GZ ISO | PLANNED |
| Programs | EXE DLL SYS MSI APK JAR ELF (files only, not installed applications) | PLANNED |
| Databases | SQLite, DB, MDB, ACCDB, PST | PLANNED |
| Virtual disks | VHD VHDX VMDK QCOW2 | PLANNED |

## RAID

RAID 0/1/5/6/10: PLANNED. Nothing today (Windows-presented arrays are read as ordinary disks).
