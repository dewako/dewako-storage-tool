//! MBR and GPT partition tables read from the raw sectors and validated.
//!
//! Windows' own layout query hides damage: it reports the primary GPT and repairs or
//! ignores the backup, and it does not check alignment or overlap. This reads both GPT
//! headers and entry arrays with their CRCs, walks MBR extended partitions, and lists
//! every problem it finds, so an operation can be refused before it starts.
use super::device::Device;
use super::{crc32, le16, le32, le64, Issue, MIB};
use serde::Serialize;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    #[serde(rename = "MBR")]
    Mbr,
    #[serde(rename = "GPT")]
    Gpt,
    #[serde(rename = "RAW")]
    Raw,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Entry {
    /// Position in the table: the GPT entry index, or MBR slot 0-3 and 4+ for logical
    /// partitions in extended-partition order.
    pub slot: usize,
    pub offset: u64,
    pub length: u64,
    /// GPT type GUID, or the MBR type byte as two hex digits.
    pub type_id: String,
    /// What the type means: "Basic data", "EFI system", "Recovery", "MSR", "Extended"...
    pub kind: String,
    /// GPT unique partition GUID; empty on MBR.
    pub unique: String,
    pub name: String,
    pub attributes: u64,
    pub active: bool,
    pub logical: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct Table {
    pub style: Style,
    pub sector: u64,
    pub disk_size: u64,
    /// GPT disk GUID or MBR signature (8 hex digits).
    pub disk_id: String,
    /// Where partitions may lie: GPT first and last usable LBA (in bytes, end
    /// exclusive), or from the first sector after the MBR to the end of the disk.
    pub usable: (u64, u64),
    /// GPT entries the table can hold; 4 primary slots on MBR.
    pub capacity: usize,
    /// Partitions, in on-disk order. MBR extended containers are not listed.
    pub entries: Vec<Entry>,
    pub issues: Vec<Issue>,
    /// Whether the backup GPT (header and entries) was read and matches the primary.
    pub backup_ok: bool,
    /// MBR extended partitions, which hold logical ones: (offset, length).
    pub containers: Vec<(u64, u64)>,
}

impl Table {
    pub fn has_errors(&self) -> bool {
        self.issues.iter().any(|i| i.severity == super::Severity::Error)
    }
}

pub const BASIC_DATA: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
pub const EFI_SYSTEM: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
pub const MSR: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
pub const RECOVERY: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";
const LDM_METADATA: &str = "5808c8aa-7e8f-42e0-85d2-e1e90434cfb3";
const LDM_DATA: &str = "af9b60a0-1431-4f62-bc68-3311714a69ad";
const STORAGE_SPACES: &str = "e75caf8f-f680-4cee-afa3-b001e56efc2d";

pub fn gpt_kind(type_guid: &str) -> &'static str {
    match type_guid {
        BASIC_DATA => "Basic data",
        EFI_SYSTEM => "EFI system",
        MSR => "Microsoft reserved",
        RECOVERY => "Recovery",
        LDM_METADATA | LDM_DATA => "Dynamic disk",
        STORAGE_SPACES => "Storage Spaces",
        _ => "Other",
    }
}

pub fn mbr_kind(code: u8) -> &'static str {
    match code {
        0x01 | 0x04 | 0x06 | 0x0E => "FAT",
        0x07 => "Basic data",
        0x0B | 0x0C => "FAT32",
        0x05 | 0x0F | 0x85 => "Extended",
        0x27 => "Recovery",
        0x42 => "Dynamic disk",
        0x83 => "Linux",
        0xEE => "GPT protective",
        0xEF => "EFI system",
        _ => "Other",
    }
}

/// A GUID stored in GPT byte order, printed as Windows prints it.
pub fn guid(b: &[u8]) -> String {
    crate::disks::guid(b)
}

fn read(dev: &dyn Device, lba: u64, count: u64) -> std::io::Result<Vec<u8>> {
    let s = dev.sector();
    dev.read_vec(lba * s, (count * s) as usize)
}

