//! Disk backup to Dewako Secure Backup (.dsb) archives, archive inspection, and restore.
//!
//! Layers, from the bottom:
//! - `format`: the DSB binary layout (docs/DSB-FORMAT.md) and its strict parsers.
//! - `crypto`, `codec`: Argon2id + XChaCha20-Poly1305 + keyed BLAKE3; LZ4 / Zstandard.
//! - `archive`: part files, records, finalisation, unlocking, verification.
//! - `source`, `capture`: what to capture (reusing the clone engine's used-space
//!   reading) and the parallel read → compress → seal → write pipeline.
//! - `restore`: planning and executing a restore, and verifying the result.
//! - `files`: file-and-folder archives and safe extraction.
//! - `capability`: what is supported for each file system, shown in the wizard.
//! - Windows only: `engine` (screens' commands, journal, VSS, virtual disks).
//!
//! Nothing here is scheduled: every backup and restore starts from a person's click.
pub mod archive;
pub mod capability;
#[cfg(windows)]
pub mod engine;
pub mod capture;
pub mod codec;
pub mod crypto;
pub mod files;
pub mod format;
pub mod manifest;
pub mod restore;
pub mod ntfsfit;
pub mod source;
#[cfg(windows)]
pub mod vhd;
#[cfg(windows)]
pub mod vss;
pub mod verification;
pub mod salvage;

use archive::{Checkpoint, NewArchive, Sealed, Secrets, Writer};
use capture::{Extent, Opener, Performance, Run, Stats};
use format::Kind;
use manifest::{Manifest, Results};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

pub const TOOL: &str = concat!("Dewako Storage Suite ", env!("CARGO_PKG_VERSION"));

pub struct Job<'a> {
    pub path: &'a Path,
    pub split: u64,
    pub secrets: Option<Secrets>,
    pub manifest: Manifest,
    pub pieces: Vec<Extent>,
    pub perf: Performance,
    pub open: Opener,
    pub stats: Arc<Stats>,
    pub cancel: &'a AtomicBool,
}

/// The public (never secret) description in an archive's header.
pub fn public_info(m: &Manifest, encrypted: bool) -> serde_json::Value {
    if encrypted {
        serde_json::json!({ "tool": TOOL, "created": m.created, "encrypted": true })
    } else {
        serde_json::json!({
            "tool": TOOL, "created": m.created, "encrypted": false, "kind": m.kind,
            "description": m.description, "source": format!("{} ({} GB)", m.source.model, m.source.size / 1_000_000_000),
        })
    }
}

/// Runs a whole backup: header, manifest, every piece, index, results. The archive comes
/// back sealed: it is not a finished backup until it is published.
/// `checkpoint` gets each durable position, for the journal.
pub fn backup(job: Job, checkpoint: &mut dyn FnMut(&Path, Checkpoint, usize)) -> Result<(Sealed, Results), String> {
    let started = std::time::Instant::now();
    let cpu0 = cpu_time();
    let encrypted = job.secrets.is_some();
    let mut w = Writer::create(NewArchive {
        path: job.path,
        split: job.split,
        chunk_size: job.perf.chunk_size,
        public: public_info(&job.manifest, encrypted),
        secrets: job.secrets,
    })?;
    let first_part = w.part_paths()[0].clone();
    let manifest_at = w.record(Kind::Manifest, 0, &serde_json::to_vec(&job.manifest).map_err(|e| e.to_string())?)?;
    let c = w.checkpoint(1)?;
    checkpoint(&first_part, c, 0);
    let run = Run {
        pieces: &job.pieces,
        first: 0,
        seq0: 1,
        open: job.open,
        perf: &job.perf,
        compression: job.manifest.compression,
        stats: job.stats.clone(),
        cancel: job.cancel,
    };
    capture::run(&mut w, run, &mut |c, n| checkpoint(&first_part, c, n))?;
    if job.cancel.load(Relaxed) {
        return Err("Cancelled.".into());
    }
    let mut results = results_of(&job.stats, started, cpu0, 1);
    results.consistency = consistency_of(&job.manifest);
    let n = job.pieces.len() as u64;
    let sealed = w.seal(manifest_at, n + 1, &serde_json::to_value(&results).map_err(|e| e.to_string())?)?;
    Ok((sealed, results))
}

