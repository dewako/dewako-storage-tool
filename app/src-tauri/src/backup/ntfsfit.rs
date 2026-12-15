//! Restoring an NTFS partition into a smaller partition in one pass, the way imaging
//! tools do: the file system is made smaller while it is written, not afterwards.
//!
//! Before anything is written, the partition's file table (MFT) and cluster bitmap are
//! read from the archive. Every cluster in use past the new end is given a free cluster
//! below it, and every file-table record that points at a moved cluster gets new
//! mapping pairs. The restore then reads the archive once, front to back: data below
//! the new end goes to its own place, data past it to its new place. Last, the changed
//! records (and the file table's mirror), the smaller cluster bitmap, the bad-cluster
//! file's new length and both boot sectors are written.
//!
//! Anything this does not handle with certainty is refused with the reason, and the
//! caller falls back to letting NTFS itself shrink a temporary copy: compressed or
//! encrypted data past the new end, a file table spread over several records, a record
//! too full for its longer mapping pairs, a volume not shut down cleanly, used clusters
//! no file claims, bad clusters.
use super::archive::Archive;
use super::format::IndexEntry;
use super::restore::Fit;
use crate::storage::device::Device;
use crate::volresize::{runs, unfix};

type Run = (u64, Option<u64>, u64);

fn le16(b: &[u8], at: usize) -> u64 {
    u64::from(u16::from_le_bytes([b[at], b[at + 1]]))
}
fn le32(b: &[u8], at: usize) -> u64 {
    u64::from(u32::from_le_bytes(b[at..at + 4].try_into().unwrap()))
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn put16(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 2].copy_from_slice(&(v as u16).to_le_bytes());
}
fn put32(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// The partition as the archive holds it: chunks by their place, zeros in between.
pub(crate) trait Source {
    fn read(&mut self, at: u64, len: usize) -> Result<Vec<u8>, String>;
}

struct View<'a> {
    a: &'a mut Archive,
    /// The partition's chunks: (start in the partition, entry), by start.
    chunks: Vec<(u64, IndexEntry)>,
    cache: Option<(usize, Vec<u8>)>,
}

impl Source for View<'_> {
    fn read(&mut self, at: u64, len: usize) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; len];
        let end = at + len as u64;
        let first = self.chunks.partition_point(|(s, e)| s + u64::from(e.prelude.length) <= at);
        for i in first..self.chunks.len() {
            let (s, e) = self.chunks[i];
            if s >= end {
                break;
            }
            if self.cache.as_ref().is_none_or(|c| c.0 != i) {
                self.cache = Some((i, self.a.read_chunk(&e)?));
            }
            let data = &self.cache.as_ref().unwrap().1;
            let from = at.max(s);
            let to = end.min(s + data.len() as u64);
            if from < to {
                out[(from - at) as usize..(to - at) as usize].copy_from_slice(&data[(from - s) as usize..(to - s) as usize]);
            }
        }
        Ok(out)
    }
}

/// What the one-pass restore writes, worked out from the archive beforehand.
#[derive(Debug, Default)]
pub struct Remap {
    pub cluster: u64,
    /// Clusters the smaller file system has; everything from here on is past its end.
    pub cut: u64,
    /// (old cluster, new cluster, clusters), by old cluster.
    pub moves: Vec<(u64, u64, u64)>,
    /// The new places, by cluster: data from the archive must not land on them.
    taken: Vec<(u64, u64)>,
    /// Written after the data, in this order: (byte offset in the partition, bytes).
    finish: Vec<(u64, Vec<u8>)>,
    /// For the result: files whose clusters moved.
    pub files_moved: usize,
}

impl Remap {
    pub fn moved_bytes(&self) -> u64 {
        self.moves.iter().map(|m| m.2).sum::<u64>() * self.cluster
    }
}

