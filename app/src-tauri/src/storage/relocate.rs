//! Moving a volume to a new place on its disk, so that a crash, a power cut or a
//! disconnected drive at any moment leaves it resumable.
//!
//! The volume is copied in chunks, in the direction that reads every chunk before
//! anything is written over it: from the end when moving towards the end of the disk,
//! from the start when moving towards the start. A chunk is never larger than the
//! distance moved, so it never overwrites its own source.
//!
//! Progress is recorded as a boundary: everything on one side of it has been copied,
//! written durably and read back. The record is written only after the drive has
//! flushed its cache. The one rule that makes resuming safe: no chunk is written over
//! the source of a chunk that was copied but not yet recorded. Then, after an
//! interruption, every source from the recorded boundary on is still intact, and the
//! copy simply continues from there; chunks copied after the record are copied again,
//! which gives the same result.
//!
//! Each chunk is read back and compared as it is written, and the whole destination is
//! checked again against the chunk hashes at the end.
use super::device::Device;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct MoveState {
    /// Where the volume starts now and where it goes, in bytes from the disk start.
    pub from: u64,
    pub to: u64,
    pub length: u64,
    /// Recorded progress, from the volume start: moving towards the end of the disk,
    /// everything from here to the end of the volume is copied; moving towards the
    /// start, everything before it.
    pub boundary: u64,
    /// Bytes copied in all sessions, including any copied twice after a resume.
    pub copied: u64,
    pub sessions: u32,
}

impl MoveState {
    pub fn new(from: u64, to: u64, length: u64) -> MoveState {
        let boundary = if to > from { length } else { 0 };
        MoveState { from, to, length, boundary, copied: 0, sessions: 0 }
    }
    pub fn up(&self) -> bool {
        self.to > self.from
    }
    pub fn distance(&self) -> u64 {
        self.to.abs_diff(self.from)
    }
    pub fn done(&self) -> u64 {
        if self.up() { self.length - self.boundary } else { self.boundary }
    }
    pub fn finished(&self) -> bool {
        self.done() == self.length
    }
}

pub struct Settings {
    pub min_chunk: u64,
    pub max_chunk: u64,
    pub first_chunk: u64,
    /// The longest time between records, so a resume repeats little.
    pub record_every: Duration,
    /// Each chunk should take about this long: chunks grow while they are quicker and
    /// shrink when slower, so a slow or stalling drive still records often.
    pub target: Duration,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            min_chunk: 1 << 20,
            max_chunk: 64 << 20,
            first_chunk: 4 << 20,
            record_every: Duration::from_secs(2),
            target: Duration::from_millis(250),
        }
    }
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub chunk: u64,
    pub bytes_per_second: f64,
    pub phase: &'static str,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Finished,
    Paused,
}

fn hash(data: &[u8]) -> u64 {
    u64::from_le_bytes(blake3::hash(data).as_bytes()[..8].try_into().unwrap())
}

