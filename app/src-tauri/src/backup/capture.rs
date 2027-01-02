//! What to capture, and the pipeline that captures it.
//!
//! The plan reuses the clone engine's used-space reading (`fastcopy::used_in_volume`),
//! the same code that decides what a "used space" clone copies: every cluster the file
//! system marks in use, its reserved and metadata regions, and the backup boot sector.
//! Anything it does not understand is captured sector by sector or, at the user's
//! choice, excluded and listed as excluded.
//!
//! The pipeline: `readers` threads read pieces in parallel (each with its own handle, so
//! the device sees that many requests at once), `workers` threads hash, compress and
//! seal them, and the calling thread writes them in order. Every queue is bounded, and
//! readers may run at most `window` pieces ahead of the writer, so memory stays within
//! about (window + workers) × chunk size whatever the speeds.
use super::archive::{Checkpoint, Writer};
use super::codec::{self, Compression};
use super::crypto::{self, Keys};
use super::format::{Kind, PRELUDE, Prelude, aad};
use super::manifest::{FileRange, Method, PartEntry};
use crate::storage::device::Device;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A stretch to capture: `length` bytes that belong at disk offset `offset`, read from
/// device `source` at `source_offset` (device 0 is the disk; others are snapshots).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub offset: u64,
    pub length: u64,
    pub part: u16,
    pub source: usize,
    pub source_offset: u64,
}

/// A `Device` as `Read + Seek`, for the clone engine's file system readers.
pub struct DevRead<'a> {
    pub dev: &'a dyn Device,
    pub pos: u64,
}

impl Read for DevRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = (self.dev.len().saturating_sub(self.pos) as usize).min(buf.len());
        if n == 0 {
            return Ok(0);
        }
        let data = self.dev.read_span(self.pos, n)?;
        buf[..n].copy_from_slice(&data);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for DevRead<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.pos = match to {
            SeekFrom::Start(p) => p,
            SeekFrom::Current(d) => self.pos.checked_add_signed(d).ok_or(std::io::ErrorKind::InvalidInput)?,
            SeekFrom::End(d) => self.dev.len().checked_add_signed(d).ok_or(std::io::ErrorKind::InvalidInput)?,
        };
        Ok(self.pos)
    }
}

/// The capture method the user picked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Choice {
    /// Used space where the file system is understood, every sector otherwise.
    Auto,
    UsedSpace,
    EverySector,
}

/// GPT types of disk groups this app does not interpret (dynamic disks, Storage Spaces).
const GROUP_TYPES: [(&str, &str); 3] = [
    ("5808C8AA-7E8F-42E0-85D2-E1E90434CFB3", "dynamic disk (LDM) metadata"),
    ("AF9B60A0-1431-4F62-BC68-3311714A69AD", "dynamic disk (LDM) data"),
    ("E75CAF8F-F680-4CEE-AFA3-B001E56EFC2D", "Storage Spaces"),
];

/// Decides how one partition is captured. `used` is its used space, from the clone
/// engine's reader, or None when it does not understand the file system.
pub fn decide(entry: &mut PartEntry, used: Option<&Vec<(u64, u64)>>, choice: Choice, raw_allowed: bool) {
    let group = GROUP_TYPES.iter().find(|(g, _)| entry.type_id.eq_ignore_ascii_case(g)).map(|(_, n)| *n)
        .or_else(|| (entry.type_id.eq_ignore_ascii_case("0x42")).then_some("dynamic disk (LDM)"));
    if let Some(g) = group {
        entry.notes.push(format!("Part of a {g}: captured sector by sector; this app does not interpret the disk group, and restoring it is not validated."));
    }
    entry.method = match (choice, used) {
        (Choice::EverySector, _) => Method::EverySector,
        (_, Some(_)) => Method::UsedSpace,
        (Choice::Auto, None) => {
            entry.notes.push(format!("{}: used space cannot be read, so every sector is captured.", entry.fs));
            Method::EverySector
        }
        (Choice::UsedSpace, None) if raw_allowed => {
            entry.notes.push(format!("{}: used-space capture is not supported, so every sector is captured (you allowed this).", entry.fs));
            Method::EverySector
        }
        (Choice::UsedSpace, None) => {
            entry.notes.push(format!("{}: used-space capture is not supported and raw capture was not allowed, so this partition is NOT in the archive.", entry.fs));
            Method::Excluded
        }
    };
}

