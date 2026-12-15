//! Keeps Windows bootable when a copy of its disk gets new identifiers.
//!
//! Windows Boot Manager finds Windows through its boot settings (the BCD store), which
//! name each partition by its GPT partition GUID and the disk by its GUID (GPT) or its
//! signature (MBR), stored as raw bytes. A restore or clone that gives the disk new IDs
//! leaves the store pointing at partitions that no longer exist, and the PC starts the
//! blue "Recovery" screen instead of Windows. This module rewrites those IDs inside
//! every BCD store on the disk's FAT partitions (the EFI system partition), in place:
//! same file, same size, same clusters.

use crate::clone::Saved;
use std::io::{Read, Seek, SeekFrom, Write};

/// Where a BCD store can be, from the root of a FAT partition.
const STORES: [&[&str]; 2] = [&["EFI", "Microsoft", "Boot", "BCD"], &["Boot", "BCD"]];

/// Points every BCD store on the disk from the IDs in `before` to those in `after`.
/// Returns one line for each store changed.
pub(crate) fn retarget<T: Read + Write + Seek>(disk: &mut T, sector: u64, before: &Saved, after: &Saved) -> std::io::Result<Vec<String>> {
    let mut swaps: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    if before.disk != [0; 16] && after.disk != [0; 16] && before.disk != after.disk {
        swaps.push((before.disk.to_vec(), after.disk.to_vec()));
    }
    for (lba, old) in &before.parts {
        if let Some((_, new)) = after.parts.iter().find(|(l, _)| l == lba) {
            if old != new && *old != [0; 16] {
                swaps.push((old.to_vec(), new.to_vec()));
            }
        }
    }
    // A GPT disk is named by its GUID; only a classic MBR disk by its signature.
    if before.disk == [0; 16] && before.signature != 0 && after.signature != 0 && before.signature != after.signature {
        swaps.push((before.signature.to_le_bytes().to_vec(), after.signature.to_le_bytes().to_vec()));
    }
    let mut notes = Vec::new();
    if swaps.is_empty() {
        return Ok(notes);
    }
    for start in partition_starts(disk, sector)? {
        let Some(fat) = Fat::open(disk, start)? else { continue };
        for path in STORES {
            let Some(file) = fat.find(disk, path)? else { continue };
            let mut data = fat.read_file(disk, &file)?;
            if data.len() < 4096 || &data[..4] != b"regf" {
                continue;
            }
            let mut count = 0;
            for (old, new) in &swaps {
                count += replace_all(&mut data, old, new);
            }
            if count > 0 {
                fat.write_file(disk, &file, &data)?;
                notes.push(format!(
                    "Boot settings (\\{}) on the partition at {} MB now point at the new disk and partition IDs ({count} references).",
                    path.join("\\"),
                    start >> 20
                ));
            }
        }
    }
    disk.flush()?;
    Ok(notes)
}

/// The byte ranges (whole clusters) of every BCD store on the disk: what `retarget`
/// may have rewritten, so a read-back check knows those bytes changed on purpose.
pub(crate) fn store_extents<T: Read + Seek>(disk: &mut T, sector: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let Ok(starts) = partition_starts(disk, sector) else { return out };
    for start in starts {
        let Ok(Some(fat)) = Fat::open(disk, start) else { continue };
        for path in STORES {
            if let Ok(Some(file)) = fat.find(disk, path) {
                if let Ok(chain) = fat.chain(disk, file.cluster) {
                    out.extend(chain.into_iter().map(|c| (fat.cluster_at(c), fat.cluster_bytes)));
                }
            }
        }
    }
    out
}

fn replace_all(data: &mut [u8], old: &[u8], new: &[u8]) -> usize {
    let mut count = 0;
    let mut i = 0;
    while i + old.len() <= data.len() {
        if &data[i..i + old.len()] == old {
            data[i..i + old.len()].copy_from_slice(new);
            count += 1;
            i += old.len();
        } else {
            i += 1;
        }
    }
    count
}

/// Raw disk handles take whole, aligned sectors only, so every read is widened to 4 KB
/// boundaries (a multiple of every sector size) and the wanted bytes taken from it.
fn read_at<T: Read + Seek>(disk: &mut T, at: u64, buf: &mut [u8]) -> std::io::Result<()> {
    const ALIGN: u64 = 4096;
    let start = at / ALIGN * ALIGN;
    let end = (at + buf.len() as u64).div_ceil(ALIGN) * ALIGN;
    let mut wide = vec![0u8; (end - start) as usize];
    disk.seek(SeekFrom::Start(start))?;
    disk.read_exact(&mut wide)?;
    let from = (at - start) as usize;
    buf.copy_from_slice(&wide[from..from + buf.len()]);
    Ok(())
}