/// Plans the one-pass restore of partition `f.part` into `f.new_length` bytes. `Ok(Err)`
/// says why it cannot be done this way (the caller then uses a temporary copy).
pub fn analyze(a: &mut Archive, idx: &[IndexEntry], f: &Fit) -> Result<Result<Remap, String>, String> {
    let mut chunks: Vec<(u64, IndexEntry)> = idx.iter().filter(|e| e.prelude.part == f.part).map(|e| (e.prelude.source - f.offset, *e)).collect();
    chunks.sort_by_key(|c| c.0);
    let mut view = View { a, chunks, cache: None };
    plan(&mut view, f.new_length)
}

/// A parsed attribute header in a record: where it is and what it says.
struct Attr {
    at: usize,
    kind: u32,
    name: String,
    flags: u64,
    non_resident: bool,
}

fn attrs(record: &[u8]) -> Vec<Attr> {
    let mut out = Vec::new();
    let mut at = le16(record, 20) as usize;
    while at + 16 <= record.len() && le32(record, at) != 0xFFFF_FFFF {
        let length = le32(record, at + 4) as usize;
        if length < 16 || at + length > record.len() {
            break;
        }
        let a = &record[at..at + length];
        let (name_len, name_at) = (a[9] as usize, le16(a, 10) as usize);
        let name = if name_at + 2 * name_len <= a.len() {
            String::from_utf16_lossy(&(0..name_len).map(|i| le16(a, name_at + 2 * i) as u16).collect::<Vec<_>>())
        } else {
            String::new()
        };
        out.push(Attr { at, kind: le32(a, 0) as u32, name, flags: le16(a, 12), non_resident: a[8] != 0 });
        at += length;
    }
    out
}

fn attr_runs(record: &[u8], a: &Attr) -> Vec<Run> {
    let r = &record[a.at..a.at + le32(record, a.at + 4) as usize];
    let pairs_at = le16(r, 32) as usize;
    if pairs_at >= r.len() {
        return Vec::new();
    }
    runs(&r[pairs_at..], le64(r, 16))
}

/// The fewest bytes that hold `v` as a signed little-endian number.
fn signed_width(v: i64) -> usize {
    (1..=8).find(|n| {
        let bits = 8 * n - 1;
        *n == 8 || (v >= -(1i64 << bits) && v < (1i64 << bits))
    }).unwrap()
}

/// Mapping pairs for `runs` (LCN deltas from 0, as NTFS stores them per attribute).
pub(crate) fn encode(runs: &[Run]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut prev = 0i64;
    for &(_, lcn, len) in runs {
        let lw = signed_width(len as i64);
        match lcn {
            None => {
                out.push(lw as u8);
                out.extend_from_slice(&(len as i64).to_le_bytes()[..lw]);
            }
            Some(l) => {
                let d = l as i64 - prev;
                let ow = signed_width(d);
                out.push(((ow << 4) | lw) as u8);
                out.extend_from_slice(&(len as i64).to_le_bytes()[..lw]);
                out.extend_from_slice(&d.to_le_bytes()[..ow]);
                prev = l as i64;
            }
        }
    }
    out.push(0);
    out
}

/// Joins neighbouring runs that continue each other.
fn merge(runs: Vec<Run>) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    for r in runs {
        if let Some(last) = out.last_mut() {
            let follows = match (last.1, r.1) {
                (Some(a), Some(b)) => a + last.2 == b,
                (None, None) => true,
                _ => false,
            };
            if follows && last.0 + last.2 == r.0 {
                last.2 += r.2;
                continue;
            }
        }
        out.push(r);
    }
    out
}