/// Splits extents into pieces of at most `chunk` bytes, in order.
pub fn pieces(extents: &[Extent], chunk: u64) -> Vec<Extent> {
    let mut out = Vec::new();
    for e in extents {
        let mut done = 0;
        while done < e.length {
            let n = (e.length - done).min(chunk);
            // A file's pieces all carry the file's number; their place in it is source_offset.
            let offset = if e.part == super::files::FILE_PART { e.offset } else { e.offset + done };
            out.push(Extent { offset, length: n, part: e.part, source: e.source, source_offset: e.source_offset + done });
            done += n;
        }
    }
    out
}

pub fn plan_hash(pieces: &[Extent]) -> String {
    let mut h = blake3::Hasher::new();
    for p in pieces {
        for v in [p.offset, p.length, u64::from(p.part)] {
            h.update(&v.to_le_bytes());
        }
    }
    h.finalize().to_hex().to_string()
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct Performance {
    pub chunk_size: u32,
    /// Threads compressing and sealing.
    pub workers: usize,
    /// Reads in flight at once (each on its own handle).
    pub readers: usize,
    /// Pieces readers may run ahead of the writer.
    pub window: usize,
    /// Lower this process's CPU and I/O priority (Windows background mode).
    pub background: bool,
    /// Unreadable sectors: record and store zeros ("skip"), or stop ("stop").
    pub on_error: String,
}

impl Performance {
    /// Settings that fit the computer: workers one fewer than logical processors (at
    /// most 8), and a window that keeps memory near 64 × chunk at most and within a
    /// quarter of free memory.
    pub fn automatic(cpus: usize, free_memory: u64) -> Performance {
        let chunk: u32 = 4 << 20;
        let workers = cpus.saturating_sub(1).clamp(1, 8);
        let by_memory = (free_memory / 4 / u64::from(chunk)) as usize;
        let window = (workers * 4).min(64).min(by_memory.max(4)).max(workers + 2);
        Performance { chunk_size: chunk, workers, readers: 2, window, background: false, on_error: "skip".into() }
    }

    pub fn memory(&self) -> u64 {
        // Pieces held: the window, plus one being compressed per worker, plus a copy
        // each for the compressed form.
        (self.window as u64 + self.workers as u64 * 2) * u64::from(self.chunk_size)
    }

    pub fn check(&self) -> Result<(), String> {
        if !(1..=64).contains(&self.workers) || !(1..=16).contains(&self.readers) || self.window < self.workers + 1 || self.window > 1024 {
            return Err("The performance settings are out of range.".into());
        }
        if self.chunk_size < 64 * 1024 || self.chunk_size > super::format::MAX_CHUNK || self.chunk_size % 4096 != 0 {
            return Err("The chunk size must be 64 KiB to 64 MiB, in 4 KiB steps.".into());
        }
        Ok(())
    }
}

/// Live figures for the screen.
#[derive(Default)]
pub struct Stats {
    pub read: AtomicU64,
    pub original_written: AtomicU64,
    pub stored_written: AtomicU64,
    pub read_ns: AtomicU64,
    pub compress_ns: AtomicU64,
    pub seal_ns: AtomicU64,
    pub write_ns: AtomicU64,
    pub zero: AtomicU64,
    pub raw: AtomicU64,
    pub packed: AtomicU64,
    pub unreadable: Mutex<Vec<(u64, u64)>>,
    /// Those of them that are in files of a file backup, each with its file.
    pub unreadable_files: Mutex<Vec<FileRange>>,
}

/// Lists what of one piece could not be read. `bad` places each range at the piece's `offset`
/// plus its place in the piece. For a piece of a file that `offset` is the file's number, not a
/// place, so the file and the place in it are listed as well.
fn record_unreadable(stats: &Stats, piece: &Extent, bad: Vec<(u64, u64)>) {
    if bad.is_empty() {
        return;
    }
    if piece.part == super::files::FILE_PART {
        stats.unreadable_files.lock().unwrap().extend(bad.iter().map(|&(at, length)| FileRange { file: piece.offset, offset: piece.source_offset + (at - piece.offset), length }));
    }
    stats.unreadable.lock().unwrap().extend(bad);
}

/// Reads `buf.len()` bytes; on an error, reads in halves down to one sector and stores
/// zeros for sectors that still fail, listing them. Returns Err only when told to stop.
fn read_robust(dev: &dyn Device, at: u64, buf: &mut [u8], disk_at: u64, stop_on_error: bool, bad: &Mutex<Vec<(u64, u64)>>) -> Result<(), String> {
    if dev.read_at(at, buf).is_ok() {
        return Ok(());
    }
    if stop_on_error {
        return Err(format!("A read error at byte {disk_at} of the source (stopping, as chosen)."));
    }
    let s = dev.sector().max(512) as usize;
    if buf.len() <= s {
        buf.fill(0);
        bad.lock().unwrap().push((disk_at, buf.len() as u64));
        return Ok(());
    }
    let half = (buf.len() / 2).div_ceil(s) * s;
    let (a, b) = buf.split_at_mut(half.min(buf.len()));
    read_robust(dev, at, a, disk_at, false, bad)?;
    if !b.is_empty() {
        read_robust(dev, at + half as u64, b, disk_at + half as u64, false, bad)?;
    }
    Ok(())
}

/// Reads again, for read-back, what the capture could read: like `read_robust`, in halves
/// down to one sector where a larger read fails. It stops at the first sector that still
/// fails and returns where that is in `buf`; nothing is stored as zeros in its place.
pub(super) fn read_again(dev: &dyn Device, at: u64, buf: &mut [u8]) -> Result<(), u64> {
    if dev.read_at(at, buf).is_ok() {
        return Ok(());
    }
    let s = dev.sector().max(512) as usize;
    if buf.len() <= s {
        return Err(0);
    }
    let half = (buf.len() / 2).div_ceil(s) * s;
    let (a, b) = buf.split_at_mut(half);
    read_again(dev, at, a)?;
    read_again(dev, at + half as u64, b).map_err(|within| half as u64 + within)
}

pub type Opener = Arc<dyn Fn(usize) -> Result<Box<dyn Device>, String> + Send + Sync>;

/// The source of a stretch that is stored as zeros on purpose: reading it gives zeros, from
/// no disk at all.
pub const ZERO_SOURCE: usize = usize::MAX;

pub struct ZeroDevice {
    pub length: u64,
    pub sector: u64,
}

impl Device for ZeroDevice {
    fn read_at(&self, _offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        buf.fill(0);
        Ok(())
    }
    fn write_at(&self, _offset: u64, _buf: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("nothing is written to a source"))
    }
    fn flush(&self) -> std::io::Result<()> {
        Ok(())
    }
    fn len(&self) -> u64 {
        self.length
    }
    fn sector(&self) -> u64 {
        self.sector
    }
}