fn le16(b: &[u8], at: usize) -> u64 {
    u64::from(u16::from_le_bytes([b[at], b[at + 1]]))
}

fn le32(b: &[u8], at: usize) -> u64 {
    u64::from(u32::from_le_bytes(b[at..at + 4].try_into().unwrap()))
}

/// Byte offsets of the partitions in the disk's table (GPT entries, or the four
/// primary MBR entries).
fn partition_starts<T: Read + Seek>(disk: &mut T, sector: u64) -> std::io::Result<Vec<u64>> {
    let ss = sector as usize;
    let mut mbr = vec![0u8; ss];
    read_at(disk, 0, &mut mbr)?;
    if mbr[510..512] != [0x55, 0xAA] {
        return Ok(Vec::new());
    }
    let mut header = vec![0u8; ss];
    read_at(disk, sector, &mut header)?;
    if &header[..8] == b"EFI PART" {
        let (lba, count, size) = (le32(&header, 72) | le32(&header, 76) << 32, le32(&header, 80) as usize, le32(&header, 84) as usize);
        if !(128..=4096).contains(&size) || count > 1024 {
            return Ok(Vec::new());
        }
        let mut entries = vec![0u8; (count * size).div_ceil(ss) * ss];
        read_at(disk, lba * sector, &mut entries)?;
        return Ok(entries
            .chunks(size)
            .take(count)
            .filter(|e| e[..16].iter().any(|b| *b != 0))
            .map(|e| (le32(e, 32) | le32(e, 36) << 32) * sector)
            .collect());
    }
    Ok((0..4)
        .map(|i| &mbr[446 + i * 16..462 + i * 16])
        .filter(|e| e[4] != 0 && e[4] != 0xEE && le32(e, 8) != 0)
        .map(|e| le32(e, 8) * sector)
        .collect())
}

/// A file found in a FAT directory.
struct Entry {
    cluster: u64,
    size: u64,
    dir: bool,
}

/// Just enough of FAT16 and FAT32 to find a file by its path and rewrite it in place.
struct Fat {
    cluster_bytes: u64,
    fat_at: u64,
    data_at: u64,
    clusters: u64,
    fat32: bool,
    /// FAT16's fixed root directory (offset, bytes); FAT32's root is a cluster chain.
    root: (u64, u64),
    root_cluster: u64,
}

impl Fat {
    fn open<T: Read + Seek>(disk: &mut T, base: u64) -> std::io::Result<Option<Fat>> {
        let mut b = [0u8; 512];
        if read_at(disk, base, &mut b).is_err() || b[510..512] != [0x55, 0xAA] {
            return Ok(None);
        }
        let (bps, spc, reserved, fats, root_entries) = (le16(&b, 11), u64::from(b[13]), le16(&b, 14), u64::from(b[16]), le16(&b, 17));
        if !bps.is_power_of_two() || !(512..=4096).contains(&bps) || !spc.is_power_of_two() || reserved == 0 || fats == 0 {
            return Ok(None);
        }
        let total = if le16(&b, 19) != 0 { le16(&b, 19) } else { le32(&b, 32) };
        let fat_sectors = if le16(&b, 22) != 0 { le16(&b, 22) } else { le32(&b, 36) };
        let root_sectors = (root_entries * 32).div_ceil(bps);
        let first_data = reserved + fats * fat_sectors + root_sectors;
        if fat_sectors == 0 || total <= first_data {
            return Ok(None);
        }
        let clusters = (total - first_data) / spc;
        if clusters < 4085 {
            return Ok(None); // FAT12: never a Windows boot partition
        }
        let fat32 = clusters >= 65525;
        Ok(Some(Fat {
            cluster_bytes: bps * spc,
            fat_at: base + reserved * bps,
            data_at: base + first_data * bps,
            clusters,
            fat32,
            root: (base + (reserved + fats * fat_sectors) * bps, root_sectors * bps),
            root_cluster: if fat32 { le32(&b, 44) } else { 0 },
        }))
    }

    fn next<T: Read + Seek>(&self, disk: &mut T, cluster: u64) -> std::io::Result<Option<u64>> {
        let next = if self.fat32 {
            let mut v = [0u8; 4];
            read_at(disk, self.fat_at + cluster * 4, &mut v)?;
            let n = le32(&v, 0) & 0x0FFF_FFFF;
            if n >= 0x0FFF_FFF7 { None } else { Some(n) }
        } else {
            let mut v = [0u8; 2];
            read_at(disk, self.fat_at + cluster * 2, &mut v)?;
            let n = le16(&v, 0);
            if n >= 0xFFF7 { None } else { Some(n) }
        };
        Ok(next.filter(|n| (2..self.clusters + 2).contains(n)))
    }

