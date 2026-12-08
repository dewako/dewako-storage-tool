//! Resizing an exFAT file system in place, while its volume is locked.
//!
//! Windows cannot shrink or grow exFAT, so this does it from the on-disk structures:
//! the boot region, the FAT, the allocation bitmap, the up-case table and every
//! directory. The steps are:
//!
//! 1. Read the whole file system into a model: every cluster chain and who points to it.
//!    Anything not understood (a dirty volume, bad clusters, lost clusters, TexFAT,
//!    vendor allocations) stops it before anything is written.
//! 2. Plan the new layout. A shrink moves the clusters past the new end into free
//!    clusters before it. A grow that needs a bigger FAT frees the first clusters of the
//!    heap and moves the heap's start, which renumbers every cluster.
//! 3. Copy the data of every moved cluster into clusters that are free now, and read
//!    every copy back. Until step 5 the old file system is untouched and valid.
//! 4. Save the current contents of every metadata range about to be written to an undo
//!    file, flushed to disk, on another volume.
//! 5. Write the metadata: first the boot sectors are made unmountable, so Windows cannot
//!    mount a half-written volume after a power cut; then the FAT, the directories and
//!    the bitmap; and last the new boot regions. Then the undo file is removed.
//!
//! An undo file left behind means step 5 was interrupted: `rollback` writes the saved
//! ranges back, which restores the file system exactly as it was before step 5.
use crate::storage::device::Device;
use crate::storage::fs::exfat_reseal;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const EOC: u32 = 0xFFFF_FFFF;
const BAD: u32 = 0xFFFF_FFF7;
const MAX_CLUSTERS: u64 = 0xFFFF_FFF5;

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}
fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// A volume inside a device, at `base`.
pub struct Vol<'a> {
    pub dev: &'a dyn Device,
    pub base: u64,
}

impl Vol<'_> {
    fn read(&self, at: u64, length: u64) -> Result<Vec<u8>, String> {
        self.dev.read_span(self.base + at, length as usize).map_err(|e| format!("Could not read the volume: {e}."))
    }
    fn write(&self, at: u64, data: &[u8]) -> Result<(), String> {
        self.dev.write_at(self.base + at, data).map_err(|e| format!("Could not write the volume: {e}."))
    }
}

/// Where everything is, in bytes from the volume start, as the boot sector says.
#[derive(Clone, Debug, PartialEq)]
pub struct Geometry {
    pub bps: u64,
    /// Cluster size.
    pub cs: u64,
    pub fat_off: u64,
    pub fat_len: u64,
    pub heap: u64,
    pub count: u64,
    pub root: u32,
    pub length: u64,
}

impl Geometry {
    fn at(&self, cluster: u64) -> u64 {
        self.heap + (cluster - 2) * self.cs
    }
    /// The most clusters the FAT has room for.
    fn fat_capacity(&self) -> u64 {
        (self.fat_len / 4).saturating_sub(2)
    }
}

/// Reads the geometry from a boot sector, or says why this file system cannot be resized.
pub fn geometry(boot: &[u8]) -> Result<Geometry, String> {
    if boot.len() < 512 || &boot[3..11] != b"EXFAT   " {
        return Err("This is not an exFAT file system.".into());
    }
    let (bs, cs) = (u32::from(boot[108]), u32::from(boot[109]));
    if !(9..=12).contains(&bs) || bs + cs > 25 {
        return Err("The exFAT boot sector has an invalid sector or cluster size.".into());
    }
    if boot[110] != 1 {
        return Err("This exFAT volume has two FATs (TexFAT), which is not supported.".into());
    }
    let flags = le16(boot, 106);
    if flags & 1 != 0 {
        return Err("This exFAT volume uses its second FAT, which is not supported.".into());
    }
    if flags & 2 != 0 {
        return Err("Windows marked this exFAT volume as not cleanly closed. Let Windows check it first (chkdsk /f), then try again.".into());
    }
    let bps = 1u64 << bs;
    Ok(Geometry {
        bps,
        cs: bps << cs,
        fat_off: u64::from(le32(boot, 80)) * bps,
        fat_len: u64::from(le32(boot, 84)) * bps,
        heap: u64::from(le32(boot, 88)) * bps,
        count: u64::from(le32(boot, 92)),
        root: le32(boot, 96),
        length: le64(boot, 72) * bps,
    })
}

