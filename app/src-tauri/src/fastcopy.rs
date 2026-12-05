//! Fast copying for clones: only the parts of a disk that hold data are copied, and the
//! next piece is read while the last one is written.
//!
//! What holds data is read from each file system's own record of used clusters (the
//! NTFS $Bitmap, the exFAT allocation bitmap, the FAT32 table). File system structures,
//! partition tables and anything not recognised are copied whole, so an unknown or
//! damaged file system is never cut short.
use crate::imaging::{BLOCK, read_at};
use std::io::{Read, Seek, Write};

/// A piece of the disk: (start, length) in bytes.
pub type Range = (u64, u64);

const MIB: u64 = 1 << 20;
/// Pieces read and written at a time. Large pieces keep USB drives streaming.
const PIECE: usize = 8 << 20;
/// Holes in the used space smaller than this are copied too: one longer read is
/// quicker than two reads and a seek.
const BRIDGE: u64 = MIB;

fn le16(b: &[u8], at: usize) -> u64 {
    u64::from(u16::from_le_bytes([b[at], b[at + 1]]))
}
fn le32(b: &[u8], at: usize) -> u64 {
    u64::from(u32::from_le_bytes(b[at..at + 4].try_into().unwrap()))
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// Turns a bitmap of used clusters into byte ranges, starting at `heap` for cluster
/// `first` (bit 0 of the bitmap).
fn bitmap_ranges(bitmap: &[u8], clusters: u64, heap: u64, cluster: u64, out: &mut Vec<Range>) {
    let used = |c: u64| bitmap.get((c / 8) as usize).is_some_and(|b| b >> (c % 8) & 1 == 1);
    let mut c = 0;
    while c < clusters {
        if c % 8 == 0 && bitmap.get((c / 8) as usize) == Some(&0) {
            c += 8;
            continue;
        }
        if !used(c) {
            c += 1;
            continue;
        }
        let start = c;
        while c < clusters && used(c) {
            c += 1;
        }
        out.push((heap + start * cluster, (c - start) * cluster));
    }
}

/// The used parts of the file system in the `length` bytes at `offset`, or None when
/// it is not one this understands, or its records do not add up.
pub fn used_in_volume<R: Read + Seek>(disk: &mut R, offset: u64, length: u64) -> Option<Vec<Range>> {
    let mut boot = vec![0u8; 512];
    read_at(disk, offset, &mut boot).ok()?;
    if boot[510..512] != [0x55, 0xAA] && &boot[3..11] != b"EXFAT   " {
        return None;
    }
    let mut out = match &boot[3..11] {
        b"NTFS    " => ntfs(disk, offset, length, &boot),
        b"EXFAT   " => exfat(disk, offset, length, &boot),
        _ if &boot[82..90] == b"FAT32   " => fat32(disk, offset, length, &boot),
        _ => None,
    }?;
    out.retain(|r| r.1 > 0);
    // Nothing may reach past the partition.
    if out.iter().any(|(s, l)| *s < offset || s + l > offset + length) {
        return None;
    }
    Some(out)
}

fn ntfs<R: Read + Seek>(disk: &mut R, offset: u64, length: u64, boot: &[u8]) -> Option<Vec<Range>> {
    let sector = le16(boot, 11);
    let per = u64::from(boot[13]);
    let per = if per > 0x80 { 1u64.checked_shl(256 - per as u32)? } else { per };
    let cluster = sector.checked_mul(per).filter(|c| *c > 0 && c.is_power_of_two())?;
    let clusters = le64(boot, 40) / per;
    let raw = boot[64] as i8;
    let record = if raw < 0 { 1u64 << -raw } else { raw as u64 * cluster };
    if !(sector == 512 || sector == 4096) || !(512..=65536).contains(&record) || clusters * cluster > length {
        return None;
    }
    // $Bitmap is record 6; the first 16 records always lie together.
    let mut r = vec![0u8; record as usize];
    read_at(disk, offset + le64(boot, 48) * cluster + 6 * record, &mut r).ok()?;
    if !crate::volresize::unfix(&mut r, sector as usize) {
        return None;
    }
    let facts = crate::volresize::facts(&r, 6)?;
    let runs = &facts.streams.iter().find(|(kind, name, _)| *kind == 0x80 && name.is_empty())?.2;
    let bytes = clusters.div_ceil(8) as usize;
    let mut bitmap = Vec::with_capacity(bytes);
    for (_, lcn, count) in runs {
        let take = ((count * cluster) as usize).min(bytes - bitmap.len());
        let mut piece = vec![0u8; take.div_ceil(BLOCK) * BLOCK];
        if let Some(lcn) = lcn {
            if lcn + count > clusters {
                return None;
            }
            read_at(disk, offset + lcn * cluster, &mut piece).ok()?;
        }
        bitmap.extend_from_slice(&piece[..take]);
        if bitmap.len() == bytes {
            break;
        }
    }
    if bitmap.len() < bytes || bitmap.first().is_none_or(|b| b & 1 == 0) {
        return None; // cluster 0, the boot sector, is always in use
    }
    let mut out = Vec::new();
    bitmap_ranges(&bitmap, clusters, offset, cluster, &mut out);
    // The backup boot sector sits after the last cluster.
    out.push((offset + clusters * cluster, length - clusters * cluster));
    Some(out)
}

fn fat32<R: Read + Seek>(disk: &mut R, offset: u64, length: u64, boot: &[u8]) -> Option<Vec<Range>> {
    let sector = le16(boot, 11);
    let cluster = sector * u64::from(boot[13]);
    let (reserved, fats, fat_sectors, total) = (le16(boot, 14), u64::from(boot[16]), le32(boot, 36), le32(boot, 32));
    if !(sector == 512 || sector == 4096) || cluster == 0 || fats == 0 || fat_sectors == 0 || total * sector > length {
        return None;
    }
    let data = (reserved + fats * fat_sectors) * sector;
    let clusters = (total * sector).checked_sub(data)? / cluster;
    let mut out = vec![(offset, data)];
    // Read the first FAT a few MB at a time, as entries for clusters 2 onwards.
    let entries = (clusters + 2).min(fat_sectors * sector / 4);
    let mut bitmap = vec![0u8; clusters.div_ceil(8) as usize];
    let mut buffer = vec![0u8; 4 * MIB as usize];
    let mut at = 0u64;
    while at < entries {
        let count = (entries - at).min(buffer.len() as u64 / 4);
        let bytes = ((count * 4) as usize).div_ceil(BLOCK) * BLOCK;
        let start = offset + reserved * sector + at * 4;
        read_at(disk, start, &mut buffer[..bytes]).ok()?;
        for i in 0..count {
            let n = at + i;
            if n >= 2 && le32(&buffer, (i * 4) as usize) & 0x0FFF_FFFF != 0 {
                bitmap[((n - 2) / 8) as usize] |= 1 << ((n - 2) % 8);
            }
        }
        at += count;
    }
    bitmap_ranges(&bitmap, clusters, offset + data, cluster, &mut out);
    out.push((offset + data + clusters * cluster, length - data - clusters * cluster));
    Some(out)
}

fn exfat<R: Read + Seek>(disk: &mut R, offset: u64, length: u64, boot: &[u8]) -> Option<Vec<Range>> {
    let (sector_shift, cluster_shift) = (u32::from(boot[108]), u32::from(boot[109]));
    if !(9..=12).contains(&sector_shift) || sector_shift + cluster_shift > 25 {
        return None;
    }
    let sector = 1u64 << sector_shift;
    let cluster = sector << cluster_shift;
    let (fat, heap, clusters, root) = (le32(boot, 80) * sector, le32(boot, 88) * sector, le32(boot, 92), le32(boot, 96));
    if heap + clusters * cluster > length || fat >= heap {
        return None;
    }
    // Follows a cluster chain through the FAT. A free entry means the file lies in one
    // piece, so the chain carries on with the next cluster.
    let next = |c: u64, disk: &mut R| -> Option<u64> {
        let mut entry = vec![0u8; BLOCK];
        let at = fat + 4 * c;
        read_at(disk, offset + at / BLOCK as u64 * BLOCK as u64, &mut entry).ok()?;
        match le32(&entry, (at % BLOCK as u64) as usize) {
            0 => Some(c + 1),
            n if (2..clusters + 2).contains(&n) => Some(n),
            _ => None,
        }
    };
    let read_cluster = |c: u64, disk: &mut R| -> Option<Vec<u8>> {
        if !(2..clusters + 2).contains(&c) {
            return None;
        }
        let mut data = vec![0u8; cluster as usize];
        read_at(disk, offset + heap + (c - 2) * cluster, &mut data).ok()?;
        Some(data)
    };
    // The allocation bitmap's entry (type 0x81) is in the root directory.
    let (mut c, mut found, mut steps) = (root, None, 0);
    'search: while steps < 4096 {
        let dir = read_cluster(c, disk)?;
        for entry in dir.chunks_exact(32) {
            match entry[0] {
                0 => break 'search,
                0x81 if entry[1] & 1 == 0 => {
                    found = Some((le32(entry, 20), le64(entry, 24)));
                    break 'search;
                }
                _ => {}
            }
        }
        c = next(c, disk)?;
        steps += 1;
    }
    let (first, size) = found?;
    if size < clusters.div_ceil(8) {
        return None;
    }
    let mut bitmap = Vec::with_capacity(size as usize);
    let mut c = first;
    while (bitmap.len() as u64) < size {
        bitmap.extend(read_cluster(c, disk)?);
        if (bitmap.len() as u64) < size {
            c = next(c, disk)?;
        }
    }
    let mut out = vec![(offset, heap)];
    bitmap_ranges(&bitmap, clusters, offset + heap, cluster, &mut out);
    out.push((offset + heap + clusters * cluster, length - heap - clusters * cluster));
    Some(out)
}

