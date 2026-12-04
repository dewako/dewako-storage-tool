//! Deleted files on FAT32 and exFAT. Deleting keeps the directory entry (marked unused)
//! with its start cluster and size, but the cluster chain is usually gone, so a deleted
//! file is assumed to have been stored in one unbroken stretch.
use super::{Data, Deleted, Listing, Run, Volume, bad, condition, read_at, u16_at, u32_at, u64_at};
use std::collections::HashSet;
use std::io::{self, Read, Seek};

/// Largest directory read; real ones are far smaller.
const MAX_DIR: u64 = 16 << 20;
const MAX_DEPTH: usize = 64;

struct Fs {
    exfat: bool,
    cluster: u64,
    /// Byte offset of cluster number 2, the first data cluster.
    heap: u64,
    count: u64,
    root: u32,
    /// The allocation table: the next cluster of each cluster.
    table: Vec<u32>,
}

struct Entry {
    name: String,
    directory: bool,
    deleted: bool,
    first: u32,
    size: u64,
    valid: u64,
    contiguous: bool,
}

fn open<R: Read + Seek>(source: &mut R) -> io::Result<Fs> {
    let mut b = [0u8; 512];
    read_at(source, 0, &mut b)?;
    let (exfat, sector, per, fat_at, heap_at, count, root) = if &b[3..11] == b"EXFAT   " {
        let sector = 1u64.checked_shl(u32::from(b[108])).unwrap_or(0);
        (
            true,
            sector,
            1u64.checked_shl(u32::from(b[109])).unwrap_or(0),
            u64::from(u32_at(&b, 80)),
            u64::from(u32_at(&b, 88)),
            u64::from(u32_at(&b, 92)),
            u32_at(&b, 96),
        )
    } else if &b[0x52..0x5A] == b"FAT32   " {
        let sector = u64::from(u16_at(&b, 0x0B));
        let per = u64::from(b[0x0D]);
        let reserved = u64::from(u16_at(&b, 0x0E));
        let heap = reserved + u64::from(b[0x10]) * u64::from(u32_at(&b, 0x24));
        let count = u64::from(u32_at(&b, 0x20)).saturating_sub(heap) / per.max(1);
        (false, sector, per, reserved, heap, count, u32_at(&b, 0x2C))
    } else {
        return Err(bad("Only NTFS, FAT32 and exFAT volumes can be listed."));
    };
    let cluster = sector.saturating_mul(per);
    if !(512..=4096).contains(&sector)
        || !(512..=32 << 20).contains(&cluster)
        || !(1..=1 << 28).contains(&count)
    {
        return Err(bad("The boot sector is damaged."));
    }
    let mut raw = vec![0u8; (count as usize + 2) * 4];
    read_at(source, fat_at * sector, &mut raw)?;
    Ok(Fs {
        exfat,
        cluster,
        heap: heap_at * sector,
        count,
        root,
        table: raw.chunks_exact(4).map(|c| u32_at(c, 0)).collect(),
    })
}

impl Fs {
    fn valid(&self, cluster: u32) -> bool {
        cluster >= 2 && u64::from(cluster) < self.count + 2
    }

    fn next(&self, cluster: u32) -> Option<u32> {
        let next = *self.table.get(cluster as usize)?;
        let next = if self.exfat { next } else { next & 0x0FFF_FFFF };
        self.valid(next).then_some(next)
    }

    /// The clusters of a live file or directory, following the table.
    fn chain(&self, first: u32, limit: u64) -> Vec<u32> {
        let mut out = Vec::new();
        let mut at = Some(first).filter(|c| self.valid(*c));
        while let Some(c) = at {
            if out.len() as u64 >= limit.min(self.count) {
                break;
            }
            out.push(c);
            at = self.next(c);
        }
        out
    }

    fn read_cluster<R: Read + Seek>(&self, source: &mut R, c: u32) -> io::Result<Vec<u8>> {
        let mut buffer = vec![0u8; self.cluster as usize];
        read_at(
            source,
            self.heap + u64::from(c - 2) * self.cluster,
            &mut buffer,
        )?;
        Ok(buffer)
    }

