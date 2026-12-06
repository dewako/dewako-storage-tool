//! Storage intelligence and operation management for the Partitions tab.
//!
//! The layers, from the bottom up:
//!
//! - `device`: reading and writing a disk or a disk image at byte offsets, so every
//!   layer above runs the same way on a real disk, a virtual disk and a test image.
//! - `table`: MBR and GPT read from the raw sectors and validated (CRCs, the backup
//!   GPT, overlaps, alignment, limits).
//! - `fs`: NTFS, FAT12, FAT16, FAT32 and exFAT recognised from their boot sectors,
//!   validated (backup boot sectors, mirrors, FAT copies, checksums), and their cluster
//!   allocation read, which gives the smallest size a volume could have.
//! - `capability`: what this app can really do with each file system. The planner
//!   refuses anything not marked supported.
//! - `planner`: a virtual copy of a disk's layout and a queue of operations on it,
//!   validated as a whole before anything touches the disk.
//! - `relocate`: moving a volume's data to a new place on its disk in an order that
//!   never overwrites data not yet copied, with a resumable, verified progress record.
//! - `opjournal`: a persistent record of every operation that changes a disk, written
//!   before each stage, from which interrupted operations are assessed and resumed.
//! - `engine`: the Windows side: running a validated plan through the disk and volume
//!   drivers, stage by stage, and the commands the screen calls.
pub mod capability;
pub mod device;
pub mod fs;
pub mod opjournal;
pub mod planner;
pub mod relocate;
pub mod table;
#[cfg(windows)]
pub mod engine;

use serde::Serialize;

pub(crate) const MIB: u64 = 1 << 20;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// Something found while checking a table, a file system or a plan.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Issue {
    pub severity: Severity,
    /// A stable name for tests and for the screen to key on.
    pub code: &'static str,
    pub message: String,
}

impl Issue {
    pub fn error(code: &'static str, message: impl Into<String>) -> Issue {
        Issue { severity: Severity::Error, code, message: message.into() }
    }
    pub fn warning(code: &'static str, message: impl Into<String>) -> Issue {
        Issue { severity: Severity::Warning, code, message: message.into() }
    }
    pub fn info(code: &'static str, message: impl Into<String>) -> Issue {
        Issue { severity: Severity::Info, code, message: message.into() }
    }
}

pub(crate) fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
pub(crate) fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
pub(crate) fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// CRC-32 (IEEE), as GPT uses it, table driven.
pub(crate) fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 == 1 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            }
            *slot = c;
        }
        t
    });
    let mut crc = !0u32;
    for &b in data {
        crc = table[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

/// Bytes, written short for messages.
pub(crate) fn size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{} MB", bytes >> 20)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc32_matches_the_reference_and_the_clone_code() {
        assert_eq!(super::crc32(b"123456789"), 0xCBF4_3926);
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 7 + 3) as u8).collect();
        assert_eq!(super::crc32(&data), crate::clone::crc32(&data));
    }
}