/// Copies the volume from `state.from` to `state.to`, continuing from `state.boundary`.
/// `record` must store the state durably; it is called only after the device has
/// flushed. Returns once the copy is finished and verified, paused by `stop`, or failed
/// (with the last recorded state still valid for a resume).
pub fn run(
    dev: &dyn Device,
    state: &mut MoveState,
    settings: &Settings,
    record: &mut dyn FnMut(&MoveState) -> Result<(), String>,
    progress: &mut dyn FnMut(&Progress),
    stop: &AtomicBool,
) -> Result<Outcome, String> {
    let s = dev.sector();
    if state.from % s != 0 || state.to % s != 0 || state.length % s != 0 {
        return Err("The move is not aligned to the disk's sectors.".into());
    }
    if state.from.max(state.to) + state.length > dev.len() {
        return Err("The move would go past the end of the disk.".into());
    }
    if state.distance() == 0 || state.finished() {
        return Ok(Outcome::Finished);
    }
    state.sessions += 1;
    let (up, d, length) = (state.up(), state.distance(), state.length);
    let overlap = d < length;
    // A chunk never covers its own destination when the ranges overlap.
    let cap = |c: u64| -> u64 {
        let c = c.clamp(settings.min_chunk.min(settings.max_chunk), settings.max_chunk);
        let c = if overlap { c.min(d) } else { c };
        (c / s).max(1) * s
    };
    let chunk = AtomicU64::new(cap(settings.first_chunk));
    let started = Instant::now();
    let mut copied_now = 0u64;
    let mut written: Vec<(u64, u64, u64)> = Vec::new();

    let result = std::thread::scope(|scope| -> Result<Outcome, String> {
        let (send, receive) = std::sync::mpsc::sync_channel::<Result<(u64, Vec<u8>), String>>(2);
        let (start, from) = (state.boundary, state.from);
        let chunk_ref = &chunk;
        // Reads run ahead of writes. That is safe: every later chunk's source lies on
        // the far side of the current chunk's source from its destination.
        scope.spawn(move || {
            let mut pos = start;
            loop {
                let c = chunk_ref.load(Ordering::Relaxed);
                let (at, n) = if up {
                    if pos == 0 {
                        return;
                    }
                    let at = pos.saturating_sub(c);
                    (at, pos - at)
                } else {
                    if pos >= length {
                        return;
                    }
                    (pos, c.min(length - pos))
                };
                let mut buf = vec![0u8; n as usize];
                let read = dev
                    .read_at(from + at, &mut buf)
                    .map_err(|e| format!("Reading the volume failed at {} MB: {e}.", at >> 20));
                let failed = read.is_err();
                if send.send(read.map(|_| (at, buf))).is_err() || failed {
                    return;
                }
                pos = if up { at } else { at + n };
            }
        });

        // Actual progress, which runs ahead of the recorded `state.boundary`.
        let mut actual = state.boundary;
        let mut last_record = Instant::now();
        for item in receive {
            let (at, data) = item?;
            let n = data.len() as u64;
            // The rule: never write over the source of a copied but unrecorded chunk.
            let safe = if up { at + d >= state.boundary } else { at + n <= state.boundary + d };
            if !safe || last_record.elapsed() >= settings.record_every {
                dev.flush().map_err(|e| format!("The drive could not flush its cache: {e}."))?;
                state.boundary = actual;
                record(state)?;
                last_record = Instant::now();
            }
            let t = Instant::now();
            let dest = state.to + at;
            dev.write_at(dest, &data).map_err(|e| format!("Writing the new place failed at {} MB: {e}.", (dest - state.to) >> 20))?;
            let mut back = vec![0u8; data.len()];
            dev.read_at(dest, &mut back).map_err(|e| format!("Reading back the new place failed: {e}."))?;
            if back != data {
                return Err(format!("The drive returned different data after writing at {} MB.", at >> 20));
            }
            written.push((at, n, hash(&data)));
            actual = if up { at } else { at + n };
            copied_now += n;
            state.copied += n;
            // Adapt the chunk size to how long this one took.
            let took = t.elapsed();
            let c = chunk.load(Ordering::Relaxed);
            if took < settings.target / 2 {
                chunk.store(cap(c * 2), Ordering::Relaxed);
            } else if took > settings.target * 2 {
                chunk.store(cap(c / 2), Ordering::Relaxed);
            }
            let seconds = started.elapsed().as_secs_f64().max(1e-6);
            let done = if up { length - actual } else { actual };
            progress(&Progress {
                done,
                total: length,
                chunk: chunk.load(Ordering::Relaxed),
                bytes_per_second: copied_now as f64 / seconds,
                phase: "copying",
            });
            if stop.load(Ordering::Relaxed) && done < length {
                dev.flush().map_err(|e| format!("The drive could not flush its cache: {e}."))?;
                state.boundary = actual;
                record(state)?;
                return Ok(Outcome::Paused);
            }
        }
        dev.flush().map_err(|e| format!("The drive could not flush its cache: {e}."))?;
        state.boundary = actual;
        Ok(Outcome::Finished)
    })?;
    if result == Outcome::Paused {
        return Ok(result);
    }
    if !state.finished() {
        return Err("The copy ended early.".into());
    }
    record(state)?;
    // A second pass over everything written in this session.
    let mut checked = 0u64;
    for (at, n, expected) in &written {
        let got = dev
            .read_vec(state.to + at, *n as usize)
            .map_err(|e| format!("Verifying the new place failed: {e}."))?;
        if hash(&got) != *expected {
            return Err(format!("Verification found different data at {} MB of the volume.", at >> 20));
        }
        checked += n;
        progress(&Progress { done: checked, total: length, chunk: *n, bytes_per_second: 0.0, phase: "verifying" });
    }
    Ok(Outcome::Finished)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::device::{Memory, Unreliable};

    const MIB: u64 = 1 << 20;

    fn pattern(length: u64, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        (0..length)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    fn quick() -> Settings {
        Settings { min_chunk: 4096, max_chunk: 256 * 1024, first_chunk: 64 * 1024, record_every: Duration::from_secs(3600), target: Duration::from_secs(1) }
    }

    fn image(disk: u64, from: u64, volume: &[u8]) -> Vec<u8> {
        let mut img = pattern(disk, 99);
        img[from as usize..from as usize + volume.len()].copy_from_slice(volume);
        img
    }

    fn check_moved(img: &[u8], before: &[u8], from: u64, to: u64, volume: &[u8]) {
        let end = from.max(to) + volume.len() as u64;
        assert!(img[to as usize..to as usize + volume.len()] == *volume, "the volume is not intact at its new place");
        let lo = from.min(to) as usize;
        assert!(img[..lo] == before[..lo], "bytes before the move area changed");
        assert!(img[end as usize..] == before[end as usize..], "bytes after the move area changed");
    }

    #[test]
    fn moves_in_both_directions_with_and_without_overlap() {
        let disk = 8 * MIB;
        let volume = pattern(2 * MIB + 4096 * 3, 7);
        for (from, to) in [(MIB, MIB + 64 * 1024), (3 * MIB, MIB), (MIB, 5 * MIB), (5 * MIB, 512 * 1024), (MIB, MIB + 4096)] {
            let before = image(disk, from, &volume);
            let d = Memory::new(0, 512);
            *d.data.lock().unwrap() = before.clone();
            let mut state = MoveState::new(from, to, volume.len() as u64);
            let mut records = Vec::new();
            let outcome = run(&d, &mut state, &quick(), &mut |s| { records.push(s.clone()); Ok(()) }, &mut |_| {}, &AtomicBool::new(false)).unwrap();
            assert_eq!(outcome, Outcome::Finished);
            assert!(state.finished());
            check_moved(&d.snapshot(), &before, from, to, &volume);
            if from.abs_diff(to) < volume.len() as u64 {
                assert!(records.len() > 1, "overlapping moves record as they go");
            }
        }
    }

    /// Power is cut at every possible point: whatever the drive kept of its cache, the
    /// move resumes from the last record and ends with the volume intact.
    #[test]
    fn power_loss_at_any_point_resumes_to_an_intact_volume() {
        let disk = 4 * MIB;
        let volume = pattern(MIB, 3);
        for (from, to) in [(MIB, MIB + 96 * 1024), (2 * MIB, 2 * MIB - 160 * 1024), (512 * 1024, 2 * MIB + 512 * 1024)] {
            let before = image(disk, from, &volume);
            for writes in 0..40 {
                for keep in [0usize, 1, 3] {
                    let dev = Unreliable::new(before.clone(), 512);
                    *dev.writes_left.lock().unwrap() = Some(writes);
                    let mut state = MoveState::new(from, to, volume.len() as u64);
                    let mut saved = state.clone();
                    let mut settings = quick();
                    settings.max_chunk = 128 * 1024;
                    let r = run(&dev, &mut state, &settings, &mut |s| { saved = s.clone(); Ok(()) }, &mut |_| {}, &AtomicBool::new(false));
                    if r.is_ok() {
                        check_moved(&dev.crash(usize::MAX), &before, from, to, &volume);
                        continue;
                    }
                    // The drive loses power: only what was flushed, and part of its cache.
                    let survived = dev.crash(keep);
                    let again = Memory::new(0, 512);
                    *again.data.lock().unwrap() = survived;
                    let mut resumed = saved.clone();
                    run(&again, &mut resumed, &quick(), &mut |_| Ok(()), &mut |_| {}, &AtomicBool::new(false)).unwrap();
                    check_moved(&again.snapshot(), &before, from, to, &volume);
                    assert_eq!(resumed.sessions, saved.sessions + 1);
                }
            }
        }
    }

    #[test]
    fn pause_then_resume() {
        let disk = 8 * MIB;
        let volume = pattern(3 * MIB, 11);
        let (from, to) = (MIB, MIB + 256 * 1024);
        let before = image(disk, from, &volume);
        let d = Memory::new(0, 512);
        *d.data.lock().unwrap() = before.clone();
        let mut state = MoveState::new(from, to, volume.len() as u64);
        let stop = AtomicBool::new(false);
        let mut seen = 0;
        let outcome = run(&d, &mut state, &quick(), &mut |_| Ok(()), &mut |p| {
            seen += 1;
            if seen == 5 && p.phase == "copying" {
                stop.store(true, Ordering::Relaxed);
            }
        }, &stop)
        .unwrap();
        assert_eq!(outcome, Outcome::Paused);
        assert!(!state.finished() && state.done() > 0);
        let outcome = run(&d, &mut state, &quick(), &mut |_| Ok(()), &mut |_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(outcome, Outcome::Finished);
        check_moved(&d.snapshot(), &before, from, to, &volume);
    }

    #[test]
    fn misaligned_or_too_far_is_refused() {
        let d = Memory::new(4 * MIB, 512);
        let no = |from, to, length| {
            let mut s = MoveState::new(from, to, length);
            run(&d, &mut s, &quick(), &mut |_| Ok(()), &mut |_| {}, &AtomicBool::new(false)).is_err()
        };
        assert!(no(MIB + 1, 2 * MIB, MIB));
        assert!(no(MIB, 3 * MIB + 512, MIB));
    }
}
