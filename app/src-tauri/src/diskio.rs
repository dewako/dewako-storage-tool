//! How a clone talks to the disks: the thread pipeline of `fastcopy` (one blocking
//! reader thread ahead of the writer), or overlapped requests through a completion
//! port (`overlapped`), several in flight at once.
//!
//! "auto" decides by measuring the clone itself: the first segments of the work are
//! done in turn by each candidate, with real writes, and the rest by the fastest. The
//! thread pipeline is kept unless an overlapped setting was clearly faster. Nothing is
//! done twice and nothing extra is read or written to decide.
use crate::fastcopy::{self, Copied, Hashed, Range, Tick};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::Instant;

const MIB: u64 = 1 << 20;
/// Bytes each candidate does per trial round, and the rounds.
const TRIAL: u64 = 128 * MIB;
const ROUNDS: usize = 2;
/// Below this much work, trials would be most of it: the thread pipeline does it all.
const SMALL: u64 = 2048 * MIB;
/// An overlapped setting must be this much faster to replace the thread pipeline.
const MARGIN: f64 = 1.05;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Io {
    Threads,
    Overlapped { piece: usize, depth: usize },
}

impl Io {
    pub fn describe(&self) -> String {
        match self {
            Io::Threads => "threads (one 8 MB read ahead of the write)".into(),
            Io::Overlapped { piece, depth } => format!("overlapped, {depth} requests of {} MB in flight", piece >> 20),
        }
    }
    fn short(&self) -> String {
        match self {
            Io::Threads => "threads".into(),
            Io::Overlapped { piece, depth } => format!("overlapped {depth}×{} MB", piece >> 20),
        }
    }
}

/// The candidates "auto" measures. Settings come from the benchmarks in docs/CLONING.md.
pub fn candidates() -> Vec<Io> {
    vec![
        Io::Threads,
        Io::Overlapped { piece: 8 << 20, depth: 4 },
        Io::Overlapped { piece: 2 << 20, depth: 8 },
        Io::Overlapped { piece: MIB as usize, depth: 32 },
    ]
}

/// The overlapped setting used when it is chosen outright. DEWAKO_IO_DEPTH and
/// DEWAKO_IO_PIECE (in MB) override it.
pub fn configured() -> Io {
    let number = |name: &str, default: usize| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    Io::Overlapped { piece: number("DEWAKO_IO_PIECE", 2).clamp(1, 64) << 20, depth: number("DEWAKO_IO_DEPTH", 8).clamp(1, 64) }
}

/// A disk seen from `start`, for the thread pipeline on a partition.
pub(crate) struct At<'a> {
    pub inner: &'a mut File,
    pub start: u64,
}
impl Read for At<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buffer)
    }
}
impl Write for At<'_> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        crate::disks::same_media(self.inner)?;
        self.inner.write(buffer)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
impl Seek for At<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let SeekFrom::Start(offset) = to else {
            return Err(std::io::Error::other("only absolute seeks are supported"));
        };
        Ok(self.inner.seek(SeekFrom::Start(self.start + offset))? - self.start)
    }
}

/// The two disks and where the copied area starts on each (0 for whole disks).
pub struct Pair<'a> {
    pub source: &'a mut File,
    pub target: &'a mut File,
    pub source_base: u64,
    pub target_base: u64,
    pub sector: u64,
    /// Device paths (`\\.\PhysicalDriveN`), which overlapped I/O opens again.
    pub source_path: Option<String>,
    pub target_path: Option<String>,
}

/// What was decided and measured, for the result and the screen.
#[derive(Default, Clone, Debug)]
pub struct Report {
    pub chosen: String,
    pub trials: Vec<(String, f64)>,
}

impl Report {
    pub fn sentence(&self, what: &str) -> String {
        if self.trials.is_empty() {
            return format!(" {what} used {}.", self.chosen);
        }
        let list: Vec<String> = self.trials.iter().map(|(name, rate)| format!("{name} {:.0} MB/s", rate / 1e6)).collect();
        format!(" {what} used {}, the fastest when measured on its first part ({}).", self.chosen, list.join(", "))
    }
}