/// What to copy of a whole disk of `size` bytes whose partitions are `parts`
/// (offset, length). Partition tables and small gaps are copied whole; large stretches
/// of unpartitioned space only at their ends, where partition tables live.
pub fn used_on_disk<R: Read + Seek>(disk: &mut R, size: u64, parts: &[Range]) -> Vec<Range> {
    let mut parts: Vec<Range> = parts.iter().copied().filter(|p| p.1 > 0 && p.0 < size).collect();
    parts.sort();
    let mut out = Vec::new();
    let mut cursor = 0;
    let gap = |from: u64, to: u64, out: &mut Vec<Range>| {
        if to <= from {
        } else if to - from <= 64 * MIB {
            out.push((from, to - from));
        } else {
            out.push((from, MIB));
            out.push((to - MIB, MIB));
        }
    };
    for (start, length) in parts {
        let length = length.min(size - start);
        gap(cursor, start, &mut out);
        match used_in_volume(disk, start, length) {
            Some(used) => out.extend(used),
            None => out.push((start, length)),
        }
        cursor = cursor.max(start + length);
    }
    gap(cursor, size, &mut out);
    tidy(out, size)
}

/// Sorts and joins ranges, rounds them out to whole blocks within `size`, and bridges
/// small holes.
pub fn tidy(mut ranges: Vec<Range>, size: u64) -> Vec<Range> {
    let block = BLOCK as u64;
    ranges.retain(|r| r.1 > 0);
    ranges.sort();
    let mut out: Vec<Range> = Vec::new();
    for (start, length) in ranges {
        let from = start / block * block;
        let to = (start + length).div_ceil(block).saturating_mul(block).min(size);
        match out.last_mut() {
            Some(last) if from <= last.0 + last.1 + BRIDGE => last.1 = last.1.max(to - last.0),
            _ => out.push((from, to - from)),
        }
    }
    out
}