/// One GPT header and its entry array, checked on its own.
struct GptCopy {
    header: Vec<u8>,
    entries: Vec<u8>,
    header_crc_ok: bool,
    entries_crc_ok: bool,
}

fn read_gpt(dev: &dyn Device, lba: u64) -> Option<GptCopy> {
    let s = dev.sector() as usize;
    let header = read(dev, lba, 1).ok()?;
    if &header[..8] != b"EFI PART" {
        return None;
    }
    let size = le32(&header, 12) as usize;
    if !(92..=s).contains(&size) {
        return Some(GptCopy { header, entries: Vec::new(), header_crc_ok: false, entries_crc_ok: false });
    }
    let mut copy = header[..size].to_vec();
    copy[16..20].fill(0);
    let header_crc_ok = crc32(&copy) == le32(&header, 16);
    let (count, entry_size) = (le32(&header, 80) as usize, le32(&header, 84) as usize);
    if !(128..=4096).contains(&entry_size) || entry_size % 8 != 0 || count == 0 || count > 16384 {
        return Some(GptCopy { header, entries: Vec::new(), header_crc_ok, entries_crc_ok: false });
    }
    let bytes = count * entry_size;
    let entries = read(dev, le64(&header, 72), bytes.div_ceil(s) as u64)
        .map(|mut e| {
            e.truncate(bytes);
            e
        })
        .unwrap_or_default();
    let entries_crc_ok = entries.len() == bytes && crc32(&entries) == le32(&header, 88);
    Some(GptCopy { header, entries, header_crc_ok, entries_crc_ok })
}

/// Reads and validates the partition table of `dev`.
pub fn read_table(dev: &dyn Device) -> std::io::Result<Table> {
    let s = dev.sector();
    let disk_size = dev.len() / s * s;
    let last_lba = disk_size / s - 1;
    let mbr = read(dev, 0, 1)?;
    let mut t = Table {
        style: Style::Raw,
        sector: s,
        disk_size,
        disk_id: String::new(),
        usable: (0, disk_size),
        capacity: 0,
        entries: Vec::new(),
        issues: Vec::new(),
        backup_ok: false,
        containers: Vec::new(),
    };
    let signed = mbr[510] == 0x55 && mbr[511] == 0xAA;
    let protective = signed && (0..4).any(|i| mbr[446 + 16 * i + 4] == 0xEE);
    let primary = read_gpt(dev, 1);
    // Windows decides as UEFI does: a protective MBR means GPT. A valid MBR without
    // one is an MBR disk, even with a GPT header left behind by a conversion.
    if protective {
        gpt_table(dev, &mut t, primary, last_lba);
    } else if signed {
        if primary.is_some() {
            t.issues.push(Issue::info(
                "stale-gpt",
                "An old GPT header is still on the disk from before it was converted to MBR. Windows ignores it.",
            ));
        }
        mbr_table(dev, &mut t, &mbr);
    } else if primary.is_some() {
        t.issues.push(Issue::warning("gpt-no-protective-mbr", "The GPT has no protective MBR in front of it."));
        gpt_table(dev, &mut t, primary, last_lba);
    } else {
        return Ok(t);
    }
    validate(&mut t);
    Ok(t)
}

