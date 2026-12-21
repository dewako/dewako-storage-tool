//! Measurements for docs/CLONING.md: the thread pipeline against overlapped I/O, on
//! real drives. Run by testing/io-bench.ps1, never by `cargo test` on its own (ignored).
//!
//! Safety: every source is opened read-only. Writes go only to a disk whose model is a
//! Windows virtual disk (a VHD/VHDX file), which must not be the source; the script puts
//! that file on a different physical drive from the source.
#![cfg(all(test, windows))]

use crate::fastcopy::{self, Range};
use crate::overlapped::{self, Disks, Job, Settings};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::time::Instant;

const MB: u64 = 1 << 20;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetProcessTimes(h: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
    fn K32GetProcessMemoryInfo(h: isize, counters: *mut u8, size: u32) -> i32;
}

fn cpu() -> f64 {
    let (mut c, mut e, mut k, mut u) = (0, 0, 0, 0);
    // SAFETY: plain out-parameters for the current process.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
    (k + u) as f64 / 1e7
}

fn peak_mb() -> u64 {
    let mut counters = [0u8; 80];
    counters[..4].copy_from_slice(&80u32.to_le_bytes());
    // SAFETY: the buffer is as large as the size passed.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), counters.as_mut_ptr(), 80) };
    u64::from_le_bytes(counters[8..16].try_into().unwrap()) >> 20
}

fn percentile(values: &[u32], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p).round() as usize] as f64 / 1000.0
}

fn mean(values: &[u32]) -> f64 {
    if values.is_empty() { 0.0 } else { values.iter().map(|&v| v as f64).sum::<f64>() / values.len() as f64 / 1000.0 }
}

fn disk(n: u32) -> serde_json::Value {
    crate::disks::layout().as_array().unwrap().iter().find(|d| d["number"].as_u64() == Some(n as u64)).cloned().unwrap()
}

fn path(n: u32) -> String {
    format!(r"\\.\PhysicalDrive{n}")
}

fn read_only(n: u32) -> File {
    std::fs::OpenOptions::new().read(true).share_mode(3).open(path(n)).unwrap()
}

/// The target: refused unless it is a Windows virtual disk other than `source`.
fn writable(n: u32, source: u32) -> File {
    assert_ne!(n, source, "the target is the source");
    let model = disk(n)["model"].as_str().unwrap_or("").to_string();
    assert!(model.contains("Virtual Disk"), "disk {n} is \"{model}\", not a virtual disk: refusing to write to it");
    crate::disks::require_disposable(n.into());
    std::fs::OpenOptions::new().read(true).write(true).share_mode(3).open(path(n)).unwrap()
}

/// The largest NTFS or exFAT partition: (offset, size).
fn data_partition(n: u32) -> (u64, u64) {
    let d = disk(n);
    d["partitions"].as_array().unwrap().iter()
        .filter(|p| matches!(p["fs"].as_str(), Some("NTFS" | "exFAT")))
        .map(|p| (p["offset"].as_u64().unwrap(), p["size"].as_u64().unwrap()))
        .max_by_key(|p| p.1)
        .expect("no NTFS or exFAT partition")
}