    fn chain<T: Read + Seek>(&self, disk: &mut T, first: u64) -> std::io::Result<Vec<u64>> {
        let mut out = Vec::new();
        let mut c = Some(first).filter(|c| (2..self.clusters + 2).contains(c));
        while let Some(at) = c {
            if out.len() as u64 > self.clusters || out.contains(&at) {
                return Err(std::io::Error::other("a FAT cluster chain loops"));
            }
            out.push(at);
            c = self.next(disk, at)?;
        }
        Ok(out)
    }

    fn cluster_at(&self, c: u64) -> u64 {
        self.data_at + (c - 2) * self.cluster_bytes
    }

    fn read_chain<T: Read + Seek>(&self, disk: &mut T, first: u64) -> std::io::Result<Vec<u8>> {
        let mut out = Vec::new();
        for c in self.chain(disk, first)? {
            let mut buf = vec![0u8; self.cluster_bytes as usize];
            read_at(disk, self.cluster_at(c), &mut buf)?;
            out.extend_from_slice(&buf);
        }
        Ok(out)
    }

    /// Follows `path` from the root, matching long or short names without regard to case.
    fn find<T: Read + Seek>(&self, disk: &mut T, path: &[&str]) -> std::io::Result<Option<Entry>> {
        let mut dir = if self.fat32 {
            self.read_chain(disk, self.root_cluster)?
        } else {
            let mut buf = vec![0u8; self.root.1 as usize];
            read_at(disk, self.root.0, &mut buf)?;
            buf
        };
        for (i, name) in path.iter().enumerate() {
            let Some(e) = lookup(&dir, name) else { return Ok(None) };
            if i + 1 == path.len() {
                return Ok((!e.dir).then_some(e));
            }
            if !e.dir {
                return Ok(None);
            }
            dir = self.read_chain(disk, e.cluster)?;
        }
        Ok(None)
    }

    fn read_file<T: Read + Seek>(&self, disk: &mut T, e: &Entry) -> std::io::Result<Vec<u8>> {
        let mut data = self.read_chain(disk, e.cluster)?;
        if (data.len() as u64) < e.size {
            return Err(std::io::Error::other("a file is shorter than its directory entry says"));
        }
        data.truncate(e.size as usize);
        Ok(data)
    }

    /// Writes `data` (the same length as the file) back over the file's clusters,
    /// only those that changed.
    fn write_file<T: Read + Write + Seek>(&self, disk: &mut T, e: &Entry, data: &[u8]) -> std::io::Result<()> {
        let old = self.read_file(disk, e)?;
        if old.len() != data.len() {
            return Err(std::io::Error::other("the new file must keep its size"));
        }
        let cb = self.cluster_bytes as usize;
        for (i, c) in self.chain(disk, e.cluster)?.into_iter().enumerate() {
            let (from, to) = (i * cb, ((i + 1) * cb).min(data.len()));
            if from >= data.len() {
                break;
            }
            if old[from..to] != data[from..to] {
                // Whole clusters (whole sectors) only: the tail past the file's end is kept.
                let mut cluster = vec![0u8; cb];
                read_at(disk, self.cluster_at(c), &mut cluster)?;
                cluster[..to - from].copy_from_slice(&data[from..to]);
                disk.seek(SeekFrom::Start(self.cluster_at(c)))?;
                disk.write_all(&cluster)?;
            }
        }
        Ok(())
    }
}

