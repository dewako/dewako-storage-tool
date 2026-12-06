//! Evaluation of Windows I/O rings (CreateIoRing, Windows 11) as a read backend, kept
//! apart from the clone engine: it is compiled for tests only and is not used by the app
//! unless measurements show it beats overlapped I/O with sound error and cancel handling.
//! See docs/CLONING.md for the results.
#![cfg(all(test, windows))]

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::time::Instant;

type Handle = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct HandleRef {
    kind: u32,
    handle: Handle,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BufferRef {
    kind: u32,
    address: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CreateFlags {
    required: u32,
    advisory: u32,
}

#[repr(C)]
#[derive(Default)]
struct Completion {
    user: usize,
    result: i32,
    information: usize,
}

#[repr(C)]
#[derive(Default, Debug)]
pub struct Capabilities {
    pub max_version: u32,
    pub max_submission: u32,
    pub max_completion: u32,
    pub features: u32,
}

#[link(name = "kernelbase", kind = "raw-dylib")]
unsafe extern "system" {
    fn QueryIoRingCapabilities(caps: *mut Capabilities) -> i32;
    fn CreateIoRing(version: u32, flags: CreateFlags, submission: u32, completion: u32, ring: *mut Handle) -> i32;
    fn BuildIoRingReadFile(ring: Handle, file: HandleRef, data: BufferRef, length: u32, offset: u64, user: usize, flags: u32) -> i32;
    fn BuildIoRingCancelRequest(ring: Handle, file: HandleRef, op: usize, user: usize) -> i32;
    fn SubmitIoRing(ring: Handle, wait: u32, ms: u32, submitted: *mut u32) -> i32;
    fn PopIoRingCompletion(ring: Handle, cqe: *mut Completion) -> i32;
    fn CloseIoRing(ring: Handle) -> i32;
}

const RAW: u32 = 0;
/// IORING_VERSION_3 (the SDK numbers them 1, 2, 300, 400).
pub const VERSION_3: u32 = 300;
const CANCEL: usize = usize::MAX;
/// HRESULT_FROM_WIN32(ERROR_OPERATION_ABORTED)
const ABORTED: i32 = 0x800703E3u32 as i32;

fn hr(code: i32, what: &str) -> std::io::Result<()> {
    if code < 0 { Err(std::io::Error::other(format!("{what} failed: HRESULT {code:#010x}"))) } else { Ok(()) }
}

pub fn capabilities() -> Option<Capabilities> {
    let mut c = Capabilities::default();
    // SAFETY: out-parameter of the documented size.
    (unsafe { QueryIoRingCapabilities(&mut c) } >= 0).then_some(c)
}

struct Ring(Handle);

impl Drop for Ring {
    fn drop(&mut self) {
        // SAFETY: the ring was created by CreateIoRing; closing it waits for nothing, so
        // callers drain their requests before the buffers go (see `read`).
        unsafe { CloseIoRing(self.0) };
    }
}

pub struct Report {
    pub bytes: u64,
    pub seconds: f64,
    pub latency: Vec<u32>,
    pub errors: Vec<(u64, i32)>,
    pub cancelled: usize,
}

/// Reads `pieces` (offset, length) with `depth` requests in flight, hashing each piece
/// with BLAKE3 when `hash`. A failed piece is recorded, not retried. When `stop_after`
/// pieces have completed, every outstanding request is cancelled and drained.
pub fn read(file: &File, pieces: &[(u64, u32)], depth: usize, hash: bool, stop_after: Option<usize>) -> std::io::Result<Report> {
    let mut ring: Handle = std::ptr::null_mut();
    // Room for a refill and a cancel per slot between two submits.
    let size = (2 * depth as u32).next_power_of_two().max(8);
    // SAFETY: documented call with an out-parameter.
    hr(unsafe { CreateIoRing(VERSION_3, CreateFlags { required: 0, advisory: 0 }, size, size * 2, &mut ring) }, "CreateIoRing")?;
    let ring = Ring(ring);
    let biggest = pieces.iter().map(|p| p.1).max().unwrap_or(0) as usize;
    let mut buffers: Vec<Vec<u8>> = (0..depth).map(|_| vec![0u8; biggest]).collect();
    let mut started = vec![Instant::now(); depth];
    let mut which = vec![0usize; depth];
    let mut busy = vec![false; depth];
    let file_ref = HandleRef { kind: RAW, handle: file.as_raw_handle() };
    let mut report = Report { bytes: 0, seconds: 0.0, latency: Vec::new(), errors: Vec::new(), cancelled: 0 };
    let (mut next, mut in_flight, mut done) = (0usize, 0usize, 0usize);
    let mut stopping = false;
    let t = Instant::now();
    let submit = |slot: usize, piece: (u64, u32), buffers: &mut Vec<Vec<u8>>| -> std::io::Result<()> {
        let data = BufferRef { kind: RAW, address: buffers[slot].as_mut_ptr().cast() };
        // SAFETY: the buffer outlives the request: it is not touched again until the
        // request's completion is popped, and the ring is drained before `buffers` drops.
        hr(unsafe { BuildIoRingReadFile(ring.0, file_ref, data, piece.1, piece.0, slot, 0) }, "BuildIoRingReadFile")
    };
    let result = (|| -> std::io::Result<()> {
        for slot in 0..depth.min(pieces.len()) {
            submit(slot, pieces[next], &mut buffers)?;
            which[slot] = next;
            busy[slot] = true;
            started[slot] = Instant::now();
            next += 1;
            in_flight += 1;
        }
        while in_flight > 0 {
            let mut submitted = 0;
            // SAFETY: documented call; waits for at least one completion or 100 ms.
            hr(unsafe { SubmitIoRing(ring.0, 1, 100, &mut submitted) }, "SubmitIoRing")?;
            loop {
                let mut c = Completion::default();
                // SAFETY: out-parameter; S_FALSE (1) means the queue is empty.
                let code = unsafe { PopIoRingCompletion(ring.0, &mut c) };
                hr(code, "PopIoRingCompletion")?;
                if code == 1 {
                    break;
                }
                if c.user == CANCEL {
                    continue;
                }
                let slot = c.user;
                in_flight -= 1;
                busy[slot] = false;
                let piece = pieces[which[slot]];
                if c.result == ABORTED {
                    report.cancelled += 1;
                    continue;
                }
                if c.result < 0 || c.information != piece.1 as usize {
                    report.errors.push((piece.0, c.result));
                } else {
                    report.latency.push(started[slot].elapsed().as_micros() as u32);
                    report.bytes += piece.1 as u64;
                    if hash {
                        std::hint::black_box(blake3::hash(&buffers[slot][..piece.1 as usize]));
                    }
                }
                done += 1;
                if stop_after.is_some_and(|n| done >= n) && !stopping {
                    stopping = true;
                    for s in (0..depth).filter(|&s| s != slot && busy[s]) {
                        // SAFETY: cancels whatever is still outstanding for the file.
                        hr(unsafe { BuildIoRingCancelRequest(ring.0, file_ref, s, CANCEL) }, "BuildIoRingCancelRequest")?;
                    }
                }
                if !stopping && next < pieces.len() {
                    submit(slot, pieces[next], &mut buffers)?;
                    which[slot] = next;
                    busy[slot] = true;
                    started[slot] = Instant::now();
                    next += 1;
                    in_flight += 1;
                }
            }
        }
        Ok(())
    })();
    if result.is_err() {
        // Drain before the buffers go: cancel everything and wait for the completions.
        for s in (0..depth).filter(|&s| busy[s]) {
            // SAFETY: as above.
            unsafe { BuildIoRingCancelRequest(ring.0, file_ref, s, CANCEL) };
        }
        let deadline = Instant::now();
        while in_flight > 0 && deadline.elapsed().as_secs() < 30 {
            let mut submitted = 0;
            // SAFETY: as above.
            unsafe { SubmitIoRing(ring.0, 1, 100, &mut submitted) };
            let mut c = Completion::default();
            // SAFETY: as above.
            while unsafe { PopIoRingCompletion(ring.0, &mut c) } == 0 {
                if c.user != CANCEL {
                    in_flight -= 1;
                }
            }
        }
        if in_flight > 0 {
            // Requests may still write into the buffers: leak them rather than free them.
            std::mem::forget(buffers);
        }
    }
    result?;
    report.seconds = t.elapsed().as_secs_f64();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn sample(name: &str, size: usize) -> (std::path::PathBuf, Vec<u8>) {
        let path = std::env::temp_dir().join(format!("dewako-ioring-{name}-{}", std::process::id()));
        let data: Vec<u8> = (0..size).map(|i| (i * 7 + i / 4096) as u8).collect();
        File::create(&path).unwrap().write_all(&data).unwrap();
        (path, data)
    }

    #[test]
    fn reads_errors_and_cancel() {
        let Some(caps) = capabilities() else { return };
        println!("I/O ring capabilities: {caps:?}");
        if caps.max_version < VERSION_3 {
            return;
        }
        let (path, data) = sample("basic", 8 << 20);
        let file = File::open(&path).unwrap();
        let pieces: Vec<(u64, u32)> = (0..64).map(|i| (i * 131072, 131072)).collect();
        let r = read(&file, &pieces, 8, true, None).unwrap();
        assert_eq!(r.bytes, data.len() as u64);
        assert!(r.errors.is_empty());
        // A read past the end comes back short or failed, and is reported.
        let r = read(&file, &[(0, 4096), ((8 << 20) + 4096, 4096)], 2, false, None).unwrap();
        assert_eq!(r.bytes, 4096);
        assert_eq!(r.errors.len(), 1);
        // Stopping after 4 pieces: everything still outstanding is cancelled or finishes,
        // and nothing is left in flight.
        let r = read(&file, &pieces, 16, false, Some(4)).unwrap();
        assert!(r.latency.len() + r.cancelled <= 64);
        drop(file);
        std::fs::remove_file(path).ok();
    }
}