/// `ranges` (sorted, not overlapping) without the parts that lie in `cut`.
pub fn subtract(ranges: &[(u64, u64)], cut: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for &(start, length) in ranges {
        let end = start + length;
        let mut at = start;
        for &(c, cl) in cut {
            let ce = c + cl;
            if ce <= at || c >= end {
                continue;
            }
            if c > at {
                out.push((at, c - at));
            }
            at = at.max(ce);
        }
        if at < end {
            out.push((at, end - at));
        }
    }
    out
}

/// The parts of `ranges` (sorted, not overlapping) that lie in `inside` (sorted, not overlapping).
pub fn intersect(ranges: &[(u64, u64)], inside: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for &(start, length) in ranges {
        for &(c, cl) in inside {
            let (from, to) = (start.max(c), (start + length).min(c + cl));
            if from < to {
                out.push((from, to - from));
            }
        }
    }
    out.sort_unstable();
    out
}

#[cfg(windows)]
fn background(on: bool) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> isize;
        fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    }
    if on {
        // THREAD_MODE_BACKGROUND_BEGIN: lower CPU, I/O and memory priority.
        unsafe { SetThreadPriority(GetCurrentThread(), 0x0001_0000) };
    }
}
#[cfg(not(windows))]
fn background(_: bool) {}

