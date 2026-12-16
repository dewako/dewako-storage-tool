# Development roadmap

Phases are gates: a phase is done when its exit test passes, not when its code exists. No dates are given.

| Phase | Work | Exit test | Status |
|---|---|---|---|
| 0 | Audit | this document set | done 2026-12-16 |
| 1 | Approve architecture; fix defects R1–R8 in the current undelete, each with a regression test; stop the automatic PhotoRec start; run `winpe` tests in CI | all eight probes fail to reproduce; VM check repeated | done 2026-12-16 |
| 2 | `recovery-core`: `ReadSource`, image files as sources, partitions, detection, result model, jobs (progress, cancel), recovery logging, minimal verified imaging; Windows-made fixtures | fixtures scan from image and VHDX with identical results | PLANNED |
| 3 | Basic: NTFS (`$ATTRIBUTE_LIST`, timestamps, folders, ADS), FAT32/exFAT chains, Recycle Bin, preview, report | ≥ fixture manifest recovered; zero "wrong" results presented as good | PLANNED |
| 4 | Medium: whole-device scan, lost partitions, orphan records, carver + first handlers (JPEG, PNG, PDF, ZIP/Office, MP4) | carving corpus with measured false positives | PLANNED |
| 5 | Advanced: fragments (JPEG, MP4 first), journals, more handlers | scored corpus; alternatives kept when ambiguous | PLANNED |
| 6 | Multi-pass imaging with maps and resume; RAID | injected errors and degraded virtual arrays | PLANNED |
| 7 | Windows edition UI | end-to-end on VHDX | PLANNED |
| 8 | WinPE edition UI, drivers, portable config | tested in the built ISO | PLANNED |
| 9 | Validation and release, limitations published | full matrix re-run | PLANNED |

UI work for 7 and 8 happens in small steps alongside 3–6; the phases mark when each edition is complete.

The remaining documents (07–31, 33–36, 38, 39, `diagrams/`) are written with the phase that implements their subject.
