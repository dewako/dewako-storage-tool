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
        _ if le16(&boot, 22) != 0 => fat12_16(disk, offset, length, &boot),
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

/// FAT12 and FAT16: a fixed root directory after the FATs, then the clusters.
fn fat12_16<R: Read + Seek>(disk: &mut R, offset: u64, length: u64, boot: &[u8]) -> Option<Vec<Range>> {
    let sector = le16(boot, 11);
    let per = u64::from(boot[13]);
    let (reserved, fats, fat_sectors, roots) = (le16(boot, 14), u64::from(boot[16]), le16(boot, 22), le16(boot, 17));
    let total = match le16(boot, 19) {
        0 => le32(boot, 32),
        n => n,
    };
    if ![512, 1024, 2048, 4096].contains(&sector) || per == 0 || !per.is_power_of_two() || reserved == 0
        || !(1..=2).contains(&fats) || total * sector > length
    {
        return None;
    }
    let cluster = sector * per;
    let data = (reserved + fats * fat_sectors + (roots * 32).div_ceil(sector)) * sector;
    let clusters = (total * sector).checked_sub(data)? / cluster;
    let twelve = match clusters {
        0..4085 => true,
        4085..65525 => false,
        _ => return None,
    };
    let fat_bytes = (fat_sectors * sector) as usize;
    let mut table = vec![0u8; fat_bytes.div_ceil(BLOCK) * BLOCK];
    read_at(disk, offset + reserved * sector, &mut table).ok()?;
    let entry = |n: u64| -> u64 {
        if twelve {
            let at = (n + n / 2) as usize;
            let v = le16(&table, at);
            if n % 2 == 1 { v >> 4 } else { v & 0xFFF }
        } else {
            le16(&table, 2 * n as usize)
        }
    };
    let last = if twelve { (clusters + 2) * 3 / 2 + 2 } else { (clusters + 2) * 2 };
    if last as usize > fat_bytes {
        return None;
    }
    let mut bitmap = vec![0u8; clusters.div_ceil(8) as usize];
    for n in 2..clusters + 2 {
        if entry(n) != 0 {
            bitmap[((n - 2) / 8) as usize] |= 1 << ((n - 2) % 8);
        }
    }
    let mut out = vec![(offset, data)];
    bitmap_ranges(&bitmap, clusters, offset + data, cluster, &mut out);
    out.push((offset + data + clusters * cluster, length - data - clusters * cluster));
    Some(out)
}

/// What is on a partition, for the report: its file system's name, and whether only
/// its used space is copied.
#[derive(Debug, PartialEq, Clone)]
pub struct Kind {
    pub name: &'static str,
    pub smart: bool,
}

