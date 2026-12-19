//! Drive speed test for the Self-test tab: sequential and random reads and writes at
//! several queue depths, with latency percentiles, a speed-over-time trace for each test
//! and an optional read profile across the whole drive.
//!
//! Safety: nothing is ever written to a disk directly. Write tests go only into a new,
//! hidden test file on a volume the user picked, opened with FILE_FLAG_DELETE_ON_CLOSE so
//! Windows removes it even if the app stops. Raw-disk tests only read.
//!
//! I/O is native overlapped I/O on an I/O completion port, with FILE_FLAG_NO_BUFFERING so
//! Windows' file cache does not inflate the numbers.
#![cfg_attr(not(windows), allow(dead_code))]

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const MB: u64 = 1 << 20;
const SAMPLE: Duration = Duration::from_millis(200);
const PROFILE_POINTS: usize = 64;

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct TestResult {
    pub name: String,
    pub write: bool,
    pub random: bool,
    pub block: u32,
    pub depth: u32,
    pub mb_s: f64,
    pub iops: f64,
    pub bytes: u64,
    pub seconds: f64,
    /// Latency in microseconds.
    pub mean_us: f64,
    pub p50_us: f64,
    pub p99_us: f64,
    pub p999_us: f64,
    pub max_us: f64,
    pub cpu: f64,
    /// MB/s every 200 ms.
    pub samples: Vec<f64>,
    pub error: Option<String>,
}

#[derive(Serialize, Clone, Default)]
pub struct Progress {
    pub running: bool,
    pub drive: u32,
    pub target: String,
    pub phase: String,
    pub test: usize,
    pub tests: usize,
    pub write: bool,
    /// Speed right now, MB/s and IOPS, over the last 200 ms.
    pub mb_s: f64,
    pub iops: f64,
    pub samples: Vec<f64>,
    pub results: Vec<TestResult>,
    /// (position as % of the drive, MB/s)
    pub profile: Vec<(f64, f64)>,
    pub message: String,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Options {
    pub drive: u32,
    /// Volume letter such as "D" for a test file; none for read-only tests on the raw disk.
    pub letter: Option<String>,
    pub size_mb: u64,
    pub seconds: f64,
    pub writes: bool,
    pub profile: bool,
}

/// One test of the suite.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spec {
    pub write: bool,
    pub random: bool,
    pub block: u32,
    pub depth: u32,
}

impl Spec {
    pub fn name(&self) -> String {
        let block = if self.block >= MB as u32 { format!("{} MB", self.block / MB as u32) } else { format!("{} KB", self.block / 1024) };
        format!("{} {} {block}, queue {}", if self.random { "Random" } else { "Sequential" }, if self.write { "write" } else { "read" }, self.depth)
    }
}

pub fn suite(writes: bool) -> Vec<Spec> {
    let mut out = Vec::new();
    for write in if writes { vec![false, true] } else { vec![false] } {
        for (random, block, depth) in [(false, MB as u32, 8), (false, MB as u32, 1), (true, 4096, 32), (true, 4096, 1)] {
            out.push(Spec { write, random, block, depth });
        }
    }
    out
}

static JOB: Mutex<Option<Progress>> = Mutex::new(None);
static STOP: AtomicBool = AtomicBool::new(false);

fn job() -> std::sync::MutexGuard<'static, Option<Progress>> {
    JOB.lock().unwrap_or_else(|p| p.into_inner())
}

fn update(f: impl FnOnce(&mut Progress)) {
    if let Some(p) = job().as_mut() {
        f(p);
    }
}

pub fn percentile(sorted: &[u32], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize] as f64
}

/// Summarises a finished test.
pub fn summarize(spec: Spec, bytes: u64, ops: u64, seconds: f64, mut latency: Vec<u32>, cpu: f64, samples: Vec<f64>) -> TestResult {
    latency.sort_unstable();
    let mean = if latency.is_empty() { 0.0 } else { latency.iter().map(|&v| v as f64).sum::<f64>() / latency.len() as f64 };
    TestResult {
        name: spec.name(),
        write: spec.write,
        random: spec.random,
        block: spec.block,
        depth: spec.depth,
        mb_s: bytes as f64 / 1e6 / seconds.max(1e-9),
        iops: ops as f64 / seconds.max(1e-9),
        bytes,
        seconds,
        mean_us: mean,
        p50_us: percentile(&latency, 0.5),
        p99_us: percentile(&latency, 0.99),
        p999_us: percentile(&latency, 0.999),
        max_us: latency.last().copied().unwrap_or(0) as f64,
        cpu,
        samples,
        error: None,
    }
}