fn gpt_table(dev: &dyn Device, t: &mut Table, primary: Option<GptCopy>, last_lba: u64) {
    t.style = Style::Gpt;
    let s = t.sector;
    let primary = primary.filter(|p| p.header_crc_ok && p.entries_crc_ok);
    // The backup header's place comes from the primary; if the primary is damaged, it
    // is looked for in the disk's last sector.
    let backup_lba = primary.as_ref().map_or(last_lba, |p| le64(&p.header, 32));
    let backup = read_gpt(dev, backup_lba).filter(|b| b.header_crc_ok && b.entries_crc_ok);
    let chosen = match (&primary, &backup) {
        (Some(p), _) => p,
        (None, Some(b)) => {
            t.issues.push(Issue::error(
                "gpt-primary-damaged",
                "The primary GPT is damaged; only the backup at the end of the disk is intact. Nothing will be changed until the table is repaired.",
            ));
            b
        }
        (None, None) => {
            t.issues.push(Issue::error("gpt-unreadable", "Neither the primary nor the backup GPT is intact."));
            return;
        }
    };
    let h = &chosen.header;
    t.disk_id = format!("{{{}}}", guid(&h[56..72]));
    t.usable = (le64(h, 40) * s, (le64(h, 48) + 1) * s);
    t.capacity = le32(h, 80) as usize;
    if let (Some(p), Some(b)) = (&primary, &backup) {
        let same_fields = le64(&p.header, 24) == le64(&b.header, 32)
            && le64(&p.header, 32) == le64(&b.header, 24)
            && p.header[40..72] == b.header[40..72]
            && p.header[80..92] == b.header[80..92];
        if !same_fields || p.entries != b.entries {
            t.issues.push(Issue::error("gpt-backup-differs", "The backup GPT does not match the primary."));
        } else {
            t.backup_ok = true;
        }
        if le64(&p.header, 24) != 1 {
            t.issues.push(Issue::error("gpt-primary-location", "The primary GPT header names the wrong sector for itself."));
        }
    } else if primary.is_some() {
        t.issues.push(Issue::error(
            "gpt-backup-damaged",
            "The backup GPT at the end of the disk is missing or damaged. Windows repairs it when it next writes the table; until then nothing will be changed here.",
        ));
    }
    if backup_lba != last_lba {
        t.issues.push(Issue::warning(
            "gpt-backup-not-last",
            "The backup GPT is not in the disk's last sector (the disk was probably enlarged or cloned to a bigger one). Space after it cannot be used until the table is rewritten.",
        ));
    }
    let entry_size = le32(h, 84) as usize;
    let mut seen = std::collections::HashSet::new();
    for (i, e) in chosen.entries.chunks_exact(entry_size).enumerate() {
        if e[..16].iter().all(|&b| b == 0) {
            continue;
        }
        let (first, last) = (le64(e, 32), le64(e, 40));
        let type_id = guid(&e[..16]);
        let unique = guid(&e[16..32]);
        if !seen.insert(unique.clone()) {
            t.issues.push(Issue::error("gpt-duplicate-guid", format!("Two partitions share the unique GUID {unique}.")));
        }
        let name_units: Vec<u16> = (0..36).map(|k| le16(e, 56 + 2 * k)).take_while(|&u| u != 0).collect();
        if last < first {
            t.issues.push(Issue::error("entry-negative", format!("Entry {i} ends before it starts.")));
            continue;
        }
        t.entries.push(Entry {
            slot: i,
            offset: first * s,
            length: (last - first + 1) * s,
            kind: gpt_kind(&type_id).into(),
            type_id,
            unique,
            name: String::from_utf16_lossy(&name_units),
            attributes: le64(e, 48),
            active: false,
            logical: false,
        });
    }
}