    /// Reads a directory. Damaged or reused parts are left out rather than failing the scan.
    fn directory<R: Read + Seek>(&self, source: &mut R, e: &Entry) -> Vec<u8> {
        let limit = MAX_DIR / self.cluster.max(1);
        let sized = e.size.div_ceil(self.cluster).min(limit);
        let mut out = Vec::new();
        if e.contiguous {
            for c in (e.first..).take(sized as usize) {
                match self
                    .valid(c)
                    .then(|| self.read_cluster(source, c))
                    .and_then(Result::ok)
                {
                    Some(bytes) => out.extend(bytes),
                    None => break,
                }
            }
        } else if !e.deleted {
            for c in self.chain(e.first, limit) {
                match self.read_cluster(source, c) {
                    Ok(bytes) => out.extend(bytes),
                    Err(_) => break,
                }
            }
        } else {
            // A deleted FAT32 folder has lost its chain: read on until the end marker.
            for c in (e.first..).take(limit as usize) {
                if !self.valid(c) || self.table[c as usize] != 0 {
                    break;
                }
                let Ok(bytes) = self.read_cluster(source, c) else {
                    break;
                };
                // A folder starts with its "." entry; anything else has been reused.
                if c == e.first && !bytes.starts_with(b".          ") {
                    break;
                }
                let ended = bytes.chunks_exact(32).any(|entry| entry[0] == 0);
                out.extend(bytes);
                if ended {
                    break;
                }
            }
        }
        out
    }
}

/// FAT32: 8.3 entries, each preceded by the pieces of its long name, last piece first.
fn fat32_entries(raw: &[u8]) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut long: Vec<u16> = Vec::new();
    for e in raw.chunks_exact(32) {
        if e[0] == 0 {
            break;
        }
        let attributes = e[11];
        if attributes == 0x0F {
            let piece = [1..11, 14..26, 28..32]
                .into_iter()
                .flat_map(|r| e[r].chunks_exact(2).map(|c| u16_at(c, 0)));
            long = piece.chain(long).collect();
            continue;
        }
        let name = std::mem::take(&mut long);
        if attributes & 0x08 != 0 || e[0] == b'.' {
            continue;
        }
        let deleted = e[0] == 0xE5;
        let end = name.iter().position(|&u| u == 0).unwrap_or(name.len());
        let mut name = String::from_utf16_lossy(&name[..end]);
        if name.is_empty() {
            // Deleting overwrites the first letter of a short name.
            let text = |part: &[u8]| String::from_utf8_lossy(part).trim_end().to_string();
            let mut stem = e[..8].to_vec();
            if deleted {
                stem[0] = b'_';
            }
            name = text(&stem);
            let extension = text(&e[8..11]);
            if !extension.is_empty() {
                name = format!("{name}.{extension}");
            }
        }
        let size = u64::from(u32_at(e, 28));
        out.push(Entry {
            name,
            directory: attributes & 0x10 != 0,
            deleted,
            first: u32::from(u16_at(e, 20)) << 16 | u32::from(u16_at(e, 26)),
            size,
            valid: size,
            contiguous: false,
        });
    }
    out
}

/// exFAT: a file entry, then a stream entry, then name entries. Deleting clears bit 7.
fn exfat_entries(raw: &[u8]) -> Vec<Entry> {
    let mut out = Vec::new();
    let entries: Vec<&[u8]> = raw.chunks_exact(32).collect();
    for (i, e) in entries.iter().enumerate() {
        if e[0] & 0x7F != 0x05 {
            continue;
        }
        let Some(set) = entries.get(i + 1..i + 1 + usize::from(e[1])) else {
            continue;
        };
        let Some(stream) = set.first().filter(|s| s[0] & 0x7F == 0x40) else {
            continue;
        };
        let wide: Vec<u16> = set[1..]
            .iter()
            .filter(|n| n[0] & 0x7F == 0x41)
            .flat_map(|n| n[2..32].chunks_exact(2).map(|c| u16_at(c, 0)))
            .take(usize::from(stream[3]))
            .collect();
        out.push(Entry {
            name: String::from_utf16_lossy(&wide),
            directory: u16_at(e, 4) & 0x10 != 0,
            deleted: e[0] & 0x80 == 0,
            first: u32_at(stream, 20),
            size: u64_at(stream, 24),
            valid: u64_at(stream, 8),
            contiguous: stream[1] & 2 != 0,
        });
    }
    out
}

