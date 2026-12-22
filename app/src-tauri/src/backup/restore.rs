//! Restoring from an archive onto a device: the whole disk, chosen partitions into
//! existing partitions, or only the disk layout.
//!
//! Every check is made before the first write: the destination's size and sector size
//! against what the archive needs, and each chunk's place inside the destination. Data
//! is written in archive order, each chunk authenticated and hash-checked first, and a
//! journal callback gets the count of chunks written after each flush, so an
//! interrupted restore can continue (after `check_written` confirms the destination
//! still holds them) instead of starting over.
use super::archive::Archive;
use super::format::{IndexEntry, NO_PART};
use super::manifest::{Manifest, Method};
use crate::storage::device::Device;
use crate::storage::fs::{self, FsKind, Part};
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq)]
pub struct Mapping {
    /// The partition in the archive (its `index`).
    pub part: u16,
    /// Where it goes on the destination: an existing partition's offset and length.
    pub dest_offset: u64,
    pub dest_length: u64,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq)]
#[serde(tag = "scope", rename_all = "kebab-case")]
pub enum Scope {
    /// The whole disk at the same offsets: table, partitions, boot areas.
    Disk { new_identity: bool },
    /// Chosen partitions into existing partitions of the destination.
    Partitions { map: Vec<Mapping> },
    /// Only the partition table and the areas outside partitions.
    LayoutOnly { new_identity: bool },
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Write1 {
    pub entry: IndexEntry,
    pub dest: u64,
}

/// A whole-disk restore onto a disk smaller than the original: the largest NTFS
/// partition is shrunk to fit (in a temporary virtual disk first, by NTFS itself), and
/// the partitions after it move up to end just before the destination's end. The disk
/// and partition IDs stay, and Windows finds its partitions by those (GPT), so moving
/// them keeps it starting.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Default)]
pub struct Fit {
    /// The partition that shrinks (archive index), its number, place and sizes.
    pub part: u16,
    pub number: u32,
    pub offset: u64,
    pub old_length: u64,
    pub new_length: u64,
    /// Bytes of that partition's data in the archive (what has to fit).
    pub used: u64,
    /// Every partition's place: (archive index, original offset, offset on the
    /// destination, length there).
    pub places: Vec<(u16, u64, u64, u64)>,
}

impl Fit {
    pub fn place(&self, part: u16) -> Option<(u64, u64)> {
        self.places.iter().find(|p| p.0 == part).map(|p| (p.2, p.3))
    }
}

const MIB: u64 = 1 << 20;

/// Plans how the archive's partitions fit a smaller destination, or says why not.
pub fn fit(m: &Manifest, index: &[IndexEntry], dest_size: u64, sector: u64) -> Result<Fit, String> {
    let need = last_partition_end(m) + 34 * sector;
    let too_small = format!("The destination ({} MB) is smaller than the backed-up partition layout ({} MB)", dest_size >> 20, need.div_ceil(MIB));
    if m.source.style != "GPT" {
        return Err(format!("{too_small}. Fitting partitions onto a smaller disk is done for GPT disks only; this backup is of an {} disk.", m.source.style));
    }
    let mut parts: Vec<_> = m.partitions.iter().collect();
    parts.sort_by_key(|p| p.offset);
    let cand = parts
        .iter()
        .filter(|p| FsKind::from_name(&p.fs) == FsKind::Ntfs && p.method == Method::UsedSpace)
        .max_by_key(|p| p.length)
        .ok_or_else(|| format!("{too_small}, and it has no NTFS partition that could be made smaller."))?;
    let used: u64 = index.iter().filter(|e| e.prelude.part == cand.index).map(|e| u64::from(e.prelude.length)).sum();
    // The partitions after it keep their sizes and move to the end, in their order.
    let end = (dest_size.saturating_sub(34 * sector)) / MIB * MIB;
    let mut at = end;
    let mut places = Vec::new();
    for p in parts.iter().rev().filter(|p| p.offset > cand.offset) {
        if p.length > at {
            return Err(format!("{too_small}."));
        }
        at = (at - p.length) / MIB * MIB;
        places.push((p.index, p.offset, at, p.length));
    }
    for p in parts.iter().filter(|p| p.offset < cand.offset) {
        if p.offset + p.length > cand.offset {
            return Err(format!("{too_small}: its partitions overlap."));
        }
        places.push((p.index, p.offset, p.offset, p.length));
    }
    let room = at.saturating_sub(cand.offset) / MIB * MIB;
    // NTFS needs room beyond the data it holds: its file table grows, files move.
    let wanted = used + (used / 10).max((1u64 << 30).min(cand.length / 4));
    if room < wanted {
        let others = parts.iter().filter(|p| p.index != cand.index).map(|p| p.length).sum::<u64>();
        return Err(format!(
            "{too_small}. Partition {} (NTFS) holds about {} MB of data and needs at least {} MB; with the other partitions ({} MB) only {} MB is left for it. Use a disk of at least {} MB.",
            cand.number,
            used >> 20,
            wanted.div_ceil(MIB),
            others >> 20,
            room >> 20,
            (cand.offset + wanted + others + 34 * sector + 8 * MIB).div_ceil(MIB)
        ));
    }
    if room >= cand.length {
        return Err(format!("{too_small}."));
    }
    places.push((cand.index, cand.offset, cand.offset, room));
    places.sort_by_key(|p| p.2);
    Ok(Fit { part: cand.index, number: cand.number, offset: cand.offset, old_length: cand.length, new_length: room, used, places })
}

#[derive(Clone, Debug, serde::Serialize, Default)]
pub struct RestorePlan {
    pub writes: Vec<Write1>,
    pub bytes: u64,
    /// Disk-level chunks past the destination's end (the old backup GPT): the table is
    /// rebuilt for the destination instead.
    pub skipped: u64,
    pub warnings: Vec<String>,
    /// Partitions whose boot sector records its start and must be updated: (archive
    /// partition, new offset, old offset, file system size, kind name).
    pub patches: Vec<(u16, u64, u64, u64, String)>,
    pub finish_table: bool,
    pub new_identity: bool,
    /// Set when the destination is smaller than the original layout (see `Fit`): the
    /// shrinking partition is not in `writes`; the caller copies it in.
    pub fit: Option<Fit>,
    /// Zeroed before the first write: the destination's old partition table, or the
    /// old boot sector of each target partition. With these gone, and the archive's own
    /// table and boot chunks written last, a restore that stops partway leaves nothing
    /// Windows would recognise and mount (and write to) in a half-written state.
    pub clear: Vec<(u64, u64)>,
}

impl serde::Serialize for IndexEntry {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("IndexEntry", 4)?;
        st.serialize_field("seq", &self.seq)?;
        st.serialize_field("source", &self.prelude.source)?;
        st.serialize_field("length", &self.prelude.length)?;
        st.serialize_field("part", &self.prelude.part)?;
        st.end()
    }
}