/// Names the file system in the `length` bytes at `offset`. File systems this copies
/// whole are named too, so the report never passes a raw copy off as a smart one.
pub fn identify<R: Read + Seek>(disk: &mut R, offset: u64, length: u64) -> Kind {
    let mut head = vec![0u8; 72 * 1024];
    let size = (length.min(head.len() as u64) as usize) / BLOCK * BLOCK;
    if size == 0 || read_at(disk, offset, &mut head[..size]).is_err() {
        return Kind { name: "unreadable", smart: false };
    }
    let name = match () {
        _ if &head[3..11] == b"NTFS    " => "NTFS",
        _ if &head[3..11] == b"EXFAT   " => "exFAT",
        _ if &head[82..90] == b"FAT32   " => "FAT32",
        _ if &head[54..59] == b"FAT12" => "FAT12",
        _ if &head[54..59] == b"FAT16" || &head[54..57] == b"FAT" => "FAT16",
        _ if &head[3..7] == b"ReFS" => "ReFS",
        _ if &head[32..36] == b"NXSB" => "APFS",
        _ if &head[1024..1026] == b"H+" || &head[1024..1026] == b"HX" => "HFS+",
        _ if &head[..4] == b"XFSB" => "XFS",
        _ if le16(&head, 1024 + 56) == 0xEF53 => "ext2/3/4",
        _ if le32(&head, 1024) == 0xF2F5_2010 => "F2FS",
        _ if &head[0x10040..0x10048] == b"_BHRfS_M" => "Btrfs",
        _ if head[..512].iter().all(|b| *b == 0) => "empty or unknown",
        _ => "unknown",
    };
    let smart = used_in_volume(disk, offset, length).is_some();
    // FAT12 and FAT16 are told apart by their cluster count, not their label.
    let name = match (name, smart) {
        ("FAT16", true) | ("FAT12", true) => name,
        ("FAT16", false) | ("FAT12", false) => "FAT (damaged)",
        _ => name,
    };
    Kind { name, smart }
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

/// One piece of the copy: where it is, how long, and the BLAKE3 hash of what was
/// written there.
pub type Hashed = (u64, u64, [u8; 32]);

/// What a copy did.
#[derive(Debug, Default)]
pub struct Copied {
    /// Every piece of the ranges, hashed as read from the source.
    pub pieces: Vec<Hashed>,
    /// The pieces that were written: all of them, or in an update only those that differed.
    pub written: Vec<usize>,
    pub bad: u64,
}

/// Live figures for the screen: bytes done, unreadable bytes, bytes written.
pub type Tick<'a> = &'a mut dyn FnMut(u64, u64, u64);

/// One read: where it is, the bytes, their hash, and the bytes that could not be read.
struct Piece {
    at: u64,
    data: Vec<u8>,
    hash: [u8; 32],
    bad: u64,
}

/// The ranges cut into pieces of at most `piece` bytes.
pub(crate) fn pieces(ranges: &[Range], piece: u64) -> Vec<Range> {
    let mut out = Vec::new();
    for &(start, length) in ranges {
        let mut done = 0;
        while done < length {
            let size = (length - done).min(piece);
            out.push((start + done, size));
            done += size;
        }
    }
    out
}

/// Reads `list` from `source` on its own thread, `ahead` pieces ahead of `consume`,
/// hashing each as it arrives. Unreadable blocks are read as zeros and counted.
/// `consume` returns false to stop. Buffers go back to the reader through `recycle`.
fn pipeline<R: Read + Seek + Send>(
    source: &mut R,
    list: &[Range],
    piece: usize,
    ahead: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
    mut consume: impl FnMut(Piece, &dyn Fn(Vec<u8>)) -> std::io::Result<bool>,
) -> std::io::Result<bool> {
    let (full_tx, full_rx) = std::sync::mpsc::sync_channel::<Piece>(ahead);
    let (empty_tx, empty_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    for _ in 0..ahead + 1 {
        let _ = empty_tx.send(Vec::with_capacity(piece));
    }
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            for &(at, length) in list {
                if cancelled() {
                    return;
                }
                let Ok(mut data) = empty_rx.recv() else { return };
                data.resize(length as usize, 0);
                let mut bad = 0;
                if read_at(source, at, &mut data).is_err() {
                    for (i, block) in data.chunks_mut(BLOCK).enumerate() {
                        if read_at(source, at + (i * BLOCK) as u64, block).is_err() {
                            block.fill(0);
                            bad += block.len() as u64;
                        }
                    }
                }
                let hash = *blake3::hash(&data).as_bytes();
                if full_tx.send(Piece { at, data, hash, bad }).is_err() {
                    return;
                }
            }
        });
        let give_back = |data: Vec<u8>| {
            let _ = empty_tx.send(data);
        };
        let mut result = Ok(true);
        for p in full_rx.iter() {
            if cancelled() {
                result = Ok(false);
                break;
            }
            match consume(p, &give_back) {
                Ok(true) => {}
                other => {
                    result = other;
                    break;
                }
            }
        }
        drop(full_rx);
        let _ = reader.join();
        if result.as_ref().is_ok_and(|r| *r) && cancelled() {
            return Ok(false);
        }
        result
    })
}

/// Reads and hashes `ranges` through the thread pipeline, writing nothing: the read
/// half of a copy, for measuring.
#[cfg(test)]
pub fn read_ranges<R: Read + Seek + Send>(source: &mut R, ranges: &[Range], piece: usize, cancelled: &(dyn Fn() -> bool + Sync)) -> std::io::Result<u64> {
    let list = pieces(ranges, piece as u64);
    let mut done = 0;
    pipeline(source, &list, piece, 3, cancelled, |p, give_back| {
        done += p.data.len() as u64;
        give_back(p.data);
        Ok(true)
    })?;
    Ok(done)
}

