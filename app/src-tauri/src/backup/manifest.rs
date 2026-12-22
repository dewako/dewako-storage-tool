//! What an archive records about its source, as JSON inside the manifest record (sealed
//! with the rest when the archive is encrypted). The results record, written last,
//! holds what was only known at the end: totals, unreadable sectors, timings.
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SourceDisk {
    pub number: u32,
    pub model: String,
    pub vendor: String,
    pub serial: String,
    pub size: u64,
    pub logical_sector: u64,
    pub physical_sector: u64,
    /// "GPT", "MBR" or "RAW".
    pub style: String,
    /// GPT disk GUID or MBR signature.
    pub table_id: String,
    pub bus: String,
    pub removable: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Method {
    /// Used clusters and every file system structure.
    UsedSpace,
    /// Every sector of the partition.
    EverySector,
    /// Not in the archive, at the user's choice. Listed so nothing is left out silently.
    Excluded,
}

/// A stretch of a partition that is in the archive as zeros on purpose, not as it was on the
/// disk. Listed so nothing is left out silently.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Exclusion {
    /// What it is: the file of the system that owns the clusters.
    pub what: String,
    /// Where it starts, in bytes from the start of the partition.
    pub offset: u64,
    pub length: u64,
    /// Why it is not captured as it is.
    pub why: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PartEntry {
    /// Position in this list; chunks refer to it.
    pub index: u16,
    pub number: u32,
    pub offset: u64,
    pub length: u64,
    /// GPT type GUID or MBR type, as text.
    pub type_id: String,
    pub kind: String,
    pub unique: String,
    pub name: String,
    pub attributes: u64,
    pub active: bool,
    pub logical: bool,
    pub letter: String,
    pub label: String,
    /// File system found: "NTFS", "FAT32", "exFAT", "BitLocker", "unknown", …
    pub fs: String,
    /// Bytes per sector the file system was made with, when known.
    pub fs_sector: u64,
    /// Size of the file system, when known (may be less than the partition).
    pub fs_size: u64,
    /// "fully supported", "raw backup only", "unsupported" (see capability.rs).
    pub support: String,
    pub method: Method,
    /// Bytes stored for this partition (before compression).
    pub captured: u64,
    /// "offline (volume locked)", "VSS snapshot (crash-consistent)", "read directly
    /// while mounted (not consistent)", "not mounted".
    pub consistency: String,
    pub notes: Vec<String>,
    /// Ranges stored as zeros on purpose (see `Exclusion`). Empty for an exact image.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusions: Vec<Exclusion>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FileEntry {
    pub n: u64,
    /// Path inside the archive, '/' separated, relative to the selection root.
    pub path: String,
    pub dir: bool,
    pub size: u64,
    pub attributes: u32,
    /// Seconds since 1970.
    pub modified: i64,
    pub created: i64,
    /// Why it was left out, if it was.
    pub skipped: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Manifest {
    pub format: String,
    pub tool: String,
    pub created: u64,
    /// "disk", "partitions" or "files".
    pub kind: String,
    pub description: String,
    pub tags: Vec<String>,
    pub source: SourceDisk,
    /// The partition table as read: entries, in table order.
    pub partitions: Vec<PartEntry>,
    /// Disk ranges outside partitions that are in the archive (tables, boot code).
    pub disk_ranges: Vec<(u64, u64)>,
    /// "auto", "used-space" or "every-sector", as chosen.
    pub method: String,
    pub compression: super::codec::Compression,
    pub encryption: String,
    pub chunk_size: u32,
    /// "live (VSS)", "offline", "auto".
    pub mode: String,
    pub files: Vec<FileEntry>,
    /// Roots for a file archive: the folders/files picked.
    pub file_roots: Vec<String>,
    pub limitations: Vec<String>,
    /// BLAKE3 of the list of extents to capture, so a resumed backup can prove it is
    /// continuing the same plan.
    pub plan_hash: String,
}

/// A stretch of one file of a file archive.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRange {
    /// The file's number in the manifest's list.
    pub file: u64,
    /// Where it starts, in bytes from the start of the file.
    pub offset: u64,
    pub length: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Results {
    pub finished: u64,
    pub original_bytes: u64,
    pub stored_bytes: u64,
    pub chunks: u64,
    pub zero_chunks: u64,
    pub raw_chunks: u64,
    pub compressed_chunks: u64,
    /// Ranges that could not be read: stored as zeros and listed here.
    pub unreadable: Vec<(u64, u64)>,
    /// The same ranges for a file archive, each with the file it is in. `unreadable` places a
    /// file's range by the file's number, so there only the number of entries means anything;
    /// which file a range belongs to is told here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreadable_files: Vec<FileRange>,
    pub sessions: u32,
    pub elapsed_ms: u64,
    pub read_ms: u64,
    pub compress_ms: u64,
    pub encrypt_ms: u64,
    pub write_ms: u64,
    pub cpu_percent: f64,
    pub peak_memory: u64,
    pub consistency: Vec<String>,
}

/// A size for a person: KiB below one MiB, else MiB with one decimal.
pub fn size_text(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MiB", bytes as f64 / (1u64 << 20) as f64)
    } else {
        format!("{} KiB", bytes.div_ceil(1024))
    }
}

impl PartEntry {
    /// How the partition is named in what a person reads: "Partition 2 (NTFS, C:)".
    fn named(&self) -> String {
        if self.letter.is_empty() {
            format!("Partition {} ({})", self.number, self.fs)
        } else {
            format!("Partition {} ({}, {}:)", self.number, self.fs, self.letter)
        }
    }

    /// What a restore of this partition must tell the person when part of it is in the archive
    /// as zeros on purpose, or None when the archive holds it exactly.
    pub fn exclusion_warning(&self) -> Option<String> {
        if self.exclusions.is_empty() {
            return None;
        }
        let total: u64 = self.exclusions.iter().map(|x| x.length).sum();
        Some(format!(
            "{} was backed up from a live snapshot: {} of Windows' own snapshot storage ({} range(s)) is in the archive as zeros, not as it was, and is restored as zeros. The rest of the volume is restored as captured, but it will not hold the restore points (shadow copies) the original had, and it is not a sector-for-sector copy of the original. The ranges are listed in the archive's details.",
            self.named(),
            size_text(total),
            self.exclusions.len()
        ))
    }

    /// One line for each range stored as zeros on purpose, for listings of the archive.
    pub fn exclusion_lines(&self) -> Vec<String> {
        self.exclusions
            .iter()
            .map(|x| format!("{}: {} at byte {} of the partition, {} (stored as zeros: {})", self.named(), x.what, x.offset, size_text(x.length), x.why))
            .collect()
    }
}

impl Manifest {
    pub fn part(&self, index: u16) -> Option<&PartEntry> {
        self.partitions.iter().find(|p| p.index == index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(letter: &str, exclusions: Vec<Exclusion>) -> PartEntry {
        PartEntry {
            index: 1, number: 2, offset: 0, length: 0, type_id: String::new(), kind: String::new(), unique: String::new(),
            name: String::new(), attributes: 0, active: false, logical: false, letter: letter.into(), label: String::new(),
            fs: "NTFS".into(), fs_sector: 0, fs_size: 0, support: String::new(), method: Method::UsedSpace, captured: 0,
            consistency: String::new(), notes: vec![], exclusions,
        }
    }
    fn range(what: &str, offset: u64, length: u64) -> Exclusion {
        Exclusion { what: what.into(), offset, length, why: "because".into() }
    }

    #[test]
    fn an_exact_partition_has_no_exclusion_warning_or_lines() {
        let p = part("C", vec![]);
        assert_eq!(p.exclusion_warning(), None);
        assert!(p.exclusion_lines().is_empty());
    }

    #[test]
    fn a_partition_with_zeroed_ranges_says_what_is_restored_as_zeros() {
        let p = part("C", vec![range("System Volume Information\\{a}", 100, 32 << 20), range("System Volume Information\\{b}", 5000, 64 << 10)]);
        let w = p.exclusion_warning().expect("a warning");
        assert!(w.starts_with("Partition 2 (NTFS, C:)"), "{w}");
        assert!(w.contains("32.1 MiB") && w.contains("2 range(s)") && w.contains("restored as zeros"), "{w}");
        assert!(w.contains("restore points") && w.contains("not a sector-for-sector copy"), "{w}");
        let lines = p.exclusion_lines();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("{a}") && lines[0].contains("at byte 100") && lines[0].contains("32.0 MiB"), "{}", lines[0]);
        assert!(lines[1].contains("64 KiB") && lines[1].contains("because"), "{}", lines[1]);
        assert!(part("", vec![range("x", 0, 1)]).exclusion_warning().unwrap().starts_with("Partition 2 (NTFS) "));
    }
}