/// The runs with every cluster from `cut` on sent to its new place.
fn remap(runs: &[Run], cut: u64, moves: &[(u64, u64, u64)]) -> Result<Vec<Run>, String> {
    let mut out = Vec::new();
    for &(vcn, lcn, len) in runs {
        let Some(l) = lcn else {
            out.push((vcn, None, len));
            continue;
        };
        let mut done = 0;
        while done < len {
            let c = l + done;
            if c < cut {
                let n = (len - done).min(cut - c);
                out.push((vcn + done, Some(c), n));
                done += n;
                continue;
            }
            let i = moves.partition_point(|m| m.0 + m.2 <= c);
            let m = moves.get(i).filter(|m| m.0 <= c).ok_or("a cluster past the new end has no new place")?;
            let n = (len - done).min(m.0 + m.2 - c);
            out.push((vcn + done, Some(m.1 + (c - m.0)), n));
            done += n;
        }
    }
    Ok(merge(out))
}

/// Replaces a non-resident attribute's mapping pairs (and, if given, its highest VCN and
/// allocated, data and initialised sizes), moving what follows it in the record.
fn rewrite(record: &mut [u8], at: usize, runs: &[Run], sizes: Option<(u64, u64, u64, u64)>) -> Result<(), String> {
    let old_len = le32(record, at + 4) as usize;
    let pairs_at = le16(record, at + 32) as usize;
    let pairs = encode(runs);
    let new_len = (pairs_at + pairs.len()).div_ceil(8) * 8;
    let used = le32(record, 24) as usize;
    let size = (le32(record, 28) as usize).min(record.len());
    if used > size || at + old_len > used || pairs_at >= old_len {
        return Err("a file-table record is not laid out as expected".into());
    }
    if used + new_len > size + old_len {
        return Err("a file-table record has no room for its file's new places".into());
    }
    let tail = record[at + old_len..used].to_vec();
    record[at + pairs_at..(at + new_len).max(at + old_len).min(size)].fill(0);
    record[at + pairs_at..at + pairs_at + pairs.len()].copy_from_slice(&pairs);
    record[at + new_len..at + new_len + tail.len()].copy_from_slice(&tail);
    let end = at + new_len + tail.len();
    if end < used {
        record[end..used].fill(0);
    }
    put32(record, at + 4, new_len as u64);
    put32(record, 24, end as u64);
    if let Some((highest, alloc, data, init)) = sizes {
        put64(record, at + 24, highest);
        put64(record, at + 40, alloc);
        put64(record, at + 48, data);
        put64(record, at + 56, init);
    }
    Ok(())
}

/// Puts the update sequence protection back on a record before it is written.
fn fix(record: &mut [u8]) {
    let (usa, count) = (le16(record, 4) as usize, le16(record, 6) as usize);
    let stride = record.len() / (count - 1);
    let usn = (le16(record, usa) + 1).max(1) & 0xFFFF;
    put16(record, usa, usn);
    for i in 1..count {
        let end = i * stride - 2;
        let (x, y) = (record[end], record[end + 1]);
        record[usa + 2 * i] = x;
        record[usa + 2 * i + 1] = y;
        put16(record, end, usn);
    }
}

/// Cluster ranges (start, length) of the set bits in `bits` from `from` to `to`.
fn ranges(bits: &[u8], from: u64, to: u64, set: bool) -> Vec<(u64, u64)> {
    let bit = |c: u64| bits.get((c / 8) as usize).is_some_and(|b| b & (1 << (c % 8)) != 0);
    let mut out = Vec::new();
    let mut c = from;
    while c < to {
        // Whole bytes that cannot start a range are skipped quickly.
        if c % 8 == 0 && c + 8 <= to {
            let b = bits.get((c / 8) as usize).copied().unwrap_or(0);
            if (set && b == 0) || (!set && b == 0xFF) {
                c += 8;
                continue;
            }
        }
        if bit(c) == set {
            let s = c;
            while c < to && bit(c) == set {
                c += 1;
            }
            out.push((s, c - s));
        } else {
            c += 1;
        }
    }
    out
}

