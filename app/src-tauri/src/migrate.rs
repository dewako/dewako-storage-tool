//! Converting a cloned disk's partition table between MBR and GPT. The partitions stay
//! exactly where they are, so their file systems need no change; only the table and the
//! disk's identifiers are new. Boot code is not migrated: a converted Windows system
//! disk will not start, and the report says so.
use crate::imaging::read_at;
use std::io::{Read, Seek, SeekFrom, Write};

/// The kinds of partition a table conversion can carry over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Role {
    /// Ordinary data; `fat` picks the MBR type for FAT file systems.
    Data { fat: Fat },
    Esp,
    /// Microsoft Reserved: holds no data, so it is left out of an MBR table.
    Msr,
    Recovery,
    Linux,
    Swap,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fat {
    No,
    Fat16,
    Fat32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    /// First byte and length in bytes.
    pub start: u64,
    pub length: u64,
    pub role: Role,
}

/// A source table, read from the disk.
#[derive(Debug, PartialEq)]
pub struct Table {
    pub gpt: bool,
    pub parts: Vec<Part>,
    /// An MBR partition marked active: the disk boots the BIOS way.
    pub bios_boot: bool,
}

// GPT type GUIDs, in the byte order stored on disk.
const BASIC: [u8; 16] = [0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7];
const ESP: [u8; 16] = [0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B];
const MSR: [u8; 16] = [0x16, 0xE3, 0xC9, 0xE3, 0x5C, 0x0B, 0xB8, 0x4D, 0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE];
const RECOVERY: [u8; 16] = [0xA4, 0xBB, 0x94, 0xDE, 0xD1, 0x06, 0x40, 0x4D, 0xA1, 0x6A, 0xBF, 0xD5, 0x01, 0x79, 0xD6, 0xAC];
const LINUX: [u8; 16] = [0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4];
const SWAP: [u8; 16] = [0x6D, 0xFD, 0x57, 0x06, 0xAB, 0xA4, 0xC4, 0x43, 0x84, 0xE5, 0x09, 0x33, 0xC8, 0x4B, 0x4F, 0x4F];
/// GPT partition entries: 128 of 128 bytes.
const ENTRIES: u64 = 128 * 128;

