//! Overlapped disk I/O through an I/O completion port: several reads and writes in
//! flight at once, instead of one blocking read on a thread and one blocking write.
//!
//! Each of `depth` slots owns its buffers (page-aligned, from VirtualAlloc) and carries
//! one piece at a time through its steps: read, hash, write. A slot takes its next piece
//! only when every request on its buffers has completed, so no buffer is touched or
//! freed while Windows may still be reading into or writing from it. On an error or a
//! cancel, the outstanding requests are cancelled and their completions waited for
//! before anything is freed; the same happens if the engine is left by a panic.
//!
//! Pieces go to distinct places, so the order in which writes finish does not matter.
//! Results are kept per piece, in the pieces' order.
use crate::fastcopy::{Copied, Hashed, Range, Tick};
use crate::imaging::{BLOCK, read_at};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::time::Instant;

type Handle = *mut c_void;
const INVALID: Handle = -1isize as Handle;
const PENDING: i32 = 997; // ERROR_IO_PENDING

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

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ReOpenFile(original: Handle, access: u32, share: u32, flags: u32) -> Handle;
    fn CreateFileW(name: *const u16, access: u32, share: u32, security: *mut c_void, disposition: u32, flags: u32, template: Handle) -> Handle;
    fn ReadFile(file: Handle, buffer: *mut u8, length: u32, done: *mut u32, overlapped: *mut Overlapped) -> i32;
    fn WriteFile(file: Handle, buffer: *const u8, length: u32, done: *mut u32, overlapped: *mut Overlapped) -> i32;
    fn CreateIoCompletionPort(file: Handle, port: Handle, key: usize, threads: u32) -> Handle;
    fn GetQueuedCompletionStatusEx(port: Handle, entries: *mut Entry, count: u32, removed: *mut u32, ms: u32, alertable: i32) -> i32;
    fn GetOverlappedResult(file: Handle, overlapped: *mut Overlapped, done: *mut u32, wait: i32) -> i32;
    fn CancelIoEx(file: Handle, overlapped: *mut Overlapped) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn VirtualAlloc(at: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(at: *mut c_void, size: usize, kind: u32) -> i32;
}

struct Owned(Handle);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this module and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// A second handle to the same disk, opened for overlapped I/O: by its device path when
/// given (ReOpenFile refuses disk devices), otherwise from the open file.
fn reopen(file: &File, path: Option<&str>, write: bool) -> std::io::Result<Owned> {
    const READ: u32 = 0x8000_0000;
    const WRITE: u32 = 0x4000_0000;
    const SHARE: u32 = 3;
    const OVERLAPPED: u32 = 0x4000_0000;
    let access = if write { READ | WRITE } else { READ };
    // For the replacement tests: the disk is swapped before the second handle opens it.
    #[cfg(test)]
    if let Some(seconds) = std::env::var("GATE_PAUSE_REOPEN").ok().filter(|_| write).and_then(|s| s.parse().ok()) {
        println!("pausing {seconds} s before reopening the disk for writing");
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        crate::disks::test_unprotect_arrival();
    }
    let handle = match path {
        Some(path) => {
            let name: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            // SAFETY: `name` is NUL-terminated; 3 is OPEN_EXISTING.
            unsafe { CreateFileW(name.as_ptr(), access, SHARE, std::ptr::null_mut(), 3, OVERLAPPED, std::ptr::null_mut()) }
        }
        // SAFETY: `file` is an open handle for the duration of the call.
        None => unsafe { ReOpenFile(file.as_raw_handle() as Handle, access, SHARE, OVERLAPPED) },
    };
    if handle == INVALID || handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let owned = Owned(handle);
    // Opening by path goes by the disk number, which a replacement can have taken over.
    // The new handle must be on the very device `file`, which was authorized, is on.
    if path.is_some() {
        // SAFETY: `owned` holds an open handle, borrowed here and not closed by the File.
        let new = std::mem::ManuallyDrop::new(unsafe { <File as std::os::windows::io::FromRawHandle>::from_raw_handle(owned.0.cast()) });
        let names = (crate::disks::sys::handle_name(file), crate::disks::sys::handle_name(&new));
        if names.0.is_none() || names.0 != names.1 {
            return Err(std::io::Error::other("the disk was removed or replaced"));
        }
    }
    Ok(owned)
}