/// exFAT records used clusters in a bitmap file named by an entry in the root.
fn bitmap<R: Read + Seek>(source: &mut R, fs: &Fs, root: &[u8]) -> Vec<u8> {
    if !fs.exfat {
        let mut bits = vec![0u8; (fs.count as usize).div_ceil(8)];
        for (i, next) in fs.table.iter().skip(2).enumerate() {
            if next & 0x0FFF_FFFF != 0 {
                bits[i / 8] |= 1 << (i % 8);
            }
        }
        return bits;
    }
    let Some(e) = root.chunks_exact(32).find(|e| e[0] == 0x81) else {
        return Vec::new();
    };
    let length = u64_at(e, 24).min(fs.count.div_ceil(8));
    let mut bits = Vec::new();
    for c in fs.chain(u32_at(e, 20), length.div_ceil(fs.cluster)) {
        match fs.read_cluster(source, c) {
            Ok(bytes) => bits.extend(bytes),
            Err(_) => break,
        }
    }
    bits.truncate(length as usize);
    bits
}

struct Walk {
    fs: Fs,
    bits: Vec<u8>,
    seen: HashSet<u32>,
    files: Vec<Deleted>,
    data: Vec<Data>,
}

impl Walk {
    fn visit<R: Read + Seek>(
        &mut self,
        source: &mut R,
        raw: &[u8],
        path: &mut Vec<String>,
        inside_deleted: bool,
    ) {
        let entries = if self.fs.exfat {
            exfat_entries(raw)
        } else {
            fat32_entries(raw)
        };
        for e in entries {
            let deleted = e.deleted || inside_deleted;
            if e.directory {
                if self.fs.valid(e.first) && path.len() < MAX_DEPTH && self.seen.insert(e.first) {
                    let inner = Entry { deleted, ..e };
                    let bytes = self.fs.directory(source, &inner);
                    path.push(inner.name);
                    self.visit(source, &bytes, path, deleted);
                    path.pop();
                }
            } else if deleted {
                let clusters = e.size.div_ceil(self.fs.cluster);
                // Nothing to copy from if the start is gone.
                if e.size > 0 && (!self.fs.valid(e.first) || clusters > self.fs.count) {
                    continue;
                }
                let data = Data {
                    size: e.size,
                    initialized: e.valid.min(e.size),
                    resident: None,
                    pieces: vec![(
                        0,
                        vec![Run {
                            clusters,
                            lcn: (e.size > 0).then(|| u64::from(e.first - 2)),
                        }],
                    )],
                    unreadable: false,
                };
                self.files.push(Deleted {
                    id: self.files.len() as u32,
                    folder: path.join("\\"),
                    name: e.name,
                    size: e.size,
                    condition: condition(&data, &self.bits),
                });
                self.data.push(data);
            }
        }
    }
}

pub(super) fn list<R: Read + Seek>(source: &mut R) -> io::Result<Listing> {
    let fs = open(source)?;
    let root = Entry {
        name: String::new(),
        directory: true,
        deleted: false,
        first: fs.root,
        size: 0,
        valid: 0,
        contiguous: false,
    };
    let bytes = fs.directory(source, &root);
    if bytes.is_empty() {
        return Err(bad("The top folder could not be read."));
    }
    let bits = bitmap(source, &fs, &bytes);
    let volume = Volume {
        cluster: fs.cluster,
        base: fs.heap,
        record: 0,
        mft: 0,
    };
    let mut walk = Walk {
        seen: HashSet::from([fs.root]),
        fs,
        bits,
        files: Vec::new(),
        data: Vec::new(),
    };
    walk.visit(source, &bytes, &mut Vec::new(), false);
    Ok(Listing {
        volume,
        files: walk.files,
        data: walk.data,
    })
}

#[cfg(test)]
mod tests {
    use super::super::{copy_data, list};
    use std::io::Cursor;

    const CLUSTER: usize = 512;