fn last_partition_end(m: &Manifest) -> u64 {
    m.partitions.iter().map(|p| p.offset + p.length).max().unwrap_or(0)
}

/// Checks the restore against the destination's size and sector size, and lists every
/// write. Nothing is written here.
pub fn plan(m: &Manifest, index: &[IndexEntry], scope: &Scope, dest_size: u64, dest_sector: u64) -> Result<RestorePlan, String> {
    let mut p = RestorePlan::default();
    if m.kind == "files" {
        return Err("This archive holds files, not a disk image: restore its files instead.".into());
    }
    let src_sector = m.source.logical_sector.max(512);
    match scope {
        Scope::Disk { new_identity } | Scope::LayoutOnly { new_identity } => {
            let layout_only = matches!(scope, Scope::LayoutOnly { .. });
            if dest_sector != src_sector {
                return Err(format!(
                    "The destination has {dest_sector}-byte sectors and the backed-up disk {src_sector}-byte sectors. The partition table counts in sectors, so a whole-disk restore needs the same sector size. Restore single partitions instead (where their file systems allow it)."
                ));
            }
            if m.kind != "disk" {
                return Err("This archive holds chosen partitions, not a whole disk. Restore its partitions into existing partitions instead.".into());
            }
            let need = last_partition_end(m) + if m.source.style == "GPT" { 34 * dest_sector } else { 0 };
            if dest_size < need {
                if layout_only {
                    return Err(format!("The destination ({} MB) is smaller than the backed-up partitions need ({} MB).", dest_size >> 20, need.div_ceil(MIB)));
                }
                return plan_fit(m, index, dest_size, dest_sector, *new_identity);
            }
            if dest_size > m.source.size {
                p.warnings.push(format!(
                    "The destination is {} MB larger than the original disk. The partitions keep their original sizes; the extra space stays free (you can extend a partition afterwards in the Partitions tab).",
                    (dest_size - m.source.size) >> 20
                ));
            } else if dest_size < m.source.size {
                p.warnings.push("The destination is smaller than the original disk, but every partition fits; the backup partition table is rebuilt at the destination's end.".into());
            }
            for e in index {
                let disk_level = e.prelude.part == NO_PART;
                if layout_only && !disk_level {
                    continue;
                }
                let end = e.prelude.source + u64::from(e.prelude.length);
                if end > dest_size {
                    if disk_level && e.prelude.source >= last_partition_end(m) {
                        p.skipped += u64::from(e.prelude.length);
                        continue;
                    }
                    return Err("Archived data lies past the end of the destination.".into());
                }
                p.bytes += u64::from(e.prelude.length);
                p.writes.push(Write1 { entry: *e, dest: e.prelude.source });
            }
            for part in &m.partitions {
                // Part of the partition is in the archive as zeros on purpose: say so before it is written.
                if part.method != Method::Excluded && !layout_only {
                    p.warnings.extend(part.exclusion_warning());
                }
                if part.method == Method::Excluded && !layout_only {
                    p.warnings.push(format!(
                        "Partition {} was not backed up (excluded). Its table entry is restored, but it will hold whatever the destination had there: format or delete it afterwards.",
                        part.number
                    ));
                }
            }
            if layout_only {
                p.warnings.push("Only the partition table and boot areas are restored. The partitions will not contain valid file systems until their data is restored.".into());
            }
            p.finish_table = true;
            p.new_identity = *new_identity;
        }
        Scope::Partitions { map } => {
            if map.is_empty() {
                return Err("Choose at least one partition to restore.".into());
            }
            let mut taken: Vec<(u64, u64)> = Vec::new();
            for mp in map {
                let part = m.part(mp.part).ok_or("The archive has no such partition.")?;
                if part.method == Method::Excluded {
                    return Err(format!("Partition {} was not backed up, so it cannot be restored.", part.number));
                }
                let needed = if part.method == Method::UsedSpace && part.fs_size > 0 { part.fs_size } else { part.length };
                if mp.dest_length < needed {
                    return Err(format!(
                        "The destination partition ({} MB) is smaller than partition {} needs ({} MB).",
                        mp.dest_length >> 20,
                        part.number,
                        needed.div_ceil(1 << 20)
                    ));
                }
                if mp.dest_offset % dest_sector != 0 || mp.dest_offset + mp.dest_length > dest_size {
                    return Err("The destination partition is outside the destination disk.".into());
                }
                let fs_sector = if part.fs_sector > 0 { part.fs_sector } else { src_sector };
                if dest_sector > fs_sector {
                    return Err(format!(
                        "Partition {}'s file system was made for {fs_sector}-byte sectors; the destination has {dest_sector}-byte sectors, and Windows does not open such a file system there.",
                        part.number
                    ));
                }
                if taken.iter().any(|(o, l)| mp.dest_offset < o + l && *o < mp.dest_offset + mp.dest_length) {
                    return Err("Two partitions would be restored onto the same place.".into());
                }
                taken.push((mp.dest_offset, mp.dest_length));
                p.warnings.extend(part.exclusion_warning());
                for e in index.iter().filter(|e| e.prelude.part == mp.part) {
                    let rel = e.prelude.source.checked_sub(part.offset).ok_or("A chunk lies before its partition.")?;
                    let end = rel + u64::from(e.prelude.length);
                    if end > mp.dest_length {
                        // Only the tail past the file system (backup boot sector area) may
                        // not fit, when restoring into a partition the exact size of the
                        // file system.
                        if part.fs_size > 0 && rel >= part.fs_size {
                            p.skipped += u64::from(e.prelude.length);
                            continue;
                        }
                        return Err("Partition data would not fit the destination partition.".into());
                    }
                    p.bytes += u64::from(e.prelude.length);
                    p.writes.push(Write1 { entry: *e, dest: mp.dest_offset + rel });
                }
                if mp.dest_offset != part.offset && matches!(FsKind::from_name(&part.fs), FsKind::Ntfs | FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 | FsKind::ExFat) {
                    p.patches.push((mp.part, mp.dest_offset, part.offset, part.fs_size.max(1), part.fs.clone()));
                }
                if mp.dest_length > needed && FsKind::from_name(&part.fs) == FsKind::Ntfs {
                    p.warnings.push(format!(
                        "The destination partition is {} MB larger than partition {}'s file system; NTFS can be extended into it afterwards in the Partitions tab.",
                        (mp.dest_length - needed) >> 20,
                        part.number
                    ));
                }
            }
        }
    }
    // Writes in archive order (the archive is read front to back), except what makes
    // the destination recognisable, which goes last: the disk's table areas, or each
    // partition's first chunk (its boot sector).
    let late: Box<dyn Fn(&Write1) -> bool> = match scope {
        Scope::Partitions { map } => {
            let starts: Vec<u64> = map.iter().map(|x| x.dest_offset).collect();
            Box::new(move |w: &Write1| starts.iter().any(|s| w.dest <= *s && *s < w.dest + u64::from(w.entry.prelude.length)))
        }
        _ => Box::new(|w: &Write1| w.entry.prelude.part == NO_PART),
    };
    p.writes.sort_by_key(|w| (late(w), w.entry.at));
    let wipe = dest_sector.max(4096);
    p.clear = match scope {
        Scope::Partitions { map } => map.iter().map(|x| (x.dest_offset, wipe.min(x.dest_length))).collect(),
        _ => {
            let table = (34 * dest_sector).min(dest_size);
            vec![(0, table), (dest_size - (33 * dest_sector).min(dest_size), (33 * dest_sector).min(dest_size))]
        }
    };
    Ok(p)
}

