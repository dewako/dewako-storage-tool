//! exFAT and FAT32 file systems built by this app, as a list of sector writes, so a
//! partition can be formatted without Windows' formatter. That formatter locks the
//! volume first, and the lock waits on every program watching it, which a storage
//! service stalled by a misbehaving drive can drag out to a minute.
//!
//! The layouts follow Microsoft's published exFAT specification and FAT32 (FAT
//! specification 1.03), with Windows' default cluster sizes. Like a quick format, only
//! the file system's own structures are written; old data elsewhere is not erased.

/// What to write, relative to the start of the partition: ranges filled with one byte
/// value first, then the blocks.
#[derive(Default, Debug)]
pub struct Plan {
    pub fill: Vec<(u64, u64, u8)>,
    pub blocks: Vec<(u64, Vec<u8>)>,
}

impl Plan {
    pub(crate) fn block(&mut self, at: u64, data: Vec<u8>) {
        self.blocks.push((at, data));
    }
    pub(crate) fn zero(&mut self, at: u64, length: u64) {
        self.fill.push((at, length, 0));
    }
}

pub(crate) fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

pub(crate) const KIB: u64 = 1 << 10;
pub(crate) const MIB: u64 = 1 << 20;
pub(crate) const GIB: u64 = 1 << 30;

/// The checksum exFAT uses for its boot region and up-case table.
pub(crate) fn rotate_sum(sum: u32, byte: u8) -> u32 {
    sum.rotate_right(1).wrapping_add(u32::from(byte))
}

/// An exFAT label: up to 11 UTF-16 units.
fn exfat_label(label: &str) -> Result<Vec<u16>, String> {
    let units: Vec<u16> = label.encode_utf16().collect();
    if units.len() > 11 {
        return Err("An exFAT label can have up to 11 characters.".into());
    }
    Ok(units)
}

/// The up-case table: every UTF-16 unit mapped to its capital, uncompressed.
pub(crate) fn upcase_table() -> Vec<u8> {
    let mut table = Vec::with_capacity(1 << 17);
    for unit in 0..=0xFFFFu32 {
        let upper = char::from_u32(unit)
            .map(|c| {
                let mut u = c.to_uppercase();
                match (u.next(), u.next()) {
                    (Some(one), None) if (one as u32) <= 0xFFFF => one as u32,
                    _ => unit,
                }
            })
            .unwrap_or(unit);
        table.extend_from_slice(&(upper as u16).to_le_bytes());
    }
    table
}

/// Windows' default exFAT cluster size for a volume of `bytes`.
fn exfat_cluster(bytes: u64, sector: u64) -> u64 {
    let size = if bytes <= 256 * MIB {
        4 * KIB
    } else if bytes <= 32 * GIB {
        32 * KIB
    } else {
        128 * KIB
    };
    size.max(sector)
}