/// Who points to a chain, so the pointer can be changed when the chain moves.
#[derive(Clone, Debug, PartialEq)]
enum Owner {
    /// The boot sector's root directory field.
    Root,
    /// A directory entry: the directory and the byte offset of the entry that holds the
    /// first cluster (a stream extension, the bitmap or the up-case entry).
    Entry { dir: usize, at: usize },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    File,
    /// A directory; its index in `Model::dirs`.
    Dir(usize),
    Bitmap,
    Upcase,
}

#[derive(Clone, Debug)]
struct Chain {
    owner: Owner,
    kind: Kind,
    clusters: Vec<u64>,
    /// Stored contiguously without FAT entries (NoFatChain).
    no_fat: bool,
}

#[derive(Clone, Debug)]
struct Dir {
    chain: usize,
    content: Vec<u8>,
}

/// The whole file system, as read.
pub struct Model {
    pub geo: Geometry,
    boot: Vec<u8>,
    chains: Vec<Chain>,
    dirs: Vec<Dir>,
    used: u64,
}

/// One bit per cluster.
struct Bits(Vec<u64>);

impl Bits {
    fn new(n: u64) -> Bits {
        Bits(vec![0; (n as usize).div_ceil(64)])
    }
    fn get(&self, i: u64) -> bool {
        self.0.get((i / 64) as usize).is_some_and(|w| w >> (i % 64) & 1 != 0)
    }
    fn set(&mut self, i: u64) {
        self.0[(i / 64) as usize] |= 1 << (i % 64);
    }
}

/// The sum Windows keeps in a file's first entry over its whole entry set.
fn set_checksum(entries: &[u8]) -> u16 {
    let mut sum = 0u16;
    for (i, &b) in entries.iter().enumerate() {
        if i == 2 || i == 3 {
            continue;
        }
        sum = sum.rotate_right(1).wrapping_add(u16::from(b));
    }
    sum
}

fn bad(what: &str) -> String {
    format!("The exFAT file system has an error ({what}). Let Windows check it first (chkdsk /f), then try again.")
}