/// Offsets for a test: sequential runs through the region and wraps; random picks
/// block-aligned places anywhere in it.
pub struct Offsets {
    base: u64,
    blocks: u64,
    block: u64,
    next: u64,
    random: bool,
    seed: u64,
}

impl Offsets {
    pub fn new(base: u64, length: u64, block: u64, random: bool, seed: u64) -> Offsets {
        Offsets { base, blocks: (length / block).max(1), block, next: 0, random, seed: seed | 1 }
    }
}

impl Iterator for Offsets {
    type Item = u64;
    fn next(&mut self) -> Option<u64> {
        let index = if self.random {
            // xorshift64*
            self.seed ^= self.seed >> 12;
            self.seed ^= self.seed << 25;
            self.seed ^= self.seed >> 27;
            self.seed.wrapping_mul(0x2545_F491_4F6C_DD1D) % self.blocks
        } else {
            let i = self.next % self.blocks;
            self.next += 1;
            i
        };
        Some(self.base + index * self.block)
    }
}

#[cfg(windows)]
pub mod native {
    use super::*;
    use std::ffi::c_void;
    use std::io;

    type Handle = *mut c_void;
    const INVALID: Handle = -1isize as Handle;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: Handle,
    }

    #[repr(C)]
    struct Entry {
        key: usize,
        overlapped: *mut Overlapped,
        internal: usize,
        bytes: u32,
    }

    /// The OVERLAPPED comes first, so a completion's pointer is also the slot's.
    #[repr(C)]
    struct Slot {
        overlapped: Overlapped,
        index: usize,
        started: Instant,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(name: *const u16, access: u32, share: u32, security: *mut c_void, disposition: u32, flags: u32, template: Handle) -> Handle;
        fn ReadFile(file: Handle, buffer: *mut u8, length: u32, done: *mut u32, overlapped: *mut Overlapped) -> i32;
        fn WriteFile(file: Handle, buffer: *const u8, length: u32, done: *mut u32, overlapped: *mut Overlapped) -> i32;
        fn CreateIoCompletionPort(file: Handle, port: Handle, key: usize, threads: u32) -> Handle;
        fn GetQueuedCompletionStatusEx(port: Handle, entries: *mut Entry, count: u32, removed: *mut u32, ms: u32, alertable: i32) -> i32;
        fn CancelIoEx(file: Handle, overlapped: *mut Overlapped) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn VirtualAlloc(at: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        fn VirtualFree(at: *mut c_void, size: usize, kind: u32) -> i32;
        fn SetFilePointerEx(file: Handle, distance: i64, new: *mut i64, method: u32) -> i32;
        fn SetEndOfFile(file: Handle) -> i32;
        fn GetDiskFreeSpaceExW(root: *const u16, free: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(h: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
    }

    const READ: u32 = 0x8000_0000;
    const WRITE: u32 = 0x4000_0000;
    const OVERLAPPED: u32 = 0x4000_0000;
    const NO_BUFFERING: u32 = 0x2000_0000;
    const WRITE_THROUGH: u32 = 0x8000_0000;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    const HIDDEN: u32 = 0x2;
    const ERROR_IO_PENDING: i32 = 997;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub struct Owned(Handle);
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: a handle this module opened and still owns.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// An open disk or file and its completion port. Windows lets a handle join one
    /// port in its lifetime, so the port lives as long as the handle.
    pub struct Device {
        port: Owned,
        handle: Owned,
    }

    fn device(handle: Handle) -> io::Result<Device> {
        let handle = Owned(handle);
        // SAFETY: a new port, then the open handle tied to it.
        let port = unsafe { CreateIoCompletionPort(INVALID, std::ptr::null_mut(), 0, 1) };
        if port.is_null() {
            return Err(io::Error::last_os_error());
        }
        let port = Owned(port);
        if unsafe { CreateIoCompletionPort(handle.0, port.0, 1, 1) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        // Fields drop in order: the port goes before the handle.
        Ok(Device { port, handle })
    }

    pub fn cpu_seconds() -> f64 {
        let (mut c, mut e, mut k, mut u) = (0, 0, 0, 0);
        // SAFETY: out-parameters for the current process.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
        (k + u) as f64 / 1e7
    }

    pub fn free_space(letter: &str) -> io::Result<u64> {
        let root = wide(&format!("{letter}:\\"));
        let (mut free, mut total, mut all) = (0u64, 0u64, 0u64);
        // SAFETY: NUL-terminated path and out-parameters.
        if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, &mut all) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(free)
    }

    /// The raw disk, read-only, unbuffered.
    pub fn open_disk(drive: u32) -> io::Result<Device> {
        let name = wide(&format!(r"\\.\PhysicalDrive{drive}"));
        // SAFETY: NUL-terminated name; 3 = OPEN_EXISTING; share read and write.
        let h = unsafe { CreateFileW(name.as_ptr(), READ, 3, std::ptr::null_mut(), 3, OVERLAPPED | NO_BUFFERING, std::ptr::null_mut()) };
        if h == INVALID {
            let e = io::Error::last_os_error();
            return Err(if e.kind() == io::ErrorKind::PermissionDenied {
                io::Error::new(e.kind(), "Reading the raw disk needs administrator rights.")
            } else {
                e
            });
        }
        device(h)
    }
    /// A new hidden test file, deleted by Windows when its handle closes.
    pub fn create_file(path: &str, size: u64) -> io::Result<Device> {
        let name = wide(path);
        // SAFETY: NUL-terminated name; 1 = CREATE_NEW, so an existing file is never touched.
        let h = unsafe { CreateFileW(name.as_ptr(), READ | WRITE, 0, std::ptr::null_mut(), 1,
            OVERLAPPED | NO_BUFFERING | WRITE_THROUGH | DELETE_ON_CLOSE | HIDDEN, std::ptr::null_mut()) };
        if h == INVALID {
            return Err(io::Error::last_os_error());
        }
        let file = device(h)?;
        let mut at = 0i64;
        // SAFETY: our own handle; 0 = FILE_BEGIN.
        if unsafe { SetFilePointerEx(file.handle.0, size as i64, &mut at, 0) } == 0 || unsafe { SetEndOfFile(file.handle.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(file)
    }

    struct Buffers {
        at: *mut u8,
        size: usize,
    }
    impl Drop for Buffers {
        fn drop(&mut self) {
            // SAFETY: allocated by VirtualAlloc below; 0x8000 = MEM_RELEASE.
            unsafe { VirtualFree(self.at.cast(), 0, 0x8000) };
        }
    }

    pub struct Run {
        pub bytes: u64,
        pub ops: u64,
        pub seconds: f64,
        pub latency: Vec<u32>,
        pub samples: Vec<f64>,
        pub error: Option<String>,
        pub stopped: bool,
    }

    fn issue(device: &Device, buffers: &Buffers, block: usize, write: bool, slot: &mut Slot, offset: u64) -> io::Result<()> {
        slot.overlapped = Overlapped { internal: 0, internal_high: 0, offset: offset as u32, offset_high: (offset >> 32) as u32, event: std::ptr::null_mut() };
        slot.started = Instant::now();
        // SAFETY: the buffer and the boxed OVERLAPPED stay put and untouched until this
        // request's completion is taken from the port.
        let ok = unsafe {
            let buffer = buffers.at.add(slot.index * block);
            if write {
                WriteFile(device.handle.0, buffer, block as u32, std::ptr::null_mut(), &mut slot.overlapped)
            } else {
                ReadFile(device.handle.0, buffer, block as u32, std::ptr::null_mut(), &mut slot.overlapped)
            }
        };
        if ok == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(ERROR_IO_PENDING) {
                return Err(e);
            }
        }
        Ok(())
    }

    /// Runs one test within `region` until `seconds` pass or `limit` bytes are done,
    /// keeping `spec.depth` requests in flight. `tick` gets MB/s and IOPS every 200 ms.
    #[allow(clippy::too_many_arguments)]
    pub fn run(
        device: &Device,
        region: (u64, u64),
        spec: Spec,
        seconds: f64,
        limit: Option<u64>,
        seed: u64,
        tick: &mut dyn FnMut(f64, f64),
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Run> {
        let depth = spec.depth as usize;
        let block = spec.block as usize;
        // SAFETY: plain allocation; 0x3000 = commit|reserve, 4 = read/write. Page
        // alignment satisfies unbuffered I/O on every sector size.
        let at = unsafe { VirtualAlloc(std::ptr::null_mut(), depth * block, 0x3000, 4) } as *mut u8;
        if at.is_null() {
            return Err(io::Error::last_os_error());
        }
        let buffers = Buffers { at, size: depth * block };
        if spec.write {
            // Incompressible data, so drives that compress do not look faster.
            let mut s = seed | 1;
            // SAFETY: the whole allocation, before any request uses it.
            let all = unsafe { std::slice::from_raw_parts_mut(buffers.at, buffers.size) };
            for chunk in all.chunks_mut(8) {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                chunk.copy_from_slice(&s.to_le_bytes()[..chunk.len()]);
            }
        }
        let mut slots: Vec<Box<Slot>> = (0..depth)
            .map(|index| Box::new(Slot {
                overlapped: Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: std::ptr::null_mut() },
                index, started: Instant::now(),
            }))
            .collect();
        let mut offsets = Offsets::new(region.0, region.1, block as u64, spec.random, seed);
        let mut out = Run { bytes: 0, ops: 0, seconds: 0.0, latency: Vec::with_capacity(1 << 16), samples: Vec::new(), error: None, stopped: false };
        let (mut in_flight, mut issued) = (0usize, 0u64);
        let begin = Instant::now();
        let (mut last, mut last_bytes, mut last_ops) = (begin, 0u64, 0u64);
        let duration = Duration::from_secs_f64(seconds);
        let room = |issued: u64| limit.is_none_or(|l| issued * (block as u64) < l);

        let mut stopping = false;
        for slot in slots.iter_mut() {
            if !room(issued) {
                break;
            }
            if let Err(e) = issue(device, &buffers, block, spec.write, slot, offsets.next().unwrap()) {
                out.error = Some(e.to_string());
                stopping = true;
                break;
            }
            issued += 1;
            in_flight += 1;
        }
        let mut entries: Vec<Entry> = (0..64).map(|_| Entry { key: 0, overlapped: std::ptr::null_mut(), internal: 0, bytes: 0 }).collect();
        let mut cancelled_at: Option<Instant> = None;
        while in_flight > 0 {
            let mut removed = 0u32;
            // SAFETY: `entries` holds 64 entries; waits up to 100 ms.
            let ok = unsafe { GetQueuedCompletionStatusEx(device.port.0, entries.as_mut_ptr(), 64, &mut removed, 100, 0) };
            if ok != 0 {
                for e in &entries[..removed as usize] {
                    // SAFETY: every OVERLAPPED issued on this port is the first field of
                    // one of this run's boxed slots (a run waits for all of its requests).
                    let slot = unsafe { &mut *(e.overlapped as *mut Slot) };
                    in_flight -= 1;
                    if e.internal != 0 || e.bytes as usize != block {
                        // 0xC0000120 = STATUS_CANCELLED, from our own stop.
                        if e.internal != 0xC000_0120 && out.error.is_none() {
                            out.error = Some(format!("{} at byte {} failed (status {:#x}, {} bytes)",
                                if spec.write { "A write" } else { "A read" },
                                slot.overlapped.offset as u64 | (slot.overlapped.offset_high as u64) << 32, e.internal, e.bytes));
                        }
                        stopping = true;
                        continue;
                    }
                    out.latency.push(slot.started.elapsed().as_micros().min(u32::MAX as u128) as u32);
                    out.bytes += block as u64;
                    out.ops += 1;
                    if !stopping && begin.elapsed() < duration && room(issued) {
                        match issue(device, &buffers, block, spec.write, slot, offsets.next().unwrap()) {
                            Ok(()) => {
                                issued += 1;
                                in_flight += 1;
                            }
                            Err(err) => {
                                out.error.get_or_insert(err.to_string());
                                stopping = true;
                            }
                        }
                    }
                }
            }
            if last.elapsed() >= SAMPLE {
                let s = last.elapsed().as_secs_f64();
                let mb_s = (out.bytes - last_bytes) as f64 / 1e6 / s;
                out.samples.push(mb_s);
                tick(mb_s, (out.ops - last_ops) as f64 / s);
                (last, last_bytes, last_ops) = (Instant::now(), out.bytes, out.ops);
            }
            if !stopping && stop() {
                stopping = true;
                out.stopped = true;
            }
            if stopping && cancelled_at.is_none() && in_flight > 0 {
                // SAFETY: cancels our own outstanding requests on this handle.
                unsafe { CancelIoEx(device.handle.0, std::ptr::null_mut()) };
                cancelled_at = Some(Instant::now());
            }
            if cancelled_at.is_some_and(|t| t.elapsed() > Duration::from_secs(30)) {
                // Requests that never came back may still use their buffers: keep them.
                std::mem::forget(buffers);
                std::mem::forget(slots);
                return Err(io::Error::other("the drive did not finish its requests after a cancel"));
            }
        }
        out.seconds = begin.elapsed().as_secs_f64();
        Ok(out)
    }
}

/// The disk's size, from the same list the app shows.
fn disk_length(drive: u32) -> Result<u64, String> {
    crate::list_drives()?
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"].as_u64() == Some(drive.into()))
        .and_then(|d| d["size"].as_u64())
        .ok_or_else(|| "The drive is no longer connected.".into())
}

#[cfg(windows)]
fn run_suite(o: Options) -> Result<String, String> {
    use native::*;
    let stop = || STOP.load(Ordering::SeqCst);
    let specs = suite(o.writes && o.letter.is_some());
    let mut file_path = String::new();
    let (handle, region, target) = match &o.letter {
        Some(letter) => {
            let letter: String = letter.chars().take(1).collect::<String>().to_uppercase();
            let size = o.size_mb.clamp(64, 65536) * MB;
            let free = free_space(&letter).map_err(|e| format!("Could not read the free space of {letter}: ({e})"))?;
            if free < size + 512 * MB {
                return Err(format!("{letter}: has {} MB free; the test needs {} MB plus 512 MB to spare.", free / MB, size / MB));
            }
            file_path = format!(r"{letter}:\DewakoSpeedTest-{}.tmp", std::process::id());
            crate::disks::authorize_path(&file_path[..3])?;
            let file = create_file(&file_path, size).map_err(|e| format!("Could not create the test file {file_path}: {e}"))?;
            (file, (0, size), format!("test file on {letter}: ({} MB)", size / MB))
        }
        None => {
            let length = disk_length(o.drive)?;
            let disk = open_disk(o.drive).map_err(|e| e.to_string())?;
            (disk, (0, length / MB * MB), "raw disk, read-only".to_string())
        }
    };
    update(|p| {
        p.target = target.clone();
        p.tests = specs.len() + usize::from(o.letter.is_some()) + usize::from(o.profile);
    });
    let mut step = 0;
    let tick = |mb_s: f64, iops: f64| update(|p| {
        p.mb_s = mb_s;
        p.iops = iops;
        p.samples.push(mb_s);
    });

    // Fill the test file first, so reads find real data on the drive. This is also a
    // sequential write, but into a new file, so it is shown and not scored.
    if o.letter.is_some() {
        update(|p| {
            (p.phase, p.test, p.write, p.samples) = ("Preparing the test file".into(), step, true, Vec::new());
        });
        let fill = Spec { write: true, random: false, block: MB as u32, depth: 8 };
        let r = run(&handle, region, fill, 3600.0, Some(region.1), 7, &mut |a, b| tick(a, b), &stop).map_err(|e| e.to_string())?;
        if let Some(e) = r.error {
            return Err(format!("Preparing the test file: {e}"));
        }
        if r.stopped {
            return Ok("Stopped.".into());
        }
        step += 1;
    }
    for (i, spec) in specs.iter().enumerate() {
        update(|p| {
            (p.phase, p.test, p.write, p.samples, p.mb_s, p.iops) = (spec.name(), step, spec.write, Vec::new(), 0.0, 0.0);
        });
        let cpu = cpu_seconds();
        let r = run(&handle, region, *spec, o.seconds, None, 0x9E37_79B9 + i as u64, &mut |a, b| tick(a, b), &stop).map_err(|e| e.to_string())?;
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
        let cpu = (cpu_seconds() - cpu) / r.seconds.max(1e-9) / cores * 100.0;
        let mut result = summarize(*spec, r.bytes, r.ops, r.seconds, r.latency, cpu, r.samples);
        result.error = r.error;
        update(|p| p.results.push(result));
        if r.stopped {
            return Ok("Stopped.".into());
        }
        step += 1;
    }
    drop(handle);
    if !file_path.is_empty() && std::path::Path::new(&file_path).exists() {
        let _ = std::fs::remove_file(&file_path);
    }

    if o.profile {
        update(|p| {
            (p.phase, p.test, p.write, p.samples) = ("Read speed across the drive".into(), step, false, Vec::new());
        });
        let length = disk_length(o.drive)? / MB * MB;
        let disk = open_disk(o.drive).map_err(|e| format!("Read profile: {e}"))?;
        let chunk = 32 * MB;
        for k in 0..PROFILE_POINTS {
            let at = (length - chunk) / (PROFILE_POINTS as u64 - 1) * k as u64 / MB * MB;
            let spec = Spec { write: false, random: false, block: MB as u32, depth: 8 };
            let r = run(&disk, (at, chunk), spec, 30.0, Some(chunk), 1, &mut |_, _| {}, &stop).map_err(|e| e.to_string())?;
            if r.stopped {
                return Ok("Stopped.".into());
            }
            let mb_s = r.bytes as f64 / 1e6 / r.seconds.max(1e-9);
            update(|p| {
                p.profile.push((at as f64 * 100.0 / length as f64, if r.error.is_some() { 0.0 } else { mb_s }));
                (p.mb_s, p.iops) = (mb_s, mb_s);
            });
        }
    }
    Ok("Finished.".into())
}

#[tauri::command(async)]
pub fn start_speed_test(options: Options) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = options;
        return Err("The speed test runs on Windows only.".into());
    }
    #[cfg(windows)]
    {
        let mut current = job();
        if current.as_ref().is_some_and(|p| p.running) {
            return Err("A speed test is already running.".into());
        }
        if !(1.0..=60.0).contains(&options.seconds) {
            return Err("Each test runs 1 to 60 seconds.".into());
        }
        STOP.store(false, Ordering::SeqCst);
        *current = Some(Progress { running: true, drive: options.drive, phase: "Starting".into(), ..Progress::default() });
        drop(current);
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(|| run_suite(options));
            update(|p| {
                p.running = false;
                p.mb_s = 0.0;
                p.iops = 0.0;
                p.message = match result {
                    Ok(Ok(m)) => m,
                    Ok(Err(e)) => e,
                    Err(_) => "The speed test stopped on an internal error.".into(),
                };
            });
        });
        Ok(())
    }
}