pub struct Run<'a> {
    pub pieces: &'a [Extent],
    /// Pieces already in the archive (a resumed backup starts after them).
    pub first: usize,
    /// Sequence number of piece 0 (the manifest is record 0).
    pub seq0: u64,
    pub open: Opener,
    pub perf: &'a Performance,
    pub compression: Compression,
    pub stats: Arc<Stats>,
    pub cancel: &'a AtomicBool,
}

/// Captures pieces `first..` into the writer. `checkpoint` is called with each durable
/// position and the number of pieces it covers.
pub fn run(w: &mut Writer, r: Run, checkpoint: &mut dyn FnMut(Checkpoint, usize)) -> Result<(), String> {
    let total = r.pieces.len();
    if r.first >= total {
        return Ok(());
    }
    let p = r.perf;
    let keys: Option<Arc<Keys>> = w.keys.clone();
    let id = w.archive_id();
    // Progress of the writer, so readers stay within the window.
    let written = Arc::new((Mutex::new(r.first), Condvar::new()));
    let next = Arc::new(AtomicU64::new(r.first as u64));
    let failed: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let (work_tx, work_rx) = sync_channel::<(usize, Vec<u8>)>(p.window);
    let work_rx = Arc::new(Mutex::new(work_rx));
    let (done_tx, done_rx) = sync_channel::<(usize, Prelude, u32, Vec<u8>)>(p.window);
    let stop = AtomicBool::new(false);

    std::thread::scope(|scope| -> Result<(), String> {
        for _ in 0..p.readers {
            let (work_tx, written, next, failed, stats) = (work_tx.clone(), written.clone(), next.clone(), failed.clone(), r.stats.clone());
            let open = r.open.clone();
            let (stop, cancel) = (&stop, r.cancel);
            scope.spawn(move || {
                background(p.background);
                let mut devs: BTreeMap<usize, Box<dyn Device>> = BTreeMap::new();
                loop {
                    let i = next.fetch_add(1, Relaxed) as usize;
                    if i >= total || stop.load(Relaxed) || cancel.load(Relaxed) {
                        return;
                    }
                    {
                        let (lock, cv) = &*written;
                        let mut w = lock.lock().unwrap();
                        while i >= *w + p.window && !stop.load(Relaxed) && !cancel.load(Relaxed) {
                            w = cv.wait_timeout(w, Duration::from_millis(100)).unwrap().0;
                        }
                    }
                    let piece = r.pieces[i];
                    let dev = match devs.get(&piece.source) {
                        Some(d) => d,
                        None => match open(piece.source) {
                            Ok(d) => devs.entry(piece.source).or_insert(d),
                            Err(e) => {
                                *failed.lock().unwrap() = Some(e);
                                stop.store(true, Relaxed);
                                return;
                            }
                        },
                    };
                    let mut buf = vec![0u8; piece.length as usize];
                    let t = Instant::now();
                    let bad = Mutex::new(Vec::new());
                    if let Err(e) = read_robust(dev.as_ref(), piece.source_offset, &mut buf, piece.offset, p.on_error == "stop", &bad) {
                        *failed.lock().unwrap() = Some(e);
                        stop.store(true, Relaxed);
                        return;
                    }
                    record_unreadable(&stats, &piece, bad.into_inner().unwrap_or_else(|e| e.into_inner()));
                    stats.read_ns.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
                    stats.read.fetch_add(piece.length, Relaxed);
                    if work_tx.send((i, buf)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(work_tx);
        for _ in 0..p.workers {
            let (work_rx, done_tx, keys, stats) = (work_rx.clone(), done_tx.clone(), keys.clone(), r.stats.clone());
            let compression = r.compression;
            let pieces = r.pieces;
            let seq0 = r.seq0;
            scope.spawn(move || {
                background(p.background);
                loop {
                    let Ok((i, data)) = work_rx.lock().unwrap().recv() else { return };
                    let piece = pieces[i];
                    let seq = seq0 + i as u64;
                    let t = Instant::now();
                    let hash = *blake3::hash(&data).as_bytes();
                    let (encoding, stored) = codec::encode(&data, &compression);
                    stats.compress_ns.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
                    match encoding {
                        codec::Encoding::Zero => stats.zero.fetch_add(1, Relaxed),
                        codec::Encoding::Raw => stats.raw.fetch_add(1, Relaxed),
                        _ => stats.packed.fetch_add(1, Relaxed),
                    };
                    let object_offset = if piece.part == super::files::FILE_PART { piece.source_offset } else { 0 };
                    let prelude = Prelude { source: piece.offset, object_offset, length: data.len() as u32, encoding: encoding as u8, part: piece.part, hash };
                    let mut plain = Vec::with_capacity(PRELUDE + stored.len());
                    plain.extend_from_slice(&prelude.encode());
                    plain.extend_from_slice(&stored);
                    let t = Instant::now();
                    let payload = match &keys {
                        Some(k) => crypto::seal(&k.records, &aad(&id, Kind::Chunk, seq), &plain),
                        None => plain,
                    };
                    stats.seal_ns.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
                    if done_tx.send((i, prelude, stored.len() as u32, payload)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(done_tx);
        // Workers hold their own handles on the queue; once they exit, readers blocked
        // on a full queue get an error and stop instead of waiting forever.
        drop(work_rx);

        let mut pending: BTreeMap<usize, (Prelude, u32, Vec<u8>)> = BTreeMap::new();
        let mut want = r.first;
        let mut last_checkpoint = Instant::now();
        let result = (|| -> Result<(), String> {
            while want < total {
                if r.cancel.load(Relaxed) {
                    return Err("Cancelled.".into());
                }
                match done_rx.recv_timeout(Duration::from_millis(200)) {
                    Ok((i, pr, sl, pl)) => {
                        pending.insert(i, (pr, sl, pl));
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if let Some(e) = failed.lock().unwrap().clone() {
                            return Err(e);
                        }
                        continue;
                    }
                    Err(_) => {
                        return Err(failed.lock().unwrap().clone().unwrap_or_else(|| "The capture stopped unexpectedly.".into()));
                    }
                }
                while let Some((pr, sl, pl)) = pending.remove(&want) {
                    let t = Instant::now();
                    w.chunk(r.seq0 + want as u64, pr, sl, &pl)?;
                    r.stats.write_ns.fetch_add(t.elapsed().as_nanos() as u64, Relaxed);
                    r.stats.original_written.fetch_add(u64::from(pr.length), Relaxed);
                    r.stats.stored_written.fetch_add(pl.len() as u64, Relaxed);
                    want += 1;
                    {
                        let (lock, cv) = &*written;
                        *lock.lock().unwrap() = want;
                        cv.notify_all();
                    }
                    if last_checkpoint.elapsed() > Duration::from_secs(2) {
                        let c = w.checkpoint(r.seq0 + want as u64)?;
                        checkpoint(c, want);
                        last_checkpoint = Instant::now();
                    }
                }
            }
            Ok(())
        })();
        stop.store(true, Relaxed);
        written.1.notify_all();
        drop(done_rx); // unblocks workers
        result
    })?;
    let c = w.checkpoint(r.seq0 + total as u64)?;
    checkpoint(c, total);
    Ok(())
}

/// The used space of each partition, through the clone engine's file system readers.
pub fn used_space(dev: &dyn Device, offset: u64, length: u64) -> Option<Vec<(u64, u64)>> {
    let mut rd = DevRead { dev, pos: 0 };
    crate::fastcopy::used_in_volume(&mut rd, offset, length)
}

/// The disk ranges outside partitions to capture: what the clone engine copies of
/// unpartitioned space (everything up to 64 MiB, or the first and last MiB of a larger
/// gap, where partition tables and boot code live).
pub fn disk_ranges(size: u64, parts: &[(u64, u64)], full: bool) -> Vec<(u64, u64)> {
    let mib = 1 << 20;
    let mut parts: Vec<(u64, u64)> = parts.iter().copied().filter(|p| p.1 > 0 && p.0 < size).collect();
    parts.sort();
    let mut out = Vec::new();
    let mut cursor = 0;
    let mut gap = |from: u64, to: u64| {
        if to <= from {
        } else if full || to - from <= 64 * mib {
            out.push((from, to - from));
        } else {
            out.push((from, mib));
            out.push((to - mib, mib));
        }
    };
    for (s, l) in parts {
        gap(cursor, s);
        cursor = cursor.max(s + l.min(size - s));
    }
    gap(cursor, size);
    out
}

/// Joins sorted ranges that touch, after rounding them out to `block` within `limit`.
pub fn merge(mut ranges: Vec<(u64, u64)>, block: u64, limit: u64) -> Vec<(u64, u64)> {
    ranges.retain(|r| r.1 > 0);
    ranges.sort();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (s, l) in ranges {
        let from = s / block * block;
        let to = (s + l).div_ceil(block).saturating_mul(block).min(limit);
        match out.last_mut() {
            Some(last) if from <= last.0 + last.1 => last.1 = last.1.max(to - last.0),
            _ => out.push((from, to - from)),
        }
    }
    out
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::archive::{Archive, NewArchive};
    use crate::storage::device::Memory;

    #[test]
    fn decisions_are_explicit() {
        let mut e = PartEntry {
            index: 0, number: 1, offset: 0, length: 0, type_id: "x".into(), kind: "".into(), unique: "".into(), name: "".into(),
            attributes: 0, active: false, logical: false, letter: "".into(), label: "".into(), fs: "ReFS".into(), fs_sector: 0,
            fs_size: 0, support: "".into(), method: Method::Excluded, captured: 0, consistency: "".into(), notes: vec![], exclusions: vec![],
        };
        decide(&mut e, None, Choice::UsedSpace, false);
        assert_eq!(e.method, Method::Excluded);
        assert!(e.notes[0].contains("NOT in the archive"));
        decide(&mut e, None, Choice::Auto, false);
        assert_eq!(e.method, Method::EverySector);
        decide(&mut e, Some(&vec![(0, 1)]), Choice::EverySector, false);
        assert_eq!(e.method, Method::EverySector);
        e.type_id = "AF9B60A0-1431-4F62-BC68-3311714A69AD".into();
        decide(&mut e, Some(&vec![(0, 1)]), Choice::Auto, true);
        assert!(e.notes.last().unwrap().contains("dynamic disk"));
    }

    #[test]
    fn ranges_can_be_cut_and_intersected_exactly() {
        assert_eq!(subtract(&[(0, 100)], &[(10, 10), (50, 10)]), vec![(0, 10), (20, 30), (60, 40)]);
        assert_eq!(subtract(&[(0, 100)], &[(0, 100)]), vec![]);
        assert_eq!(subtract(&[(10, 10)], &[(0, 5), (30, 5)]), vec![(10, 10)]);
        assert_eq!(subtract(&[(10, 10)], &[(5, 10)]), vec![(15, 5)]);
        assert_eq!(subtract(&[(0, 10), (20, 10)], &[(5, 20)]), vec![(0, 5), (25, 5)]);
        assert_eq!(intersect(&[(0, 100)], &[(10, 10), (50, 10)]), vec![(10, 10), (50, 10)]);
        assert_eq!(intersect(&[(0, 15), (40, 30)], &[(10, 10), (50, 10)]), vec![(10, 5), (50, 10)]);
        assert_eq!(intersect(&[(0, 10)], &[(10, 10)]), vec![]);
        // what is cut and what is kept always add up to the original
        let ranges = [(0u64, 40u64), (100, 60)];
        let cut = [(30u64, 80u64), (120, 10)];
        let kept: u64 = subtract(&ranges, &cut).iter().map(|r| r.1).sum();
        let cutout: u64 = intersect(&ranges, &cut).iter().map(|r| r.1).sum();
        assert_eq!(kept + cutout, 100);
    }

    #[test]
    fn a_zero_source_reads_zeros_and_cannot_be_written() {
        let z = ZeroDevice { length: 1 << 20, sector: 512 };
        assert!(z.read_vec(4096, 1000).unwrap().iter().all(|b| *b == 0));
        assert!(z.write_at(0, &[1]).is_err());
    }

    #[test]
    fn ranges() {
        let mib = 1 << 20;
        assert_eq!(disk_ranges(100 * mib, &[(mib, 98 * mib)], false), vec![(0, mib), (99 * mib, mib)]);
        assert_eq!(disk_ranges(1000 * mib, &[(mib, 10 * mib)], true), vec![(0, mib), (11 * mib, 989 * mib)]);
        assert_eq!(disk_ranges(1000 * mib, &[(mib, 10 * mib)], false), vec![(0, mib), (11 * mib, mib), (999 * mib, mib)]);
        assert_eq!(merge(vec![(10, 5), (0, 3), (4090, 10)], 4096, 1 << 20), vec![(0, 8192)]);
        let p = pieces(&[Extent { offset: 0, length: 10, part: 1, source: 0, source_offset: 100 }], 4);
        assert_eq!(p.len(), 3);
        assert_eq!((p[2].offset, p[2].length, p[2].source_offset), (8, 2, 108));
    }

    /// The pipeline writes every piece once, in order, from several readers and
    /// workers, and unreadable sectors are listed and stored as zeros.
    #[test]
    fn pipeline_captures_in_order_and_handles_bad_sectors() {
        struct Bad(Memory);
        impl Device for Bad {
            fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> {
                if o <= 5000 && 5000 < o + b.len() as u64 {
                    return Err(std::io::Error::other("bad sector"));
                }
                self.0.read_at(o, b)
            }
            fn write_at(&self, o: u64, b: &[u8]) -> std::io::Result<()> { self.0.write_at(o, b) }
            fn flush(&self) -> std::io::Result<()> { Ok(()) }
            fn len(&self) -> u64 { self.0.len() }
            fn sector(&self) -> u64 { 512 }
        }
        let size = 3 << 20;
        let mem = Memory::new(size, 512);
        let data: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
        mem.write_at(0, &data).unwrap();
        let shared = Arc::new(Bad(mem));
        let dir = std::env::temp_dir().join(format!("dsb-pipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.dsb");
        let mut w = Writer::create(NewArchive { path: &path, split: 0, chunk_size: 64 * 1024, public: serde_json::json!({}), secrets: None }).unwrap();
        let manifest_at = w.record(Kind::Manifest, 0, b"{}").unwrap();
        let ps = pieces(&[Extent { offset: 0, length: size, part: 0, source: 0, source_offset: 0 }], 64 * 1024);
        let perf = Performance { chunk_size: 64 * 1024, workers: 3, readers: 3, window: 6, background: false, on_error: "skip".into() };
        let stats = Arc::new(Stats::default());
        let cancel = AtomicBool::new(false);
        let s2 = shared.clone();
        let open: Opener = Arc::new(move |_| {
            struct Share(Arc<Bad>);
            impl Device for Share {
                fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> { self.0.read_at(o, b) }
                fn write_at(&self, o: u64, b: &[u8]) -> std::io::Result<()> { self.0.write_at(o, b) }
                fn flush(&self) -> std::io::Result<()> { Ok(()) }
                fn len(&self) -> u64 { self.0.len() }
                fn sector(&self) -> u64 { 512 }
            }
            Ok(Box::new(Share(s2.clone())) as Box<dyn Device>)
        });
        let mut checkpoints = 0;
        run(&mut w, Run { pieces: &ps, first: 0, seq0: 1, open, perf: &perf, compression: Compression::RECOMMENDED, stats: stats.clone(), cancel: &cancel }, &mut |_, _| checkpoints += 1).unwrap();
        assert!(checkpoints >= 1);
        assert_eq!(*stats.unreadable.lock().unwrap(), vec![(4608, 512)]);
        let n = ps.len() as u64;
        w.finish(manifest_at, n + 1, &serde_json::json!({})).unwrap();
        let mut a = Archive::open(&path).unwrap();
        let idx = a.index().unwrap();
        assert_eq!(idx.len(), ps.len());
        let mut back = Vec::new();
        for e in &idx {
            back.extend(a.read_chunk(e).unwrap());
        }
        let mut expect = data.clone();
        expect[4608..5120].fill(0);
        assert_eq!(back, expect);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