/// Where byte `pos` of an attribute's data lies, given its runs.
fn locate(runs: &[Run], cluster: u64, pos: u64) -> Option<u64> {
    let vcn = pos / cluster;
    runs.iter().find(|r| r.0 <= vcn && vcn < r.0 + r.2).and_then(|r| r.1.map(|l| (l + vcn - r.0) * cluster + pos % cluster))
}

pub(crate) fn plan(view: &mut dyn Source, new_length: u64) -> Result<Result<Remap, String>, String> {
    macro_rules! refuse {
        ($($t:tt)*) => { return Ok(Err(format!($($t)*))) };
    }
    let boot = view.read(0, 512)?;
    if &boot[3..11] != b"NTFS    " || boot[510..512] != [0x55, 0xAA] {
        refuse!("its boot sector is not NTFS");
    }
    let bps = le16(&boot, 11);
    let spc = match boot[13] {
        x if x > 0x80 => 1u64 << (256 - u32::from(x)),
        x => u64::from(x),
    };
    let cluster = bps * spc;
    let record_size = match boot[64] as i8 {
        x if x < 0 => 1u64 << (-x as u32),
        x => x as u64 * cluster,
    } as usize;
    let (old_sectors, mft_lcn) = (le64(&boot, 40), le64(&boot, 48));
    if !bps.is_power_of_two() || cluster == 0 || !(256..=65536).contains(&record_size) {
        refuse!("its boot sector does not describe a usable NTFS");
    }
    let new_sectors = new_length / bps - 1;
    let cut = new_sectors / spc;
    let old_total = old_sectors / spc;
    if cut >= old_total {
        refuse!("it is not getting smaller");
    }

    // The file table: record 0 holds where the rest of it is.
    let read_record = |view: &mut dyn Source, at: u64| -> Result<Option<Vec<u8>>, String> {
        let mut r = view.read(at, record_size)?;
        Ok(unfix(&mut r, bps as usize).then_some(r))
    };
    let Some(r0) = read_record(view, mft_lcn * cluster)? else { refuse!("its file table cannot be read") };
    let a0 = attrs(&r0);
    if a0.iter().any(|a| a.kind == 0x20) {
        refuse!("its file table is spread over several records");
    }
    let Some(mft_attr) = a0.iter().find(|a| a.kind == 0x80 && a.name.is_empty() && a.non_resident) else { refuse!("its file table has no data") };
    let mft_runs = attr_runs(&r0, mft_attr);
    let mft_bytes = le64(&r0, mft_attr.at + 48);
    if mft_bytes > 4 << 30 {
        refuse!("its file table is very large");
    }
    let records = (mft_bytes / record_size as u64) as usize;
    let mut table = Vec::with_capacity(records);
    for n in 0..records {
        let pos = n as u64 * record_size as u64;
        let Some(at) = locate(&mft_runs, cluster, pos) else {
            table.push(None);
            continue;
        };
        let raw = view.read(at, record_size)?;
        let mut r = raw.clone();
        table.push((unfix(&mut r, bps as usize) && le16(&r, 22) & 1 != 0).then_some(r));
    }
    let rec = |n: usize| table.get(n).and_then(|r| r.as_ref());

    // A volume Windows did not close cleanly has changes still in its log.
    if let Some(v) = rec(3) {
        for a in attrs(v).iter().filter(|a| a.kind == 0x70 && !a.non_resident) {
            let value = a.at + le16(v, a.at + 20) as usize;
            if value + 12 <= v.len() && le16(v, value + 10) & 1 != 0 {
                refuse!("it was not shut down cleanly (its dirty flag is set)");
            }
        }
    }

    // The cluster bitmap.
    let Some(r6) = rec(6) else { refuse!("its cluster bitmap cannot be found") };
    let Some(bm_attr) = attrs(r6).into_iter().find(|a| a.kind == 0x80 && a.non_resident) else { refuse!("its cluster bitmap cannot be read") };
    let bm_runs = attr_runs(r6, &bm_attr);
    let bm_bytes = le64(r6, bm_attr.at + 48);
    let mut bits = Vec::with_capacity(bm_bytes as usize);
    for r in &bm_runs {
        match r.1 {
            Some(l) => bits.extend(view.read(l * cluster, (r.2 * cluster) as usize)?),
            None => bits.extend(vec![0u8; (r.2 * cluster) as usize]),
        }
    }
    bits.truncate(bm_bytes as usize);
    if (bits.len() as u64) * 8 < old_total {
        refuse!("its cluster bitmap is shorter than the volume");
    }

    // Who holds every cluster past the new end.
    let mut owned: Vec<(u64, u64)> = Vec::new();
    let mut touched: Vec<usize> = Vec::new();
    for (n, r) in table.iter().enumerate() {
        let Some(r) = r else { continue };
        let mut hit = false;
        for a in attrs(r).iter().filter(|a| a.non_resident) {
            if n == 8 && a.name == "$Bad" {
                if attr_runs(r, a).iter().any(|x| x.1.is_some()) {
                    refuse!("it has bad clusters recorded");
                }
                continue;
            }
            for (_, lcn, len) in attr_runs(r, a) {
                let Some(l) = lcn else { continue };
                if l + len > cut {
                    if a.flags & 0x40FF != 0 {
                        refuse!("a compressed or encrypted file (record {n}) lies past the new end");
                    }
                    let s = l.max(cut);
                    owned.push((s, l + len - s));
                    hit = true;
                }
            }
        }
        if hit {
            touched.push(n);
        }
    }
    owned.sort();
    // Every used cluster past the end must belong to something that is being moved.
    let used_past = ranges(&bits, cut, old_total, true);
    {
        let mut i = 0;
        for (s, l) in &used_past {
            let mut c = *s;
            while c < s + l {
                while i < owned.len() && owned[i].0 + owned[i].1 <= c {
                    i += 1;
                }
                match owned.get(i) {
                    Some(o) if o.0 <= c => c = (o.0 + o.1).min(s + l),
                    _ => refuse!("clusters in use past the new end belong to no file"),
                }
            }
        }
    }

    // New places, lowest free clusters first.
    let mut free = ranges(&bits, 0, cut, false).into_iter();
    let mut current = free.next();
    let mut moves = Vec::new();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (s, l) in owned {
        match merged.last_mut() {
            Some(m) if m.0 + m.1 >= s => m.1 = m.1.max(s + l - m.0),
            _ => merged.push((s, l)),
        }
    }
    for (s, l) in merged {
        let mut done = 0;
        while done < l {
            let Some((fs, fl)) = current else { refuse!("there is not enough free space below the new end") };
            let n = fl.min(l - done);
            moves.push((s + done, fs, n));
            done += n;
            current = if n == fl { free.next() } else { Some((fs + n, fl - n)) };
        }
    }
    let mut taken: Vec<(u64, u64)> = moves.iter().map(|m| (m.1, m.2)).collect();
    taken.sort();

    // New records: every attribute that points past the end, the bitmap's new size,
    // the bad-cluster file's new length.
    let mut changed: std::collections::BTreeMap<usize, Vec<u8>> = std::collections::BTreeMap::new();
    for &n in &touched {
        let mut r = rec(n).unwrap().clone();
        for a in attrs(&r).into_iter().rev().filter(|a| a.non_resident) {
            let old = attr_runs(&r, &a);
            if old.iter().any(|x| x.1.is_some_and(|l| l + x.2 > cut)) {
                let new = remap(&old, cut, &moves)?;
                if let Err(e) = rewrite(&mut r, a.at, &new, None) {
                    refuse!("{e} (record {n})");
                }
            }
        }
        changed.insert(n, r);
    }
    let files_moved = touched.iter().filter(|n| **n >= 16 || **n == 0).count();

    // $Bitmap: one bit per remaining cluster, in whole 8-byte words; its clusters past
    // what it needs now are let go.
    let new_bytes = cut.div_ceil(64) * 8;
    let new_alloc_clusters = new_bytes.div_ceil(cluster);
    let mut r6n = changed.get(&6).cloned().unwrap_or_else(|| r6.clone());
    let bm_attr = attrs(&r6n).into_iter().find(|a| a.kind == 0x80 && a.non_resident).unwrap();
    let bm_now = attr_runs(&r6n, &bm_attr);
    let mut keep = Vec::new();
    let mut released = Vec::new();
    for (vcn, lcn, len) in bm_now {
        if vcn >= new_alloc_clusters {
            if let Some(l) = lcn {
                released.push((l, len));
            }
            continue;
        }
        let n = len.min(new_alloc_clusters - vcn);
        keep.push((vcn, lcn, n));
        if n < len {
            if let Some(l) = lcn {
                released.push((l + n, len - n));
            }
        }
    }
    let alloc = new_alloc_clusters * cluster;
    if let Err(e) = rewrite(&mut r6n, bm_attr.at, &keep, Some((new_alloc_clusters - 1, alloc, new_bytes, new_bytes))) {
        refuse!("{e} (the cluster bitmap)");
    }
    changed.insert(6, r6n);

    // $BadClus:$Bad covers the whole volume, all of it a hole.
    let Some(mut r8) = changed.get(&8).cloned().or_else(|| rec(8).cloned()) else { refuse!("its bad-cluster file cannot be found") };
    let Some(bad) = attrs(&r8).into_iter().find(|a| a.kind == 0x80 && a.name == "$Bad" && a.non_resident) else { refuse!("its bad-cluster file cannot be read") };
    let init = le64(&r8, bad.at + 56).min(cut * cluster);
    if let Err(e) = rewrite(&mut r8, bad.at, &[(0, None, cut)], Some((cut - 1, cut * cluster, cut * cluster, init))) {
        refuse!("{e} (the bad-cluster file)");
    }
    changed.insert(8, r8);

    // The new cluster bitmap: what was used below the end, the new places taken, the
    // bitmap's own released clusters freed, and the bits past the end set.
    let mut nb = bits[..(new_bytes as usize).min(bits.len())].to_vec();
    nb.resize(new_bytes as usize, 0);
    let set = |nb: &mut Vec<u8>, c: u64, on: bool| {
        let (i, m) = ((c / 8) as usize, 1u8 << (c % 8));
        if on { nb[i] |= m } else { nb[i] &= !m }
    };
    for c in cut..new_bytes * 8 {
        set(&mut nb, c, true);
    }
    for &(s, l) in &taken {
        for c in s..s + l {
            set(&mut nb, c, true);
        }
    }
    for (l, n) in released {
        for c in l..(l + n).min(cut) {
            set(&mut nb, c, false);
        }
    }

    // Where the records now live, and what goes where at the end.
    let r0n = changed.get(&0).cloned().unwrap_or_else(|| r0.clone());
    let mft_now = attr_runs(&r0n, attrs(&r0n).iter().find(|a| a.kind == 0x80 && a.name.is_empty()).unwrap());
    let mut finish = Vec::new();
    for (n, r) in &changed {
        let mut r = r.clone();
        fix(&mut r);
        let at = locate(&mft_now, cluster, *n as u64 * record_size as u64).ok_or("a changed record has no place in the file table")?;
        finish.push((at, r));
    }
    // The file table's mirror: its first records, as they are now.
    let r1 = changed.get(&1).cloned().or_else(|| rec(1).cloned()).ok_or("the file table's mirror cannot be found")?;
    let mirr = attrs(&r1).into_iter().find(|a| a.kind == 0x80 && a.non_resident).ok_or("the file table's mirror cannot be read")?;
    let mirr_runs = attr_runs(&r1, &mirr);
    let mirr_count = (le64(&r1, mirr.at + 48) / record_size as u64) as usize;
    for n in 0..mirr_count {
        let r = match changed.get(&n) {
            Some(r) => {
                let mut r = r.clone();
                fix(&mut r);
                r
            }
            None => {
                let at = locate(&mft_now, cluster, n as u64 * record_size as u64).ok_or("the file table's first records have no place")?;
                // Unchanged records are copied as they are on disk (protected).
                let src = locate(&mft_runs, cluster, n as u64 * record_size as u64).unwrap_or(at);
                view.read(src, record_size)?
            }
        };
        let at = locate(&mirr_runs, cluster, n as u64 * record_size as u64).ok_or("the file table's mirror has no place")?;
        finish.push((at, r));
    }
    for (vcn, lcn, len) in attr_runs(changed.get(&6).unwrap(), &attrs(changed.get(&6).unwrap()).into_iter().find(|a| a.kind == 0x80).unwrap()) {
        let Some(l) = lcn else { continue };
        // Whole clusters: the bytes past the bitmap's length are zeros, as NTFS keeps them.
        let from = (vcn * cluster) as usize;
        let to = ((vcn + len) * cluster) as usize;
        if from < nb.len() {
            let mut piece = nb[from..to.min(nb.len())].to_vec();
            piece.resize(to - from, 0);
            finish.push((l * cluster, piece));
        }
    }
    // Boot sectors: the new size, and the file table and mirror where they start now.
    let mut nboot = view.read(0, bps as usize)?;
    put64(&mut nboot, 40, new_sectors);
    put64(&mut nboot, 48, mft_now.first().and_then(|r| r.1).unwrap_or(mft_lcn));
    put64(&mut nboot, 56, mirr_runs.first().and_then(|r| r.1).unwrap_or(le64(&boot, 56)));
    finish.push((new_sectors * bps, nboot.clone()));
    finish.push((0, nboot));

    Ok(Ok(Remap { cluster, cut, moves, taken, finish, files_moved }))
}