#[tauri::command]
pub fn speed_test_status() -> Option<Progress> {
    job().clone()
}

#[tauri::command]
pub fn stop_speed_test() {
    STOP.store(true, Ordering::SeqCst);
}

#[cfg(all(test, windows))]
mod tests {
    use super::native::*;
    use super::*;

    #[test]
    fn offsets_stay_in_the_region_and_on_blocks() {
        let seq: Vec<u64> = Offsets::new(4096, 3 * 4096, 4096, false, 1).take(5).collect();
        assert_eq!(seq, [4096, 8192, 12288, 4096, 8192]);
        for o in Offsets::new(MB, 64 * MB, 4096, true, 42).take(10_000) {
            assert!(o >= MB && o < 65 * MB && o % 4096 == 0);
        }
    }

    #[test]
    fn suite_has_writes_only_when_asked() {
        assert!(suite(false).iter().all(|s| !s.write));
        assert_eq!(suite(true).iter().filter(|s| s.write).count(), 4);
        assert_eq!(suite(false)[2].name(), "Random read 4 KB, queue 32");
    }

    #[test]
    fn summary_figures() {
        let spec = Spec { write: false, random: true, block: 4096, depth: 1 };
        let r = summarize(spec, 4096 * 1000, 1000, 2.0, (1..=1000).rev().collect(), 1.0, vec![]);
        assert_eq!(r.iops, 500.0);
        assert!((r.mb_s - 2.048).abs() < 1e-9);
        assert_eq!(r.p50_us, 501.0);
        assert_eq!(r.p99_us, 990.0);
        assert_eq!(r.max_us, 1000.0);
    }