/// Reads the file system. Refuses anything it does not fully understand.
pub fn load(v: &Vol) -> Result<Model, String> {
    let first = v.read(0, 512)?;
    let geo = geometry(&first)?;
    let region = v.read(0, 12 * geo.bps)?;
    let mut sealed = region.clone();
    exfat_reseal(&mut sealed, geo.bps as usize);
    if sealed != region {
        return Err(bad("boot region checksum"));
    }
    if geo.count < 1 || geo.count > MAX_CLUSTERS || geo.fat_capacity() < geo.count || geo.heap + geo.count * geo.cs > geo.length {
        return Err(bad("layout"));
    }
    let fat_bytes = v.read(geo.fat_off, (geo.count + 2) * 4)?;
    let fat: Vec<u32> = fat_bytes.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    if fat[2..].contains(&BAD) {
        return Err("This exFAT volume has clusters marked bad, which is not supported.".into());
    }
    let valid = |c: u64| (2..geo.count + 2).contains(&c);
    let follow = |start: u64, limit: Option<u64>| -> Result<Vec<u64>, String> {
        let mut out = Vec::new();
        let mut c = start;
        loop {
            if !valid(c) || out.len() as u64 > geo.count {
                return Err(bad("cluster chain"));
            }
            out.push(c);
            if limit == Some(out.len() as u64) {
                return Ok(out);
            }
            let next = fat[c as usize];
            if next == EOC {
                return match limit {
                    Some(_) => Err(bad("chain shorter than its file")),
                    None => Ok(out),
                };
            }
            c = u64::from(next);
        }
    };
    let read_chain = |clusters: &[u64]| -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(clusters.len() * geo.cs as usize);
        for c in clusters {
            out.extend(v.read(geo.at(*c), geo.cs)?);
        }
        Ok(out)
    };

    let mut chains = vec![Chain { owner: Owner::Root, kind: Kind::Dir(0), clusters: follow(u64::from(geo.root), None)?, no_fat: false }];
    let mut dirs = vec![Dir { chain: 0, content: read_chain(&chains[0].clusters)? }];
    let mut i = 0;
    while i < dirs.len() {
        let content = dirs[i].content.clone();
        let mut at = 0;
        while at + 32 <= content.len() {
            let t = content[at];
            if t == 0 {
                break;
            }
            if t & 0x80 == 0 {
                at += 32;
                continue;
            }
            match t {
                0x81 | 0x82 => {
                    if i != 0 {
                        return Err(bad("bitmap or up-case entry outside the root"));
                    }
                    if t == 0x81 && content[at + 1] & 1 != 0 {
                        return Err("This exFAT volume has a second allocation bitmap (TexFAT), which is not supported.".into());
                    }
                    let (start, length) = (u64::from(le32(&content, at + 20)), le64(&content, at + 24));
                    let n = length.div_ceil(geo.cs).max(1);
                    let kind = if t == 0x81 { Kind::Bitmap } else { Kind::Upcase };
                    chains.push(Chain { owner: Owner::Entry { dir: i, at }, kind, clusters: follow(start, Some(n))?, no_fat: false });
                    at += 32;
                }
                0x85 => {
                    let secondary = usize::from(content[at + 1]);
                    let end = at + 32 * (secondary + 1);
                    if secondary < 2 || end > content.len() || content[at + 32] != 0xC0 {
                        return Err(bad("file entry"));
                    }
                    for s in 2..=secondary {
                        let st = content[at + 32 * s];
                        if st == 0xE1 {
                            return Err("A file on this volume has a vendor allocation entry, which is not supported.".into());
                        }
                        // Critical secondary entries other than names are not understood.
                        if st & 0x20 == 0 && st != 0xC1 {
                            return Err(bad("unknown directory entry"));
                        }
                    }
                    let stream = at + 32;
                    let flags = content[stream + 1];
                    let (start, length) = (u64::from(le32(&content, stream + 20)), le64(&content, stream + 24));
                    let is_dir = le16(&content, at + 4) & 0x10 != 0;
                    if flags & 1 != 0 && length > 0 && start != 0 {
                        let n = length.div_ceil(geo.cs);
                        let no_fat = flags & 2 != 0;
                        let clusters = if no_fat {
                            if !valid(start) || !valid(start + n - 1) {
                                return Err(bad("cluster range"));
                            }
                            (start..start + n).collect()
                        } else {
                            follow(start, Some(n))?
                        };
                        let kind = if is_dir { Kind::Dir(dirs.len()) } else { Kind::File };
                        chains.push(Chain { owner: Owner::Entry { dir: i, at: stream }, kind, clusters, no_fat });
                        if is_dir {
                            let content = read_chain(&chains.last().unwrap().clusters)?;
                            dirs.push(Dir { chain: chains.len() - 1, content });
                        }
                    }
                    at = end;
                }
                // Volume label, volume GUID, TexFAT padding: no clusters.
                0x83 | 0xA0 | 0xA1 => at += 32,
                // Other benign primary entries are skipped; critical ones are not understood.
                t if t & 0x20 != 0 => at += 32,
                _ => return Err(bad("unknown directory entry")),
            }
        }
        i += 1;
    }

    // Every cluster belongs to exactly one chain, and the bitmap says exactly that.
    let bitmap = chains.iter().find(|c| c.kind == Kind::Bitmap).ok_or_else(|| bad("no allocation bitmap"))?;
    let bits = read_chain(&bitmap.clusters)?;
    if (bits.len() as u64) < geo.count.div_ceil(8) {
        return Err(bad("allocation bitmap too short"));
    }
    if !chains.iter().any(|c| c.kind == Kind::Upcase) {
        return Err(bad("no up-case table"));
    }
    let mut claimed = Bits::new(geo.count + 2);
    let mut used = 0;
    for chain in &chains {
        for &c in &chain.clusters {
            if claimed.get(c) {
                return Err(bad("a cluster in two files"));
            }
            claimed.set(c);
            used += 1;
            let i = c - 2;
            if bits[(i / 8) as usize] >> (i % 8) & 1 == 0 {
                return Err(bad("a file cluster marked free"));
            }
        }
    }
    for i in 0..geo.count {
        if bits[(i / 8) as usize] >> (i % 8) & 1 != 0 && !claimed.get(i + 2) {
            return Err(bad("lost clusters"));
        }
    }
    Ok(Model { geo, boot: region, chains, dirs, used })
}

/// What a resize will write: data copies first, then metadata.
pub struct Plan {
    pub geo: Geometry,
    /// (from, to, bytes) within the volume. Every target is free in the old layout.
    pub copies: Vec<(u64, u64, u64)>,
    /// (at, data) within the volume, in the order they must be written. The last two
    /// are the main and backup boot regions.
    pub writes: Vec<(u64, Vec<u8>)>,
    pub moved_bytes: u64,
}

/// The smallest volume length, in bytes, the file system fits in (its used clusters,
/// plus a bitmap and FAT of the right size).
pub fn smallest(m: &Model) -> u64 {
    let g = &m.geo;
    let bitmap_now = m.chains.iter().find(|c| c.kind == Kind::Bitmap).map_or(0, |c| c.clusters.len() as u64);
    let count = (m.used - bitmap_now) + 1 + 16;
    g.heap + count * g.cs
}

