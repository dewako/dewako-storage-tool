//! Deleted files on FAT32 and exFAT. Deleting keeps the directory entry (marked unused)
//! with its start cluster and size, but the cluster chain is usually gone, so a deleted
//! file is assumed to have been stored in one unbroken stretch.
use super::{Data, Deleted, Listing, Run, Volume, bad, condition, read_at, u16_at, u32_at, u64_at};
use std::collections::HashSet;
use std::io::{self, Read, Seek};

/// Largest directory read; real ones are far smaller.
const MAX_DIR: u64 = 16 << 20;
const MAX_DEPTH: usize = 64;
/// The FAT value that ends an exFAT chain.
const EXFAT_END: u32 = 0xFFFF_FFFF;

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

/// Folders that may have been read only in part.
#[derive(Default)]
struct Gaps {
    /// Cut short by a read error.
    unreadable: u32,
    /// Deleted FAT32 folders of more than one cluster: where the rest was is not recorded.
    guessed: u32,
    /// Deleted folders whose first cluster now holds something else.
    reused: u32,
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
    fn volume(&self) -> Volume {
        Volume {
            cluster: self.cluster,
            clusters: self.count,
            base: self.heap,
            record: 0,
            mft: 0,
        }
    }

    /// Whether a cluster belongs to something that exists now. FAT32 says so in the
    /// table, exFAT in its bitmap (a live exFAT file need not have a table entry).
    fn taken(&self, cluster: u32, bits: &[u8]) -> bool {
        if !self.exfat {
            return self.table[cluster as usize] != 0;
        }
        let at = (cluster - 2) as usize;
        bits.get(at / 8).is_some_and(|byte| byte >> (at % 8) & 1 != 0)
    }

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

    /// The chain a deleted exFAT entry left in the FAT, only if it is complete: exactly
    /// `clusters` long, without repeats, and closed by the end marker.
    fn intact_chain(&self, first: u32, clusters: u64) -> Option<Vec<u32>> {
        if clusters == 0 || clusters > self.count || !self.valid(first) {
            return None;
        }
        let chain = self.chain(first, clusters);
        let last = *chain.last()?;
        let unique = chain.iter().collect::<HashSet<_>>().len() == chain.len();
        (chain.len() as u64 == clusters && unique && self.table.get(last as usize) == Some(&EXFAT_END))
            .then_some(chain)
    }

    /// Reads a directory. Damaged or reused parts are left out rather than failing the
    /// scan, and counted in `gaps`.
    fn directory<R: Read + Seek>(&self, source: &mut R, e: &Entry, gaps: &mut Gaps) -> Vec<u8> {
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
                    None => {
                        gaps.unreadable += u32::from(self.valid(c));
                        break;
                    }
                }
            }
        } else if !e.deleted {
            for c in self.chain(e.first, limit) {
                match self.read_cluster(source, c) {
                    Ok(bytes) => out.extend(bytes),
                    Err(_) => {
                        gaps.unreadable += 1;
                        break;
                    }
                }
            }
        } else if self.exfat {
            // A deleted exFAT folder that used the FAT: its chain usually survives.
            // Without it only the first cluster's place is certain, and that only if it
            // still begins like a directory.
            let chain = self.intact_chain(e.first, sized);
            let first_only = chain.is_none();
            for c in chain.unwrap_or_else(|| vec![e.first]) {
                if !self.valid(c) {
                    break;
                }
                let Ok(bytes) = self.read_cluster(source, c) else {
                    gaps.unreadable += 1;
                    break;
                };
                if first_only && !matches!(bytes[0], 0x85 | 0x05) {
                    // An empty folder starts with zero; anything else took its place.
                    gaps.reused += u32::from(bytes[0] != 0);
                    break;
                }
                out.extend(bytes);
            }
        } else {
            // A deleted FAT32 folder has lost its chain: read on until the end marker.
            for c in (e.first..).take(limit as usize) {
                if !self.valid(c) || self.table[c as usize] != 0 {
                    gaps.reused += u32::from(c == e.first);
                    break;
                }
                let Ok(bytes) = self.read_cluster(source, c) else {
                    gaps.unreadable += 1;
                    break;
                };
                // A folder starts with its "." entry; anything else has been reused.
                if c == e.first && !bytes.starts_with(b".          ") {
                    gaps.reused += 1;
                    break;
                }
                let ended = bytes.chunks_exact(32).any(|entry| entry[0] == 0);
                gaps.guessed += u32::from(c == e.first && !ended);
                out.extend(bytes);
                if ended {
                    break;
                }
            }
        }
        out
    }
}