/// Copies `ranges` from `source` to the same places on `target`, reading ahead on
/// another thread. Blocks that cannot be read are written as zeros and counted. None
/// if cancelled.
pub fn copy_ranges<R: Read + Seek + Send, W: Write + Seek>(
    source: &mut R,
    target: &mut W,
    ranges: &[Range],
    tick: Tick,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> std::io::Result<Option<Copied>> {
    copy_with(source, target, ranges, PIECE, tick, cancelled)
}

/// `copy_ranges` with a chosen piece size, for benchmarks.
pub fn copy_with<R: Read + Seek + Send, W: Write + Seek>(
    source: &mut R,
    target: &mut W,
    ranges: &[Range],
    piece: usize,
    tick: Tick,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> std::io::Result<Option<Copied>> {
    let list = pieces(ranges, piece as u64);
    let mut copied = Copied::default();
    let mut done = 0;
    let finished = pipeline(source, &list, piece, 3, cancelled, |p, give_back| {
        target.seek(std::io::SeekFrom::Start(p.at))?;
        target.write_all(&p.data)?;
        done += p.data.len() as u64;
        copied.bad += p.bad;
        copied.written.push(copied.pieces.len());
        copied.pieces.push((p.at, p.data.len() as u64, p.hash));
        tick(done, copied.bad, done);
        give_back(p.data);
        Ok(true)
    })?;
    if !finished {
        return Ok(None);
    }
    target.flush()?;
    Ok(Some(copied))
}

/// Brings `target` up to date with `source` over `ranges`: both are read at once, and
/// only pieces that differ are written. Nothing about the target is assumed: every
/// piece is compared. None if cancelled.
pub fn update_ranges<R: Read + Seek + Send, T: Read + Write + Seek>(
    source: &mut R,
    target: &mut T,
    ranges: &[Range],
    tick: Tick,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> std::io::Result<Option<Copied>> {
    let list = pieces(ranges, PIECE as u64);
    let mut copied = Copied::default();
    let (mut done, mut written) = (0, 0);
    let mut theirs = vec![0u8; PIECE];
    let finished = pipeline(source, &list, PIECE, 3, cancelled, |p, give_back| {
        let length = p.data.len();
        let same = read_at(target, p.at, &mut theirs[..length]).is_ok() && *blake3::hash(&theirs[..length]).as_bytes() == p.hash;
        if !same {
            target.seek(std::io::SeekFrom::Start(p.at))?;
            target.write_all(&p.data)?;
            written += length as u64;
            copied.written.push(copied.pieces.len());
        }
        done += length as u64;
        copied.bad += p.bad;
        copied.pieces.push((p.at, length as u64, p.hash));
        tick(done, copied.bad, written);
        give_back(p.data);
        Ok(true)
    })?;
    if !finished {
        return Ok(None);
    }
    target.flush()?;
    Ok(Some(copied))
}

/// Reads back `pieces` of the target and checks each against the hash of what was
/// written. Only the target is read. Where a piece differs, the source is read to
/// count the bytes. None if cancelled, otherwise the bytes that differ.
pub fn verify_pieces<S: Read + Seek, T: Read + Seek + Send>(
    source: &mut S,
    target: &mut T,
    pieces: &[Hashed],
    tick: Tick,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> std::io::Result<Option<u64>> {
    let list: Vec<Range> = pieces.iter().map(|p| (p.0, p.1)).collect();
    let (mut done, mut differ, mut index) = (0u64, 0u64, 0usize);
    let mut ours = vec![0u8; PIECE];
    let finished = pipeline(target, &list, PIECE, 2, cancelled, |p, give_back| {
        let expected = pieces[index].2;
        index += 1;
        if p.hash != expected || p.bad > 0 {
            let theirs = &p.data;
            let ours = &mut ours[..theirs.len()];
            differ += match read_at(source, p.at, ours) {
                Ok(()) => ours.iter().zip(theirs).filter(|(a, b)| a != b).count().max(1) as u64,
                // The source cannot be read there either: count the whole piece.
                Err(_) => theirs.len() as u64,
            };
        }
        done += p.data.len() as u64;
        tick(done, differ, 0);
        give_back(p.data);
        Ok(true)
    })?;
    Ok(finished.then_some(differ))
}

/// Compares `ranges` of both disks byte for byte, reading both. Areas the source
/// cannot read are skipped. None if cancelled, otherwise the bytes that differ.
#[cfg(test)]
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
    for (at, size) in pieces(ranges, PIECE as u64) {
        if cancelled() {
            return Ok(None);
        }
        let size = size as usize;
        let (ours, theirs) = (&mut a[..size], &mut b[..size]);
        read_at(target, at, theirs)?;
        if read_at(source, at, ours).is_ok() {
            if ours != theirs {
                differ += count(ours, theirs);
            }
        } else {
            for (i, (block, copy)) in ours.chunks_mut(BLOCK).zip(theirs.chunks(BLOCK)).enumerate() {
                if read_at(source, at + (i * BLOCK) as u64, block).is_ok() {
                    differ += count(block, copy);
                }
            }
        }
        done += size as u64;
        on_progress(done, differ);
    }
    Ok(Some(differ))
}

/// The ranges cut at each of `points`, so pieces never straddle them.
pub fn split(ranges: &[Range], points: &[u64]) -> Vec<Range> {
    let mut out = Vec::new();
    for &(start, length) in ranges {
        let mut from = start;
        let mut cuts: Vec<u64> = points.iter().copied().filter(|p| *p > start && *p < start + length).collect();
        cuts.sort();
        for cut in cuts {
            out.push((from, cut - from));
            from = cut;
        }
        out.push((from, start + length - from));
    }
    out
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
    fn ranges_are_cut_at_points() {
        assert_eq!(split(&[(0, 100), (200, 50)], &[10, 220, 300]), vec![(0, 10), (10, 90), (200, 20), (220, 30)]);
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
            assert!(copy_ranges(&mut Cursor::new(image.clone()), &mut copy, &ranges, &mut |_, _, _| {}, &|| false).unwrap().is_some());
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
        let copied = copy_ranges(&mut source, &mut target, &[(0, 20 * MIB)], &mut |d, b, _| last = (d, b), &|| false).unwrap().unwrap();
        assert_eq!(last, (20 * MIB, BLOCK as u64));
        assert_eq!((copied.bad, copied.pieces.len(), copied.written.len()), (BLOCK as u64, 3, 3));
        let out = target.into_inner();
        assert!(out[9 * MIB as usize..9 * MIB as usize + BLOCK].iter().all(|b| *b == 0));
        assert_eq!(out[..9 * MIB as usize], data[..9 * MIB as usize]);
        assert_eq!(out[10 * MIB as usize..], data[10 * MIB as usize..]);
    }

    #[test]
    fn an_update_writes_only_what_differs_and_verify_reads_the_target() {
        let source: Vec<u8> = (0..40 * MIB).map(|i| (i * 7 % 253) as u8).collect();
        let mut target = source.clone();
        target[(20 * MIB + 3) as usize] ^= 1; // one byte off in the third piece
        target[(39 * MIB) as usize] ^= 1; // and one in the last
        let mut written = 0;
        let mut t = Cursor::new(target);
        let done = update_ranges(&mut Cursor::new(source.clone()), &mut t, &[(0, 40 * MIB)], &mut |_, _, w| written = w, &|| false)
            .unwrap().unwrap();
        assert_eq!(done.pieces.len(), 5);
        assert_eq!(done.written, vec![2, 4]);
        assert_eq!(written, 2 * PIECE as u64);
        assert!(t.get_ref() == &source);
        // A later change on the target is found by reading the target alone.
        t.get_mut()[(9 * MIB) as usize] ^= 0xFF;
        let differ = verify_pieces(&mut Cursor::new(source.clone()), &mut t, &done.pieces, &mut |_, _, _| {}, &|| false);
        assert_eq!(differ.unwrap(), Some(1));
        t.get_mut()[(9 * MIB) as usize] ^= 0xFF;
        let differ = verify_pieces(&mut Cursor::new(source), &mut t, &done.pieces, &mut |_, _, _| {}, &|| false);
        assert_eq!(differ.unwrap(), Some(0));
    }

    #[test]
    fn cancelling_stops_partway() {
        let source = vec![1u8; (30 * MIB) as usize];
        let mut target = Cursor::new(vec![0u8; source.len()]);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let stop = || calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 3;
        let r = copy_ranges(&mut Cursor::new(source), &mut target, &[(0, 30 * MIB)], &mut |_, _, _| {}, &stop).unwrap();
        assert!(r.is_none());
    }

    /// A FAT12 or FAT16 volume: boot sector, two FATs, root directory, then clusters.
    fn small_fat(total: u64, per: u8, roots: u64, fat_sectors: u64) -> Vec<u8> {
        let mut v = vec![0u8; (total * 512) as usize];
        v[11..13].copy_from_slice(&512u16.to_le_bytes());
        v[13] = per;
        v[14..16].copy_from_slice(&1u16.to_le_bytes());
        v[16] = 2;
        v[17..19].copy_from_slice(&(roots as u16).to_le_bytes());
        v[19..21].copy_from_slice(&(total as u16).to_le_bytes());
        v[22..24].copy_from_slice(&(fat_sectors as u16).to_le_bytes());
        v[54..62].copy_from_slice(b"FAT     ");
        v[510] = 0x55;
        v[511] = 0xAA;
        v
    }

    #[test]
    fn fat12_and_fat16_map_their_clusters() {
        // A 1.44 MB floppy: 2847 clusters of 512 bytes, so FAT12.
        let mut floppy = small_fat(2880, 1, 224, 9);
        floppy[512..512 + 6].copy_from_slice(&[0xF0, 0xFF, 0xFF, 0x03, 0xF0, 0xFF]); // 2 -> 3 -> end
        floppy[512 + 150..512 + 152].copy_from_slice(&[0xFF, 0x0F]); // cluster 100
        let data = (1 + 18 + 14) * 512;
        let used = used_in_volume(&mut Cursor::new(&floppy), 0, floppy.len() as u64).unwrap();
        assert_eq!(&used[..3], &[(0, data), (data, 2 * 512), (data + 98 * 512, 512)]);
        assert_eq!(identify(&mut Cursor::new(&floppy), 0, floppy.len() as u64), Kind { name: "FAT16", smart: true });
        // 20 MB with 2 KB clusters: 9990 clusters, so FAT16.
        let mut disk = small_fat(40000, 4, 512, 40);
        disk[512 + 4..512 + 8].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]); // clusters 2 and 3
        let data = (1 + 80 + 32) * 512;
        let used = used_in_volume(&mut Cursor::new(&disk), 0, disk.len() as u64).unwrap();
        assert_eq!(&used[..2], &[(0, data), (data, 2 * 2048)]);
        // Claiming more sectors than the partition has is refused.
        assert_eq!(used_in_volume(&mut Cursor::new(&disk), 0, disk.len() as u64 / 2), None);
    }

    #[test]
    fn other_file_systems_are_named_and_copied_whole() {
        let mut ext = vec![0u8; 2 * MIB as usize];
        ext[1024 + 56..1024 + 58].copy_from_slice(&0xEF53u16.to_le_bytes());
        assert_eq!(identify(&mut Cursor::new(&ext), 0, 2 * MIB), Kind { name: "ext2/3/4", smart: false });
        let mut xfs = vec![0u8; 2 * MIB as usize];
        xfs[..4].copy_from_slice(b"XFSB");
        assert_eq!(identify(&mut Cursor::new(&xfs), 0, 2 * MIB).name, "XFS");
        let image = formatted("NTFS", 64 * MIB, MIB);
        assert_eq!(identify(&mut Cursor::new(&image), MIB, 64 * MIB), Kind { name: "NTFS", smart: true });
    }
}