/// Page-aligned memory, which satisfies every disk's alignment requirement.
struct Buffer {
    at: *mut u8,
    size: usize,
}

impl Buffer {
    fn new(size: usize) -> std::io::Result<Buffer> {
        // SAFETY: a plain allocation request: MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE.
        let at = unsafe { VirtualAlloc(std::ptr::null_mut(), size, 0x3000, 4) } as *mut u8;
        if at.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Buffer { at, size })
    }
    /// SAFETY: no request may be in flight on this buffer.
    unsafe fn bytes(&mut self, length: usize) -> &mut [u8] {
        // SAFETY: `at` holds `size` bytes, and the caller keeps Windows off them.
        unsafe { std::slice::from_raw_parts_mut(self.at, length.min(self.size)) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: allocated by VirtualAlloc above; MEM_RELEASE frees all of it.
        unsafe { VirtualFree(self.at as *mut c_void, 0, 0x8000) };
    }
}

/// What a slot's request was.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    ReadSource,
    ReadTarget,
    Write,
}

/// One request. The OVERLAPPED comes first, so a completion's pointer leads back here.
#[repr(C)]
struct Request {
    overlapped: Overlapped,
    slot: usize,
    kind: Kind,
    started: Instant,
}

struct Slot {
    /// Request 0 uses buffer 0 (source data, and the write from it); request 1 uses
    /// buffer 1 (the target's data in an update).
    requests: [Box<Request>; 2],
    buffers: [Buffer; 2],
    piece: usize,
    /// Requests of this slot not yet completed.
    waiting: u8,
    /// Requests of this slot whose completion has not been handled yet.
    unhandled: u8,
    /// Results of the reads, kept until both are in.
    source_ok: bool,
    target_ok: bool,
}

/// What to do with each piece.
pub enum Job<'a> {
    /// Read the source, hash, write the target.
    Copy,
    /// Read both; write the source's piece where they differ.
    Update,
    /// Read the target and compare with these hashes, one per piece of the list.
    Verify(&'a [Hashed]),
    /// Read the source only, for measuring; hashes if asked.
    #[cfg_attr(not(test), allow(dead_code))]
    Read { hash: bool },
    /// Write the target only, from buffers of noise, for measuring.
    #[cfg_attr(not(test), allow(dead_code))]
    Write,
}

/// Size of each request and how many slots carry pieces at once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub piece: usize,
    pub depth: usize,
}

/// Measurements of a run.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub reads: u64,
    pub writes: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    /// Microseconds from submitting each request to its completion.
    pub read_latency: Vec<u32>,
    pub write_latency: Vec<u32>,
    /// Requests in flight, averaged over the run's time.
    pub queue: f64,
    pub seconds: f64,
}

/// The outcome of a run: the pieces done (None if cancelled), bytes that differ in a
/// verify, and the measurements.
pub struct Outcome {
    pub copied: Option<Copied>,
    pub differ: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub stats: Stats,
}

/// The two disks: overlapped handles for the work, plain ones for the rare retry of an
/// unreadable piece, block by block, and `base` added to every place (for partitions).
pub struct Disks<'a> {
    pub source: &'a mut File,
    pub target: Option<&'a mut File>,
    pub source_base: u64,
    pub target_base: u64,
    /// Device paths such as `\\.\PhysicalDrive1`, for disks.
    pub source_path: Option<String>,
    pub target_path: Option<String>,
}

/// Whether the engine can carry `list`: every piece must start and end on a sector.
pub fn fits(list: &[Range], sector: u64, bases: (u64, u64)) -> bool {
    let sector = sector.max(512);
    bases.0 % sector == 0 && bases.1 % sector == 0 && list.iter().all(|&(at, length)| at % sector == 0 && length % sector == 0)
}

/// Waits for every request still in flight, cancelling them first, when the engine is
/// left early (an error, a cancel, a panic). Until then the buffers stay allocated.
struct Drain<'a> {
    port: Handle,
    handles: [Handle; 2],
    outstanding: &'a std::cell::Cell<usize>,
}