fn mbr_table(dev: &dyn Device, t: &mut Table, mbr: &[u8]) {
    t.style = Style::Mbr;
    let s = t.sector;
    t.disk_id = format!("{:08x}", le32(mbr, 440));
    t.usable = (s, t.disk_size);
    t.capacity = 4;
    let mut extended = None;
    for slot in 0..4 {
        let e = &mbr[446 + 16 * slot..462 + 16 * slot];
        let (code, start, count) = (e[4], u64::from(le32(e, 8)), u64::from(le32(e, 12)));
        if code == 0 || count == 0 {
            continue;
        }
        if e[0] != 0 && e[0] != 0x80 {
            t.issues.push(Issue::warning("mbr-boot-flag", format!("Slot {slot} has an invalid boot flag {:#04x}.", e[0])));
        }
        if [0x05, 0x0F, 0x85].contains(&code) {
            if extended.is_some() {
                t.issues.push(Issue::error("mbr-two-extended", "The MBR has more than one extended partition."));
            }
            extended = Some((start, count));
            t.containers.push((start * s, count * s));
            continue;
        }
        t.entries.push(Entry {
            slot,
            offset: start * s,
            length: count * s,
            type_id: format!("{code:02x}"),
            kind: mbr_kind(code).into(),
            unique: String::new(),
            name: String::new(),
            attributes: 0,
            active: e[0] == 0x80,
            logical: false,
        });
    }
    // Logical partitions: a chain of EBRs, each giving one partition relative to
    // itself and the next EBR relative to the extended partition's start.
    if let Some((base, count)) = extended {
        let mut next = 0u64;
        let mut seen = std::collections::HashSet::new();
        for slot in 4.. {
            if !seen.insert(next) || slot > 4 + 128 {
                t.issues.push(Issue::error("ebr-loop", "The chain of logical partitions loops."));
                break;
            }
            if next >= count {
                t.issues.push(Issue::error("ebr-outside", "A logical partition record lies outside the extended partition."));
                break;
            }
            let Ok(ebr) = read(dev, base + next, 1) else {
                t.issues.push(Issue::error("ebr-unreadable", "A logical partition record could not be read."));
                break;
            };
            if ebr[510] != 0x55 || ebr[511] != 0xAA {
                t.issues.push(Issue::error("ebr-signature", "A logical partition record has no signature."));
                break;
            }
            let (e, link) = (&ebr[446..462], &ebr[462..478]);
            if e[4] != 0 && le32(e, 12) != 0 {
                t.entries.push(Entry {
                    slot,
                    offset: (base + next + u64::from(le32(e, 8))) * s,
                    length: u64::from(le32(e, 12)) * s,
                    type_id: format!("{:02x}", e[4]),
                    kind: mbr_kind(e[4]).into(),
                    unique: String::new(),
                    name: String::new(),
                    attributes: 0,
                    active: e[0] == 0x80,
                    logical: true,
                });
            }
            if link[4] == 0 || le32(link, 12) == 0 {
                break;
            }
            next = u64::from(le32(link, 8));
        }
    }
}

/// Checks that apply to both styles: bounds, overlaps, alignment, MBR limits.
fn validate(t: &mut Table) {
    let (lo, hi) = t.usable;
    for e in &t.entries {
        if e.length == 0 {
            t.issues.push(Issue::error("entry-empty", format!("Partition in slot {} has no length.", e.slot)));
        }
        if e.offset < lo || e.offset + e.length > hi {
            t.issues.push(Issue::error(
                "entry-outside",
                format!("Partition in slot {} lies outside the usable area of the disk.", e.slot),
            ));
        }
        if e.offset % MIB != 0 {
            let physical_ok = e.offset % 4096 == 0;
            t.issues.push(if physical_ok {
                Issue::info("entry-not-mib", format!("Partition in slot {} does not start on a 1 MB boundary.", e.slot))
            } else {
                Issue::warning(
                    "entry-misaligned",
                    format!("Partition in slot {} is not aligned to 4 KB, which slows Advanced Format and SSD drives.", e.slot),
                )
            });
        }
        if t.style == Style::Mbr && (e.offset + e.length) / t.sector > u64::from(u32::MAX) + 1 {
            t.issues.push(Issue::error("mbr-limit", format!("Partition in slot {} goes past the MBR limit of 2 TB.", e.slot)));
        }
    }
    let mut sorted: Vec<&Entry> = t.entries.iter().collect();
    sorted.sort_by_key(|e| e.offset);
    for pair in sorted.windows(2) {
        if pair[0].offset + pair[0].length > pair[1].offset {
            t.issues.push(Issue::error(
                "entry-overlap",
                format!("Partitions in slots {} and {} overlap.", pair[0].slot, pair[1].slot),
            ));
        }
    }
    if t.style == Style::Mbr && t.disk_size / t.sector > u64::from(u32::MAX) + 1 {
        t.issues.push(Issue::warning("mbr-large-disk", "This disk is larger than MBR can address; space past 2 TB is unusable."));
    }
}