/// The work units, cut at `size` bytes from the start.
fn take(units: &[Range], mut size: u64) -> usize {
    let mut n = 0;
    while n < units.len() && size > 0 {
        size = size.saturating_sub(units[n].1);
        n += 1;
    }
    n
}

/// Splits `units` (in order) between trials and the rest, runs each part with its
/// backend through `run`, and says which was used. `run` returns false when cancelled.
fn drive(
    units: &[Range],
    choice: &str,
    aligned: bool,
    announce: &mut dyn FnMut(String),
    mut run: impl FnMut(Io, std::ops::Range<usize>) -> std::io::Result<bool>,
) -> std::io::Result<(bool, Report)> {
    let total = fastcopy::total(units);
    let fixed = match choice {
        "threads" => Some(Io::Threads),
        "overlapped" if aligned => Some(configured()),
        _ if !aligned => Some(Io::Threads),
        _ if total < SMALL => Some(Io::Threads),
        _ => None,
    };
    if let Some(io) = fixed {
        announce(io.describe());
        let finished = run(io, 0..units.len())?;
        return Ok((finished, Report { chosen: io.describe(), trials: Vec::new() }));
    }
    let candidates = candidates();
    let mut measured = vec![(0u64, 0f64); candidates.len()];
    let mut at = 0;
    for _ in 0..ROUNDS {
        for (i, &io) in candidates.iter().enumerate() {
            let n = take(&units[at..], TRIAL);
            announce(format!("measuring: {}", io.short()));
            let clock = Instant::now();
            if !run(io, at..at + n)? {
                return Ok((false, Report::default()));
            }
            measured[i].0 += fastcopy::total(&units[at..at + n]);
            measured[i].1 += clock.elapsed().as_secs_f64();
            at += n;
        }
    }
    let rate = |m: &(u64, f64)| if m.1 > 0.0 { m.0 as f64 / m.1 } else { 0.0 };
    let threads = rate(&measured[0]);
    let (best, best_rate) = (1..candidates.len()).map(|i| (i, rate(&measured[i]))).fold((0, threads), |a, b| if b.1 > a.1 { b } else { a });
    let winner = if best != 0 && best_rate >= threads * MARGIN { candidates[best] } else { Io::Threads };
    let trials = candidates.iter().zip(&measured).map(|(io, m)| (io.short(), rate(m))).collect();
    announce(winner.describe());
    let finished = run(winner, at..units.len())?;
    Ok((finished, Report { chosen: winner.describe(), trials }))
}