/// What one read gave: where it goes, the bytes, and the blocks that could not be read.
struct Piece {
    at: u64,
    data: Vec<u8>,
    bad: Vec<(u64, usize)>,
}

/// Copies `ranges` from `source` to the same places on `target`. One thread reads ahead
/// while this one writes. Blocks that cannot be read are written as zeros and reported.
/// Returns false if cancelled.
pub fn copy_ranges<R: Read + Seek + Send, W: Write + Seek>(
    source: &mut R,
    target: &mut W,
    ranges: &[Range],
    mut on_progress: impl FnMut(u64, u64),
    cancelled: impl Fn() -> bool + Sync,
) -> std::io::Result<bool> {
    let (full_tx, full_rx) = std::sync::mpsc::sync_channel::<Piece>(3);
    let (empty_tx, empty_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    for _ in 0..4 {
        let _ = empty_tx.send(vec![0u8; PIECE]);
    }
    let cancelled = &cancelled;
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || -> std::io::Result<()> {
            for &(start, length) in ranges {
                let mut done = 0;
                while done < length {
                    if cancelled() {
                        return Ok(());
                    }
                    let Ok(mut data) = empty_rx.recv() else { return Ok(()) };
                    let size = (length - done).min(PIECE as u64) as usize;
                    data.resize(size, 0);
                    let at = start + done;
                    let mut bad = Vec::new();
                    if read_at(source, at, &mut data).is_err() {
                        for (i, block) in data.chunks_mut(BLOCK).enumerate() {
                            let offset = at + (i * BLOCK) as u64;
                            if read_at(source, offset, block).is_err() {
                                block.fill(0);
                                bad.push((offset, block.len()));
                            }
                        }
                    }
                    if full_tx.send(Piece { at, data, bad }).is_err() {
                        return Ok(());
                    }
                    done += size as u64;
                }
            }
            Ok(())
        });
        let (mut done, mut bad) = (0u64, 0u64);
        let mut result = Ok(true);
        for piece in full_rx.iter() {
            if cancelled() {
                result = Ok(false);
                break;
            }
            if let Err(e) = target.seek(std::io::SeekFrom::Start(piece.at)).and_then(|_| target.write_all(&piece.data)) {
                result = Err(e);
                break;
            }
            done += piece.data.len() as u64;
            bad += piece.bad.iter().map(|b| b.1 as u64).sum::<u64>();
            on_progress(done, bad);
            let _ = empty_tx.send(piece.data);
        }
        drop(full_rx);
        drop(empty_tx);
        reader.join().unwrap_or(Ok(()))?;
        if cancelled() {
            return Ok(false);
        }
        target.flush()?;
        result
    })
}