/// Free gaps in the usable area of length at least `min`, MiB aligned: (offset, length).
#[cfg(test)]
pub fn gaps(usable: (u64, u64), taken: &[(u64, u64)], min: u64) -> Vec<(u64, u64)> {
    let mut used: Vec<(u64, u64)> = taken.to_vec();
    used.sort();
    used.push((usable.1, 0));
    let (mut cursor, mut out) = (usable.0, Vec::new());
    for (start, length) in used {
        let at = cursor.div_ceil(MIB) * MIB;
        let end = start.min(usable.1) / MIB * MIB;
        if end > at && end - at >= min {
            out.push((at, end - at));
        }
        cursor = cursor.max(start + length);
    }
    out
}

// ---- Building tables, for tests and for test images (and the temporary virtual disk
// a partition from an archive is mounted from). ----

pub mod build {
    use super::*;

    pub fn guid_bytes(text: &str) -> [u8; 16] {
        let hex: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        let b: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        let mut out = [0u8; 16];
        out[..4].copy_from_slice(&[b[3], b[2], b[1], b[0]]);
        out[4..6].copy_from_slice(&[b[5], b[4]]);
        out[6..8].copy_from_slice(&[b[7], b[6]]);
        out[8..].copy_from_slice(&b[8..]);
        out
    }

    /// Writes a protective MBR and both GPTs with `parts` as (offset, length, type).
    #[cfg(test)]
    pub fn gpt(dev: &dyn Device, parts: &[(u64, u64, &str)]) {
        try_gpt(dev, parts).unwrap()
    }

    /// The same, with write errors returned.
    pub fn try_gpt(dev: &dyn Device, parts: &[(u64, u64, &str)]) -> std::io::Result<()> {
        let s = dev.sector();
        let last = dev.len() / s - 1;
        let entries_sectors = (128 * 128u64).div_ceil(s);
        let mut mbr = vec![0u8; s as usize];
        mbr[446 + 4] = 0xEE;
        mbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
        mbr[446 + 12..446 + 16].copy_from_slice(&(last.min(u32::MAX as u64) as u32).to_le_bytes());
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        dev.write_at(0, &mbr)?;
        let mut entries = vec![0u8; 128 * 128];
        for (i, (offset, length, kind)) in parts.iter().enumerate() {
            let e = &mut entries[128 * i..128 * (i + 1)];
            e[..16].copy_from_slice(&guid_bytes(kind));
            e[16..32].copy_from_slice(&[i as u8 + 1; 16]);
            e[32..40].copy_from_slice(&(offset / s).to_le_bytes());
            e[40..48].copy_from_slice(&((offset + length) / s - 1).to_le_bytes());
        }
        let first_usable = 2 + entries_sectors;
        let last_usable = last - 1 - entries_sectors;
        let header = |me: u64, other: u64, table: u64| {
            let mut h = vec![0u8; s as usize];
            h[..8].copy_from_slice(b"EFI PART");
            h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
            h[12..16].copy_from_slice(&92u32.to_le_bytes());
            h[24..32].copy_from_slice(&me.to_le_bytes());
            h[32..40].copy_from_slice(&other.to_le_bytes());
            h[40..48].copy_from_slice(&first_usable.to_le_bytes());
            h[48..56].copy_from_slice(&last_usable.to_le_bytes());
            h[56..72].copy_from_slice(&[0xAB; 16]);
            h[72..80].copy_from_slice(&table.to_le_bytes());
            h[80..84].copy_from_slice(&128u32.to_le_bytes());
            h[84..88].copy_from_slice(&128u32.to_le_bytes());
            h[88..92].copy_from_slice(&crc32(&entries).to_le_bytes());
            let crc = crc32(&h[..92]);
            h[16..20].copy_from_slice(&crc.to_le_bytes());
            h
        };
        dev.write_at(s, &header(1, last, 2))?;
        dev.write_at(2 * s, &entries)?;
        let backup_table = last - entries_sectors;
        dev.write_at(backup_table * s, &entries)?;
        dev.write_at(last * s, &header(last, 1, backup_table))?;
        Ok(())
    }