/// The plan for a restore onto a smaller disk: the areas before the shrinking
/// partition at their places, every other partition at its place from `fit`.
fn plan_fit(m: &Manifest, index: &[IndexEntry], dest_size: u64, dest_sector: u64, new_identity: bool) -> Result<RestorePlan, String> {
    let f = fit(m, index, dest_size, dest_sector)?;
    let mut p = RestorePlan { finish_table: true, new_identity, ..Default::default() };
    for e in index {
        let len = u64::from(e.prelude.length);
        if e.prelude.part == NO_PART {
            // The table and the gaps before the shrinking partition; past it, the
            // partitions are in other places.
            if e.prelude.source + len <= f.offset {
                p.bytes += len;
                p.writes.push(Write1 { entry: *e, dest: e.prelude.source });
            } else {
                p.skipped += len;
            }
            continue;
        }
        if e.prelude.part == f.part {
            continue;
        }
        let part = m.part(e.prelude.part).ok_or("A chunk names a partition the archive does not have.")?;
        let (to, length) = f.place(part.index).ok_or("A partition has no place on the destination.")?;
        let rel = e.prelude.source.checked_sub(part.offset).ok_or("A chunk lies before its partition.")?;
        if rel + len > length {
            return Err("Partition data would not fit the destination partition.".into());
        }
        p.bytes += len;
        p.writes.push(Write1 { entry: *e, dest: to + rel });
    }
    for part in &m.partitions {
        let (to, _) = f.place(part.index).unwrap_or((part.offset, 0));
        if part.index != f.part && part.method != Method::Excluded && to != part.offset
            && matches!(FsKind::from_name(&part.fs), FsKind::Ntfs | FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 | FsKind::ExFat)
        {
            p.patches.push((part.index, to, part.offset, part.fs_size.max(1), part.fs.clone()));
        }
        if part.method != Method::Excluded {
            p.warnings.extend(part.exclusion_warning());
        }
        if part.method == Method::Excluded {
            p.warnings.push(format!("Partition {} was not backed up (excluded). Its table entry is restored, but it will hold whatever the destination had there.", part.number));
        }
    }
    p.warnings.push(format!(
        "The destination is smaller than the original disk ({} MB), so partition {} (NTFS, about {} MB of data) is made smaller while restoring: from {} MB to {} MB. Data past the new end moves into free space below it and NTFS's records are updated. If its layout cannot be mapped that way, NTFS shrinks a temporary copy next to the archive instead (about {} MB free needed there; deleted afterwards). {}",
        m.source.size >> 20,
        f.number,
        f.used >> 20,
        f.old_length >> 20,
        f.new_length >> 20,
        (f.used + (1 << 30)) >> 20,
        if f.places.iter().any(|(_, from, to, _)| from != to) {
            "The partitions after it move up to fit; the disk and partition IDs stay, so Windows finds them."
        } else {
            "No other partition moves."
        }
    ));
    let late = |w: &Write1| w.entry.prelude.part == NO_PART;
    p.writes.sort_by_key(|w| (late(w), w.entry.at));
    let table = (34 * dest_sector).min(dest_size);
    p.clear = vec![(0, table), (dest_size - table, table)];
    p.fit = Some(f);
    Ok(p)
}