/// An exFAT file system over `bytes` of a partition that starts `offset` bytes into
/// a disk with `sector`-byte sectors.
pub fn exfat(bytes: u64, offset: u64, sector: u64, label: &str, serial: u32) -> Result<Plan, String> {
    if !(512..=4096).contains(&sector) || !sector.is_power_of_two() {
        return Err(format!("{sector}-byte sectors are not supported."));
    }
    let label = exfat_label(label)?;
    let cluster = exfat_cluster(bytes, sector);
    let spc = cluster / sector;
    let volume = bytes / sector;
    let round = |n: u64| n.div_ceil(spc) * spc;
    let fat_offset = round(24);
    // The FAT's length depends on the cluster count and the other way round: settle it.
    let mut fat_length = 1u64;
    for _ in 0..8 {
        let clusters = volume.saturating_sub(round(fat_offset + fat_length)) / spc;
        fat_length = ((clusters + 2) * 4).div_ceil(sector);
    }
    let heap = round(fat_offset + fat_length);
    let clusters = volume.saturating_sub(heap) / spc;
    if clusters < 16 {
        return Err("The partition is too small for exFAT.".into());
    }
    if clusters > 0xFFFF_FFF5 {
        return Err("The partition is too large for exFAT.".into());
    }

    // The cluster heap begins with the allocation bitmap, the up-case table and the
    // root directory, each in whole clusters, one after another from cluster 2.
    let upcase = upcase_table();
    let bitmap_bytes = clusters.div_ceil(8);
    let bitmap_clusters = bitmap_bytes.div_ceil(cluster);
    let upcase_clusters = (upcase.len() as u64).div_ceil(cluster);
    let first_bitmap = 2u64;
    let first_upcase = first_bitmap + bitmap_clusters;
    let root = first_upcase + upcase_clusters;
    let used = bitmap_clusters + upcase_clusters + 1;
    if used + 2 > clusters {
        return Err("The partition is too small for exFAT.".into());
    }
    let at_cluster = |c: u64| (heap + (c - 2) * spc) * sector;

    let mut plan = Plan::default();
    // Boot region and its backup, the FAT, and the system clusters start out zeroed.
    plan.zero(0, 24 * sector);
    plan.zero(fat_offset * sector, fat_length * sector);
    plan.zero(at_cluster(2), used * cluster);

    // Main boot region: boot sector, 8 extended boot sectors, OEM and reserved
    // sectors, then the checksum sector. The backup region repeats it.
    let s = sector as usize;
    let mut region = vec![0u8; 12 * s];
    {
        let b = &mut region[..s];
        b[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
        b[3..11].copy_from_slice(b"EXFAT   ");
        put64(b, 64, offset / sector);
        put64(b, 72, volume);
        put32(b, 80, fat_offset as u32);
        put32(b, 84, fat_length as u32);
        put32(b, 88, heap as u32);
        put32(b, 92, clusters as u32);
        put32(b, 96, root as u32);
        put32(b, 100, serial);
        put16(b, 104, 0x0100);
        b[108] = sector.trailing_zeros() as u8;
        b[109] = spc.trailing_zeros() as u8;
        b[110] = 1; // one FAT
        b[111] = 0x80;
        b[112] = 0; // percent in use
        b[120..510].fill(0xF4); // boot code: halt
        b[510] = 0x55;
        b[511] = 0xAA;
    }
    for i in 1..=8 {
        let end = (i + 1) * s;
        region[end - 2] = 0x55;
        region[end - 1] = 0xAA;
    }
    let mut sum = 0u32;
    for (i, byte) in region[..11 * s].iter().enumerate() {
        if i != 106 && i != 107 && i != 112 {
            sum = rotate_sum(sum, *byte);
        }
    }
    for chunk in region[11 * s..].chunks_mut(4) {
        chunk.copy_from_slice(&sum.to_le_bytes());
    }
    plan.block(0, region.clone());
    plan.block(12 * sector, region);

    // FAT: the two reserved entries, then a chain through each system file.
    let chained = (2 + used) as usize;
    let mut fat = vec![0u8; chained * 4];
    put32(&mut fat, 0, 0xFFFF_FFF8);
    put32(&mut fat, 4, 0xFFFF_FFFF);
    for (first, count) in [(first_bitmap, bitmap_clusters), (first_upcase, upcase_clusters), (root, 1)] {
        for c in first..first + count {
            let next = if c + 1 == first + count { 0xFFFF_FFFF } else { c as u32 + 1 };
            put32(&mut fat, c as usize * 4, next);
        }
    }
    plan.block(fat_offset * sector, pad(fat, sector));

    // Allocation bitmap: the system clusters are in use.
    let mut bitmap = vec![0u8; used.div_ceil(8) as usize];
    for i in 0..used as usize {
        bitmap[i / 8] |= 1 << (i % 8);
    }
    plan.block(at_cluster(first_bitmap), pad(bitmap, sector));

    let upcase_sum = upcase.iter().fold(0u32, |s, b| rotate_sum(s, *b));
    let upcase_length = upcase.len() as u64;
    plan.block(at_cluster(first_upcase), pad(upcase, sector));

    // Root directory: label, allocation bitmap and up-case table entries.
    let mut dir = vec![0u8; 96];
    if label.is_empty() {
        dir[0] = 0x03; // an unused label entry, as Windows writes for no label
    } else {
        dir[0] = 0x83;
        dir[1] = label.len() as u8;
        for (i, unit) in label.iter().enumerate() {
            put16(&mut dir, 2 + 2 * i, *unit);
        }
    }
    dir[32] = 0x81;
    put32(&mut dir, 32 + 20, first_bitmap as u32);
    put64(&mut dir, 32 + 24, bitmap_bytes);
    dir[64] = 0x82;
    put32(&mut dir, 64 + 4, upcase_sum);
    put32(&mut dir, 64 + 20, first_upcase as u32);
    put64(&mut dir, 64 + 24, upcase_length);
    plan.block(at_cluster(root), pad(dir, sector));
    Ok(plan)
}

/// A FAT32 label: up to 11 characters, stored in capitals.
fn fat_label(label: &str) -> Result<[u8; 11], String> {
    let upper = label.to_ascii_uppercase();
    if upper.len() > 11 || !upper.bytes().all(|b| b.is_ascii_alphanumeric() || b" _-".contains(&b)) {
        return Err("A FAT32 label can have up to 11 letters A-Z, digits, spaces, - or _.".into());
    }
    let mut out = [b' '; 11];
    out[..upper.len()].copy_from_slice(upper.as_bytes());
    Ok(out)
}

/// Windows' default FAT32 cluster size for a volume of `bytes`.
fn fat32_cluster(bytes: u64, sector: u64) -> u64 {
    let size = match bytes {
        b if b < 64 * MIB => 512,
        b if b < 128 * MIB => KIB,
        b if b < 256 * MIB => 2 * KIB,
        b if b < 8 * GIB => 4 * KIB,
        b if b < 16 * GIB => 8 * KIB,
        b if b < 32 * GIB => 16 * KIB,
        _ => 32 * KIB,
    };
    size.max(sector)
}

/// A FAT32 file system, as `exfat` but for FAT32.
pub fn fat32(bytes: u64, offset: u64, sector: u64, label: &str, serial: u32) -> Result<Plan, String> {
    if !(512..=4096).contains(&sector) || !sector.is_power_of_two() {
        return Err(format!("{sector}-byte sectors are not supported."));
    }
    let name = fat_label(label)?;
    let cluster = fat32_cluster(bytes, sector);
    let spc = cluster / sector;
    let total = bytes / sector;
    if total > u64::from(u32::MAX) {
        return Err("The partition is too large for FAT32.".into());
    }
    let mut reserved = 32u64;
    let mut fat_size = 1u64;
    for _ in 0..8 {
        let clusters = total.saturating_sub(reserved + 2 * fat_size) / spc;
        fat_size = ((clusters + 2) * 4).div_ceil(sector);
    }
    // Start the data area on a cluster boundary, which suits flash memory.
    reserved += (spc - (reserved + 2 * fat_size) % spc) % spc;
    let clusters = total.saturating_sub(reserved + 2 * fat_size) / spc;
    if clusters < 65_525 {
        return Err("The partition is too small for FAT32: use exFAT.".into());
    }
    if clusters > 0x0FFF_FFF5 {
        return Err("The partition is too large for FAT32.".into());
    }
    let data = reserved + 2 * fat_size;

    let mut plan = Plan::default();
    plan.zero(0, data * sector);
    plan.zero(data * sector, cluster); // the root directory, cluster 2

    let s = sector as usize;
    let mut boot = vec![0u8; s];
    boot[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    boot[3..11].copy_from_slice(b"MSWIN4.1");
    put16(&mut boot, 11, sector as u16);
    boot[13] = spc as u8;
    put16(&mut boot, 14, reserved as u16);
    boot[16] = 2; // FATs
    boot[21] = 0xF8; // fixed disk
    put16(&mut boot, 24, 63);
    put16(&mut boot, 26, 255);
    put32(&mut boot, 28, (offset / sector) as u32);
    put32(&mut boot, 32, total as u32);
    put32(&mut boot, 36, fat_size as u32);
    put32(&mut boot, 44, 2); // root directory cluster
    put16(&mut boot, 48, 1); // FSInfo sector
    put16(&mut boot, 50, 6); // backup boot sector
    boot[64] = 0x80;
    boot[66] = 0x29;
    put32(&mut boot, 67, serial);
    boot[71..82].copy_from_slice(if label.is_empty() { b"NO NAME    " } else { &name });
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510] = 0x55;
    boot[511] = 0xAA;

    let mut info = vec![0u8; s];
    put32(&mut info, 0, 0x4161_5252);
    put32(&mut info, 484, 0x6141_7272);
    put32(&mut info, 488, (clusters - 1) as u32); // free: all but the root directory
    put32(&mut info, 492, 3);
    put32(&mut info, 508, 0xAA55_0000);

    let mut third = vec![0u8; s];
    third[510] = 0x55;
    third[511] = 0xAA;
    for base in [0u64, 6] {
        plan.block(base * sector, boot.clone());
        plan.block((base + 1) * sector, info.clone());
        plan.block((base + 2) * sector, third.clone());
    }

    let mut fat = vec![0u8; 12];
    put32(&mut fat, 0, 0x0FFF_FFF8);
    put32(&mut fat, 4, 0x0FFF_FFFF);
    put32(&mut fat, 8, 0x0FFF_FFFF); // the root directory: one cluster
    for copy in 0..2 {
        plan.block((reserved + copy * fat_size) * sector, pad(fat.clone(), sector));
    }
    if !label.is_empty() {
        let mut entry = vec![0u8; 32];
        entry[..11].copy_from_slice(&name);
        entry[11] = 0x08; // volume label
        plan.block(data * sector, pad(entry, sector));
    }
    Ok(plan)
}

/// `data` grown to whole sectors with zeros.
pub(crate) fn pad(mut data: Vec<u8>, sector: u64) -> Vec<u8> {
    let s = sector as usize;
    data.resize(data.len().div_ceil(s) * s, 0);
    data
}

/// Writes a plan into the partition at `offset` through a disk handle. The partition
/// must not be in the partition table while this runs, so no volume is using it.
pub fn write<W: std::io::Write + std::io::Seek>(disk: &mut W, offset: u64, plan: &Plan) -> std::io::Result<()> {
    use std::io::SeekFrom;
    for &(at, length, value) in &plan.fill {
        let chunk = vec![value; MIB as usize];
        disk.seek(SeekFrom::Start(offset + at))?;
        let mut left = length;
        while left > 0 {
            let n = left.min(MIB) as usize;
            disk.write_all(&chunk[..n])?;
            left -= n as u64;
        }
    }
    for (at, data) in &plan.blocks {
        disk.seek(SeekFrom::Start(offset + at))?;
        disk.write_all(data)?;
    }
    disk.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn image(bytes: u64, plan: &Plan) -> Vec<u8> {
        let mut disk = Cursor::new(vec![0xEEu8; bytes as usize]);
        write(&mut disk, 0, plan).unwrap();
        disk.into_inner()
    }
    fn le32(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn le64(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
    }

    #[test]
    fn exfat_boot_region_fat_bitmap_and_root_are_consistent() {
        let bytes = 300 * MIB;
        let plan = exfat(bytes, 1 << 20, 512, "Fresh", 0x1234_5678).unwrap();
        let d = image(bytes, &plan);
        assert_eq!(&d[3..11], b"EXFAT   ");
        assert_eq!(d[11..64].iter().all(|b| *b == 0), true, "must-be-zero area");
        assert_eq!(le64(&d, 64), 2048, "partition offset in sectors");
        assert_eq!(le64(&d, 72), bytes / 512);
        let (fat_offset, fat_length, heap, clusters, root) =
            (le32(&d, 80) as usize, le32(&d, 84) as usize, le32(&d, 88) as usize, le32(&d, 92) as u64, le32(&d, 96) as u64);
        assert_eq!((d[108], d[109]), (9, 6), "512-byte sectors, 32 KiB clusters");
        assert!(fat_offset >= 24 && heap >= fat_offset + fat_length);
        assert!((heap as u64 + clusters * 64) * 512 <= bytes);
        assert!(fat_length * 512 >= (clusters as usize + 2) * 4);
        // Checksum sector and backup region.
        let mut sum = 0u32;
        for (i, b) in d[..11 * 512].iter().enumerate() {
            if ![106, 107, 112].contains(&i) {
                sum = rotate_sum(sum, *b);
            }
        }
        assert!(d[11 * 512..12 * 512].chunks(4).all(|c| le32(c, 0) == sum));
        assert_eq!(d[..12 * 512], d[12 * 512..24 * 512]);
        for i in 1..=8 {
            assert_eq!(&d[(i + 1) * 512 - 2..(i + 1) * 512], &[0x55, 0xAA]);
        }
        // Root directory entries point at a bitmap and table whose FAT chains end.
        let cluster_at = |c: u64| (heap + (c as usize - 2) * 64) * 512;
        let r = cluster_at(root);
        assert_eq!(d[r], 0x83);
        assert_eq!(d[r + 1], 5);
        assert_eq!(String::from_utf16(&(0..5).map(|i| u16::from_le_bytes([d[r + 2 + 2 * i], d[r + 3 + 2 * i]])).collect::<Vec<_>>()).unwrap(), "Fresh");
        assert_eq!(d[r + 32], 0x81);
        assert_eq!(le64(&d, r + 56), clusters.div_ceil(8));
        assert_eq!(d[r + 64], 0x82);
        let (up_first, up_len) = (le32(&d, r + 84) as u64, le64(&d, r + 88) as usize);
        let up = &d[cluster_at(up_first)..cluster_at(up_first) + up_len];
        assert_eq!(le32(&d, r + 68), up.iter().fold(0, |s, b| rotate_sum(s, *b)));
        assert_eq!(u16::from_le_bytes([up[2 * 0x61], up[2 * 0x61 + 1]]), 0x41, "a is A");
        let fat = |c: u64| le32(&d, fat_offset * 512 + c as usize * 4);
        assert_eq!((fat(0), fat(1)), (0xFFFF_FFF8, 0xFFFF_FFFF));
        let mut c = up_first;
        let mut steps = 1;
        while fat(c) != 0xFFFF_FFFF {
            c = fat(c) as u64;
            steps += 1;
        }
        assert_eq!(steps, up_len.div_ceil(32 * 1024));
        assert_eq!(fat(root), 0xFFFF_FFFF);
        assert_eq!(fat(root + 1), 0, "the rest is free");
        // Bitmap marks exactly the system clusters.
        let used = root - 1;
        let bitmap = cluster_at(2);
        let marked: u64 = d[bitmap..bitmap + clusters.div_ceil(8) as usize].iter().map(|b| u64::from(b.count_ones())).sum();
        assert_eq!(marked, used);
    }

    #[test]
    fn exfat_uses_windows_cluster_sizes_and_4k_sectors() {
        assert_eq!(exfat_cluster(200 * MIB, 512), 4 * KIB);
        assert_eq!(exfat_cluster(20 * GIB, 512), 32 * KIB);
        assert_eq!(exfat_cluster(238 * GIB, 512), 128 * KIB);
        let plan = exfat(64 * MIB, 0, 4096, "", 1).unwrap();
        let d = image(64 * MIB, &plan);
        assert_eq!((d[108], d[109]), (12, 0));
        assert_eq!(&d[4096 * 2 - 2..4096 * 2], &[0x55, 0xAA]);
        assert!(exfat_label("Twelve chars").is_err());
    }

    #[test]
    fn fat32_boot_sector_fsinfo_and_fats_are_consistent() {
        let bytes = 100 * MIB;
        let plan = fat32(bytes, 1 << 20, 512, "usb stick", 0xCAFE_F00D).unwrap();
        let d = image(bytes, &plan);
        let le16 = |at: usize| u16::from_le_bytes([d[at], d[at + 1]]) as u64;
        let (bps, spc, reserved, fats, fat_size) = (le16(11), d[13] as u64, le16(14), d[16] as u64, le32(&d, 36) as u64);
        assert_eq!((bps, spc, fats), (512, 2, 2), "1 KiB clusters below 128 MB");
        assert_eq!(le32(&d, 32) as u64, bytes / 512);
        assert_eq!(le32(&d, 28), 2048);
        let data = reserved + 2 * fat_size;
        assert_eq!(data % spc, 0, "data starts on a cluster boundary");
        let clusters = (bytes / 512 - data) / spc;
        assert!(clusters >= 65_525);
        assert!(fat_size * 512 >= (clusters + 2) * 4);
        assert_eq!(&d[71..82], b"USB STICK  ");
        assert_eq!(&d[82..90], b"FAT32   ");
        assert_eq!(&d[510..512], &[0x55, 0xAA]);
        assert_eq!(d[..512], d[6 * 512..7 * 512], "backup boot sector");
        assert_eq!(le32(&d, 512), 0x4161_5252);
        assert_eq!(le32(&d, 512 + 488) as u64, clusters - 1);
        for copy in 0..2 {
            let f = ((reserved + copy * fat_size) * 512) as usize;
            assert_eq!((le32(&d, f), le32(&d, f + 4), le32(&d, f + 8), le32(&d, f + 12)), (0x0FFF_FFF8, 0x0FFF_FFFF, 0x0FFF_FFFF, 0));
        }
        let root = (data * 512) as usize;
        assert_eq!((&d[root..root + 11], d[root + 11]), (&b"USB STICK  "[..], 0x08));
        assert_eq!(d[root + 32], 0, "nothing else in the root");
    }

    #[test]
    fn fat32_refuses_what_windows_could_not_mount() {
        assert!(fat32(20 * MIB, 0, 512, "", 1).unwrap_err().contains("too small"));
        assert!(fat_label("ÄÖ").is_err());
        assert!(fat_label("TWELVE CHARS").is_err());
        assert_eq!(fat32_cluster(20 * GIB, 512), 16 * KIB);
        assert_eq!(fat32_cluster(200 * MIB, 4096), 4096);
    }
}