    /// Writes an MBR with primary `parts` as (offset, length, type byte).
    #[cfg(test)]
    pub fn mbr(dev: &dyn Device, parts: &[(u64, u64, u8)]) {
        let s = dev.sector();
        let mut m = vec![0u8; s as usize];
        m[440..444].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        for (i, (offset, length, code)) in parts.iter().enumerate() {
            let e = &mut m[446 + 16 * i..462 + 16 * i];
            e[4] = *code;
            e[8..12].copy_from_slice(&((offset / s) as u32).to_le_bytes());
            e[12..16].copy_from_slice(&((length / s) as u32).to_le_bytes());
        }
        m[510] = 0x55;
        m[511] = 0xAA;
        dev.write_at(0, &m).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::build::*;
    use super::*;
    use crate::storage::device::Memory;

    fn codes(t: &Table) -> Vec<&'static str> {
        t.issues.iter().map(|i| i.code).collect()
    }

    #[test]
    fn a_clean_gpt_reads_back_with_both_copies() {
        let d = Memory::new(64 * MIB, 512);
        gpt(&d, &[(MIB, 16 * MIB, BASIC_DATA), (17 * MIB, 8 * MIB, RECOVERY)]);
        let t = read_table(&d).unwrap();
        assert_eq!(t.style, Style::Gpt);
        assert!(t.backup_ok, "{:?}", t.issues);
        assert!(t.issues.is_empty(), "{:?}", t.issues);
        assert_eq!(t.entries.len(), 2);
        assert_eq!((t.entries[0].offset, t.entries[0].length), (MIB, 16 * MIB));
        assert_eq!(t.entries[1].kind, "Recovery");
        assert_eq!(t.capacity, 128);
        assert_eq!(t.usable.0, 34 * 512);
        assert_eq!(t.usable.1, (64 * MIB / 512 - 33) * 512);
    }

    #[test]
    fn damaged_gpt_copies_are_reported() {
        let d = Memory::new(64 * MIB, 512);
        gpt(&d, &[(MIB, 16 * MIB, BASIC_DATA)]);
        let last = 64 * MIB - 512;
        // A flipped bit in the backup header.
        d.data.lock().unwrap()[last as usize + 60] ^= 1;
        let t = read_table(&d).unwrap();
        assert!(codes(&t).contains(&"gpt-backup-damaged"));
        assert!(t.has_errors() && !t.backup_ok);
        // The primary damaged too: nothing intact.
        d.data.lock().unwrap()[512 + 60] ^= 1;
        assert!(codes(&read_table(&d).unwrap()).contains(&"gpt-unreadable"));
        // Only the primary damaged: the backup is used, and it is still an error.
        gpt(&d, &[(MIB, 16 * MIB, BASIC_DATA)]);
        d.data.lock().unwrap()[2 * 512 + 40] ^= 1; // the entry array
        let t = read_table(&d).unwrap();
        assert!(codes(&t).contains(&"gpt-primary-damaged"));
        assert_eq!(t.entries.len(), 1);
    }

    #[test]
    fn a_backup_that_differs_is_an_error() {
        let d = Memory::new(64 * MIB, 512);
        gpt(&d, &[(MIB, 16 * MIB, BASIC_DATA)]);
        let other = Memory::new(64 * MIB, 512);
        gpt(&other, &[(MIB, 20 * MIB, BASIC_DATA)]);
        // The backup half of `other`, with valid CRCs, but different entries.
        let tail = 33 * 512;
        let o = other.snapshot();
        d.data.lock().unwrap()[(64 * MIB) as usize - tail..].copy_from_slice(&o[o.len() - tail..]);
        assert!(codes(&read_table(&d).unwrap()).contains(&"gpt-backup-differs"));
    }

    #[test]
    fn overlap_bounds_and_alignment() {
        let d = Memory::new(64 * MIB, 512);
        gpt(&d, &[(MIB, 16 * MIB, BASIC_DATA), (16 * MIB, 8 * MIB, BASIC_DATA), (30 * MIB + 512, MIB, BASIC_DATA)]);
        let c = codes(&read_table(&d).unwrap());
        assert!(c.contains(&"entry-overlap"), "{c:?}");
        assert!(c.contains(&"entry-misaligned"), "{c:?}");
        gpt(&d, &[(MIB, 70 * MIB, BASIC_DATA)]);
        assert!(codes(&read_table(&d).unwrap()).contains(&"entry-outside"));
    }