/// The checksum that ties long-name entries to their 8.3 entry.
fn short_checksum(name: &[u8]) -> u8 {
    name.iter().fold(0u8, |sum, &c| sum.rotate_right(1).wrapping_add(c))
}

/// Whether the long name belongs to this 8.3 entry. Deleting overwrites the first byte,
/// but the checksum still fixes what it was: it must be the byte Windows would have made
/// from the long name.
fn belongs(long: &[u16], checksum: u8, short: &[u8]) -> bool {
    let mut name = [0u8; 11];
    name.copy_from_slice(&short[..11]);
    if name[0] != 0xE5 {
        return short_checksum(&name) == checksum;
    }
    let Some(first) = char::decode_utf16(long.iter().copied())
        .map(|c| c.unwrap_or('_'))
        .find(|c| !matches!(c, ' ' | '.'))
    else {
        return false;
    };
    (0..=u8::MAX)
        .find(|&b| {
            name[0] = b;
            short_checksum(&name) == checksum
        })
        .is_some_and(|b| {
            if first.is_ascii() {
                let made = if "+,;=[]".contains(first) { '_' } else { first.to_ascii_uppercase() };
                char::from(b) == made
            } else {
                // Stored in the code page of the machine that made it, or as "_".
                b == b'_' || b >= 0x80 || b == 0x05
            }
        })
}

/// FAT32: 8.3 entries, each preceded by the pieces of its long name, last piece first.
fn fat32_entries(raw: &[u8]) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut long: Vec<u16> = Vec::new();
    let mut checksum = 0u8;
    for e in raw.chunks_exact(32) {
        if e[0] == 0 {
            break;
        }
        let attributes = e[11];
        if attributes == 0x0F {
            let piece = [1..11, 14..26, 28..32]
                .into_iter()
                .flat_map(|r| e[r].chunks_exact(2).map(|c| u16_at(c, 0)));
            // Pieces of different names never join.
            if e[13] != checksum {
                long.clear();
                checksum = e[13];
            }
            long = piece.chain(long).collect();
            continue;
        }
        let name = std::mem::take(&mut long);
        if attributes & 0x08 != 0 || e[0] == b'.' {
            continue;
        }
        let deleted = e[0] == 0xE5;
        let end = name.iter().position(|&u| u == 0).unwrap_or(name.len());
        let end = if belongs(&name[..end], checksum, e) { end } else { 0 };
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
    /// Deleted folders met in live ones, with the path to them. They are searched only
    /// once every live folder has been, so a live folder that reuses a deleted folder's
    /// cluster is never mistaken for it, whatever order the entries are in.
    later: Vec<(Vec<String>, Entry)>,
    /// The clusters of the live folders, once all of them are known.
    live: HashSet<u32>,
    files: Vec<Deleted>,
    data: Vec<Data>,
    gaps: Gaps,
}

impl Walk {
    /// Searches a folder, once per cluster.
    fn enter<R: Read + Seek>(
        &mut self,
        source: &mut R,
        e: Entry,
        path: &mut Vec<String>,
        deleted: bool,
    ) {
        if self.fs.valid(e.first) && path.len() < MAX_DEPTH && self.seen.insert(e.first) {
            let inner = Entry { deleted, ..e };
            let bytes = self.fs.directory(source, &inner, &mut self.gaps);
            path.push(inner.name);
            self.visit(source, &bytes, path, deleted);
            path.pop();
        }
    }