/// Plans resizing the file system to a volume of `length` bytes.
pub fn plan(m: &Model, length: u64) -> Result<Plan, String> {
    let g = &m.geo;
    let length = length / g.bps * g.bps;
    // The new geometry. The FAT may be longer than needed, so a shrink keeps it; a grow
    // past what it can hold moves the heap's start, a whole number of clusters at a time.
    let (mut heap, mut fat_len) = (g.heap, g.fat_len);
    let mut count = length.saturating_sub(heap) / g.cs;
    if count > g.fat_capacity() {
        for _ in 0..16 {
            let need = ((count.min(MAX_CLUSTERS) + 2) * 4).div_ceil(g.bps) * g.bps;
            let extra = (g.fat_off + need).saturating_sub(g.heap).div_ceil(g.cs);
            heap = g.heap + extra * g.cs;
            fat_len = heap - g.fat_off;
            count = length.saturating_sub(heap) / g.cs;
        }
    }
    let count = count.min(MAX_CLUSTERS);
    if count < 16 {
        return Err("That is too small for this exFAT file system.".into());
    }
    let shift = (heap - g.heap) / g.cs;
    let new = Geometry { fat_len, heap, count, length, ..g.clone() };

    // Old clusters by position: old c sits where new c - shift does.
    let mut claimed = Bits::new(g.count + 2);
    for c in m.chains.iter().flat_map(|c| &c.clusters) {
        claimed.set(*c);
    }
    let keeps = |c: u64| c >= 2 + shift && c - shift < count + 2;
    let free_now = |n: u64| {
        let old = n + shift;
        old >= g.count + 2 || !claimed.get(old)
    };
    let mut cursor = 2u64;
    let mut taken = Bits::new(count + 2);
    let mut take = |taken: &mut Bits| -> Result<u64, String> {
        while cursor < count + 2 && (!free_now(cursor) || taken.get(cursor)) {
            cursor += 1;
        }
        if cursor >= count + 2 {
            return Err(format!(
                "There is not enough free space in the file system for that size: it needs at least {} MB.",
                smallest(m).div_ceil(1 << 20)
            ));
        }
        taken.set(cursor);
        Ok(cursor)
    };

    let mut chains = m.chains.clone();
    let mut copies: Vec<(u64, u64, u64)> = Vec::new();
    let mut moved_bytes = 0;
    for (i, chain) in chains.iter_mut().enumerate() {
        let rewritten = matches!(m.chains[i].kind, Kind::Dir(_) | Kind::Bitmap);
        for c in chain.clusters.iter_mut() {
            if keeps(*c) {
                *c -= shift;
                continue;
            }
            let n = take(&mut taken)?;
            if !rewritten {
                let (from, to) = (g.at(*c), new.at(n));
                match copies.last_mut() {
                    Some(last) if last.0 + last.2 == from && last.1 + last.2 == to && last.2 < 64 << 20 => last.2 += g.cs,
                    _ => copies.push((from, to, g.cs)),
                }
                moved_bytes += g.cs;
            }
            *c = n;
        }
    }
    // The bitmap takes as many clusters as the new cluster count needs.
    let bitmap_bytes = count.div_ceil(8);
    let b = chains.iter().position(|c| c.kind == Kind::Bitmap).unwrap();
    let want = bitmap_bytes.div_ceil(g.cs) as usize;
    chains[b].clusters.truncate(want);
    while chains[b].clusters.len() < want {
        let n = take(&mut taken)?;
        chains[b].clusters.push(n);
    }

    // New FAT and bitmap.
    let mut fat = vec![0u32; (count + 2) as usize];
    fat[0] = 0xFFFF_FFF8;
    fat[1] = EOC;
    let mut bits = vec![0u8; (want as u64 * g.cs) as usize];
    let mut used = 0u64;
    for chain in chains.iter_mut() {
        let contiguous = chain.clusters.windows(2).all(|w| w[1] == w[0] + 1);
        if !(chain.no_fat && contiguous) {
            chain.no_fat = false;
            for w in chain.clusters.windows(2) {
                fat[w[0] as usize] = w[1] as u32;
            }
            if let Some(&last) = chain.clusters.last() {
                fat[last as usize] = EOC;
            }
        }
        for &c in &chain.clusters {
            bits[((c - 2) / 8) as usize] |= 1 << ((c - 2) % 8);
            used += 1;
        }
    }

    // Directory entries pointing to the chains.
    let mut dirs = m.dirs.clone();
    let mut boot = m.boot.clone();
    for (i, chain) in chains.iter().enumerate() {
        let first = chain.clusters.first().copied().unwrap_or(0) as u32;
        match chain.owner {
            Owner::Root => put32(&mut boot, 96, first),
            Owner::Entry { dir, at } => {
                let content = &mut dirs[dir].content;
                put32(content, at + 20, first);
                match m.chains[i].kind {
                    Kind::Bitmap => put64(content, at + 24, bitmap_bytes),
                    Kind::Upcase => {}
                    Kind::File | Kind::Dir(_) => {
                        content[at + 1] = (content[at + 1] & !2) | if chain.no_fat { 2 } else { 0 };
                    }
                }
            }
        }
    }
    // Set checksums of every file whose stream changed.
    for (d, dir) in dirs.iter_mut().enumerate() {
        if dir.content == m.dirs[d].content {
            continue;
        }
        let mut at = 0;
        while at + 32 <= dir.content.len() {
            let t = dir.content[at];
            if t == 0 {
                break;
            }
            if t == 0x85 {
                let end = at + 32 * (usize::from(dir.content[at + 1]) + 1);
                let sum = set_checksum(&dir.content[at..end]);
                put16(&mut dir.content, at + 2, sum);
                at = end;
            } else {
                at += 32;
            }
        }
    }

    // Writes: FAT, changed or moved directories, bitmap, then the boot regions.
    let mut writes: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut fat_bytes: Vec<u8> = fat.iter().flat_map(|e| e.to_le_bytes()).collect();
    fat_bytes.resize(fat_len as usize, 0);
    writes.push((g.fat_off, fat_bytes));
    let runs = |clusters: &[u64], data: &[u8], writes: &mut Vec<(u64, Vec<u8>)>| {
        let mut i = 0;
        while i < clusters.len() {
            let mut j = i + 1;
            while j < clusters.len() && clusters[j] == clusters[j - 1] + 1 {
                j += 1;
            }
            let (from, to) = (i * g.cs as usize, j * g.cs as usize);
            writes.push((new.at(clusters[i]), data[from..to].to_vec()));
            i = j;
        }
    };
    for (d, dir) in dirs.iter().enumerate() {
        let chain = &chains[dir.chain];
        if dir.content != m.dirs[d].content || chain.clusters != m.chains[dir.chain].clusters || shift > 0 {
            runs(&chain.clusters, &dir.content, &mut writes);
        }
    }
    runs(&chains[b].clusters, &bits, &mut writes);
    put64(&mut boot, 72, length / g.bps);
    put32(&mut boot, 84, (fat_len / g.bps) as u32);
    put32(&mut boot, 88, (heap / g.bps) as u32);
    put32(&mut boot, 92, count as u32);
    boot[112] = (used * 100 / count).min(100) as u8;
    exfat_reseal(&mut boot, g.bps as usize);
    writes.push((0, boot.clone()));
    writes.push((12 * g.bps, boot));
    Ok(Plan { geo: new, copies, writes, moved_bytes })
}