fn le32(b: &[u8], at: usize) -> u64 {
    u64::from(u32::from_le_bytes(b[at..at + 4].try_into().unwrap()))
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// Which FAT, if any, the partition at `start` holds, for its MBR type.
fn fat_of<R: Read + Seek>(disk: &mut R, start: u64) -> Fat {
    let mut boot = vec![0u8; 4096];
    if read_at(disk, start, &mut boot).is_err() {
        return Fat::No;
    }
    match () {
        _ if &boot[82..90] == b"FAT32   " => Fat::Fat32,
        _ if &boot[54..57] == b"FAT" && boot[510..512] == [0x55, 0xAA] => Fat::Fat16,
        _ => Fat::No,
    }
}

/// Reads the partition table at the start of a disk with `sector`-byte sectors.
pub fn read_table<R: Read + Seek>(disk: &mut R, sector: u64) -> Result<Table, String> {
    let mut mbr = vec![0u8; sector as usize];
    read_at(disk, 0, &mut mbr).map_err(|e| format!("Could not read the partition table: {e}."))?;
    if mbr[510..512] != [0x55, 0xAA] {
        return Err("The source has no partition table to convert.".into());
    }
    let mut parts = Vec::new();
    if mbr[446 + 4] == 0xEE {
        let mut header = vec![0u8; sector as usize];
        read_at(disk, sector, &mut header).map_err(|e| e.to_string())?;
        if &header[..8] != b"EFI PART" {
            return Err("The GPT header could not be read.".into());
        }
        let (lba, count, size) = (le64(&header, 72), le32(&header, 80), le32(&header, 84));
        if !(128..=4096).contains(&size) || count > 1024 {
            return Err("The GPT partition entries look damaged.".into());
        }
        let mut entries = vec![0u8; ((count * size).div_ceil(sector) * sector) as usize];
        read_at(disk, lba * sector, &mut entries).map_err(|e| e.to_string())?;
        for e in entries.chunks(size as usize).take(count as usize) {
            let kind: [u8; 16] = e[..16].try_into().unwrap();
            if kind == [0; 16] {
                continue;
            }
            let (first, last) = (le64(e, 32), le64(e, 40));
            let start = first * sector;
            let role = match kind {
                BASIC => Role::Data { fat: fat_of(disk, start) },
                ESP => Role::Esp,
                MSR => Role::Msr,
                RECOVERY => Role::Recovery,
                LINUX => Role::Linux,
                SWAP => Role::Swap,
                _ => return Err("A partition of a type MBR cannot hold is on the source, so the table is not converted.".into()),
            };
            parts.push(Part { start, length: (last + 1 - first) * sector, role });
        }
        return Ok(Table { gpt: true, parts, bios_boot: false });
    }
    let mut bios_boot = false;
    let role = |kind: u8, fat: Fat| -> Result<Role, String> {
        Ok(match kind {
            0x07 => Role::Data { fat: Fat::No },
            0x01 | 0x04 | 0x06 | 0x0E | 0x0B | 0x0C => Role::Data { fat: if fat == Fat::No { Fat::Fat16 } else { fat } },
            0xEF => Role::Esp,
            0x27 => Role::Recovery,
            0x83 => Role::Linux,
            0x82 => Role::Swap,
            other => return Err(format!("A partition of type {other:#04x} is on the source, and GPT has no match for it.")),
        })
    };
    let entry = |b: &[u8], i: usize| (b[446 + 16 * i], b[446 + 16 * i + 4], le32(b, 446 + 16 * i + 8), le32(b, 446 + 16 * i + 12));
    for i in 0..4 {
        let (flag, kind, first, count) = entry(&mbr, i);
        if kind == 0 || count == 0 {
            continue;
        }
        bios_boot |= flag == 0x80;
        if [0x05, 0x0F, 0x85].contains(&kind) {
            // Logical partitions: a chain of extended boot records inside this one.
            let base = first;
            let mut next = first;
            for _ in 0..128 {
                let mut ebr = vec![0u8; sector as usize];
                read_at(disk, next * sector, &mut ebr).map_err(|e| e.to_string())?;
                if ebr[510..512] != [0x55, 0xAA] {
                    break;
                }
                let (_, kind, rel, count) = entry(&ebr, 0);
                if kind != 0 && count > 0 {
                    let start = (next + rel) * sector;
                    parts.push(Part { start, length: count * sector, role: role(kind, fat_of(disk, start))? });
                }
                let (_, link, rel, _) = entry(&ebr, 1);
                if link == 0 {
                    break;
                }
                next = base + rel;
            }
            continue;
        }
        let start = first * sector;
        parts.push(Part { start, length: count * sector, role: role(kind, fat_of(disk, start))? });
    }
    parts.sort_by_key(|p| p.start);
    Ok(Table { gpt: false, parts, bios_boot })
}

/// Checks that `table` can be written as GPT (`to_gpt`) or MBR on a disk of `size`
/// bytes, and says what will not carry over.
pub fn check(table: &Table, sector: u64, size: u64, to_gpt: bool) -> Result<Vec<String>, String> {
    let mut notes = Vec::new();
    if table.gpt == to_gpt {
        return Err(format!("The source already uses {}.", if to_gpt { "GPT" } else { "MBR" }));
    }
    if to_gpt {
        let first = (2 + ENTRIES.div_ceil(sector)) * sector;
        let last = size - (1 + ENTRIES.div_ceil(sector)) * sector;
        if let Some(p) = table.parts.iter().find(|p| p.start < first || p.start + p.length > last) {
            return Err(format!(
                "The partition at {} MB leaves no room for the GPT tables, so the table cannot be converted.",
                p.start >> 20
            ));
        }
        if table.bios_boot {
            notes.push(
                "The copy will not start a computer: Windows on an MBR disk boots the BIOS way, and GPT needs UEFI boot \
                 files on an EFI partition. Windows' mbr2gpt tool can convert a system disk."
                    .into(),
            );
        }
    } else {
        let kept: Vec<&Part> = table.parts.iter().filter(|p| p.role != Role::Msr).collect();
        if kept.len() > 4 {
            return Err(format!("MBR holds 4 partitions and the source has {}, so the table cannot be converted.", kept.len()));
        }
        if kept.iter().any(|p| (p.start + p.length) / sector > u64::from(u32::MAX)) {
            return Err("A partition reaches past 2 TB (with 512-byte sectors), which MBR cannot address.".into());
        }
        if kept.len() < table.parts.len() {
            notes.push("The Microsoft Reserved partition holds no files and has no MBR type, so it was left out.".into());
        }
        if table.parts.iter().any(|p| p.role == Role::Esp) {
            notes.push("The copy will not start a computer: UEFI boot files on an EFI partition do not boot from MBR.".into());
        }
    }
    Ok(notes)
}

/// Writes `table` onto `disk` as GPT or MBR with new identifiers, replacing what the
/// copy put there. `check` must have passed.
pub fn write<D: Read + Write + Seek>(
    disk: &mut D,
    table: &Table,
    sector: u64,
    size: u64,
    to_gpt: bool,
    guid: &mut dyn FnMut() -> [u8; 16],
) -> std::io::Result<()> {
    let ss = sector as usize;
    let last = size / sector - 1;
    let mut mbr = vec![0u8; ss];
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    let at = |d: &mut D, lba: u64, data: &[u8]| -> std::io::Result<()> {
        d.seek(SeekFrom::Start(lba * sector))?;
        d.write_all(data)
    };
    if to_gpt {
        let entry_sectors = ENTRIES.div_ceil(sector);
        let mut entries = vec![0u8; (entry_sectors * sector) as usize];
        for (i, p) in table.parts.iter().enumerate() {
            let e = &mut entries[128 * i..128 * (i + 1)];
            let (kind, name) = match p.role {
                Role::Data { .. } => (BASIC, "Basic data partition"),
                Role::Esp => (ESP, "EFI system partition"),
                Role::Msr => (MSR, "Microsoft reserved partition"),
                Role::Recovery => (RECOVERY, "Recovery"),
                Role::Linux => (LINUX, "Linux filesystem"),
                Role::Swap => (SWAP, "Linux swap"),
            };
            e[..16].copy_from_slice(&kind);
            e[16..32].copy_from_slice(&guid());
            e[32..40].copy_from_slice(&(p.start / sector).to_le_bytes());
            e[40..48].copy_from_slice(&((p.start + p.length) / sector - 1).to_le_bytes());
            if p.role == Role::Recovery {
                e[48..56].copy_from_slice(&0x8000_0000_0000_0001u64.to_le_bytes()); // required, no letter
            }
            for (j, unit) in name.encode_utf16().enumerate() {
                e[56 + 2 * j..58 + 2 * j].copy_from_slice(&unit.to_le_bytes());
            }
        }
        let entries_crc = crate::clone::crc32(&entries[..ENTRIES as usize]);
        let header = |current: u64, other: u64, entries_lba: u64, disk_id: &[u8; 16]| {
            let mut h = vec![0u8; ss];
            h[..8].copy_from_slice(b"EFI PART");
            h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
            h[12..16].copy_from_slice(&92u32.to_le_bytes());
            h[24..32].copy_from_slice(&current.to_le_bytes());
            h[32..40].copy_from_slice(&other.to_le_bytes());
            h[40..48].copy_from_slice(&(2 + entry_sectors).to_le_bytes());
            h[48..56].copy_from_slice(&(last - entry_sectors - 1).to_le_bytes());
            h[56..72].copy_from_slice(disk_id);
            h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
            h[80..84].copy_from_slice(&128u32.to_le_bytes());
            h[84..88].copy_from_slice(&128u32.to_le_bytes());
            h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
            let crc = crate::clone::crc32(&h[..92]);
            h[16..20].copy_from_slice(&crc.to_le_bytes());
            h
        };
        let id = guid();
        at(disk, 2, &entries)?;
        at(disk, last - entry_sectors, &entries)?;
        at(disk, last, &header(last, 1, last - entry_sectors, &id))?;
        at(disk, 1, &header(1, last, 2, &id))?;
        // The protective MBR covers the whole disk, up to what 32 bits can count.
        mbr[446 + 4] = 0xEE;
        mbr[446 + 2] = 0x02;
        mbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
        mbr[446 + 12..446 + 16].copy_from_slice(&(last.min(u64::from(u32::MAX)) as u32).to_le_bytes());
        at(disk, 0, &mbr)?;
    } else {
        let kept = table.parts.iter().filter(|p| p.role != Role::Msr);
        for (i, p) in kept.enumerate() {
            let e = &mut mbr[446 + 16 * i..446 + 16 * (i + 1)];
            e[4] = match p.role {
                Role::Data { fat: Fat::Fat32 } => 0x0C,
                Role::Data { fat: Fat::Fat16 } => 0x0E,
                Role::Data { fat: Fat::No } => 0x07,
                Role::Esp => 0xEF,
                Role::Recovery => 0x27,
                Role::Linux => 0x83,
                Role::Swap => 0x82,
                Role::Msr => unreachable!(),
            };
            // CHS fields say "use the LBA values", as modern tools write them.
            e[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
            e[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
            e[8..12].copy_from_slice(&((p.start / sector) as u32).to_le_bytes());
            e[12..16].copy_from_slice(&((p.length / sector) as u32).to_le_bytes());
        }
        let signature = u32::from_le_bytes(guid()[..4].try_into().unwrap()).max(1);
        mbr[440..444].copy_from_slice(&signature.to_le_bytes());
        at(disk, 0, &mbr)?;
        // No GPT header may be left for tools to find.
        let blank = vec![0u8; ss];
        at(disk, 1, &blank)?;
        at(disk, last, &blank)?;
    }
    disk.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    const MIB: u64 = 1 << 20;

    fn guids() -> impl FnMut() -> [u8; 16] {
        let mut n = 0u8;
        move || {
            n += 1;
            [n; 16]
        }
    }

    fn mbr_disk(size: u64, parts: &[(u8, u64, u64, bool)]) -> Vec<u8> {
        let mut d = vec![0u8; size as usize];
        for (i, (kind, start, length, active)) in parts.iter().enumerate() {
            let e = 446 + 16 * i;
            d[e] = if *active { 0x80 } else { 0 };
            d[e + 4] = *kind;
            d[e + 8..e + 12].copy_from_slice(&((start / 512) as u32).to_le_bytes());
            d[e + 12..e + 16].copy_from_slice(&((length / 512) as u32).to_le_bytes());
        }
        d[510] = 0x55;
        d[511] = 0xAA;
        d
    }

    #[test]
    fn mbr_becomes_gpt_and_back_with_the_same_partitions() {
        let size = 64 * MIB;
        let mut disk = Cursor::new(mbr_disk(size, &[(0x07, MIB, 20 * MIB, false), (0x0C, 21 * MIB, 30 * MIB, false)]));
        disk.get_mut()[(21 * MIB + 82) as usize..(21 * MIB + 90) as usize].copy_from_slice(b"FAT32   ");
        let table = read_table(&mut disk, 512).unwrap();
        assert_eq!(table.parts.len(), 2);
        assert_eq!(table.parts[1].role, Role::Data { fat: Fat::Fat32 });
        assert!(check(&table, 512, size, true).unwrap().is_empty());
        write(&mut disk, &table, 512, size, true, &mut guids()).unwrap();
        let gpt = read_table(&mut disk, 512).unwrap();
        assert!(gpt.gpt);
        assert_eq!(gpt.parts, table.parts);
        // The backup header and its CRC are right too.
        let d = disk.get_ref();
        let backup = &d[(size - 512) as usize..];
        assert_eq!(&backup[..8], b"EFI PART");
        let mut h = backup[..92].to_vec();
        h[16..20].fill(0);
        assert_eq!(crate::clone::crc32(&h), le32(backup, 16) as u32);
        // And back to MBR: types follow the file systems.
        write(&mut disk, &gpt, 512, size, false, &mut guids()).unwrap();
        let back = read_table(&mut disk, 512).unwrap();
        assert!(!back.gpt);
        assert_eq!(back.parts, table.parts);
        assert_eq!(disk.get_ref()[446 + 16 + 4], 0x0C);
        assert_eq!(&disk.get_ref()[512..520], &[0u8; 8]);
    }

    #[test]
    fn logical_partitions_are_carried_into_gpt() {
        let size = 64 * MIB;
        let mut d = mbr_disk(size, &[(0x07, MIB, 10 * MIB, true), (0x0F, 11 * MIB, 40 * MIB, false)]);
        // Two logicals: EBR at 11 MB (data 1 MB after it), next EBR at 31 MB.
        let ebr = |d: &mut Vec<u8>, at: u64, rel: u64, len: u64, next: u64| {
            let b = at as usize;
            d[b + 446 + 4] = 0x07;
            d[b + 446 + 8..b + 446 + 12].copy_from_slice(&((rel / 512) as u32).to_le_bytes());
            d[b + 446 + 12..b + 446 + 16].copy_from_slice(&((len / 512) as u32).to_le_bytes());
            if next > 0 {
                d[b + 462 + 4] = 0x05;
                d[b + 462 + 8..b + 462 + 12].copy_from_slice(&((next / 512) as u32).to_le_bytes());
            }
            d[b + 510] = 0x55;
            d[b + 511] = 0xAA;
        };
        ebr(&mut d, 11 * MIB, MIB, 19 * MIB, 20 * MIB);
        ebr(&mut d, 31 * MIB, MIB, 19 * MIB, 0);
        let table = read_table(&mut Cursor::new(d), 512).unwrap();
        let starts: Vec<u64> = table.parts.iter().map(|p| p.start >> 20).collect();
        assert_eq!(starts, vec![1, 12, 32]);
        assert!(table.bios_boot);
        let notes = check(&table, 512, size, true).unwrap();
        assert!(notes[0].contains("will not start"));
    }

    #[test]
    fn what_cannot_convert_is_refused() {
        let size = 64 * MIB;
        // A partition right after the MBR leaves no room for GPT's tables.
        let tight = read_table(&mut Cursor::new(mbr_disk(size, &[(0x07, 512, 10 * MIB, false)])), 512).unwrap();
        assert!(check(&tight, 512, size, true).unwrap_err().contains("no room"));
        // Five partitions do not fit MBR.
        let five = Table {
            gpt: true,
            bios_boot: false,
            parts: (0..5).map(|i| Part { start: (1 + i) * MIB, length: MIB, role: Role::Data { fat: Fat::No } }).collect(),
        };
        assert!(check(&five, 512, size, false).unwrap_err().contains("4 partitions"));
        // An MSR is dropped and an EFI partition warned about.
        let mut windows = five;
        windows.parts.truncate(3);
        windows.parts[0].role = Role::Esp;
        windows.parts[1].role = Role::Msr;
        let notes = check(&windows, 512, size, false).unwrap();
        assert_eq!(notes.len(), 2);
        assert!(check(&windows, 512, size, true).unwrap_err().contains("already"));
        // Unknown MBR types have no GPT match.
        let odd = mbr_disk(size, &[(0xA5, MIB, MIB, false)]);
        assert!(read_table(&mut Cursor::new(odd), 512).unwrap_err().contains("0xa5"));
    }
}