impl Drop for Drain<'_> {
    fn drop(&mut self) {
        if self.outstanding.get() == 0 {
            return;
        }
        for h in self.handles {
            if !h.is_null() {
                // SAFETY: cancels every request of this thread's handles; harmless if none.
                unsafe { CancelIoEx(h, std::ptr::null_mut()) };
            }
        }
        let mut entries: [Entry; 16] = unsafe { std::mem::zeroed() };
        while self.outstanding.get() > 0 {
            let mut removed = 0u32;
            // SAFETY: `entries` has room for 16; INFINITE wait, since every request
            // completes once cancelled.
            let ok = unsafe { GetQueuedCompletionStatusEx(self.port, entries.as_mut_ptr(), 16, &mut removed, u32::MAX, 0) };
            if ok == 0 {
                break;
            }
            self.outstanding.set(self.outstanding.get().saturating_sub(removed as usize));
        }
    }
}

/// Runs `job` over `list` (places and lengths, each at most `settings.piece`).
pub fn run(
    job: Job,
    disks: Disks,
    list: &[Range],
    settings: Settings,
    tick: Tick,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> std::io::Result<Outcome> {
    let Disks { source, target, source_base, target_base, source_path, target_path } = disks;
    let started = Instant::now();
    let writes = matches!(job, Job::Copy | Job::Update | Job::Write);
    let reads_target = matches!(job, Job::Update | Job::Verify(_));
    if (writes || reads_target) && target.is_none() {
        return Err(std::io::Error::other("this job needs a target"));
    }
    let source_io = if matches!(job, Job::Verify(_) | Job::Write) { None } else { Some(reopen(source, source_path.as_deref(), false)?) };
    let target_io = match &target {
        Some(t) if writes || reads_target => Some(reopen(t, target_path.as_deref(), writes)?),
        _ => None,
    };
    // SAFETY: creating a new port with no file yet.
    let port = unsafe { CreateIoCompletionPort(INVALID, std::ptr::null_mut(), 0, 1) };
    if port.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let port = Owned(port);
    for io in [&source_io, &target_io].into_iter().flatten() {
        // SAFETY: both handles are open and were opened for overlapped I/O.
        if unsafe { CreateIoCompletionPort(io.0, port.0, 0, 0) }.is_null() {
            return Err(std::io::Error::last_os_error());
        }
    }
    let largest = list.iter().map(|r| r.1 as usize).max().unwrap_or(0).max(BLOCK);
    let depth = settings.depth.clamp(1, list.len().max(1));
    let mut slots = Vec::with_capacity(depth);
    for i in 0..depth {
        let request = |kind| {
            Box::new(Request {
                overlapped: Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event: std::ptr::null_mut() },
                slot: i,
                kind,
                started: Instant::now(),
            })
        };
        slots.push(Slot {
            requests: [request(Kind::ReadSource), request(Kind::ReadTarget)],
            buffers: [Buffer::new(largest)?, Buffer::new(if matches!(job, Job::Update) { largest } else { BLOCK })?],
            piece: 0,
            waiting: 0,
            unhandled: 0,
            source_ok: false,
            target_ok: false,
        });
    }

    if matches!(job, Job::Write) {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for slot in slots.iter_mut() {
            // SAFETY: no request is in flight yet.
            for b in unsafe { slot.buffers[0].bytes(largest) } {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
        }
    }
    let outstanding = std::cell::Cell::new(0usize);
    let handles = [source_io.as_ref().map_or(std::ptr::null_mut(), |h| h.0), target_io.as_ref().map_or(std::ptr::null_mut(), |h| h.0)];
    // Declared after the slots and handles, so it is dropped first: nothing is freed
    // before every request has completed.
    let _drain = Drain { port: port.0, handles, outstanding: &outstanding };

    let mut stats = Stats::default();
    let mut hashes: Vec<Option<(Hashed, bool)>> = vec![None; list.len()];
    let (mut done, mut bad, mut written, mut differ) = (0u64, 0u64, 0u64, 0u64);
    let mut next = 0usize;
    let mut failure: Option<std::io::Error> = None;
    let mut stopping = false;
    let mut last = Instant::now();
    let mut queue_area = 0f64;
    // Completions to handle: (slot, kind, ok, bytes, error).
    let mut events: VecDeque<(usize, Kind, Option<std::io::Error>)> = VecDeque::new();
    let source = source;
    // The handle that was authorized; the overlapped one is on the same device.
    let checked: Option<File> = match target.as_deref().filter(|_| writes) {
        Some(f) => Some(crate::disks::duplicate(f)?),
        None => None,
    };
    let mut target = target;

    // Submits a request; a failure to submit becomes a completion with that error.
    let submit = |slot: &mut Slot, which: usize, kind: Kind, at: u64, length: usize, events: &mut VecDeque<(usize, Kind, Option<std::io::Error>)>, outstanding: &std::cell::Cell<usize>, stats: &mut Stats| {
        let index = slot.requests[which].slot;
        let request = &mut slot.requests[which];
        request.kind = kind;
        request.started = Instant::now();
        request.overlapped = Overlapped { internal: 0, internal_high: 0, offset: at as u32, offset_high: (at >> 32) as u32, event: std::ptr::null_mut() };
        let buffer = slot.buffers[which].at;
        let pointer = &mut request.overlapped as *mut Overlapped;
        slot.unhandled += 1;
        if kind == Kind::Write
            && let Some(Err(e)) = checked.as_ref().map(crate::disks::same_media)
        {
            events.push_back((index, kind, Some(e)));
            return;
        }
        // SAFETY: the buffer holds `length` bytes and is not touched until this request
        // completes; the OVERLAPPED is boxed, so it does not move meanwhile.
        let ok = unsafe {
            match kind {
                Kind::ReadSource => ReadFile(handles[0], buffer, length as u32, std::ptr::null_mut(), pointer),
                Kind::ReadTarget => ReadFile(handles[1], buffer, length as u32, std::ptr::null_mut(), pointer),
                Kind::Write => WriteFile(handles[1], buffer, length as u32, std::ptr::null_mut(), pointer),
            }
        };
        let error = std::io::Error::last_os_error();
        if ok == 0 && error.raw_os_error() != Some(PENDING) {
            events.push_back((index, kind, Some(error)));
            return;
        }
        if kind == Kind::Write {
            stats.writes += 1;
        } else {
            stats.reads += 1;
        }
        slot.waiting += 1;
        outstanding.set(outstanding.get() + 1);
    };

    // Starts the slot's next piece, if there is one and the run goes on.
    let start = |slot: &mut Slot, next: &mut usize, stopping: bool, events: &mut VecDeque<_>, stats: &mut Stats| -> bool {
        if stopping || *next >= list.len() {
            return false;
        }
        slot.piece = *next;
        *next += 1;
        let (at, length) = list[slot.piece];
        slot.source_ok = false;
        slot.target_ok = false;
        match job {
            Job::Copy | Job::Read { .. } => submit(slot, 0, Kind::ReadSource, source_base + at, length as usize, events, &outstanding, stats),
            Job::Write => submit(slot, 0, Kind::Write, target_base + at, length as usize, events, &outstanding, stats),
            Job::Update => {
                submit(slot, 0, Kind::ReadSource, source_base + at, length as usize, events, &outstanding, stats);
                submit(slot, 1, Kind::ReadTarget, target_base + at, length as usize, events, &outstanding, stats);
            }
            // The target's piece is read into buffer 0, as the hash is all that is kept.
            Job::Verify(_) => submit(slot, 0, Kind::ReadTarget, target_base + at, length as usize, events, &outstanding, stats),
        }
        true
    };

    for slot in slots.iter_mut() {
        start(slot, &mut next, false, &mut events, &mut stats);
    }
    let mut entries: [Entry; 64] = unsafe { std::mem::zeroed() };
    loop {
        if !stopping && (failure.is_some() || cancelled()) {
            stopping = true;
            for h in handles.into_iter().filter(|h| !h.is_null()) {
                // SAFETY: cancels this handle's outstanding requests; they still complete.
                unsafe { CancelIoEx(h, std::ptr::null_mut()) };
            }
        }
        if events.is_empty() {
            if outstanding.get() == 0 {
                break;
            }
            let mut removed = 0u32;
            // SAFETY: room for 64 entries; waits up to 100 ms so a cancel is seen.
            let ok = unsafe { GetQueuedCompletionStatusEx(port.0, entries.as_mut_ptr(), 64, &mut removed, 100, 0) };
            let now = Instant::now();
            queue_area += outstanding.get() as f64 * (now - last).as_secs_f64();
            last = now;
            if ok == 0 {
                continue; // timed out
            }
            for entry in &entries[..removed as usize] {
                // SAFETY: every OVERLAPPED given to Windows is the first field of a Request.
                let request = unsafe { &mut *(entry.overlapped as *mut Request) };
                outstanding.set(outstanding.get() - 1);
                let slot = &mut slots[request.slot];
                slot.waiting -= 1;
                let micros = request.started.elapsed().as_micros().min(u32::MAX as u128) as u32;
                let length = list[slot.piece].1;
                let error = if entry.internal != 0 || entry.bytes as u64 != length {
                    let file = if request.kind == Kind::ReadSource { handles[0] } else { handles[1] };
                    let mut moved = 0u32;
                    // SAFETY: the request has completed; this only reads its result.
                    let fine = unsafe { GetOverlappedResult(file, &mut request.overlapped, &mut moved, 0) };
                    Some(if fine == 0 { std::io::Error::last_os_error() } else { std::io::Error::other("short transfer") })
                } else {
                    None
                };
                match request.kind {
                    Kind::Write => {
                        stats.write_latency.push(micros);
                        stats.write_bytes += entry.bytes as u64;
                    }
                    kind => {
                        stats.read_latency.push(micros);
                        stats.read_bytes += entry.bytes as u64;
                        if error.is_none() {
                            if kind == Kind::ReadSource { slot.source_ok = true } else { slot.target_ok = true }
                        }
                    }
                }
                events.push_back((request.slot, request.kind, error));
            }
            continue;
        }

        let (index, kind, error) = events.pop_front().unwrap();
        let slot = &mut slots[index];
        slot.unhandled -= 1;
        if stopping {
            continue; // the run is ending: this request is accounted for, nothing more
        }
        let piece = slot.piece;
        let (at, length) = list[piece];
        let length = length as usize;
        if kind == Kind::Write {
            if let Some(e) = error {
                failure = Some(e);
                continue;
            }
            done += length as u64;
            written += length as u64;
            tick(done, bad, written);
        } else {
            if slot.unhandled > 0 {
                continue; // the other read of an update is still to come
            }
            // Every read of this piece is in. Retry what failed on the plain handles,
            // whole and then block by block; blocks that still fail are zeros, counted.
            let retry = |file: &mut File, base: u64, data: &mut [u8]| -> u64 {
                if read_at(file, base + at, data).is_ok() {
                    return 0;
                }
                let mut missing = 0;
                for (i, block) in data.chunks_mut(BLOCK).enumerate() {
                    if read_at(file, base + at + (i * BLOCK) as u64, block).is_err() {
                        block.fill(0);
                        missing += block.len() as u64;
                    }
                }
                missing
            };
            let mut lost = 0;
            if matches!(job, Job::Verify(_)) {
                if !slot.target_ok {
                    if let Some(t) = target.as_deref_mut() {
                        // SAFETY: no request of this slot is in flight.
                        lost = retry(t, target_base, unsafe { slot.buffers[0].bytes(length) });
                    }
                }
            } else if !slot.source_ok {
                // SAFETY: no request of this slot is in flight.
                lost = retry(source, source_base, unsafe { slot.buffers[0].bytes(length) });
            }
            // SAFETY: no request of this slot is in flight.
            let data = unsafe { slot.buffers[0].bytes(length) };
            let hash = if matches!(job, Job::Read { hash: false }) { [0; 32] } else { *blake3::hash(data).as_bytes() };
            match job {
                Job::Copy => {
                    bad += lost;
                    hashes[piece] = Some(((at, length as u64, hash), true));
                    submit(slot, 0, Kind::Write, target_base + at, length, &mut events, &outstanding, &mut stats);
                    continue;
                }
                Job::Update => {
                    bad += lost;
                    let same = slot.target_ok && {
                        // SAFETY: no request of this slot is in flight.
                        let theirs = unsafe { slot.buffers[1].bytes(length) };
                        *blake3::hash(theirs).as_bytes() == hash
                    };
                    hashes[piece] = Some(((at, length as u64, hash), !same));
                    if !same {
                        submit(slot, 0, Kind::Write, target_base + at, length, &mut events, &outstanding, &mut stats);
                        continue;
                    }
                    done += length as u64;
                    tick(done, bad, written);
                }
                Job::Verify(expected) => {
                    if hash != expected[piece].2 || lost > 0 {
                        let mut ours = vec![0u8; length];
                        differ += match read_at(source, source_base + at, &mut ours) {
                            Ok(()) => ours.iter().zip(data.iter()).filter(|(a, b)| a != b).count().max(1) as u64,
                            // The source cannot be read there either: count the whole piece.
                            Err(_) => length as u64,
                        };
                    }
                    done += length as u64;
                    tick(done, differ, 0);
                }
                Job::Write => {}
                Job::Read { .. } => {
                    bad += lost;
                    done += length as u64;
                    tick(done, bad, 0);
                }
            }
        }
        // The slot's piece is finished: it takes the next one.
        start(slot, &mut next, stopping, &mut events, &mut stats);
    }
    stats.seconds = started.elapsed().as_secs_f64();
    stats.queue = if stats.seconds > 0.0 { queue_area / stats.seconds } else { 0.0 };
    if let Some(e) = failure {
        return Err(e);
    }
    if stopping {
        return Ok(Outcome { copied: None, differ, stats });
    }
    let mut copied = Copied { bad, ..Copied::default() };
    if matches!(job, Job::Copy | Job::Update) {
        for (i, entry) in hashes.into_iter().enumerate() {
            let (hashed, wrote) = entry.expect("every piece was done");
            if wrote {
                copied.written.push(i);
            }
            copied.pieces.push(hashed);
        }
    }
    Ok(Outcome { copied: Some(copied), differ, stats })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    const MB: u64 = 1 << 20;

    fn file(name: &str, data: &[u8]) -> (std::path::PathBuf, File) {
        let path = std::env::temp_dir().join(format!("dewako-ov-{}-{name}", std::process::id()));
        let mut f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        f.write_all(data).unwrap();
        f.sync_all().unwrap();
        (path, f)
    }

    fn contents(f: &mut File) -> Vec<u8> {
        let mut out = Vec::new();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.read_to_end(&mut out).unwrap();
        out
    }

    fn noise(size: usize, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        (0..size).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x as u8 }).collect()
    }

    fn never() -> bool {
        false
    }

    fn go(job: Job, source: &mut File, target: &mut File, list: &[Range], piece: usize, depth: usize, bases: (u64, u64)) -> Outcome {
        let disks = Disks { source, target: Some(target), source_base: bases.0, target_base: bases.1, source_path: None, target_path: None };
        run(job, disks, list, Settings { piece, depth }, &mut |_, _, _| {}, &never).unwrap()
    }

    #[test]
    fn copies_ranges_with_many_requests_in_flight() {
        let source = noise(40 * MB as usize, 7);
        let (p1, mut src) = file("copy-src", &source);
        let (p2, mut dst) = file("copy-dst", &vec![0xEE; 40 * MB as usize]);
        // Gaps between ranges, a range shorter than a piece, and an odd last piece.
        let ranges = [(0, 3 * MB), (5 * MB, 4096), (8 * MB, 20 * MB + 8192)];
        let list = crate::fastcopy::pieces(&ranges, MB);
        let out = go(Job::Copy, &mut src, &mut dst, &list, MB as usize, 8, (0, 0));
        let copied = out.copied.unwrap();
        assert_eq!(copied.pieces.len(), list.len());
        assert_eq!(copied.written.len(), list.len());
        assert_eq!(copied.bad, 0);
        let got = contents(&mut dst);
        for (i, &(at, len)) in list.iter().enumerate() {
            let (a, b) = (at as usize, (at + len) as usize);
            assert_eq!(&got[a..b], &source[a..b]);
            assert_eq!(copied.pieces[i], (at, len, *blake3::hash(&source[a..b]).as_bytes()));
        }
        // Outside the ranges the target is untouched.
        assert!(got[3 * MB as usize..5 * MB as usize].iter().all(|&b| b == 0xEE));
        assert!(got[29 * MB as usize..].iter().all(|&b| b == 0xEE));
        assert_eq!(out.stats.reads, list.len() as u64);
        assert_eq!(out.stats.writes, list.len() as u64);
        assert!(out.stats.queue > 0.0);
        drop((src, dst));
        let _ = (std::fs::remove_file(p1), std::fs::remove_file(p2));
    }

    #[test]
    fn same_result_as_the_thread_pipeline() {
        let source = noise(24 * MB as usize, 3);
        let (p1, mut src) = file("same-src", &source);
        let (p2, mut a) = file("same-a", &vec![0; 24 * MB as usize]);
        let (p3, mut b) = file("same-b", &vec![0; 24 * MB as usize]);
        let ranges = [(MB, 10 * MB), (16 * MB, 8 * MB)];
        let list = crate::fastcopy::pieces(&ranges, 8 * MB);
        let ours = go(Job::Copy, &mut src, &mut a, &list, 8 * MB as usize, 4, (0, 0)).copied.unwrap();
        let theirs = crate::fastcopy::copy_ranges(&mut src, &mut b, &ranges, &mut |_, _, _| {}, &never).unwrap().unwrap();
        assert_eq!(ours.pieces, theirs.pieces);
        assert_eq!(contents(&mut a), contents(&mut b));
        drop((src, a, b));
        let _ = (std::fs::remove_file(p1), std::fs::remove_file(p2), std::fs::remove_file(p3));
    }

    #[test]
    fn update_writes_only_changed_pieces_and_verify_finds_differences() {
        let mut source = noise(16 * MB as usize, 11);
        let (p2, mut dst) = file("upd-dst", &source);
        source[5 * MB as usize + 17] ^= 0xFF;
        source[12 * MB as usize] ^= 0x01;
        let (p1, mut src) = file("upd-src", &source);
        let list = crate::fastcopy::pieces(&[(0, 16 * MB)], 2 * MB);
        let out = go(Job::Update, &mut src, &mut dst, &list, 2 * MB as usize, 4, (0, 0));
        let copied = out.copied.unwrap();
        assert_eq!(copied.written, vec![2, 6]);
        assert_eq!(out.stats.writes, 2);
        assert_eq!(contents(&mut dst), source);

        let verified = go(Job::Verify(&copied.pieces), &mut src, &mut dst, &list, 2 * MB as usize, 4, (0, 0));
        assert_eq!(verified.differ, 0);
        assert!(verified.copied.is_some());
        dst.seek(SeekFrom::Start(9 * MB)).unwrap();
        dst.write_all(&[1, 2, 3]).unwrap();
        dst.sync_all().unwrap();
        let verified = go(Job::Verify(&copied.pieces), &mut src, &mut dst, &list, 2 * MB as usize, 4, (0, 0));
        assert!(verified.differ >= 1 && verified.differ <= 3, "{}", verified.differ);
        drop((src, dst));
        let _ = (std::fs::remove_file(p1), std::fs::remove_file(p2));
    }

    #[test]
    fn bases_shift_both_sides() {
        let source = noise(8 * MB as usize, 5);
        let (p1, mut src) = file("base-src", &source);
        let (p2, mut dst) = file("base-dst", &vec![0; 8 * MB as usize]);
        let list = crate::fastcopy::pieces(&[(0, 2 * MB)], MB);
        go(Job::Copy, &mut src, &mut dst, &list, MB as usize, 2, (4 * MB, MB)).copied.unwrap();
        let got = contents(&mut dst);
        assert_eq!(&got[MB as usize..3 * MB as usize], &source[4 * MB as usize..6 * MB as usize]);
        assert!(got[..MB as usize].iter().all(|&b| b == 0));
        drop((src, dst));
        let _ = (std::fs::remove_file(p1), std::fs::remove_file(p2));
    }

    #[test]
    fn cancel_waits_for_requests_and_reports_none() {
        let source = noise(32 * MB as usize, 9);
        let (p1, mut src) = file("cancel-src", &source);
        let (p2, mut dst) = file("cancel-dst", &vec![0; 32 * MB as usize]);
        let list = crate::fastcopy::pieces(&[(0, 32 * MB)], MB);
        let seen = std::sync::atomic::AtomicU64::new(0);
        let cancelled = || seen.load(std::sync::atomic::Ordering::SeqCst) >= 3 * MB;
        let disks = Disks { source: &mut src, target: Some(&mut dst), source_base: 0, target_base: 0, source_path: None, target_path: None };
        let out = run(Job::Copy, disks, &list, Settings { piece: MB as usize, depth: 16 },
            &mut |done, _, _| seen.store(done, std::sync::atomic::Ordering::SeqCst), &cancelled).unwrap();
        assert!(out.copied.is_none());
        assert!(out.stats.writes < list.len() as u64);
        drop((src, dst));
        let _ = (std::fs::remove_file(p1), std::fs::remove_file(p2));
    }

    #[test]
    fn a_target_that_cannot_be_written_is_an_error() {
        let (p1, mut src) = file("ro-src", &noise(4 * MB as usize, 1));
        let (p2, dst) = file("ro-dst", &vec![0; 4 * MB as usize]);
        drop(dst);
        let mut permissions = std::fs::metadata(&p2).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&p2, permissions.clone()).unwrap();
        let mut read_only = File::open(&p2).unwrap();
        let list = crate::fastcopy::pieces(&[(0, 4 * MB)], MB);
        let disks = Disks { source: &mut src, target: Some(&mut read_only), source_base: 0, target_base: 0, source_path: None, target_path: None };
        assert!(run(Job::Copy, disks, &list, Settings { piece: MB as usize, depth: 4 }, &mut |_, _, _| {}, &never).is_err());
        drop((src, read_only));
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(&p2, permissions).unwrap();
        let _ = (std::fs::remove_file(p1), std::fs::remove_file(p2));
    }

    #[test]
    fn a_read_past_the_end_is_retried_and_counted_as_zeros() {
        // The source is shorter than the piece asked for: the request comes back short,
        // the retry fails, and the missing blocks are written as zeros and counted.
        let source = noise(3 * MB as usize, 2);
        let (p1, mut src) = file("short-src", &source);
        let (p2, mut dst) = file("short-dst", &vec![0xAA; 4 * MB as usize]);
        let list = crate::fastcopy::pieces(&[(0, 4 * MB)], MB);
        let copied = go(Job::Copy, &mut src, &mut dst, &list, MB as usize, 4, (0, 0)).copied.unwrap();
        assert_eq!(copied.bad, MB);
        let got = contents(&mut dst);
        assert_eq!(&got[..3 * MB as usize], &source[..]);
        assert!(got[3 * MB as usize..].iter().all(|&b| b == 0));
        drop((src, dst));
        let _ = (std::fs::remove_file(p1), std::fs::remove_file(p2));
    }

    #[test]
    fn pieces_must_sit_on_sectors() {
        assert!(fits(&[(0, 4096), (8192, 512)], 512, (0, 1 << 20)));
        assert!(!fits(&[(0, 4096), (8192, 512)], 4096, (0, 0)));
        assert!(!fits(&[(100, 512)], 512, (0, 0)));
        assert!(!fits(&[(0, 512)], 512, (7, 0)));
    }

    /// Reads the start of a physical disk, read-only: DEWAKO_READ_DISK=<number>.
    #[test]
    #[ignore]
    fn real_read_only() {
        let number: u32 = std::env::var("DEWAKO_READ_DISK").unwrap().parse().unwrap();
        let mut disk = File::open(format!(r"\\.\PhysicalDrive{number}")).unwrap();
        let list = crate::fastcopy::pieces(&[(0, 64 * MB)], MB);
        let path = format!(r"\\.\PhysicalDrive{number}");
        let disks = Disks { source: &mut disk, target: None, source_base: 0, target_base: 0, source_path: Some(path), target_path: None };
        let out = run(Job::Read { hash: true }, disks, &list, Settings { piece: MB as usize, depth: 4 }, &mut |_, _, _| {}, &never);
        match out {
            Ok(o) => println!("read {} bytes in {:.3}s, bad {}", o.stats.read_bytes, o.stats.seconds, o.copied.map_or(0, |c| c.bad)),
            Err(e) => panic!("{e}"),
        }
    }
}