/// The one pass: every chunk of the partition read once from the archive and written
/// to its place (or its new place), then the file system's own records. `dest` is
/// where the partition starts on `target`. Returns the bytes written.
pub fn write(
    a: &mut Archive,
    idx: &[IndexEntry],
    f: &Fit,
    r: &Remap,
    target: &dyn Device,
    verify: bool,
    progress: &mut dyn FnMut(u64, u64),
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<u64, String> {
    let mut chunks: Vec<&IndexEntry> = idx.iter().filter(|e| e.prelude.part == f.part).collect();
    chunks.sort_by_key(|e| e.at);
    let total: u64 = chunks.iter().map(|e| u64::from(e.prelude.length)).sum();
    let mut done = 0;
    let mut written = 0;
    let cl = r.cluster;
    let end = r.cut * cl;
    let mut put = |at: u64, data: &[u8]| -> Result<(), String> {
        let to = f.offset + at;
        target.write_at(to, data).map_err(|e| format!("Writing the destination at byte {to} ({} MB) failed: {e}.{}", to >> 20, crate::storage::device::hardware_hint(&e)))?;
        if verify {
            let back = target.read_vec(to, data.len()).map_err(|e| format!("Reading the destination back failed: {e}"))?;
            if back != data {
                return Err(format!("Partition {} read back differently at byte {to}.", f.number));
            }
        }
        written += data.len() as u64;
        Ok(())
    };
    for e in chunks {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("Cancelled. The destination is incomplete.".into());
        }
        let data = a.read_chunk(e)?;
        let s = e.prelude.source - f.offset;
        let e_end = s + data.len() as u64;
        // Below the new end: in place, except where moved clusters now go.
        if s < end {
            let mut x = s;
            let stop = e_end.min(end);
            let first = r.taken.partition_point(|t| (t.0 + t.1) * cl <= x);
            for t in &r.taken[first..] {
                let (ts, te) = (t.0 * cl, (t.0 + t.1) * cl);
                if ts >= stop {
                    break;
                }
                if ts > x {
                    put(x, &data[(x - s) as usize..(ts - s) as usize])?;
                }
                x = x.max(te);
            }
            if x < stop {
                put(x, &data[(x - s) as usize..(stop - s) as usize])?;
            }
        }
        // Past it: only what was in use, to its new place.
        if e_end > end {
            let from = s.max(end);
            let first = r.moves.partition_point(|m| (m.0 + m.2) * cl <= from);
            for m in &r.moves[first..] {
                let (ms, me) = (m.0 * cl, (m.0 + m.2) * cl);
                if ms >= e_end {
                    break;
                }
                let (x, y) = (ms.max(from), me.min(e_end));
                if x < y {
                    put(m.1 * cl + (x - ms), &data[(x - s) as usize..(y - s) as usize])?;
                }
            }
        }
        done += data.len() as u64;
        progress(done, total);
    }
    target.flush().map_err(|e| e.to_string())?;
    for (at, bytes) in &r.finish {
        put(*at, bytes)?;
    }
    target.flush().map_err(|e| e.to_string())?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_pairs_round_trip() {
        let runs = vec![(0, Some(786_432), 64), (64, None, 16), (80, Some(12), 1), (81, Some(40_000_000_000), 300)];
        assert_eq!(crate::volresize::runs(&encode(&runs), 0), runs);
    }

    #[test]
    fn clusters_past_the_end_follow_their_moves() {
        let runs = vec![(0, Some(10), 5), (5, Some(98), 6)];
        let moves = vec![(100, 20, 2), (102, 50, 2)];
        // 98, 99 stay; 100, 101 go to 20, 21; 102, 103 to 50, 51.
        assert_eq!(remap(&runs, 100, &moves).unwrap(), vec![(0, Some(10), 5), (5, Some(98), 2), (7, Some(20), 2), (9, Some(50), 2)]);
        assert!(remap(&[(0, Some(200), 1)], 100, &moves).is_err());
    }

    #[test]
    fn a_record_takes_longer_mapping_pairs_or_says_it_cannot() {
        // A record with one non-resident attribute, then the end marker.
        let mut r = vec![0u8; 1024];
        r[..4].copy_from_slice(b"FILE");
        put16(&mut r, 20, 56);
        put32(&mut r, 28, 1024);
        let at = 56;
        put32(&mut r, at, 0x80);
        r[at + 8] = 1;
        put16(&mut r, at + 32, 64);
        let pairs = encode(&[(0, Some(100), 10)]);
        r[at + 64..at + 64 + pairs.len()].copy_from_slice(&pairs);
        let len = (64 + pairs.len()).div_ceil(8) * 8;
        put32(&mut r, at + 4, len as u64);
        put32(&mut r, at + len, 0xFFFF_FFFF);
        put32(&mut r, 24, (at + len + 8) as u64);

        let new = vec![(0, Some(100), 3), (3, Some(5_000_000), 4), (7, Some(7), 3)];
        rewrite(&mut r, at, &new, None).unwrap();
        let a = attrs(&r);
        assert_eq!(a.len(), 1);
        assert_eq!(attr_runs(&r, &a[0]), new);
        let used = le32(&r, 24) as usize;
        assert_eq!(le32(&r, used - 8), 0xFFFF_FFFF);

        let many: Vec<Run> = (0..400).map(|i| (i, Some(1_000_000 + 7 * i), 1)).collect();
        assert!(rewrite(&mut r, at, &many, None).is_err());
    }

    #[test]
    fn bit_ranges() {
        let bits = [0b0000_0110u8, 0xFF, 0x00, 0x80];
        assert_eq!(ranges(&bits, 0, 32, true), vec![(1, 2), (8, 8), (31, 1)]);
        assert_eq!(ranges(&bits, 0, 32, false), vec![(0, 1), (3, 5), (16, 15)]);
    }
}