/// One line per captured partition (or the file selection) on how it was kept still.
pub fn consistency_of(m: &Manifest) -> Vec<String> {
    let mut out: Vec<String> = m
        .partitions
        .iter()
        .filter(|p| p.method != manifest::Method::Excluded)
        .map(|p| format!("Partition {} ({}): {}", p.number, p.fs, if p.consistency.is_empty() { "not recorded" } else { &p.consistency }))
        .collect();
    if m.kind == "files" {
        out.extend(m.limitations.iter().cloned());
    }
    out
}

pub fn results_of(stats: &Stats, started: std::time::Instant, cpu0: Option<u64>, sessions: u32) -> Results {
    let ms = |ns: &std::sync::atomic::AtomicU64| ns.load(Relaxed) / 1_000_000;
    let elapsed = started.elapsed();
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    let cpu_percent = match (cpu0, cpu_time()) {
        (Some(a), Some(b)) if elapsed.as_nanos() > 0 => (b - a) as f64 / 1e7 / elapsed.as_secs_f64() / cpus * 100.0,
        _ => 0.0,
    };
    Results {
        finished: crate::journal::now(),
        original_bytes: stats.original_written.load(Relaxed),
        stored_bytes: stats.stored_written.load(Relaxed),
        chunks: stats.zero.load(Relaxed) + stats.raw.load(Relaxed) + stats.packed.load(Relaxed),
        zero_chunks: stats.zero.load(Relaxed),
        raw_chunks: stats.raw.load(Relaxed),
        compressed_chunks: stats.packed.load(Relaxed),
        unreadable: stats.unreadable.lock().unwrap().clone(),
        unreadable_files: stats.unreadable_files.lock().unwrap().clone(),
        sessions,
        elapsed_ms: elapsed.as_millis() as u64,
        read_ms: ms(&stats.read_ns),
        compress_ms: ms(&stats.compress_ns),
        encrypt_ms: ms(&stats.seal_ns),
        write_ms: ms(&stats.write_ns),
        cpu_percent: (cpu_percent * 10.0).round() / 10.0,
        peak_memory: peak_memory(),
        consistency: Vec::new(),
    }
}

/// Process CPU time (user + kernel) in 100 ns units.
#[cfg(windows)]
pub fn cpu_time() -> Option<u64> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(p: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
    }
    let (mut c, mut e, mut k, mut u) = (0, 0, 0, 0);
    // SAFETY: four out-parameters of the right size.
    (unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } != 0).then_some(k + u)
}
#[cfg(not(windows))]
pub fn cpu_time() -> Option<u64> {
    None
}

/// The process's peak working set, in bytes.
#[cfg(windows)]
pub fn peak_memory() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(h: isize, counters: *mut u8, size: u32) -> i32;
    }
    // PROCESS_MEMORY_COUNTERS (72 bytes on x64); PeakWorkingSetSize at offset 8.
    let mut c = [0u8; 80];
    c[..4].copy_from_slice(&72u32.to_le_bytes());
    // SAFETY: the buffer is larger than the structure, whose size is given.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), c.as_mut_ptr(), 72) } != 0 { u64::from_le_bytes(c[8..16].try_into().unwrap()) } else { 0 }
}
#[cfg(not(windows))]
pub fn peak_memory() -> u64 {
    0
}