    fn put(b: &mut [u8], at: usize, bytes: &[u8]) {
        b[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn short(name: &[u8; 11], attributes: u8, first: u16, size: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        put(&mut e, 0, name);
        e[11] = attributes;
        put(&mut e, 26, &first.to_le_bytes());
        put(&mut e, 28, &size.to_le_bytes());
        e
    }

    fn long(text: &str) -> [u8; 32] {
        let mut units: Vec<u16> = text.encode_utf16().collect();
        units.push(0);
        units.resize(13, 0xFFFF);
        let mut e = [0u8; 32];
        e[0] = 0xE5;
        e[11] = 0x0F;
        let slots = (1..11).chain(14..26).chain(28..32).step_by(2);
        for (at, unit) in slots.zip(units) {
            put(&mut e, at, &unit.to_le_bytes());
        }
        e
    }

    fn content(image: &mut [u8], at: usize, length: usize) -> Vec<u8> {
        let bytes: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
        put(image, at, &bytes);
        bytes
    }

    fn listed(image: Vec<u8>) -> Vec<(String, String, u64, &'static str, Vec<u8>)> {
        let mut source = Cursor::new(image);
        let listing = list(&mut source).unwrap();
        listing
            .files
            .iter()
            .zip(&listing.data)
            .map(|(f, d)| {
                let mut bytes = Vec::new();
                copy_data(&mut source, listing.volume, d, &mut bytes).unwrap();
                (f.folder.clone(), f.name.clone(), f.size, f.condition, bytes)
            })
            .collect()
    }

    #[test]
    fn fat32_deleted_files_come_back_with_folder_and_name() {
        // Sector 0 boot, sector 1 FAT, data from sector 2 (cluster 2 = root).
        let mut image = vec![0u8; 64 * CLUSTER];
        put(&mut image, 0x0B, &512u16.to_le_bytes());
        image[0x0D] = 1;
        put(&mut image, 0x0E, &1u16.to_le_bytes());
        image[0x10] = 1;
        put(&mut image, 0x20, &64u32.to_le_bytes());
        put(&mut image, 0x24, &1u32.to_le_bytes());
        put(&mut image, 0x2C, &2u32.to_le_bytes());
        put(&mut image, 0x52, b"FAT32   ");
        for cluster in [2usize, 3, 9] {
            put(
                &mut image,
                CLUSTER + cluster * 4,
                &0x0FFF_FFFFu32.to_le_bytes(),
            );
        }
        let cluster = |n: usize| (2 + n - 2) * CLUSTER;
        put(&mut image, cluster(2), &short(b"PHOTOS     ", 0x10, 3, 0));
        put(&mut image, cluster(3), &long("holiday.jpg"));
        put(
            &mut image,
            cluster(3) + 32,
            &short(b"\xE5OLIDA~1JPG", 0x20, 5, 700),
        );
        put(
            &mut image,
            cluster(3) + 64,
            &short(b"\xE5OTE    TXT", 0x20, 9, 10),
        );
        put(
            &mut image,
            cluster(3) + 96,
            &short(b"KEPT    TXT", 0x20, 9, 10),
        );
        let photo = content(&mut image, cluster(5), 700);

        let found = listed(image);
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0],
            ("PHOTOS".into(), "holiday.jpg".into(), 700, "good", photo)
        );
        assert_eq!(
            (found[1].1.as_str(), found[1].3),
            ("_OTE.TXT", "overwritten")
        );
    }

    #[test]
    fn exfat_deleted_files_come_back() {
        // Sector 1 FAT, heap from sector 2: cluster 2 bitmap, cluster 3 root.
        let mut image = vec![0u8; 64 * CLUSTER];
        put(&mut image, 3, b"EXFAT   ");
        put(&mut image, 80, &1u32.to_le_bytes());
        put(&mut image, 88, &2u32.to_le_bytes());
        put(&mut image, 92, &32u32.to_le_bytes());
        put(&mut image, 96, &3u32.to_le_bytes());
        image[108] = 9;
        let root = 3 * CLUSTER;
        image[root] = 0x81;
        put(&mut image, root + 20, &2u32.to_le_bytes());
        put(&mut image, root + 24, &4u64.to_le_bytes());
        // A deleted file set: file, stream, name.
        image[root + 32] = 0x05;
        image[root + 33] = 2;
        image[root + 64] = 0x40;
        image[root + 65] = 0x03; // stored without a chain
        image[root + 67] = 9;
        put(&mut image, root + 72, &600u64.to_le_bytes());
        put(&mut image, root + 84, &6u32.to_le_bytes());
        put(&mut image, root + 88, &600u64.to_le_bytes());
        image[root + 96] = 0x41;
        for (i, unit) in "video.mp4".encode_utf16().enumerate() {
            put(&mut image, root + 98 + i * 2, &unit.to_le_bytes());
        }
        let video = content(&mut image, 6 * CLUSTER, 600);

        assert_eq!(
            listed(image),
            [(String::new(), "video.mp4".into(), 600, "good", video)]
        );
    }
}