// ---------------------------------------------------------------- undo records

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Undo {
    pub id: String,
    /// The app's disk id, so the ranges go back only to the same disk.
    pub disk_id: String,
    pub disk: u32,
    /// The partition's start on the disk.
    pub offset: u64,
    pub what: String,
    pub time: u64,
    /// (offset on the disk, length): the saved bytes follow the header in this order.
    pub ranges: Vec<(u64, u64)>,
}

pub fn undo_dir() -> Result<PathBuf, String> {
    Ok(crate::environment::data_dir()?.join("exfat-undo"))
}

/// Interrupted exFAT resizes, newest first.
pub fn pending() -> Vec<Undo> {
    let Ok(dir) = undo_dir() else { return Vec::new() };
    let mut out: Vec<Undo> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| read_header(&e.path()).ok())
        .collect();
    out.sort_by_key(|u| std::cmp::Reverse(u.time));
    out
}

fn read_header(path: &std::path::Path) -> Result<Undo, String> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut line = String::new();
    std::io::BufReader::new(file).read_line(&mut line).map_err(|e| e.to_string())?;
    serde_json::from_str(line.trim_end()).map_err(|e| e.to_string())
}

fn write_undo(path: &std::path::Path, undo: &Undo, data: &[Vec<u8>]) -> Result<(), String> {
    use std::io::Write;
    let fail = |e: std::io::Error| format!("Could not save the undo record ({e}). Choose a log folder on another disk.");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let mut f = std::fs::File::create(path).map_err(fail)?;
    f.write_all(serde_json::to_string(undo).map_err(|e| e.to_string())?.as_bytes()).map_err(fail)?;
    f.write_all(b"\n").map_err(fail)?;
    for d in data {
        f.write_all(d).map_err(fail)?;
    }
    f.sync_all().map_err(fail)
}