/// Copies (or, with `update`, brings up to date) `ranges` from the source to the target.
pub fn copy(
    pair: Pair,
    ranges: &[Range],
    update: bool,
    choice: &str,
    announce: &mut dyn FnMut(String),
    tick: Tick,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> std::io::Result<(Option<Copied>, Report)> {
    let units = fastcopy::pieces(ranges, 8 * MIB);
    let aligned = cfg!(windows) && overlapped_fits(&units, &pair);
    let Pair { source, target, source_base, target_base, source_path, target_path, .. } = pair;
    let mut all = Copied::default();
    let (mut base_done, mut base_bad, mut base_written) = (0u64, 0u64, 0u64);
    let (finished, report) = drive(&units, choice, aligned, announce, |io, part| {
        let slice = &units[part];
        let (mut done, mut bad, mut written) = (0, 0, 0);
        let mut inner = |d: u64, b: u64, w: u64| {
            (done, bad, written) = (d, b, w);
            tick(base_done + d, base_bad + b, base_written + w);
        };
        let copied = match io {
            Io::Threads => {
                let mut from = At { inner: source, start: source_base };
                let mut to = At { inner: target, start: target_base };
                if update {
                    fastcopy::update_ranges(&mut from, &mut to, slice, &mut inner, cancelled)?
                } else {
                    fastcopy::copy_ranges(&mut from, &mut to, slice, &mut inner, cancelled)?
                }
            }
            Io::Overlapped { piece, depth } => overlapped_run(
                if update { Work::Update } else { Work::Copy },
                source, target, source_base, target_base, (&source_path, &target_path),
                &fastcopy::pieces(slice, piece as u64), piece, depth, &mut inner, cancelled,
            )?.0,
        };
        let Some(copied) = copied else { return Ok(false) };
        let offset = all.pieces.len();
        all.written.extend(copied.written.iter().map(|i| i + offset));
        all.pieces.extend(copied.pieces);
        all.bad += copied.bad;
        (base_done, base_bad, base_written) = (base_done + done, base_bad + bad, base_written + written);
        Ok(true)
    })?;
    Ok((finished.then_some(all), report))
}

/// Reads back `pieces` of the target and compares their hashes; None if cancelled,
/// otherwise the bytes that differ.
pub fn verify(
    pair: Pair,
    pieces: &[Hashed],
    choice: &str,
    announce: &mut dyn FnMut(String),
    tick: Tick,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> std::io::Result<(Option<u64>, Report)> {
    let units: Vec<Range> = pieces.iter().map(|p| (p.0, p.1)).collect();
    let aligned = cfg!(windows) && overlapped_fits(&units, &pair);
    let Pair { source, target, source_base, target_base, source_path, target_path, .. } = pair;
    let (mut base_done, mut base_differ) = (0u64, 0u64);
    let (finished, report) = drive(&units, choice, aligned, announce, |io, part| {
        let slice = &pieces[part];
        let mut done = 0;
        let mut inner = |d: u64, x: u64, _: u64| {
            done = d;
            tick(base_done + d, base_differ + x, 0);
        };
        let differ = match io {
            Io::Threads => {
                let mut from = At { inner: source, start: source_base };
                let mut to = At { inner: target, start: target_base };
                fastcopy::verify_pieces(&mut from, &mut to, slice, &mut inner, cancelled)?
            }
            Io::Overlapped { piece, depth } => {
                let list: Vec<Range> = slice.iter().map(|p| (p.0, p.1)).collect();
                let (copied, differ) = overlapped_run(Work::Verify(slice), source, target, source_base, target_base, (&source_path, &target_path), &list, piece, depth, &mut inner, cancelled)?;
                copied.map(|_| differ)
            }
        };
        let Some(differ) = differ else { return Ok(false) };
        base_done += done;
        base_differ += differ;
        Ok(true)
    })?;
    Ok((finished.then_some(base_differ), report))
}

fn overlapped_fits(units: &[Range], pair: &Pair) -> bool {
    #[cfg(windows)]
    {
        crate::overlapped::fits(units, pair.sector, (pair.source_base, pair.target_base))
    }
    #[cfg(not(windows))]
    {
        let _ = (units, pair);
        false
    }
}

enum Work<'a> {
    Copy,
    Update,
    Verify(&'a [Hashed]),
}

#[allow(clippy::too_many_arguments)]
fn overlapped_run(
    work: Work,
    source: &mut File,
    target: &mut File,
    source_base: u64,
    target_base: u64,
    paths: (&Option<String>, &Option<String>),
    list: &[Range],
    piece: usize,
    depth: usize,
    tick: Tick,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> std::io::Result<(Option<Copied>, u64)> {
    #[cfg(windows)]
    {
        use crate::overlapped::{Disks, Job, Settings, run};
        let job = match work {
            Work::Copy => Job::Copy,
            Work::Update => Job::Update,
            Work::Verify(p) => Job::Verify(p),
        };
        let disks = Disks { source, target: Some(target), source_base, target_base, source_path: paths.0.clone(), target_path: paths.1.clone() };
        let outcome = run(job, disks, list, Settings { piece, depth }, tick, cancelled)?;
        Ok((outcome.copied, outcome.differ))
    }
    #[cfg(not(windows))]
    {
        let _ = (work, source, target, source_base, target_base, paths, list, piece, depth, tick, cancelled);
        Err(std::io::Error::other("overlapped I/O is only on Windows"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(gb: u64) -> Vec<Range> {
        fastcopy::pieces(&[(0, gb << 30)], 8 * MIB)
    }

    /// Runs `drive` with a fake backend whose speed depends on the choice, in MB/s.
    fn decide(speeds: &dyn Fn(Io) -> f64, choice: &str, aligned: bool, gb: u64) -> (Report, Vec<(Io, u64)>) {
        let units = work(gb);
        let mut log = Vec::new();
        let mut seen = Vec::new();
        let (finished, report) = drive(&units, choice, aligned, &mut |s| seen.push(s), |io, part| {
            let bytes = fastcopy::total(&units[part]);
            log.push((io, bytes));
            // Simulated: a trial of 128 MB takes 4 × bytes / speed. Long enough that the
            // scheduler's jitter (other tests running in parallel) cannot flip the choice.
            std::thread::sleep(std::time::Duration::from_secs_f64((4.0 * bytes as f64 / 1e6 / speeds(io)).min(0.2)));
            Ok(true)
        })
        .unwrap();
        assert!(finished);
        assert!(!seen.is_empty());
        // Every unit was done exactly once.
        assert_eq!(log.iter().map(|l| l.1).sum::<u64>(), gb << 30);
        (report, log)
    }

    #[test]
    fn auto_keeps_threads_unless_overlapped_is_clearly_faster() {
        let flat = |_: Io| 4000.0; // every trial of 128 MB takes about 130 ms (simulated)
        let (report, log) = decide(&flat, "auto", true, 4);
        assert_eq!(log.last().unwrap().0, Io::Threads, "{report:?}");
        assert_eq!(report.trials.len(), candidates().len());

        let fast = |io: Io| if matches!(io, Io::Overlapped { piece, .. } if piece == 2 << 20) { 6000.0 } else { 3000.0 };
        let (report, log) = decide(&fast, "auto", true, 4);
        assert_eq!(log.last().unwrap().0, Io::Overlapped { piece: 2 << 20, depth: 8 }, "{report:?}");
        assert!(report.sentence("Copying").contains("fastest when measured"));
    }

    #[test]
    fn fixed_choices_small_copies_and_unaligned_work_skip_the_trials() {
        let any = |_: Io| 1000.0;
        let (_, log) = decide(&any, "threads", true, 3);
        assert_eq!(log, vec![(Io::Threads, 3 << 30)]);
        let (_, log) = decide(&any, "overlapped", true, 3);
        assert_eq!(log, vec![(configured(), 3 << 30)]);
        let (_, log) = decide(&any, "overlapped", false, 3);
        assert_eq!(log, vec![(Io::Threads, 3 << 30)]);
        let (_, log) = decide(&any, "auto", true, 1);
        assert_eq!(log, vec![(Io::Threads, 1 << 30)]);
    }

    #[test]
    fn copy_and_verify_join_their_parts() {
        use std::io::Write as _;
        let dir = std::env::temp_dir();
        let size = 24 * MIB as usize;
        let mut x = 1u32;
        let data: Vec<u8> = (0..size).map(|_| { x = x.wrapping_mul(1664525).wrapping_add(1013904223); (x >> 24) as u8 }).collect();
        let open = |name: &str, bytes: &[u8]| {
            let path = dir.join(format!("dewako-dio-{}-{name}", std::process::id()));
            let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
            f.write_all(bytes).unwrap();
            (path, f)
        };
        let (p1, mut src) = open("src", &data);
        let (p2, mut dst) = open("dst", &vec![0; size]);
        for choice in ["threads", "overlapped"] {
            let pair = Pair { source: &mut src, target: &mut dst, source_base: 0, target_base: 0, sector: 512, source_path: None, target_path: None };
            let mut last = 0;
            let (copied, report) = copy(pair, &[(0, 20 * MIB), (21 * MIB, MIB)], false, choice, &mut |_| {}, &mut |d, _, _| last = d, &|| false).unwrap();
            let copied = copied.unwrap();
            assert_eq!(last, 21 * MIB, "{choice}: progress reaches the total");
            assert!(report.chosen.starts_with(choice));
            let pair = Pair { source: &mut src, target: &mut dst, source_base: 0, target_base: 0, sector: 512, source_path: None, target_path: None };
            let (differ, _) = verify(pair, &copied.pieces, choice, &mut |_| {}, &mut |_, _, _| {}, &|| false).unwrap();
            assert_eq!(differ, Some(0), "{choice}");
        }
        drop((src, dst));
        let _ = (std::fs::remove_file(p1), std::fs::remove_file(p2));
    }
}