/// A `Device` as Read + Write + Seek, for the clone engine's table fix-up.
pub struct DevRw<'a> {
    pub dev: &'a dyn Device,
    pub pos: u64,
}
impl Read for DevRw<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = (self.dev.len().saturating_sub(self.pos) as usize).min(buf.len());
        let data = self.dev.read_span(self.pos, n)?;
        buf[..n].copy_from_slice(&data);
        self.pos += n as u64;
        Ok(n)
    }
}
impl Write for DevRw<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        crate::storage::fs::write_span(self.dev, self.pos, buf).map_err(std::io::Error::other)?;
        self.pos += buf.len() as u64;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.dev.flush()
    }
}
impl Seek for DevRw<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        if let SeekFrom::Start(p) = to {
            self.pos = p;
            Ok(p)
        } else {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, Default)]
pub struct Done {
    pub written: u64,
    pub chunks: usize,
    pub table: String,
    pub patched: Vec<String>,
    /// The disk ID given to the destination, if a new one was given.
    pub new_id: Option<String>,
}

/// Writes the plan's chunks from `first` on, then the table fix-up and boot sector
/// updates. `checkpoint(n)` is called after each flush with the chunks written.
pub fn execute(
    a: &mut Archive,
    plan: &RestorePlan,
    target: &dyn Device,
    first: usize,
    new_id: Option<[u8; 16]>,
    progress: &mut dyn FnMut(u64, u64),
    checkpoint: &mut dyn FnMut(usize),
    cancel: &AtomicBool,
) -> Result<Done, String> {
    let mut done = Done::default();
    let mut since = std::time::Instant::now();
    let total = plan.bytes;
    let mut bytes: u64 = plan.writes[..first.min(plan.writes.len())].iter().map(|w| u64::from(w.entry.prelude.length)).sum();
    if first == 0 {
        for (at, len) in &plan.clear {
            target.write_at(*at, &vec![0u8; *len as usize]).map_err(|e| format!("Clearing the destination's old layout at byte {at} failed: {e}.{}", crate::storage::device::hardware_hint(&e)))?;
        }
        target.flush().map_err(|e| e.to_string())?;
    }
    // Decoding (authentication, decompression, hashing) runs on a worker thread while
    // this thread writes: a bounded hand-over of a few chunks.
    let (tx, rx) = std::sync::mpsc::sync_channel::<Result<(usize, Vec<u8>), String>>(4);
    std::thread::scope(|s| -> Result<(), String> {
        // Owned here, so stopping early (an error or a cancel) drops it and the decoder,
        // perhaps waiting to hand over a chunk, gets an error instead of waiting forever.
        let rx = rx;
        let writes = &plan.writes;
        let a = &mut *a;
        s.spawn(move || {
            for (i, w) in writes.iter().enumerate().skip(first) {
                if cancel.load(Relaxed) {
                    return;
                }
                let r = a.read_chunk(&w.entry).map(|d| (i, d));
                let stop = r.is_err();
                if tx.send(r).is_err() || stop {
                    return;
                }
            }
        });
        let mut written = first;
        // When stopping early, what was written is flushed and recorded, so a later
        // continuation reads it back and goes on after it.
        for r in rx.iter() {
            if cancel.load(Relaxed) {
                return stopped(target, first, written, &mut *checkpoint, "Cancelled. The destination is incomplete.".into());
            }
            let (i, data) = match r {
                Ok(x) => x,
                Err(e) => return stopped(target, first, written, &mut *checkpoint, format!("The archive could not be read: {e} Nothing after this chunk was written.")),
            };
            let w = &writes[i];
            if let Err(e) = target.write_at(w.dest, &data) {
                return stopped(target, first, written, &mut *checkpoint, format!("Writing the destination at byte {} ({} MB) failed: {e}.{}", w.dest, w.dest >> 20, crate::storage::device::hardware_hint(&e)));
            }
            bytes += data.len() as u64;
            written = i + 1;
            done.chunks = written;
            progress(bytes, total);
            if since.elapsed().as_secs() >= 2 {
                target.flush().map_err(|e| e.to_string())?;
                checkpoint(written);
                since = std::time::Instant::now();
            }
        }
        Ok(())
    })?;
    if done.chunks < plan.writes.len() && first < plan.writes.len() {
        if cancel.load(Relaxed) {
            return Err("Cancelled. The destination is incomplete.".into());
        }
        return Err("The restore stopped before every chunk was written.".into());
    }
    done.chunks = plan.writes.len();
    target.flush().map_err(|e| e.to_string())?;
    checkpoint(plan.writes.len());
    done.written = bytes;

    if plan.finish_table {
        let mut rw = DevRw { dev: target, pos: 0 };
        if let Some(f) = &plan.fit {
            let sector = target.sector();
            let moves: Vec<(u64, u64, u64)> = f.places.iter().map(|(_, from, to, len)| (from / sector, to / sector, len / sector)).collect();
            crate::clone::move_entries(&mut rw, sector, &moves).map_err(|e| format!("Placing the partitions failed: {e}"))?;
        }
        let before = crate::clone::saved_ids(&mut rw, target.sector());
        let t = crate::clone::finish(&mut rw, target.sector(), target.len(), new_id, None).map_err(|e| format!("Rebuilding the partition table failed: {e}"))?;
        done.table = format!("{t:?}");
        if let Some(id) = new_id {
            done.new_id = Some(crate::storage::table::guid(&id));
            // Windows' boot settings name the disk and its partitions by these IDs.
            let after = crate::clone::saved_ids(&mut rw, target.sector());
            let notes = crate::bootfix::retarget(&mut rw, target.sector(), &before, &after).map_err(|e| format!("Updating the boot settings for the new disk IDs failed: {e}"))?;
            done.patched.extend(notes);
        }
    }
    for (_, new, old, size, kind) in &plan.patches {
        let k = FsKind::from_name(kind);
        fs::patch_start(target, *new, *old, *size, k)?;
        done.patched.push(format!("{kind} at {} MB: boot sector updated for its new place", new >> 20));
    }
    target.flush().map_err(|e| e.to_string())?;
    Ok(done)
}