/// Writes the saved bytes of an undo record back to `dev` (the whole disk).
pub fn restore(dev: &dyn Device, path: &std::path::Path) -> Result<(), String> {
    let undo = read_header(path)?;
    let all = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut at = all.iter().position(|b| *b == b'\n').ok_or("The undo record is damaged.")? + 1;
    let total: u64 = undo.ranges.iter().map(|r| r.1).sum();
    if (all.len() - at) as u64 != total {
        return Err("The undo record is incomplete, so it was not applied.".into());
    }
    // In reverse order, so the boot sectors, written first, are restored last.
    let mut parts = Vec::new();
    for &(offset, length) in &undo.ranges {
        parts.push((offset, &all[at..at + length as usize]));
        at += length as usize;
    }
    for (offset, data) in parts.into_iter().rev() {
        // A buffer of its own: the saved bytes start right after the header line, at an
        // odd address, and raw disks refuse unaligned buffers.
        let data = data.to_vec();
        dev.write_at(offset, &data).map_err(|e| format!("Could not write the disk at {offset} ({} bytes): {e}.", data.len()))?;
    }
    dev.flush().map_err(|e| format!("Could not flush the disk: {e}."))
}

// ---------------------------------------------------------------- running it

/// Copies the moved data, saves the undo record, writes the metadata, removes the record.
/// `dev` is the whole disk; the volume starts at `v.base`.
pub fn apply(v: &Vol, plan: &Plan, undo: &mut Undo, undo_path: &std::path::Path, progress: &dyn Fn(String)) -> Result<(), String> {
    let total = plan.moved_bytes;
    let mut done = 0u64;
    for &(from, to, length) in &plan.copies {
        let data = v.read(from, length)?;
        v.write(to, &data)?;
        done += length;
        if total > 0 {
            progress(format!("Moving data: {} of {} MB", done >> 20, total >> 20));
        }
    }
    v.dev.flush().map_err(|e| format!("Could not flush the disk: {e}."))?;
    progress("Checking the moved data".into());
    for &(from, to, length) in &plan.copies {
        if v.read(from, length)? != v.read(to, length)? {
            return Err("A moved piece of data did not read back the same. Nothing else was changed; the file system is as it was.".into());
        }
    }

    // The boot sectors are made unmountable first, so a half-written volume is never
    // mounted; the undo record holds every range written, boot regions included.
    let bps = plan.geo.bps;
    let mut writes: Vec<(u64, Vec<u8>)> = Vec::new();
    for at in [0, 12 * bps] {
        let mut s = v.read(at, bps)?;
        s[3..11].copy_from_slice(b"RESIZING");
        writes.push((at, s));
    }
    writes.extend(plan.writes.iter().cloned());
    let mut seen: Vec<(u64, u64)> = Vec::new();
    let mut saved = Vec::new();
    for (at, data) in &writes {
        let range = (v.base + at, data.len() as u64);
        if seen.contains(&range) {
            continue;
        }
        seen.push(range);
        saved.push(v.read(*at, data.len() as u64)?);
    }
    undo.ranges = seen;
    progress("Saving the undo record".into());
    write_undo(undo_path, undo, &saved)?;
    progress("Writing the file system".into());
    for (at, data) in &writes {
        v.write(*at, data)?;
        if *at == 12 * bps && data.len() as u64 == bps {
            // Both boot sectors are now unmountable: the rest may be written.
            v.dev.flush().map_err(|e| format!("Could not flush the disk: {e}."))?;
        }
    }
    v.dev.flush().map_err(|e| format!("Could not flush the disk: {e}."))?;
    std::fs::remove_file(undo_path).map_err(|e| format!("The resize finished, but its undo record could not be removed: {e}."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::device::Memory;

    const MIB: u64 = 1 << 20;

    /// A volume formatted by this app's own exFAT writer, in memory.
    fn formatted(bytes: u64, device: u64) -> Memory {
        let plan = crate::fsformat::exfat(bytes, 0, 512, "Test", 1234).unwrap();
        let mut image = std::io::Cursor::new(vec![0u8; device as usize]);
        crate::fsformat::write(&mut image, 0, &plan).unwrap();
        let m = Memory::new(device, 512);
        *m.data.lock().unwrap() = image.into_inner();
        m
    }

    /// Adds a file to the root directory with `clusters` clusters of `fill` bytes, as a
    /// FAT chain over the given clusters, or NoFatChain when they are contiguous and
    /// `no_fat` is set.
    fn add_file(dev: &Memory, name: &str, clusters: &[u64], fill: u8, no_fat: bool, length: u64) {
        let v = Vol { dev, base: 0 };
        let m = load(&v).unwrap();
        let g = m.geo.clone();
        let root = &m.chains[0].clusters;
        let mut content = m.dirs[0].content.clone();
        let at = content.chunks(32).position(|e| e[0] == 0).unwrap() * 32;
        let units: Vec<u16> = name.encode_utf16().collect();
        let names = units.len().div_ceil(15);
        let mut set = vec![0u8; 32 * (2 + names)];
        set[0] = 0x85;
        set[1] = (1 + names) as u8;
        put16(&mut set, 4, 0x20);
        set[32] = 0xC0;
        set[33] = 1 | if no_fat { 2 } else { 0 };
        set[35] = units.len() as u8;
        put64(&mut set, 40, length);
        put32(&mut set, 52, clusters[0] as u32);
        put64(&mut set, 56, length);
        for (k, chunk) in units.chunks(15).enumerate() {
            let e = 64 + 32 * k;
            set[e] = 0xC1;
            for (j, u) in chunk.iter().enumerate() {
                put16(&mut set, e + 2 + 2 * j, *u);
            }
        }
        let sum = set_checksum(&set);
        put16(&mut set, 2, sum);
        content[at..at + set.len()].copy_from_slice(&set);
        for (i, c) in root.iter().enumerate() {
            v.write(g.at(*c), &content[i * g.cs as usize..(i + 1) * g.cs as usize]).unwrap();
        }
        // FAT, bitmap and data.
        let bitmap = m.chains.iter().find(|c| c.kind == Kind::Bitmap).unwrap().clusters[0];
        for (i, &c) in clusters.iter().enumerate() {
            if !no_fat {
                let next = clusters.get(i + 1).map_or(EOC, |n| *n as u32);
                v.write(g.fat_off + c * 4, &next.to_le_bytes()).unwrap();
            }
            let byte = v.read(g.at(bitmap) + (c - 2) / 8, 1).unwrap()[0] | 1 << ((c - 2) % 8);
            v.write(g.at(bitmap) + (c - 2) / 8, &[byte]).unwrap();
            v.write(g.at(c), &vec![fill.wrapping_add(i as u8); g.cs as usize]).unwrap();
        }
    }

    /// Reads a root file's bytes through the model, by name length match on first char.
    fn file_bytes(dev: &Memory, index: usize) -> Vec<u8> {
        let v = Vol { dev, base: 0 };
        let m = load(&v).unwrap();
        let files: Vec<&Chain> = m.chains.iter().filter(|c| c.kind == Kind::File).collect();
        files[index].clusters.iter().flat_map(|c| v.read(m.geo.at(*c), m.geo.cs).unwrap()).collect()
    }

    fn resize(dev: &Memory, length: u64) -> Geometry {
        let v = Vol { dev, base: 0 };
        let m = load(&v).unwrap();
        let p = plan(&m, length).unwrap();
        let dir = std::env::temp_dir().join(format!("dewako-exfat-test-{}", std::process::id()));
        let path = dir.join(format!("{length}.undo"));
        let mut undo = Undo { id: "t".into(), disk_id: "mem".into(), disk: 0, offset: 0, what: String::new(), time: 0, ranges: vec![] };
        apply(&v, &p, &mut undo, &path, &|_| {}).unwrap();
        assert!(!path.exists(), "the undo record is removed when it finishes");
        load(&v).unwrap().geo
    }

    #[test]
    fn a_volume_with_files_at_the_end_shrinks_and_keeps_every_byte() {
        let dev = formatted(64 * MIB, 64 * MIB);
        let g = load(&Vol { dev: &dev, base: 0 }).unwrap().geo;
        let last = g.count + 1;
        // A fragmented FAT-chained file running into the end, and a contiguous NoFatChain one.
        add_file(&dev, "tail.bin", &[last - 5, 40, last, last - 1], 7, false, 4 * g.cs - 100);
        add_file(&dev, "contig.bin", &[last - 20, last - 19, last - 18], 50, true, 3 * g.cs);
        let (a, b) = (file_bytes(&dev, 0), file_bytes(&dev, 1));
        let after = resize(&dev, 32 * MIB);
        assert_eq!(after.length, 32 * MIB);
        assert!(after.count < g.count);
        assert_eq!((file_bytes(&dev, 0), file_bytes(&dev, 1)), (a, b), "the files read the same");
        let m = load(&Vol { dev: &dev, base: 0 }).unwrap();
        assert!(m.chains.iter().flat_map(|c| &c.clusters).all(|c| *c < after.count + 2));
    }

    #[test]
    fn growing_past_the_fats_room_moves_the_heap_and_renumbers_everything() {
        let dev = formatted(32 * MIB, 256 * MIB);
        let g = load(&Vol { dev: &dev, base: 0 }).unwrap().geo;
        add_file(&dev, "early.bin", &[g.root as u64 + 1, g.root as u64 + 3, g.root as u64 + 2], 9, false, 3 * g.cs);
        let a = file_bytes(&dev, 0);
        let after = resize(&dev, 256 * MIB);
        assert!(after.heap > g.heap, "the FAT grew into the heap: {after:?}");
        assert!(after.count > g.count * 7);
        assert_eq!(file_bytes(&dev, 0), a);
        // And back down, below where it started.
        let again = resize(&dev, 24 * MIB);
        assert_eq!(again.length, 24 * MIB);
        assert_eq!(file_bytes(&dev, 0), a);
    }

    #[test]
    fn too_small_is_refused_before_anything_is_written() {
        let dev = formatted(64 * MIB, 64 * MIB);
        let g = load(&Vol { dev: &dev, base: 0 }).unwrap().geo;
        let many: Vec<u64> = (g.root as u64 + 1..g.root as u64 + 400).collect();
        // 1 MiB holds fewer clusters than the file has.
        add_file(&dev, "big.bin", &many, 1, true, many.len() as u64 * g.cs);
        let before = dev.snapshot();
        let m = load(&Vol { dev: &dev, base: 0 }).unwrap();
        let err = plan(&m, MIB).err().unwrap();
        assert!(err.contains("at least"), "{err}");
        assert_eq!(dev.snapshot(), before);
    }

    #[test]
    fn an_interrupted_resize_is_undone_exactly() {
        let dev = formatted(64 * MIB, 64 * MIB);
        let g = load(&Vol { dev: &dev, base: 0 }).unwrap().geo;
        add_file(&dev, "end.bin", &[g.count, g.count + 1], 3, false, 2 * g.cs);
        let before = dev.snapshot();
        let v = Vol { dev: &dev, base: 0 };
        let p = plan(&load(&v).unwrap(), 16 * MIB).unwrap();
        // Data copies go only to free clusters; then the undo record, then half the metadata.
        for &(from, to, length) in &p.copies {
            v.write(to, &v.read(from, length).unwrap()).unwrap();
        }
        let path = std::env::temp_dir().join(format!("dewako-exfat-undo-{}.undo", std::process::id()));
        let mut ranges = Vec::new();
        let mut saved = Vec::new();
        for (at, data) in &p.writes {
            ranges.push((*at, data.len() as u64));
            saved.push(v.read(*at, data.len() as u64).unwrap());
        }
        let undo = Undo { id: "x".into(), disk_id: "mem".into(), disk: 0, offset: 0, what: String::new(), time: 0, ranges };
        write_undo(&path, &undo, &saved).unwrap();
        for (at, data) in p.writes.iter().take(2) {
            v.write(*at, data).unwrap();
        }
        restore(&dev, &path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let m = load(&v).unwrap();
        assert_eq!(m.geo, g, "the old file system is back");
        // Only clusters that were free changed (the copies).
        let after = dev.snapshot();
        let changed: Vec<usize> = (0..before.len()).step_by(g.cs as usize).filter(|&i| before[i..i + g.cs as usize] != after[i..i + g.cs as usize]).collect();
        for i in changed {
            assert!(p.copies.iter().any(|c| (c.1..c.1 + c.2).contains(&(i as u64))), "cluster at {i} changed");
        }
    }

    #[test]
    fn dirty_texfat_and_foreign_volumes_are_refused() {
        let dev = formatted(64 * MIB, 64 * MIB);
        let v = Vol { dev: &dev, base: 0 };
        let mut s = v.read(0, 512).unwrap();
        s[106] |= 2;
        assert!(geometry(&s).unwrap_err().contains("chkdsk"));
        s[106] = 0;
        s[110] = 2;
        assert!(geometry(&s).unwrap_err().contains("TexFAT"));
        s[3..11].copy_from_slice(b"NTFS    ");
        assert!(geometry(&s).unwrap_err().contains("not an exFAT"));
    }
}