/// Used space of the partition, from its own map, starting `skip` bytes in, up to `size`.
fn used(file: &mut File, part: (u64, u64), skip: u64, size: u64) -> Vec<Range> {
    let all = fastcopy::used_in_volume(file, part.0, part.1).expect("no used-space map");
    let mut out = Vec::new();
    let mut left = size;
    for (at, len) in all {
        let (start, end) = (at.max(part.0 + skip), at + len);
        if start >= end || left == 0 {
            continue;
        }
        let take = (end - start).min(left) / 4096 * 4096;
        if take > 0 {
            out.push((start, take));
            left -= take;
        }
    }
    out
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn grid() -> Vec<Settings> {
    let mut out = Vec::new();
    for piece in [256 * 1024, MB as usize, 2 * MB as usize, 8 * MB as usize] {
        for depth in [1, 2, 4, 8, 16, 32] {
            if piece * depth <= 256 * MB as usize {
                out.push(Settings { piece, depth });
            }
        }
    }
    out
}

fn line(text: String) {
    println!("BENCH {text}");
}

/// Read-only: DEWAKO_BENCH_DISKS=0,1,2 and DEWAKO_BENCH_MB (per run; DEWAKO_BENCH_MB_USB
/// for USB drives).
#[test]
#[ignore]
fn real_read_bench() {
    let disks: Vec<u32> = env("DEWAKO_BENCH_DISKS").unwrap().split(',').map(|s| s.trim().parse().unwrap()).collect();
    for n in disks {
        let d = disk(n);
        let usb = d["model"].as_str().unwrap_or("").contains("JMS") || env("DEWAKO_BENCH_USB").is_some_and(|v| v.split(',').any(|x| x == n.to_string()));
        let size = env(if usb { "DEWAKO_BENCH_MB_USB" } else { "DEWAKO_BENCH_MB" }).and_then(|v| v.parse().ok()).unwrap_or(if usb { 256 } else { 2048 }) * MB;
        let mut file = read_only(n);
        let part = data_partition(n);
        let ranges = used(&mut file, part, 64 * MB, size);
        let bytes = fastcopy::total(&ranges);
        let name = format!("disk {n} {}", d["model"].as_str().unwrap_or("").trim());
        line(format!("read {name}: {} MB of used space from {:.1} GB in", bytes / MB, (ranges[0].0 - part.0) as f64 / 1e9));
        // The thread pipeline: one blocking 8 MB read ahead, hashed.
        let (c, t) = (cpu(), Instant::now());
        fastcopy::read_ranges(&mut file, &ranges, 8 * MB as usize, &|| false).unwrap();
        let s = t.elapsed().as_secs_f64();
        line(format!("read {name} threads 8MB: {:.0} MB/s, cpu {:.2}s, buffers 32 MB", bytes as f64 / 1e6 / s, cpu() - c));
        let mut settings = grid();
        if usb {
            settings.retain(|s| s.piece >= MB as usize && [1, 4, 8, 32].contains(&s.depth));
        }
        for hash in [true, false] {
            for &st in &settings {
                if !hash && !(st.depth == 8 || st.depth == 32) {
                    continue;
                }
                let c = cpu();
                let list = fastcopy::pieces(&ranges, st.piece as u64);
                let disks = Disks { source: &mut file, target: None, source_base: 0, target_base: 0, source_path: Some(path(n)), target_path: None };
                let out = overlapped::run(Job::Read { hash }, disks, &list, st, &mut |_, _, _| {}, &|| false).unwrap();
                let s = out.stats;
                line(format!(
                    "read {name} overlapped {}x{}K{}: {:.0} MB/s, cpu {:.2}s, latency mean {:.2} ms p99 {:.2} ms, queue {:.1}/{}, buffers {} MB",
                    st.depth, st.piece >> 10, if hash { "" } else { " nohash" }, s.read_bytes as f64 / 1e6 / s.seconds, cpu() - c,
                    mean(&s.read_latency), percentile(&s.read_latency, 0.99), s.queue, st.depth, (st.depth * st.piece) as u64 / MB
                ));
            }
        }
        // The thread pipeline again, so its first run's cold start does not decide it.
        let (c, t) = (cpu(), Instant::now());
        fastcopy::read_ranges(&mut file, &ranges, 8 * MB as usize, &|| false).unwrap();
        let s = t.elapsed().as_secs_f64();
        line(format!("read {name} threads 8MB (again): {:.0} MB/s, cpu {:.2}s, buffers 32 MB", bytes as f64 / 1e6 / s, cpu() - c));
        // I/O rings, for comparison only (src/ioring.rs).
        if env("DEWAKO_BENCH_RING").is_some() && crate::ioring::capabilities().is_some_and(|c| c.max_version >= crate::ioring::VERSION_3) {
            for hash in [true, false] {
                for (piece, depth) in [(MB, 8), (2 * MB, 8), (MB, 32), (2 * MB, 32), (8 * MB, 4)] {
                    let list: Vec<(u64, u32)> = fastcopy::pieces(&ranges, piece).iter().map(|&(a, l)| (a, l as u32)).collect();
                    let c = cpu();
                    let r = crate::ioring::read(&file, &list, depth, hash, None).unwrap();
                    assert!(r.errors.is_empty(), "{:?}", r.errors);
                    line(format!(
                        "read {name} ioring {depth}x{}K{}: {:.0} MB/s, cpu {:.2}s, latency mean {:.2} ms p99 {:.2} ms",
                        piece >> 10, if hash { "" } else { " nohash" }, r.bytes as f64 / 1e6 / r.seconds, cpu() - c,
                        mean(&r.latency), percentile(&r.latency, 0.99)
                    ));
                }
            }
        }
    }
    line(format!("peak memory {} MB", peak_mb()));
}

/// Copies from a real drive (read-only) onto a virtual disk on another drive.
/// DEWAKO_BENCH_SOURCE, DEWAKO_BENCH_TARGET, DEWAKO_BENCH_MB (window size).
#[test]
#[ignore]
fn real_clone_bench() {
    let source: u32 = env("DEWAKO_BENCH_SOURCE").unwrap().parse().unwrap();
    let target: u32 = env("DEWAKO_BENCH_TARGET").unwrap().parse().unwrap();
    let mut dst = writable(target, source);
    let mut src = read_only(source);
    let target_size = disk(target)["size"].as_u64().unwrap();
    let part = data_partition(source);
    // A window of the source's data partition, 1 GB in, copied to the start of the target.
    let base = part.0 + 1024 * MB;
    let window = (env("DEWAKO_BENCH_MB").and_then(|v| v.parse().ok()).unwrap_or(4096) * MB).min(target_size - MB).min(part.1 - 1024 * MB) / MB * MB;
    let exact = vec![(0, window)];
    let smart: Vec<Range> = used(&mut src, part, 1024 * MB, window).into_iter()
        .filter(|r| r.0 + r.1 <= base + window).map(|(at, len)| (at - base, len)).collect();
    let label = format!("disk {source} {} -> virtual disk {target}", disk(source)["model"].as_str().unwrap_or("").trim());
    line(format!("clone {label}: window {} MB at {:.1} GB, used {} MB", window / MB, base as f64 / 1e9, fastcopy::total(&smart) / MB));

    // Write-only.
    let size = window.min(2048 * MB);
    let (c, t) = (cpu(), Instant::now());
    let noise: Vec<u8> = (0..8 * MB as usize).map(|i| (i * 2654435761usize >> 13) as u8).collect();
    for at in (0..size).step_by(8 * MB as usize) {
        dst.seek(SeekFrom::Start(at)).unwrap();
        dst.write_all(&noise).unwrap();
    }
    dst.sync_all().unwrap();
    let s = t.elapsed().as_secs_f64();
    line(format!("write {label} threads 8MB: {:.0} MB/s, cpu {:.2}s", size as f64 / 1e6 / s, cpu() - c));
    for st in grid().into_iter().filter(|s| s.piece >= MB as usize && [1, 4, 8, 16, 32].contains(&s.depth)) {
        let c = cpu();
        let list = fastcopy::pieces(&[(0, size)], st.piece as u64);
        let disks = Disks { source: &mut src, target: Some(&mut dst), source_base: 0, target_base: 0, source_path: None, target_path: Some(path(target)) };
        let out = overlapped::run(Job::Write, disks, &list, st, &mut |_, _, _| {}, &|| false).unwrap();
        dst.sync_all().unwrap();
        let s = out.stats;
        line(format!(
            "write {label} overlapped {}x{}K: {:.0} MB/s, cpu {:.2}s, latency mean {:.2} ms p99 {:.2} ms, queue {:.1}/{}",
            st.depth, st.piece >> 10, s.write_bytes as f64 / 1e6 / s.seconds, cpu() - c, mean(&s.write_latency), percentile(&s.write_latency, 0.99), s.queue, st.depth
        ));
    }

    // Copy, then verify, each way.
    let backends: Vec<Option<Settings>> = vec![
        None,
        Some(Settings { piece: 8 * MB as usize, depth: 4 }),
        Some(Settings { piece: 4 * MB as usize, depth: 8 }),
        Some(Settings { piece: 2 * MB as usize, depth: 8 }),
        Some(Settings { piece: 2 * MB as usize, depth: 16 }),
        Some(Settings { piece: MB as usize, depth: 16 }),
        Some(Settings { piece: MB as usize, depth: 32 }),
    ];
    for (work, ranges) in [("exact", &exact), ("smart", &smart)] {
        let bytes = fastcopy::total(ranges);
        for backend in &backends {
            let (c, t) = (cpu(), Instant::now());
            let (copied, detail) = match backend {
                None => {
                    let mut from = crate::diskio::At { inner: &mut src, start: base };
                    let mut to = crate::diskio::At { inner: &mut dst, start: 0 };
                    (fastcopy::copy_ranges(&mut from, &mut to, ranges, &mut |_, _, _| {}, &|| false).unwrap().unwrap(), String::new())
                }
                Some(st) => {
                    let list = fastcopy::pieces(ranges, st.piece as u64);
                    let disks = Disks { source: &mut src, target: Some(&mut dst), source_base: base, target_base: 0, source_path: Some(path(source)), target_path: Some(path(target)) };
                    let out = overlapped::run(Job::Copy, disks, &list, *st, &mut |_, _, _| {}, &|| false).unwrap();
                    let s = &out.stats;
                    let detail = format!(", read latency {:.2}/{:.2} ms, write latency {:.2}/{:.2} ms (mean/p99), queue {:.1}/{}",
                        mean(&s.read_latency), percentile(&s.read_latency, 0.99), mean(&s.write_latency), percentile(&s.write_latency, 0.99), s.queue, st.depth * 2);
                    (out.copied.unwrap(), detail)
                }
            };
            dst.sync_all().unwrap();
            let copy_s = t.elapsed().as_secs_f64();
            let copy_cpu = cpu() - c;
            let (c, t) = (cpu(), Instant::now());
            let differ = match backend {
                None => {
                    let mut from = crate::diskio::At { inner: &mut src, start: base };
                    let mut to = crate::diskio::At { inner: &mut dst, start: 0 };
                    fastcopy::verify_pieces(&mut from, &mut to, &copied.pieces, &mut |_, _, _| {}, &|| false).unwrap().unwrap()
                }
                Some(st) => {
                    let list: Vec<Range> = copied.pieces.iter().map(|p| (p.0, p.1)).collect();
                    let disks = Disks { source: &mut src, target: Some(&mut dst), source_base: base, target_base: 0, source_path: Some(path(source)), target_path: Some(path(target)) };
                    overlapped::run(Job::Verify(&copied.pieces), disks, &list, *st, &mut |_, _, _| {}, &|| false).unwrap().differ
                }
            };
            let verify_s = t.elapsed().as_secs_f64();
            assert_eq!(differ, 0, "verify found differences");
            let name = match backend {
                None => "threads 8MB".to_string(),
                Some(st) => format!("overlapped {}x{}K", st.depth, st.piece >> 10),
            };
            let buffers = match backend {
                None => 5 * 8,
                Some(st) => (st.depth * st.piece) as u64 / MB,
            };
            line(format!(
                "copy {label} {work} {name}: {} MB, copy {:.0} MB/s (cpu {:.2}s), verify {:.0} MB/s (cpu {:.2}s), copy+verify {:.0} MB/s, buffers {buffers} MB{detail}",
                bytes / MB, bytes as f64 / 1e6 / copy_s, copy_cpu, bytes as f64 / 1e6 / verify_s, cpu() - c, bytes as f64 / 1e6 / (copy_s + verify_s)
            ));
        }
        // What "auto" picks on this pair.
        let t = Instant::now();
        let pair = crate::diskio::Pair { source: &mut src, target: &mut dst, source_base: base, target_base: 0, sector: 512,
            source_path: Some(path(source)), target_path: Some(path(target)) };
        let (_, report) = crate::diskio::copy(pair, ranges, false, "auto", &mut |_| {}, &mut |_, _, _| {}, &|| false).unwrap();
        line(format!("copy {label} {work} auto: {:.0} MB/s, chose {} ({:?})", bytes as f64 / 1e6 / t.elapsed().as_secs_f64(), report.chosen, report.trials));
    }
    line(format!("peak memory {} MB", peak_mb()));
}