/// Compares `ranges` of both disks. Areas the source cannot read are skipped, since the
/// copy wrote zeros there. Returns None if cancelled, otherwise the bytes that differ.
pub fn verify_ranges<S: Read + Seek, T: Read + Seek>(
    source: &mut S,
    target: &mut T,
    ranges: &[Range],
    mut on_progress: impl FnMut(u64, u64),
    cancelled: impl Fn() -> bool,
) -> std::io::Result<Option<u64>> {
    let (mut a, mut b) = (vec![0u8; PIECE], vec![0u8; PIECE]);
    let (mut done, mut differ) = (0u64, 0u64);
    let count = |x: &[u8], y: &[u8]| x.iter().zip(y).filter(|(p, q)| p != q).count() as u64;
    for &(start, length) in ranges {
        let mut at = 0;
        while at < length {
            if cancelled() {
                return Ok(None);
            }
            let size = (length - at).min(PIECE as u64) as usize;
            let (ours, theirs) = (&mut a[..size], &mut b[..size]);
            read_at(target, start + at, theirs)?;
            if read_at(source, start + at, ours).is_ok() {
                if ours != theirs {
                    differ += count(ours, theirs);
                }
            } else {
                for (i, (block, copy)) in ours.chunks_mut(BLOCK).zip(theirs.chunks(BLOCK)).enumerate() {
                    if read_at(source, start + at + (i * BLOCK) as u64, block).is_ok() {
                        differ += count(block, copy);
                    }
                }
            }
            at += size as u64;
            done += size as u64;
            on_progress(done, differ);
        }
    }
    Ok(Some(differ))
}