/// Continues an interrupted backup. The archive is scanned to its last good record;
/// the pieces already in it are read again from the source and must hash the same, or
/// the source changed and the backup must start over.
pub fn resume(
    partial: &Path,
    unlock: Option<&str>,
    pieces: &[Extent],
    plan_hash: &str,
    perf: &Performance,
    open: Opener,
    stats: Arc<Stats>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&str, u64, u64),
    checkpoint: &mut dyn FnMut(&Path, Checkpoint, usize),
) -> Result<(Sealed, Results), String> {
    let started = std::time::Instant::now();
    let cpu0 = cpu_time();
    let mut a = archive::Archive::open(partial)?;
    if !a.partial {
        return Err("This archive is not an interrupted one.".into());
    }
    if a.header.encrypted() {
        a.unlock_password(unlock.ok_or("Enter the archive's password to continue it.")?)?;
    }
    // Whatever happens next, no older version may continue this archive any more.
    let held = archive::hold_back(&a)?;
    let partial = held.as_path();
    let keys = a.keys.take();
    let mut a = archive::Archive::open(partial)?;
    a.keys = keys;
    let m: Manifest = serde_json::from_slice(&a.manifest_raw()?).map_err(|e| format!("The manifest cannot be read: {e}"))?;
    if m.plan_hash != plan_hash {
        return Err("The source's layout or the backup settings changed since the backup was interrupted. Start a fresh backup.".into());
    }
    let len = a.logical_len;
    let scan = a.scan(len, &mut |d, t| progress("Checking what was already written", d, t), &|| cancel.load(Relaxed), true)?;
    // Chunk records are pieces 0.. in order; verify each against the source.
    let n = scan.chunk_records.len();
    let mut index = Vec::with_capacity(n);
    let mut devs: std::collections::BTreeMap<usize, Box<dyn crate::storage::device::Device>> = Default::default();
    for (i, (seq, at, plen)) in scan.chunk_records.iter().enumerate() {
        if cancel.load(Relaxed) {
            return Err("Cancelled.".into());
        }
        let (rh, payload) = a.record_at(*at)?;
        let plain = a.open_payload(&rh, &payload)?;
        let prelude = format::Prelude::decode(&plain)?;
        let piece = pieces.get(i).ok_or("The archive holds more pieces than the plan.")?;
        if prelude.source != piece.offset || u64::from(prelude.length) != piece.length || *seq != i as u64 + 1 {
            return Err("The archive does not follow the plan. Start a fresh backup.".into());
        }
        if !devs.contains_key(&piece.source) {
            devs.insert(piece.source, open(piece.source)?);
        }
        let data = devs[&piece.source].read_vec(piece.source_offset, piece.length as usize).map_err(|e| e.to_string())?;
        if blake3::hash(&data).as_bytes() != &prelude.hash {
            return Err(format!(
                "The source changed since the backup was interrupted (data at byte {} differs). The archive cannot be continued; start a fresh backup.",
                piece.offset
            ));
        }
        index.push(format::IndexEntry { seq: *seq, at: *at, record_len: format::RECORD as u32 + *plen, stored_len: (plain.len() - format::PRELUDE) as u32, prelude });
        stats.original_written.fetch_add(piece.length, Relaxed);
        progress("Checking the source against the archive", i as u64 + 1, n as u64);
    }
    // Continue after the last chunk (or the manifest). An index, results or trailer left
    // by an interrupted finish are written again, so they must not be kept.
    let end = match scan.chunk_records.last() {
        Some((_, at, plen)) => at + format::RECORD as u64 + u64::from(*plen),
        None => {
            let at = a.header.len() as u64;
            at + format::RECORD as u64 + u64::from(a.record_at(at)?.0.payload_len)
        }
    };
    let dek_keys = a.keys.take();
    let final_path = partial.with_file_name(archive::base_of(partial)?.1);
    let first_part = a.paths()[0].clone();
    let mut w = Writer::resume(a, None, end, index, &final_path)?;
    w.keys = dek_keys.map(Arc::new);
    let run = Run { pieces, first: n, seq0: 1, open, perf, compression: m.compression, stats: stats.clone(), cancel };
    capture::run(&mut w, run, &mut |c, k| checkpoint(&first_part, c, k))?;
    let mut results = results_of(&stats, started, cpu0, 2);
    results.consistency = consistency_of(&m);
    results.consistency.push("Continued after an interruption; the pieces written before it were re-read from the source and matched.".into());
    let total = pieces.len() as u64;
    let manifest_at = w.header.len() as u64;
    let sealed = w.seal(manifest_at, total + 1, &serde_json::to_value(&results).map_err(|e| e.to_string())?)?;
    Ok((sealed, results))
}

#[cfg(test)]
mod safety_tests;
#[cfg(test)]
mod tests;