/// Finds `name` in a directory's raw entries.
fn lookup(dir: &[u8], name: &str) -> Option<Entry> {
    let want = name.to_uppercase();
    let mut long: Vec<(u8, Vec<u16>)> = Vec::new();
    for e in dir.chunks_exact(32) {
        match e[0] {
            0 => break,
            0xE5 => {
                long.clear();
                continue;
            }
            _ => {}
        }
        if e[11] == 0x0F {
            let mut part = Vec::new();
            for at in (1..11).step_by(2).chain((14..26).step_by(2)).chain((28..32).step_by(2)) {
                part.push(u16::from_le_bytes([e[at], e[at + 1]]));
            }
            long.push((e[0] & 0x1F, part));
            continue;
        }
        if e[11] & 0x08 != 0 {
            long.clear();
            continue; // volume label
        }
        let short = {
            let base = String::from_utf8_lossy(&e[..8]).trim_end().to_string();
            let ext = String::from_utf8_lossy(&e[8..11]).trim_end().to_string();
            if ext.is_empty() { base } else { format!("{base}.{ext}") }
        };
        long.sort_by_key(|(n, _)| *n);
        let units: Vec<u16> = long.iter().flat_map(|(_, p)| p.iter().copied()).take_while(|u| *u != 0 && *u != 0xFFFF).collect();
        let full = String::from_utf16_lossy(&units);
        long.clear();
        if short.to_uppercase() == want || (!full.is_empty() && full.to_uppercase() == want) {
            return Some(Entry { cluster: le16(e, 26) | le16(e, 20) << 16, size: le32(e, 28), dir: e[11] & 0x10 != 0 });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const SS: u64 = 512;

    fn put(img: &mut [u8], at: usize, data: &[u8]) {
        img[at..at + data.len()].copy_from_slice(data);
    }

    fn short(name: &str, ext: &str, attr: u8, cluster: u32, size: u32) -> [u8; 32] {
        let mut e = [b' '; 32];
        e[..name.len()].copy_from_slice(name.as_bytes());
        e[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
        e[11..].fill(0);
        e[11] = attr;
        e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
        e[28..32].copy_from_slice(&size.to_le_bytes());
        e
    }

    /// One long-name entry (names of up to 13 characters).
    fn long(name: &str) -> [u8; 32] {
        let mut e = [0xFFu8; 32];
        e[0] = 0x41;
        e[11] = 0x0F;
        e[12] = 0;
        e[13] = 0;
        e[26] = 0;
        e[27] = 0;
        let mut units: Vec<u16> = name.encode_utf16().collect();
        units.push(0);
        let places: Vec<usize> = (1..11).step_by(2).chain((14..26).step_by(2)).chain((28..32).step_by(2)).collect();
        for (u, at) in units.iter().zip(places) {
            e[at..at + 2].copy_from_slice(&u.to_le_bytes());
        }
        e
    }

    /// A GPT disk with one FAT32 EFI system partition holding \EFI\Microsoft\Boot\BCD,
    /// a store of two clusters with the disk and partition GUIDs in it.
    fn disk(disk_id: [u8; 16], esp_id: [u8; 16], os_id: [u8; 16]) -> Vec<u8> {
        let esp_lba = 2048u64;
        let (reserved, fat_sectors, total) = (32u64, 600u64, 70_000u64);
        let mut img = vec![0u8; ((esp_lba + total + 64) * SS) as usize];
        // Protective MBR and a GPT header with two entries.
        img[510] = 0x55;
        img[511] = 0xAA;
        img[450] = 0xEE;
        let h = SS as usize;
        put(&mut img, h, b"EFI PART");
        put(&mut img, h + 56, &disk_id);
        put(&mut img, h + 72, &2u64.to_le_bytes());
        put(&mut img, h + 80, &128u32.to_le_bytes());
        put(&mut img, h + 84, &128u32.to_le_bytes());
        let e = 2 * SS as usize;
        put(&mut img, e, &[1; 16]);
        put(&mut img, e + 16, &esp_id);
        put(&mut img, e + 32, &esp_lba.to_le_bytes());
        put(&mut img, e + 128, &[2; 16]);
        put(&mut img, e + 128 + 16, &os_id);
        put(&mut img, e + 128 + 32, &(esp_lba + total).to_le_bytes());
        // FAT32 boot sector.
        let b = (esp_lba * SS) as usize;
        put(&mut img, b + 11, &512u16.to_le_bytes());
        img[b + 13] = 1;
        put(&mut img, b + 14, &(reserved as u16).to_le_bytes());
        img[b + 16] = 2;
        put(&mut img, b + 32, &(total as u32).to_le_bytes());
        put(&mut img, b + 36, &(fat_sectors as u32).to_le_bytes());
        put(&mut img, b + 44, &2u32.to_le_bytes());
        img[b + 510] = 0x55;
        img[b + 511] = 0xAA;
        // FAT: root 2, EFI 3, Microsoft 4, Boot 5, BCD 6 -> 7.
        let fat = b + (reserved * SS) as usize;
        for (c, next) in [(0u32, 0x0FFF_FFF8u32), (1, 0x0FFF_FFFF), (2, 0x0FFF_FFFF), (3, 0x0FFF_FFFF), (4, 0x0FFF_FFFF), (5, 0x0FFF_FFFF), (6, 7), (7, 0x0FFF_FFFF)] {
            put(&mut img, fat + c as usize * 4, &next.to_le_bytes());
        }
        let data = b + ((reserved + 2 * fat_sectors) * SS) as usize;
        let cl = |c: usize| data + (c - 2) * SS as usize;
        put(&mut img, cl(2), &short("EFI", "", 0x10, 3, 0));
        put(&mut img, cl(3), &long("Microsoft"));
        put(&mut img, cl(3) + 32, &short("MICROS~1", "", 0x10, 4, 0));
        put(&mut img, cl(4), &short("BOOT", "", 0x10, 5, 0));
        put(&mut img, cl(5), &short("BCD", "", 0x20, 6, 1000));
        // The store: a hive header, then IDs, one straddling the two clusters.
        put(&mut img, cl(6), b"regf");
        put(&mut img, cl(6) + 100, &os_id);
        put(&mut img, cl(6) + 140, &disk_id);
        put(&mut img, cl(6) + 504, &esp_id); // 8 bytes here, 8 in the next cluster
        put(&mut img, cl(7) + 400, &os_id);
        img
    }

    fn count(hay: &[u8], needle: &[u8]) -> usize {
        hay.windows(needle.len()).filter(|w| *w == needle).count()
    }

    #[test]
    fn small_files_are_not_taken_for_stores() {
        let (d0, e0, o0) = ([0x11; 16], [0x22; 16], [0x33; 16]);
        let (d1, e1, o1) = ([0x44; 16], [0x55; 16], [0x66; 16]);
        let mut img = disk(d0, e0, o0);
        let before = crate::clone::saved_ids(&mut Cursor::new(&mut img), SS);
        // What `finish` does to the table, by hand here.
        put(&mut img, SS as usize + 56, &d1);
        put(&mut img, 2 * SS as usize + 16, &e1);
        put(&mut img, 2 * SS as usize + 128 + 16, &o1);
        let after = crate::clone::saved_ids(&mut Cursor::new(&mut img), SS);
        // The file is only 1000 bytes: too small to be a real store, so it is left alone.
        let notes = retarget(&mut Cursor::new(&mut img), SS, &before, &after).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn every_reference_is_rewritten_and_nothing_else() {
        let (d0, e0, o0) = ([0x11; 16], [0x22; 16], [0x33; 16]);
        let (d1, e1, o1) = ([0x44; 16], [0x55; 16], [0x66; 16]);
        let mut img = disk(d0, e0, o0);
        // Make the store a believable size: 4 KB in eight clusters.
        let b = (2048 * SS) as usize;
        let fat = b + (32 * SS) as usize;
        for c in 7u32..13 {
            put(&mut img, fat + c as usize * 4, &(c + 1).to_le_bytes());
        }
        put(&mut img, fat + 13 * 4, &0x0FFF_FFFFu32.to_le_bytes());
        let data = b + ((32 + 2 * 600) * SS) as usize;
        put(&mut img, data + 3 * SS as usize + 28, &4096u32.to_le_bytes());
        let original = img.clone();

        let before = crate::clone::saved_ids(&mut Cursor::new(&mut img), SS);
        put(&mut img, SS as usize + 56, &d1);
        put(&mut img, 2 * SS as usize + 16, &e1);
        put(&mut img, 2 * SS as usize + 128 + 16, &o1);
        let after = crate::clone::saved_ids(&mut Cursor::new(&mut img), SS);
        let notes = retarget(&mut Cursor::new(&mut img), SS, &before, &after).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("4 references"), "{notes:?}");

        let store = &img[data + 4 * SS as usize..data + 12 * SS as usize];
        assert_eq!((count(store, &o0), count(store, &d0), count(store, &e0)), (0, 0, 0));
        assert_eq!((count(store, &o1), count(store, &d1), count(store, &e1)), (2, 1, 1));
        // Outside the store and the table, nothing changed.
        let outside = |v: &[u8]| [&v[3 * SS as usize..data + 4 * SS as usize], &v[data + 12 * SS as usize..]].concat();
        assert!(outside(&img) == outside(&original));
    }

    #[test]
    fn the_store_clusters_are_found() {
        let mut img = disk([0x11; 16], [0x22; 16], [0x33; 16]);
        let data = (2048 + 32 + 2 * 600) * SS;
        let extents = store_extents(&mut Cursor::new(&mut img), SS);
        assert_eq!(extents, vec![(data + 4 * SS, SS), (data + 5 * SS, SS)]);
    }

    #[test]
    fn same_ids_change_nothing() {
        let mut img = disk([0x11; 16], [0x22; 16], [0x33; 16]);
        let original = img.clone();
        let ids = crate::clone::saved_ids(&mut Cursor::new(&mut img), SS);
        assert!(retarget(&mut Cursor::new(&mut img), SS, &ids, &ids).unwrap().is_empty());
        assert!(img == original);
    }
}