fn stopped(target: &dyn Device, first: usize, written: usize, checkpoint: &mut dyn FnMut(usize), why: String) -> Result<(), String> {
    if written > first && target.flush().is_ok() {
        checkpoint(written);
    }
    Err(why)
}

/// Before resuming: are the first `n` chunks of the plan still on the destination, as
/// written? Reads them back and compares hashes.
pub fn check_written(plan: &RestorePlan, target: &dyn Device, n: usize, cancel: &AtomicBool) -> Result<(), String> {
    for w in plan.writes.iter().take(n) {
        if cancel.load(Relaxed) {
            return Err("Cancelled.".into());
        }
        let data = target.read_vec(w.dest, w.entry.prelude.length as usize).map_err(|e| e.to_string())?;
        if blake3::hash(&data).as_bytes() != &w.entry.prelude.hash {
            return Err(format!(
                "The destination changed since the restore was interrupted (data at byte {} differs). It cannot be resumed; start a fresh restore.",
                w.dest
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, Default)]
pub struct Verification {
    pub data_checked: u64,
    pub data_mismatches: Vec<u64>,
    /// Chunks not compared because the table fix-up or a boot sector update changes
    /// them on purpose; the table and file systems are checked instead.
    pub data_skipped: u64,
    pub table: Option<String>,
    pub table_ok: bool,
    pub filesystems: Vec<(u32, String, bool, String)>,
    pub level: String,
}

/// After a restore: every written chunk read back and compared, the partition table
/// read and compared with the archive's, and each restored file system validated.
pub fn verify(m: &Manifest, plan: &RestorePlan, target: &dyn Device, scope: &Scope, cancel: &AtomicBool, progress: &mut dyn FnMut(u64, u64)) -> Result<Verification, String> {
    let mut v = Verification::default();
    let s = target.sector();
    // Regions changed on purpose after the data was written.
    let mut changed: Vec<(u64, u64)> = Vec::new();
    if plan.finish_table {
        changed.push((0, 34 * s));
        changed.push((target.len().saturating_sub(34 * s), 34 * s));
        if m.source.size > 34 * s {
            changed.push((m.source.size - 34 * s, 34 * s));
        }
    }
    for (_, new, _, _, _) in &plan.patches {
        changed.push((*new, 64 * 1024)); // boot region (exFAT: 24 sectors of up to 4 KiB)
        changed.push((*new, 0));
    }
    // A new identity rewrites the IDs inside Windows' boot settings (see `bootfix`).
    if plan.finish_table && plan.new_identity {
        changed.extend(crate::bootfix::store_extents(&mut DevRw { dev: target, pos: 0 }, s));
    }
    let mut done = 0;
    for w in &plan.writes {
        if cancel.load(Relaxed) {
            return Err("Cancelled.".into());
        }
        let len = u64::from(w.entry.prelude.length);
        let touched = changed.iter().any(|(o, l)| w.dest < o + l && *o < w.dest + len);
        if touched {
            v.data_skipped += len;
            continue;
        }
        let data = target.read_vec(w.dest, len as usize).map_err(|e| e.to_string())?;
        if blake3::hash(&data).as_bytes() != &w.entry.prelude.hash {
            // NTFS keeps its start field in the backup boot sector too, at its end.
            let patched_backup = plan.patches.iter().any(|(_, new, _, size, _)| w.dest <= new + size && new + size < w.dest + len + 4096);
            if patched_backup {
                v.data_skipped += len;
            } else {
                v.data_mismatches.push(w.dest);
            }
        } else {
            v.data_checked += len;
        }
        done += len;
        progress(done, plan.bytes);
    }
    if plan.finish_table {
        let t = crate::storage::table::read_table(target).map_err(|e| e.to_string())?;
        let mut problems: Vec<String> = t.issues.iter().filter(|i| i.severity == crate::storage::Severity::Error).map(|i| i.message.clone()).collect();
        for p in &m.partitions {
            let (offset, length) = plan.fit.as_ref().and_then(|f| f.place(p.index)).unwrap_or((p.offset, p.length));
            if !t.entries.iter().any(|e| e.offset == offset && e.length == length) {
                problems.push(format!("partition {} is not in the restored table at {} MB", p.number, offset >> 20));
            }
        }
        v.table_ok = problems.is_empty() && format!("{:?}", t.style).eq_ignore_ascii_case(&m.source.style);
        let places = if plan.fit.is_some() { "every partition at its planned place" } else { "every partition at its original place" };
        v.table = Some(if problems.is_empty() { format!("{:?} table valid; {places}", t.style) } else { problems.join("; ") });
    }
    let targets: Vec<(u16, u64, u64)> = match scope {
        Scope::Disk { .. } => m
            .partitions
            .iter()
            .filter(|p| p.method != Method::Excluded)
            .map(|p| {
                let (o, l) = plan.fit.as_ref().and_then(|f| f.place(p.index)).unwrap_or((p.offset, p.length));
                (p.index, o, l)
            })
            .collect(),
        Scope::Partitions { map } => map.iter().map(|x| (x.part, x.dest_offset, x.dest_length)).collect(),
        Scope::LayoutOnly { .. } => vec![],
    };
    for (idx, off, len) in targets {
        let p = m.part(idx).unwrap();
        let want = FsKind::from_name(&p.fs);
        if want == FsKind::Unknown || want == FsKind::BitLocker {
            v.filesystems.push((p.number, p.fs.clone(), true, "not a file system this app validates; restored sector by sector".into()));
            continue;
        }
        let info = fs::analyze(&Part { dev: target, offset: off, length: len }, false, false);
        let errors: Vec<String> = info.issues.iter().filter(|i| i.severity == crate::storage::Severity::Error).map(|i| i.message.clone()).collect();
        let ok = info.kind == want && errors.is_empty();
        let note = if ok { format!("{} valid", info.kind.name()) } else if info.kind != want { format!("expected {}, found {}", p.fs, info.kind.name()) } else { errors.join("; ") };
        v.filesystems.push((p.number, p.fs.clone(), ok, note));
    }
    let all = v.data_mismatches.is_empty() && (!plan.finish_table || v.table_ok) && v.filesystems.iter().all(|f| f.2);
    v.level = if all {
        "Restored data read back and matched; partition table and file systems valid. Booting was not tested.".into()
    } else {
        "Verification FAILED: see the details.".into()
    };
    Ok(v)
}