    /// A deleted folder whose place now belongs to something else is gone. The live
    /// folders are known by then, so this holds even where the allocation map could not
    /// be read.
    fn enter_deleted<R: Read + Seek>(&mut self, source: &mut R, e: Entry, path: &mut Vec<String>) {
        if self.fs.valid(e.first)
            && (self.live.contains(&e.first) || self.fs.taken(e.first, &self.bits))
        {
            self.gaps.reused += 1;
            return;
        }
        self.enter(source, e, path, true);
    }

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
                if !deleted {
                    self.enter(source, e, path, false);
                } else if inside_deleted {
                    self.enter_deleted(source, e, path);
                } else {
                    self.later.push((path.clone(), e));
                }
            } else if deleted {
                let clusters = e.size.div_ceil(self.fs.cluster);
                // Nothing to copy from if the start is gone.
                if e.size > 0 && (!self.fs.valid(e.first) || clusters > self.fs.count) {
                    continue;
                }
                // Where the pieces were. exFAT may still have the chain; a file marked
                // as unbroken, or of one cluster, has only one possible place. Anything
                // else is taken as one run, which a fragmented file would not be.
                let chain = (self.fs.exfat && !e.contiguous)
                    .then(|| self.fs.intact_chain(e.first, clusters))
                    .flatten();
                let assumed = chain.is_none() && !e.contiguous && clusters > 1;
                let runs = match chain {
                    Some(chain) => chain
                        .into_iter()
                        .map(|c| Run { clusters: 1, lcn: Some(u64::from(c - 2)) })
                        .collect(),
                    None => vec![Run {
                        clusters,
                        lcn: (e.size > 0).then(|| u64::from(e.first - 2)),
                    }],
                };
                let data = Data {
                    size: e.size,
                    initialized: e.valid.min(e.size),
                    resident: None,
                    pieces: vec![(0, runs)],
                    unreadable: false,
                };
                let state = condition(&data, self.fs.volume(), &self.bits);
                self.files.push(Deleted {
                    id: self.files.len() as u32,
                    folder: path.join("\\"),
                    name: e.name,
                    size: e.size,
                    condition: if assumed && state == "good" { "unverified" } else { state },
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
    let mut gaps = Gaps::default();
    let bytes = fs.directory(source, &root, &mut gaps);
    if bytes.is_empty() {
        return Err(bad("The top folder could not be read."));
    }
    let bits = bitmap(source, &fs, &bytes);
    let volume = fs.volume();
    let mut walk = Walk {
        seen: HashSet::from([fs.root]),
        fs,
        bits,
        files: Vec::new(),
        data: Vec::new(),
        gaps,
        later: Vec::new(),
        live: HashSet::new(),
    };
    walk.visit(source, &bytes, &mut Vec::new(), false);
    walk.live = walk.seen.clone();
    for (mut path, e) in std::mem::take(&mut walk.later) {
        walk.enter_deleted(source, e, &mut path);
    }
    let mut warnings = Vec::new();
    if (walk.bits.len() as u64) < walk.fs.count.div_ceil(8) {
        warnings.push("The allocation bitmap could not be read, so reuse of the files' space is not known.".into());
    }
    if walk.gaps.unreadable > 0 {
        warnings.push(format!("{} folders could not be read completely, so deleted files may be missing from the list.", walk.gaps.unreadable));
    }
    if walk.gaps.reused > 0 {
        warnings.push(format!(
            "{} deleted folders have had their place used for something else, so files deleted from them are not listed there. A folder that was only moved or renamed is searched under its new place.",
            walk.gaps.reused
        ));
    }
    if walk.gaps.guessed > 0 {
        warnings.push(format!(
            "{} deleted folders were larger than one cluster. FAT32 no longer records where the rest of such a folder was, so some of its files may be missing.",
            walk.gaps.guessed
        ));
    }
    Ok(Listing {
        volume,
        files: walk.files,
        data: walk.data,
        warnings,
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

    /// `short` is the 8.3 name before deletion: its checksum is in the long entry.
    fn long(text: &str, short: &[u8; 11]) -> [u8; 32] {
        let mut units: Vec<u16> = text.encode_utf16().collect();
        units.push(0);
        units.resize(13, 0xFFFF);
        let mut e = [0u8; 32];
        e[0] = 0xE5;
        e[11] = 0x0F;
        e[13] = super::short_checksum(short);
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
        put(&mut image, cluster(3), &long("holiday.jpg", b"HOLIDA~1JPG"));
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
            ("PHOTOS".into(), "holiday.jpg".into(), 700, "unverified", photo)
        );
        assert_eq!(
            (found[1].1.as_str(), found[1].3),
            ("_OTE.TXT", "overwritten")
        );
    }

    /// An empty FAT32 volume of 512-byte clusters whose root is cluster 2.
    fn fat32() -> Vec<u8> {
        let mut image = vec![0u8; 64 * CLUSTER];
        put(&mut image, 0x0B, &512u16.to_le_bytes());
        image[0x0D] = 1;
        put(&mut image, 0x0E, &1u16.to_le_bytes());
        image[0x10] = 1;
        put(&mut image, 0x20, &64u32.to_le_bytes());
        put(&mut image, 0x24, &1u32.to_le_bytes());
        put(&mut image, 0x2C, &2u32.to_le_bytes());
        put(&mut image, 0x52, b"FAT32   ");
        put(&mut image, CLUSTER + 8, &0x0FFF_FFFFu32.to_le_bytes());
        image
    }

    #[test]
    fn a_deleted_fat32_file_of_several_clusters_is_never_called_good() {
        // Stored in clusters 5 and 8; the one in between was another deleted file.
        let mut image = fat32();
        put(&mut image, 2 * CLUSTER, &short(b"\xE5PLIT   BIN", 0x20, 5, 1024));
        put(&mut image, 2 * CLUSTER + 32, &short(b"\xE5NE     BIN", 0x20, 6, 512));
        let found = listed(image);
        assert_eq!((found[0].3, found[1].3), ("unverified", "good"));
    }

    #[test]
    fn a_deleted_fat32_folder_of_more_than_one_cluster_is_reported() {
        let mut image = fat32();
        put(&mut image, 2 * CLUSTER, &short(b"\xE5HOTOS     ", 0x10, 3, 0));
        put(&mut image, 3 * CLUSTER, b".          \x10");
        for i in 1..16 {
            put(&mut image, 3 * CLUSTER + i * 32, &short(b"\xE5ILE    BIN", 0x20, 20, 10));
        }
        let listing = list(&mut Cursor::new(image)).unwrap();
        assert!(listing.warnings.iter().any(|w| w.starts_with("1 deleted folders were larger")));
    }

    #[test]
    fn a_deleted_folder_whose_place_was_reused_is_reported() {
        // Once taken by a live file (FAT entry set), once overwritten and freed again.
        for taken in [true, false] {
            let mut image = fat32();
            put(&mut image, 2 * CLUSTER, &short(b"\xE5HOTOS     ", 0x10, 3, 0));
            put(&mut image, 3 * CLUSTER, b"other data");
            if taken {
                put(&mut image, CLUSTER + 3 * 4, &0x0FFF_FFFFu32.to_le_bytes());
            }
            let listing = list(&mut Cursor::new(image)).unwrap();
            assert!(listing.files.is_empty());
            assert!(listing.warnings.iter().any(|w| w.starts_with("1 deleted folders have had")));
        }
    }

    #[test]
    fn a_live_folder_that_took_a_deleted_folders_place_is_still_searched() {
        // The deleted and the live entry name the same cluster, in either order.
        for deleted_first in [true, false] {
            let mut image = fat32();
            let (old, new) = if deleted_first { (0, 32) } else { (32, 0) };
            put(&mut image, 2 * CLUSTER + old, &short(b"\xE5HOTOS     ", 0x10, 3, 0));
            put(&mut image, 2 * CLUSTER + new, &short(b"NEW        ", 0x10, 3, 0));
            put(&mut image, CLUSTER + 3 * 4, &0x0FFF_FFFFu32.to_le_bytes());
            put(&mut image, 3 * CLUSTER, &short(b"\xE5NE     BIN", 0x20, 9, 10));
            let listing = list(&mut Cursor::new(image)).unwrap();
            let found: Vec<_> = listing
                .files
                .iter()
                .map(|f| (f.folder.as_str(), f.name.as_str()))
                .collect();
            assert_eq!(found, [("NEW", "_NE.BIN")], "deleted first: {deleted_first}");
            assert!(listing.warnings.iter().any(|w| w.starts_with("1 deleted folders have had")));
        }
    }

    #[test]
    fn a_live_looking_entry_in_a_deleted_folder_is_not_read_from_reused_space() {
        // "Parent" was deleted; the entry for "Child" inside it was never marked. The
        // child's cluster now belongs to a live file, whose bytes look like a folder.
        let mut image = exfat();
        image[2 * CLUSTER] = 0b0001_0000; // the bitmap: cluster 6 is taken
        set(&mut image, 3 * CLUSTER + 32, "Parent", true, true, 5, 512);
        set(&mut image, 5 * CLUSTER, "Child", true, true, 6, 512);
        image[5 * CLUSTER] = 0x85;
        set(&mut image, 6 * CLUSTER, "ghost.jpg", false, true, 8, 10);
        let listing = list(&mut Cursor::new(image)).unwrap();
        let names: Vec<_> = listing.files.iter().map(|f| f.name.as_str()).collect();
        assert!(names.is_empty(), "listed from another file's data: {names:?}");
        assert!(listing.warnings.iter().any(|w| w.starts_with("1 deleted folders have had")));
    }

    #[test]
    fn without_the_exfat_bitmap_a_live_folder_is_still_not_hidden_by_a_deleted_one() {
        let mut image = exfat();
        image[3 * CLUSTER] = 0x01; // no bitmap entry: nothing says which clusters are taken
        // The deleted entry comes first and names the cluster the live folder uses now.
        set(&mut image, 3 * CLUSTER + 32, "Old", true, true, 6, 512);
        set(&mut image, 3 * CLUSTER + 128, "New", true, true, 6, 512);
        image[3 * CLUSTER + 128] = 0x85;
        set(&mut image, 6 * CLUSTER, "a.jpg", false, true, 8, 10);
        let listing = list(&mut Cursor::new(image)).unwrap();
        let found: Vec<_> = listing
            .files
            .iter()
            .map(|f| (f.folder.as_str(), f.name.as_str(), f.condition))
            .collect();
        assert_eq!(found, [("New", "a.jpg", "unknown")]);
        assert!(listing.warnings.iter().any(|w| w.contains("bitmap")));
        assert!(listing.warnings.iter().any(|w| w.starts_with("1 deleted folders have had")));
    }

    #[test]
    fn a_long_name_of_another_file_is_not_used() {
        let mut image = fat32();
        put(&mut image, 2 * CLUSTER, &long("old.jpg", b"OLD     JPG"));
        put(&mut image, 2 * CLUSTER + 32, &short(b"\xE5THER   DOC", 0x20, 5, 10));
        // A live entry checks the checksum itself.
        put(&mut image, 2 * CLUSTER + 64, &long("mine.txt", b"MINE    TXT"));
        put(&mut image, 2 * CLUSTER + 96, &short(b"\xE5INE    TXT", 0x20, 6, 10));
        let names: Vec<_> = listed(image).into_iter().map(|f| f.1).collect();
        assert_eq!(names, ["_THER.DOC", "mine.txt"]);
        assert!(super::belongs(&"mine.txt".encode_utf16().collect::<Vec<_>>(), super::short_checksum(b"MINE    TXT"), b"MINE    TXT"));
        assert!(!super::belongs(&"mine.txt".encode_utf16().collect::<Vec<_>>(), 0, b"MINE    TXT"));
    }

    /// An empty exFAT volume: cluster 2 holds the bitmap, cluster 3 the root.
    fn exfat() -> Vec<u8> {
        let mut image = vec![0u8; 64 * CLUSTER];
        put(&mut image, 3, b"EXFAT   ");
        put(&mut image, 80, &1u32.to_le_bytes());
        put(&mut image, 88, &2u32.to_le_bytes());
        put(&mut image, 92, &32u32.to_le_bytes());
        put(&mut image, 96, &3u32.to_le_bytes());
        image[108] = 9;
        put(&mut image, CLUSTER + 12, &super::EXFAT_END.to_le_bytes());
        image[3 * CLUSTER] = 0x81;
        put(&mut image, 3 * CLUSTER + 20, &2u32.to_le_bytes());
        put(&mut image, 3 * CLUSTER + 24, &4u64.to_le_bytes());
        image
    }

    /// Writes a deleted entry set at `at`.
    fn set(image: &mut [u8], at: usize, name: &str, folder: bool, contiguous: bool, first: u32, size: u64) {
        image[at] = 0x05;
        image[at + 1] = 2;
        image[at + 4] = if folder { 0x10 } else { 0 };
        image[at + 32] = 0x40;
        image[at + 33] = if contiguous { 3 } else { 1 };
        image[at + 35] = name.len() as u8;
        put(image, at + 40, &size.to_le_bytes());
        put(image, at + 52, &first.to_le_bytes());
        put(image, at + 56, &size.to_le_bytes());
        image[at + 64] = 0x41;
        for (i, unit) in name.encode_utf16().enumerate() {
            put(image, at + 66 + i * 2, &unit.to_le_bytes());
        }
    }

    #[test]
    fn a_fragmented_exfat_file_follows_the_chain_left_in_the_fat() {
        let mut image = exfat();
        set(&mut image, 3 * CLUSTER + 32, "split.bin", false, false, 6, 1024);
        put(&mut image, CLUSTER + 6 * 4, &9u32.to_le_bytes());
        put(&mut image, CLUSTER + 9 * 4, &super::EXFAT_END.to_le_bytes());
        image[6 * CLUSTER..7 * CLUSTER].fill(b'A');
        image[7 * CLUSTER..8 * CLUSTER].fill(b'x');
        image[9 * CLUSTER..10 * CLUSTER].fill(b'B');
        let found = listed(image.clone());
        assert_eq!(found[0].3, "good");
        assert_eq!(found[0].4, [[b'A'; CLUSTER], [b'B'; CLUSTER]].concat());
        // Without a complete chain the place of the second cluster is only assumed.
        put(&mut image, CLUSTER + 9 * 4, &0u32.to_le_bytes());
        assert_eq!(listed(image)[0].3, "unverified");
    }

    #[test]
    fn a_deleted_exfat_folder_is_read_with_or_without_a_chain() {
        for (contiguous, chained) in [(true, false), (false, true), (false, false)] {
            let mut image = exfat();
            set(&mut image, 3 * CLUSTER + 32, "Photos", true, contiguous, 6, 512);
            if chained {
                put(&mut image, CLUSTER + 6 * 4, &super::EXFAT_END.to_le_bytes());
            }
            set(&mut image, 6 * CLUSTER, "a.jpg", false, true, 8, 10);
            let found = listed(image);
            assert_eq!(found.len(), 1, "contiguous {contiguous}, chained {chained}");
            assert_eq!((found[0].0.as_str(), found[0].1.as_str()), ("Photos", "a.jpg"));
        }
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