    #[test]
    fn mbr_with_logical_partitions() {
        let d = Memory::new(64 * MIB, 512);
        mbr(&d, &[(MIB, 10 * MIB, 0x07), (11 * MIB, 40 * MIB, 0x0F)]);
        // Two logical partitions: EBR at the extended start and 20 MB in.
        let ebr = |own_start: u64, own_len: u64, next: Option<u64>| {
            let mut b = vec![0u8; 512];
            b[446 + 4] = 0x07;
            b[446 + 8..446 + 12].copy_from_slice(&((own_start / 512) as u32).to_le_bytes());
            b[446 + 12..446 + 16].copy_from_slice(&((own_len / 512) as u32).to_le_bytes());
            if let Some(n) = next {
                b[462 + 4] = 0x05;
                b[462 + 8..462 + 12].copy_from_slice(&((n / 512) as u32).to_le_bytes());
                b[462 + 12..462 + 16].copy_from_slice(&((10 * MIB / 512) as u32).to_le_bytes());
            }
            b[510] = 0x55;
            b[511] = 0xAA;
            b
        };
        d.write_at(11 * MIB, &ebr(MIB, 9 * MIB, Some(20 * MIB))).unwrap();
        d.write_at(31 * MIB, &ebr(MIB, 5 * MIB, None)).unwrap();
        let t = read_table(&d).unwrap();
        assert_eq!(t.style, Style::Mbr);
        assert!(t.issues.is_empty(), "{:?}", t.issues);
        let logical: Vec<(u64, u64)> = t.entries.iter().filter(|e| e.logical).map(|e| (e.offset, e.length)).collect();
        assert_eq!(logical, vec![(12 * MIB, 9 * MIB), (32 * MIB, 5 * MIB)]);
        // A loop in the chain is caught, not followed forever.
        d.write_at(31 * MIB, &ebr(MIB, 5 * MIB, Some(20 * MIB))).unwrap();
        assert!(codes(&read_table(&d).unwrap()).contains(&"ebr-loop"));
    }

    #[test]
    fn a_valid_mbr_wins_over_a_leftover_gpt_header() {
        let d = Memory::new(64 * MIB, 512);
        gpt(&d, &[(MIB, 16 * MIB, BASIC_DATA)]);
        mbr(&d, &[(MIB, 40 * MIB, 0x07)]);
        let t = read_table(&d).unwrap();
        assert_eq!(t.style, Style::Mbr);
        assert_eq!(t.entries.len(), 1);
        assert_eq!(t.entries[0].length, 40 * MIB);
        assert_eq!(t.issues.iter().map(|i| i.code).collect::<Vec<_>>(), vec!["stale-gpt"]);
    }

    #[test]
    fn a_blank_disk_is_raw() {
        let d = Memory::new(8 * MIB, 512);
        let t = read_table(&d).unwrap();
        assert_eq!(t.style, Style::Raw);
        assert!(t.entries.is_empty());
    }

    #[test]
    fn gaps_are_mib_aligned() {
        let g = gaps((17408, 100 * MIB), &[(MIB, 10 * MIB), (20 * MIB + 512, 5 * MIB)], MIB);
        assert_eq!(g, vec![(11 * MIB, 9 * MIB), (26 * MIB, 74 * MIB)]);
    }

    #[test]
    fn four_k_sectors() {
        let d = Memory::new(64 * MIB, 4096);
        gpt(&d, &[(MIB, 16 * MIB, BASIC_DATA)]);
        let t = read_table(&d).unwrap();
        assert!(t.issues.is_empty(), "{:?}", t.issues);
        assert_eq!(t.entries[0].offset, MIB);
        assert_eq!(t.usable.0, 6 * 4096);
    }
}