    fn temp_path(name: &str) -> String {
        std::env::temp_dir().join(format!("dewako-speed-{name}-{}.tmp", std::process::id())).to_string_lossy().into_owned()
    }

    #[test]
    fn reads_and_writes_a_test_file_that_then_disappears() {
        let path = temp_path("rw");
        let size = 16 * MB;
        let file = create_file(&path, size).unwrap();
        assert!(std::path::Path::new(&path).exists());
        let never = || false;
        for spec in suite(true) {
            let r = run(&file, (0, size), spec, 0.3, None, 3, &mut |_, _| {}, &never).unwrap();
            assert!(r.error.is_none(), "{spec:?}: {:?}", r.error);
            assert!(r.ops > 0 && r.bytes == r.ops * spec.block as u64);
            assert_eq!(r.latency.len() as u64, r.ops);
        }
        // A byte limit stops after exactly that much.
        let fill = Spec { write: true, random: false, block: MB as u32, depth: 4 };
        let r = run(&file, (0, size), fill, 60.0, Some(size), 1, &mut |_, _| {}, &never).unwrap();
        assert_eq!(r.bytes, size);
        drop(file);
        assert!(!std::path::Path::new(&path).exists(), "the test file must be deleted on close");
    }

    #[test]
    fn an_existing_file_is_never_reused() {
        let path = temp_path("exists");
        std::fs::write(&path, b"keep me").unwrap();
        assert!(create_file(&path, MB).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn stop_cancels_and_drains() {
        let path = temp_path("stop");
        let file = create_file(&path, 64 * MB).unwrap();
        let start = Instant::now();
        let stop = || start.elapsed() > Duration::from_millis(150);
        let spec = Spec { write: false, random: true, block: 4096, depth: 32 };
        let r = run(&file, (0, 64 * MB), spec, 30.0, None, 9, &mut |_, _| {}, &stop).unwrap();
        assert!(r.stopped);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_read_past_the_end_is_an_error_not_a_hang() {
        let path = temp_path("end");
        let file = create_file(&path, MB).unwrap();
        let spec = Spec { write: false, random: false, block: MB as u32, depth: 2 };
        let r = run(&file, (4 * MB, MB), spec, 1.0, None, 1, &mut |_, _| {}, &|| false).unwrap();
        assert!(r.error.is_some());
    }

    /// Read-only on a real disk: DEWAKO_SPEED_DISK=1.
    #[test]
    #[ignore]
    fn real_disk_read_only() {
        let n: u32 = std::env::var("DEWAKO_SPEED_DISK").unwrap().parse().unwrap();
        let length = super::disk_length(n).unwrap();
        let disk = open_disk(n).unwrap();
        for spec in suite(false) {
            let r = run(&disk, (0, length / MB * MB), spec, 2.0, None, 5, &mut |_, _| {}, &|| false).unwrap();
            let s = summarize(spec, r.bytes, r.ops, r.seconds, r.latency, 0.0, r.samples);
            println!("SPEED disk {n} {}: {:.0} MB/s, {:.0} IOPS, mean {:.0} µs, p99 {:.0} µs", s.name, s.mb_s, s.iops, s.mean_us, s.p99_us);
        }
    }
}