pub fn total(ranges: &[Range]) -> u64 {
    ranges.iter().map(|r| r.1).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn ranges_are_joined_rounded_and_bridged() {
        let r = tidy(vec![(5000, 10), (0, 100), (3 * MIB, 4096), (3 * MIB + 4096, 4096), (9 * MIB, 1)], 9 * MIB + 100);
        assert_eq!(r, vec![(0, 8192), (3 * MIB, 8192), (9 * MIB, 100)]);
        let bridged = tidy(vec![(0, 4096), (MIB / 2, 4096)], 1 << 30);
        assert_eq!(bridged, vec![(0, MIB / 2 + 4096)]);
    }

    #[test]
    fn bitmaps_become_ranges() {
        let mut out = Vec::new();
        bitmap_ranges(&[0b0000_0111, 0, 0b1000_0000], 24, 1000, 10, &mut out);
        assert_eq!(out, vec![(1000, 30), (1230, 10)]);
    }

    /// Writes this app's formatter output for `fs` onto a disk image, with garbage
    /// everywhere first, so anything the copy misses would show.
    fn formatted(fs: &str, size: u64, offset: u64) -> Vec<u8> {
        let mut disk = Cursor::new((0..offset + size + MIB).map(|i| (i * 7 % 251) as u8).collect::<Vec<u8>>());
        let plan = match fs {
            "NTFS" => crate::ntfs::ntfs(size, offset, 512, "T", 7),
            "exFAT" => crate::fsformat::exfat(size, offset, 512, "T", 7),
            _ => crate::fsformat::fat32(size, offset, 512, "T", 7),
        }
        .unwrap();
        crate::fsformat::write(&mut disk, offset, &plan).unwrap();
        disk.into_inner()
    }

    #[test]
    fn each_file_system_maps_little_of_an_empty_volume() {
        for (fs, size) in [("NTFS", 200 * MIB), ("exFAT", 200 * MIB), ("FAT32", 300 * MIB)] {
            let image = formatted(fs, size, MIB);
            let used = used_in_volume(&mut Cursor::new(&image), MIB, size).unwrap_or_else(|| panic!("{fs} not read"));
            let bytes = total(&tidy(used.clone(), image.len() as u64));
            println!("{fs}: {} ranges, {} KB of {} MB", used.len(), bytes >> 10, size >> 20);
            assert!(bytes < size / 4, "{fs} maps {bytes} bytes as used");
            assert_eq!(used[0].0, MIB, "{fs} starts with its boot sector");
            // Copying only that onto zeros gives a volume the same mapper reads the same.
            let mut copy = Cursor::new(vec![0u8; image.len()]);
            let ranges = tidy(used.clone(), image.len() as u64);
            assert!(copy_ranges(&mut Cursor::new(image.clone()), &mut copy, &ranges, |_, _| {}, || false).unwrap());
            let again = used_in_volume(&mut copy, MIB, size).unwrap();
            assert_eq!(again, used, "{fs}");
            let mut copy = copy.into_inner();
            let differ = verify_ranges(&mut Cursor::new(image), &mut Cursor::new(&mut copy), &ranges, |_, _| {}, || false);
            assert_eq!(differ.unwrap(), Some(0));
        }
    }

    #[test]
    fn unknown_and_damaged_volumes_are_copied_whole() {
        let image = vec![0u8; 4 * MIB as usize];
        assert_eq!(used_in_volume(&mut Cursor::new(&image), MIB, 2 * MIB), None);
        let disk = used_on_disk(&mut Cursor::new(&image), 4 * MIB, &[(MIB, 2 * MIB)]);
        assert_eq!(disk, vec![(0, 4 * MIB)]);
        // A boot sector claiming more than the partition holds is not trusted.
        let mut image = formatted("NTFS", 200 * MIB, MIB);
        let len = image.len() as u64;
        assert_eq!(used_in_volume(&mut Cursor::new(&image), MIB, 100 * MIB), None);
        image[MIB as usize + 3..MIB as usize + 11].copy_from_slice(b"NTFS    ");
        let whole = used_on_disk(&mut Cursor::new(&image), len, &[(MIB, 100 * MIB)]);
        assert!(whole.iter().any(|r| r.0 <= MIB && r.0 + r.1 >= 101 * MIB));
    }

    #[test]
    fn big_free_gaps_keep_only_their_ends() {
        let image = vec![0u8; 300 * MIB as usize];
        let r = used_on_disk(&mut Cursor::new(&image), 300 * MIB, &[]);
        assert_eq!(r, vec![(0, MIB), (299 * MIB, MIB)]);
    }

    /// A source that fails reads touching one block.
    struct Flaky(Cursor<Vec<u8>>, u64);
    impl Read for Flaky {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let at = self.0.position();
            if (at..at + buffer.len() as u64).contains(&self.1) {
                return Err(std::io::Error::other("bad sector"));
            }
            self.0.read(buffer)
        }
    }
    impl Seek for Flaky {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            self.0.seek(to)
        }
    }

    #[test]
    fn unreadable_blocks_become_zeros_and_are_counted() {
        let data: Vec<u8> = (0..20 * MIB).map(|i| (i % 255 + 1) as u8).collect();
        let mut source = Flaky(Cursor::new(data.clone()), 9 * MIB + 5);
        let mut target = Cursor::new(vec![0xEEu8; data.len()]);
        let mut last = (0, 0);
        assert!(copy_ranges(&mut source, &mut target, &[(0, 20 * MIB)], |d, b| last = (d, b), || false).unwrap());
        assert_eq!(last, (20 * MIB, BLOCK as u64));
        let out = target.into_inner();
        assert!(out[9 * MIB as usize..9 * MIB as usize + BLOCK].iter().all(|b| *b == 0));
        assert_eq!(out[..9 * MIB as usize], data[..9 * MIB as usize]);
        assert_eq!(out[10 * MIB as usize..], data[10 * MIB as usize..]);
    }
}
