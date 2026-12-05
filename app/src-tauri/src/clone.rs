//! Cloning, sector by sector: a whole drive onto another, or one partition onto a
//! partition of another drive. Everything on the target is overwritten, so each request
//! is checked against a freshly read layout and the target is taken offline or locked
//! before the first write.
use crate::imaging::{open_drive, read_at};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Serialize, Clone, Default)]
pub struct Progress {
    pub(crate) running: bool,
    /// What is copied where, such as "Disk 1 → Disk 3".
    pub(crate) title: String,
    /// "Copying", "Verifying" or "Finishing".
    pub(crate) phase: String,
    pub(crate) source: u32,
    pub(crate) target: u32,
    pub(crate) done: u64,
    pub(crate) total: u64,
    pub(crate) bad_bytes: u64,
    pub(crate) mismatched: u64,
    pub(crate) message: String,
}

static JOB: Mutex<Option<Progress>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);

fn job() -> std::sync::MutexGuard<'static, Option<Progress>> {
    JOB.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, PartialEq)]
struct Pair {
    /// Whether the source can be taken offline during the copy, so its volumes cannot
    /// change underneath it. The Windows disk itself has to stay online.
    freeze: bool,
    source_size: u64,
    target_size: u64,
    sector: u64,
}

/// Checks that `target` may receive a copy of `source`, using the layout from
/// `partition::disk_layout`.
fn check_pair(
    layout: &Value,
    source: u32,
    target: u32,
    target_id: &str,
    confirm: &str,
) -> Result<Pair, String> {
    let disk = |n: u32| {
        layout
            .as_array()
            .into_iter()
            .flatten()
            .find(|d| d["number"].as_u64() == Some(n.into()))
    };
    let src = disk(source).ok_or("The source drive is no longer connected.")?;
    let dst = disk(target).ok_or("The target drive is no longer connected.")?;
    if src["responding"] == false {
        return Err("The source drive is not responding.".into());
    }
    if dst["responding"] == false {
        return Err("The target drive is not responding.".into());
    }
    if source == target {
        return Err("Choose a different drive as the target.".into());
    }
    if target_id.is_empty() || dst["id"] != target_id {
        return Err("The target disk changed. Refresh and try again.".into());
    }
    if dst["system"].as_bool() != Some(false) {
        return Err("The target holds Windows or the boot files, so it is locked.".into());
    }
    if dst["readonly"].as_bool() != Some(false) {
        return Err("The target disk is read-only.".into());
    }
    let size = |d: &Value| d["size"].as_u64().filter(|s| *s > 0);
    let (Some(source_size), Some(target_size)) = (size(src), size(dst)) else {
        return Err("The disk sizes could not be read.".into());
    };
    let (a, b) = (src["sector"].as_u64(), dst["sector"].as_u64());
    let sector = match (a, b) {
        (Some(a), Some(b)) if a == b && [512, 4096].contains(&a) => a,
        (Some(a), Some(b)) => {
            return Err(format!(
                "The drives use different sector sizes ({a} and {b} bytes), so the copied partition table would point to the wrong places."
            ));
        }
        _ => return Err("The sector sizes could not be read.".into()),
    };
    if source_size % sector != 0 || target_size % sector != 0 {
        return Err("A disk size is not a whole number of sectors.".into());
    }
    if target_size < source_size {
        return Err(format!(
            "The target ({} GB) is smaller than the source ({} GB). A sector copy needs a target at least as large.",
            target_size / 1_000_000_000,
            source_size.div_ceil(1_000_000_000)
        ));
    }
    if !confirm.trim().eq_ignore_ascii_case("erase") {
        return Err("Type ERASE to confirm.".into());
    }
    let freeze = src["system"].as_bool() == Some(false);
    Ok(Pair {
        freeze,
        source_size,
        target_size,
        sector,
    })
}

/// Compares the first `total` bytes of both disks, as the clones' verify does.
#[cfg(test)]
fn verify<S: Read + Seek, T: Read + Seek>(
    source: &mut S,
    target: &mut T,
    total: u64,
    on_progress: impl FnMut(u64, u64),
    cancelled: impl Fn() -> bool,
) -> std::io::Result<Option<u64>> {
    crate::fastcopy::verify_ranges(source, target, &[(0, total)], on_progress, cancelled)
}

// ---- Partition table fix-ups, done on the target after the copy. ----

const GPT_SIGNATURE: &[u8] = b"EFI PART";

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap_or_default())
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or_default())
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn write_at<T: Write + Seek>(disk: &mut T, offset: u64, data: &[u8]) -> std::io::Result<()> {
    disk.seek(SeekFrom::Start(offset))?;
    disk.write_all(data)
}

/// A random version 4 GUID, in the byte order GPT stores it.
pub(crate) fn random_guid() -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut hash = Sha256::new();
    hash.update(now.to_le_bytes());
    hash.update(std::process::id().to_le_bytes());
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    hash.update(CALLS.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let digest = hash.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    id[7] = (id[7] & 0x0F) | 0x40;
    id[8] = (id[8] & 0x3F) | 0x80;
    id
}

/// What `finish` did, for the closing message.
#[derive(Debug, PartialEq)]
enum Table {
    Gpt,
    Mbr,
    /// No partition table that could be checked, so nothing was changed.
    Unknown,
}

/// Puts the GPT backup header and partition entries at the real end of the target
/// (they were copied to where the source disk ended), refreshes the protective MBR,
/// and optionally gives the disk a new ID so Windows can keep both disks online.
fn finish<T: Read + Write + Seek>(
    disk: &mut T,
    sector: u64,
    target_size: u64,
    new_id: Option<[u8; 16]>,
) -> std::io::Result<Table> {
    let ss = sector as usize;
    let mut mbr = vec![0u8; ss];
    read_at(disk, 0, &mut mbr)?;
    let mut primary = vec![0u8; ss];
    read_at(disk, sector, &mut primary)?;

    let header_size = le32(&primary, 12) as usize;
    let sealed = |h: &[u8]| {
        let mut copy = h[..header_size].to_vec();
        copy[16..20].fill(0);
        crc32(&copy) == le32(h, 16)
    };
    if &primary[..8] != GPT_SIGNATURE || !(92..=ss).contains(&header_size) || !sealed(&primary) {
        // Not GPT. A classic MBR disk needs no move, only a new signature if asked.
        if mbr[510..512] != [0x55, 0xAA] {
            return Ok(Table::Unknown);
        }
        if let Some(id) = new_id {
            let signature = le32(&id, 0).max(1);
            put32(&mut mbr, 440, signature);
            write_at(disk, 0, &mbr)?;
        }
        disk.flush()?;
        return Ok(Table::Mbr);
    }

    let entries_lba = le64(&primary, 72);
    let entry_bytes = u64::from(le32(&primary, 80)) * u64::from(le32(&primary, 84));
    if entry_bytes == 0 || entry_bytes > 1 << 20 {
        return Ok(Table::Unknown);
    }
    let entry_sectors = entry_bytes.div_ceil(sector);
    let mut entries = vec![0u8; (entry_sectors * sector) as usize];
    read_at(disk, entries_lba * sector, &mut entries)?;
    if crc32(&entries[..entry_bytes as usize]) != le32(&primary, 88) {
        return Ok(Table::Unknown);
    }

    let last = target_size / sector - 1;
    let old_backup = le64(&primary, 32);
    let backup_entries = last - entry_sectors;
    put64(&mut primary, 32, last);
    put64(&mut primary, 48, backup_entries - 1);
    if let Some(id) = new_id {
        primary[56..72].copy_from_slice(&id);
        // Windows names a GPT volume by its partition GUID; while two match, only one
        // of them gets a drive letter. So each partition in use gets a new one too.
        let size = le32(&primary, 84) as usize;
        for entry in entries[..entry_bytes as usize].chunks_mut(size) {
            if entry[..16].iter().any(|b| *b != 0) {
                entry[16..32].copy_from_slice(&random_guid());
            }
        }
        put32(&mut primary, 88, crc32(&entries[..entry_bytes as usize]));
    }
    let mut backup = primary.clone();
    put64(&mut backup, 24, last);
    put64(&mut backup, 32, 1);
    put64(&mut backup, 72, backup_entries);
    for header in [&mut primary, &mut backup] {
        header[16..20].fill(0);
        let crc = crc32(&header[..header_size]);
        put32(header, 16, crc);
    }

    // A stale backup header in the middle of the disk would confuse repair tools.
    if old_backup != last && old_backup > 1 && old_backup < last {
        write_at(disk, old_backup * sector, &vec![0u8; ss])?;
    }
    write_at(disk, entries_lba * sector, &entries)?;
    write_at(disk, backup_entries * sector, &entries)?;
    write_at(disk, last * sector, &backup)?;
    write_at(disk, sector, &primary)?;
    // The protective MBR entry covers the whole disk, up to the 32-bit limit.
    if mbr[450] == 0xEE {
        put32(&mut mbr, 446 + 12, last.min(u64::from(u32::MAX)) as u32);
        write_at(disk, 0, &mbr)?;
    }
    disk.flush()?;
    Ok(Table::Gpt)
}

// ---- Windows side ----

fn open_disk(id: u32, what: &str) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!(r"\\.\PhysicalDrive{id}"))
        .map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => "Cloning needs administrator rights.".into(),
            _ => format!("Could not open the {what} disk: {e}"),
        })
}

/// Offline until the next restart at most: Windows unmounts the disk's volumes, so
/// nothing else writes to it, and raw writes are let through.
fn take_offline(disk: &File, what: &str) -> Result<(), String> {
    crate::disks::set_offline(disk, true)
        .map_err(|e| format!("Could not take the {what} disk offline: {e}"))
}

/// Windows refuses while another disk has the same ID.
fn bring_online(disk: &File) -> bool {
    let online = crate::disks::set_offline(disk, false).is_ok();
    let _ = crate::disks::reread(disk);
    online
}

#[tauri::command(async)]
pub fn start_clone(
    source: u32,
    target: u32,
    target_id: String,
    confirm: String,
    new_id: bool,
    verify: bool,
) -> Result<(), String> {
    // Read straight from the drivers, so a stalled drive elsewhere cannot hold this up.
    let disks = crate::disks::list();
    let pair = check_pair(&disks, source, target, &target_id, &confirm)?;

    // Hold the lock while setting up, so two clones cannot start together.
    let mut current = job();
    if current.as_ref().is_some_and(|p| p.running) {
        return Err("A clone is already running.".into());
    }
    let freeze = if pair.freeze { Some(open_disk(source, "source")?) } else { None };
    let mut dst = open_disk(target, "target")?;
    let mut src = open_drive(source)?;
    if let Some(disk) = &freeze {
        flush_volumes(source);
        take_offline(disk, "source")?;
    }
    if let Err(e) = take_offline(&dst, "target") {
        if let Some(disk) = &freeze {
            bring_online(disk);
        }
        return Err(e);
    }
    CANCEL.store(false, Ordering::SeqCst);
    *current = Some(Progress {
        running: true,
        phase: "Copying".into(),
        title: format!("Disk {source} → Disk {target}"),
        source,
        target,
        total: pair.source_size,
        ..Progress::default()
    });
    drop(current);

    std::thread::spawn(move || {
        let update = |change: &dyn Fn(&mut Progress)| {
            if let Some(p) = job().as_mut() {
                change(p);
            }
        };
        let cancelled = || CANCEL.load(Ordering::SeqCst);
        let result = (|| -> std::io::Result<String> {
            // Only an offline source is mapped: a disk in use could fill space as it is copied.
            let ranges = match (&freeze, partitions_of(&src)) {
                (Some(_), Some(parts)) => {
                    update(&|p| p.phase = "Finding the used space".into());
                    crate::fastcopy::used_on_disk(&mut src, pair.source_size, &parts)
                }
                _ => vec![(0, pair.source_size)],
            };
            let skipped = pair.source_size - crate::fastcopy::total(&ranges);
            update(&|p| (p.phase, p.total) = ("Copying".into(), crate::fastcopy::total(&ranges)));
            let copied = crate::fastcopy::copy_ranges(
                &mut src,
                &mut dst,
                &ranges,
                |done, bad| update(&|p| (p.done, p.bad_bytes) = (done, bad)),
                cancelled,
            )?;
            if !copied {
                return Ok("Cancelled. The target is incomplete and will not open correctly.".into());
            }
            dst.sync_all()?;

            let mut note = String::new();
            if verify {
                update(&|p| (p.phase, p.done) = ("Verifying".into(), 0));
                let checked = crate::fastcopy::verify_ranges(
                    &mut src,
                    &mut dst,
                    &ranges,
                    |done, differ| update(&|p| (p.done, p.mismatched) = (done, differ)),
                    cancelled,
                )?;
                note = match checked {
                    None => " Verification was cancelled.".into(),
                    Some(0) => " Verified: the copy matches the source.".into(),
                    Some(n) => format!(" Verification found {n} bytes that differ."),
                };
            }

            update(&|p| p.phase = "Finishing".into());
            let id = new_id.then(random_guid);
            let table = finish(&mut dst, pair.sector, pair.target_size, id)?;
            dst.sync_all()?;
            let table = match table {
                Table::Gpt if pair.target_size > pair.source_size => {
                    " The GPT backup table was moved to the end of the larger disk."
                }
                Table::Unknown => " No partition table was recognised, so it was copied as is.",
                _ => "",
            };
            Ok(format!("Finished.{note}{table}{}", skipped_note(skipped)))
        })();
        drop(src);
        // The source first: with an unchanged ID, Windows then keeps the copy offline.
        if let Some(disk) = &freeze {
            bring_online(disk);
        }
        let online = bring_online(&dst);
        drop(dst);
        update(&|p| {
            p.running = false;
            let mut message = match &result {
                Ok(text) => text.clone(),
                Err(e) => format!("Stopped: {e}. The target is incomplete."),
            };
            if p.bad_bytes > 0 {
                message.push_str(&format!(
                    " {} bytes could not be read from the source and were written as zeros.",
                    p.bad_bytes
                ));
            }
            if !online {
                message.push_str(
                    " Windows kept the target offline, usually because the original disk with the same ID is still connected. Unplug one of them, or bring it online in Disk Management.",
                );
            }
            p.message = message;
        });
    });
    Ok(())
}


/// The source's partitions (offset, length), from its partition table; None if it has
/// none that can be read. MBR extended containers are left out: their logical
/// partitions are listed on their own.
#[cfg(windows)]
fn partitions_of(disk: &File) -> Option<Vec<(u64, u64)>> {
    let layout = crate::disks::sys::ioctl(disk, 0x0007_0050, &[], 64 * 1024).ok()?;
    if layout.len() < 48 || le32(&layout, 0) > 1 {
        return None;
    }
    let count = (le32(&layout, 4) as usize).min((layout.len() - 48) / 144);
    Some(
        (0..count)
            .map(|i| &layout[48 + 144 * i..48 + 144 * (i + 1)])
            .filter(|e| le64(e, 16) > 0 && !(le32(e, 0) == 0 && [0x05, 0x0F, 0x85].contains(&e[32])))
            .map(|e| (le64(e, 8), le64(e, 16)))
            .collect(),
    )
}
#[cfg(not(windows))]
fn partitions_of(_: &File) -> Option<Vec<(u64, u64)>> {
    None
}

/// Writes out everything Windows still holds in memory for the disk's volumes. Going
/// offline does not, so files saved just before would be missing from the copy.
#[cfg(windows)]
fn flush_volumes(disk: u32) {
    use std::os::windows::fs::OpenOptionsExt;
    let layout = crate::disks::layout();
    let volumes = find_disk(&layout, disk)
        .and_then(|d| d["partitions"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|p| p["volume"].as_str().filter(|v| !v.is_empty()).map(String::from));
    for volume in volumes {
        if let Ok(handle) = OpenOptions::new().read(true).write(true).share_mode(3).open(volume.trim_end_matches('\\')) {
            let _ = handle.sync_all();
        }
    }
}
#[cfg(not(windows))]
fn flush_volumes(_: u32) {}

/// Says how much free space was left out of the copy.
fn skipped_note(skipped: u64) -> String {
    if skipped < 1 << 30 {
        return String::new();
    }
    format!(" {:.1} GB of free space was skipped, since it holds no files.", skipped as f64 / (1u64 << 30) as f64)
}

// ---- One partition onto another ----

/// The types a target partition may have: ordinary data partitions only.
const ORDINARY: [&str; 5] = ["Basic", "IFS", "FAT32", "FAT32 XINT13", "XINT13"];

#[derive(Deserialize, Clone, Default)]
pub struct PartitionRequest {
    source: u32,
    source_partition: u64,
    source_offset: u64,
    target: u32,
    target_id: String,
    target_partition: u64,
    target_offset: u64,
    /// "erase" in any case, typed by the user.
    confirm: String,
    verify: bool,
}

#[derive(Debug, PartialEq)]
struct PartitionPair {
    source_offset: u64,
    size: u64,
    target_offset: u64,
    target_size: u64,
    /// The source volume, locked during the copy unless it holds Windows.
    source_volume: Option<String>,
    target_volume: Option<String>,
    /// Windows runs from the source, so it cannot be locked and may change.
    live: bool,
    title: String,
}

fn find_disk(layout: &Value, number: u32) -> Option<&Value> {
    layout.as_array()?.iter().find(|d| d["number"].as_u64() == Some(number.into()))
}

fn find_partition(disk: &Value, number: u64, offset: u64) -> Option<&Value> {
    disk["partitions"]
        .as_array()?
        .iter()
        .find(|p| p["number"].as_u64() == Some(number) && p["offset"].as_u64() == Some(offset))
}

/// Checks a partition clone against the layout from `disks::layout`.
fn check_partitions(layout: &Value, r: &PartitionRequest) -> Result<PartitionPair, String> {
    let src_disk = find_disk(layout, r.source).ok_or("The source drive is no longer connected.")?;
    let dst_disk = find_disk(layout, r.target).ok_or("The target drive is no longer connected.")?;
    for (disk, which) in [(src_disk, "source"), (dst_disk, "target")] {
        if disk["responding"] == false {
            return Err(format!("The {which} drive is not responding."));
        }
    }
    let src = find_partition(src_disk, r.source_partition, r.source_offset)
        .ok_or("The source partition changed. Refresh and try again.")?;
    if r.target_id.is_empty() || dst_disk["id"] != r.target_id.as_str() {
        return Err("The target disk changed. Refresh and try again.".into());
    }
    let dst = find_partition(dst_disk, r.target_partition, r.target_offset)
        .ok_or("The target partition changed. Refresh and try again.")?;
    if r.source == r.target && r.source_offset == r.target_offset {
        return Err("Choose a different partition as the target.".into());
    }
    if dst_disk["system"].as_bool() != Some(false) {
        return Err("The target is on the disk that holds Windows, so it is locked.".into());
    }
    if dst_disk["readonly"].as_bool() != Some(false) {
        return Err("The target disk is read-only.".into());
    }
    let kind = dst["type"].as_str().unwrap_or("");
    if dst["locked"].as_bool() != Some(false) || !ORDINARY.contains(&kind) {
        return Err(format!("{kind} partitions are protected, so they cannot be a target."));
    }
    let (size, target_size) = (src["size"].as_u64().unwrap_or(0), dst["size"].as_u64().unwrap_or(0));
    if size == 0 {
        return Err("The source partition size could not be read.".into());
    }
    if target_size < size {
        return Err(format!(
            "The target partition ({} MB) is smaller than the source ({} MB).",
            target_size >> 20,
            size.div_ceil(1 << 20)
        ));
    }
    // The file system records the sector size it was made with; Windows mounts it only
    // on a drive whose sectors are that size or smaller.
    let (a, b) = (src_disk["sector"].as_u64().unwrap_or(0), dst_disk["sector"].as_u64().unwrap_or(0));
    if a == 0 || b == 0 {
        return Err("The sector sizes could not be read.".into());
    }
    if b > a {
        return Err(format!(
            "The target drive has {b}-byte sectors and the source {a}-byte sectors. A file system made for {a}-byte sectors does not open on a drive with larger ones."
        ));
    }
    if !r.confirm.trim().eq_ignore_ascii_case("erase") {
        return Err("Type ERASE to confirm.".into());
    }
    let volume = |p: &Value| p["volume"].as_str().filter(|v| !v.is_empty()).map(String::from);
    let windows = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let live = src["locked"] == true || format!("{}:", src["letter"].as_str().unwrap_or("")).eq_ignore_ascii_case(&windows);
    let name = |disk: u32, p: &Value| match p["letter"].as_str().filter(|l| !l.is_empty()) {
        Some(l) => format!("{l}: (Disk {disk} partition {})", p["number"]),
        None => format!("Disk {disk} partition {}", p["number"]),
    };
    Ok(PartitionPair {
        source_offset: r.source_offset,
        size,
        target_offset: r.target_offset,
        target_size,
        source_volume: volume(src),
        target_volume: volume(dst),
        live,
        title: format!("{} → {}", name(r.source, src), name(r.target, dst)),
    })
}

/// A view of a disk that starts at a partition, so offset 0 is the partition's start.
struct Window<'a, F> {
    inner: &'a mut F,
    start: u64,
}

impl<F: Read> Read for Window<'_, F> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buffer)
    }
}
impl<F: Write> Write for Window<'_, F> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buffer)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
impl<F: Seek> Seek for Window<'_, F> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let SeekFrom::Start(offset) = to else {
            return Err(std::io::Error::other("only absolute seeks are supported"));
        };
        Ok(self.inner.seek(SeekFrom::Start(self.start + offset))? - self.start)
    }
}

#[tauri::command(async)]
pub fn start_partition_clone(request: PartitionRequest) -> Result<(), String> {
    let layout = crate::disks::layout();
    let pair = check_partitions(&layout, &request)?;

    let mut current = job();
    if current.as_ref().is_some_and(|p| p.running) {
        return Err("A clone is already running.".into());
    }
    // The target's file system is about to be replaced, so it is unmounted even with
    // files open. The source is only locked, and only if nothing on it is open.
    let target_lock = match &pair.target_volume {
        Some(v) => Some(crate::disks::lock_volume(v, true).map_err(|e| format!("Target: {e}"))?),
        None => None,
    };
    let source_lock = match (&pair.source_volume, pair.live) {
        (Some(v), false) => Some(crate::disks::lock_volume(v, false).map_err(|e| format!("Source: {e}"))?),
        _ => None,
    };
    let mut src = open_drive(request.source)?;
    let mut dst = open_disk(request.target, "target")?;
    CANCEL.store(false, Ordering::SeqCst);
    *current = Some(Progress {
        running: true,
        phase: "Copying".into(),
        title: pair.title.clone(),
        source: request.source,
        target: request.target,
        total: pair.size,
        ..Progress::default()
    });
    drop(current);

    std::thread::spawn(move || {
        let update = |change: &dyn Fn(&mut Progress)| {
            if let Some(p) = job().as_mut() {
                change(p);
            }
        };
        let cancelled = || CANCEL.load(Ordering::SeqCst);
        let result = (|| -> std::io::Result<String> {
            let mut from = Window { inner: &mut src, start: pair.source_offset };
            let mut to = Window { inner: &mut dst, start: pair.target_offset };
            // Only a source nothing can write to is mapped: one in use could fill space as
            // it is copied.
            let still = !pair.live && (source_lock.is_some() || pair.source_volume.is_none());
            let ranges = match still {
                true => {
                    update(&|p| p.phase = "Finding the used space".into());
                    crate::fastcopy::used_in_volume(&mut from, 0, pair.size)
                        .map(|used| crate::fastcopy::tidy(used, pair.size))
                        .unwrap_or_else(|| vec![(0, pair.size)])
                }
                false => vec![(0, pair.size)],
            };
            let skipped = pair.size - crate::fastcopy::total(&ranges);
            update(&|p| (p.phase, p.total) = ("Copying".into(), crate::fastcopy::total(&ranges)));
            let copied = crate::fastcopy::copy_ranges(
                &mut from,
                &mut to,
                &ranges,
                |done, bad| update(&|p| (p.done, p.bad_bytes) = (done, bad)),
                cancelled,
            )?;
            if !copied {
                return Ok("Cancelled. The target partition is incomplete and will not open correctly.".into());
            }
            to.inner.sync_all()?;
            let mut note = String::new();
            if request.verify {
                update(&|p| (p.phase, p.done) = ("Verifying".into(), 0));
                note = match crate::fastcopy::verify_ranges(
                    &mut from,
                    &mut to,
                    &ranges,
                    |done, differ| update(&|p| (p.done, p.mismatched) = (done, differ)),
                    cancelled,
                )? {
                    None => " Verification was cancelled.".into(),
                    Some(0) => " Verified: the copy matches the source.".into(),
                    Some(n) => format!(" Verification found {n} bytes that differ."),
                };
            }
            if pair.target_size > pair.size {
                note.push_str(&format!(
                    " The target partition has {} MB more than the copied file system uses; extend it in the Partitions tab to use that space.",
                    (pair.target_size - pair.size) >> 20
                ));
            }
            if pair.live {
                note.push_str(" Windows was running from the source, so files that changed during the copy may not match.");
            }
            Ok(format!("Finished.{note}{}", skipped_note(skipped)))
        })();
        drop((src, dst, source_lock));
        // Unlocking lets Windows mount the copied file system on the target.
        drop(target_lock);
        update(&|p| {
            p.running = false;
            let mut message = match &result {
                Ok(text) => text.clone(),
                Err(e) => format!("Stopped: {e}. The target partition is incomplete."),
            };
            if p.bad_bytes > 0 {
                message.push_str(&format!(
                    " {} bytes could not be read from the source and were written as zeros.",
                    p.bad_bytes
                ));
            }
            p.message = message;
        });
    });
    Ok(())
}

#[tauri::command]
pub fn clone_status() -> Option<Progress> {
    job().clone()
}

#[tauri::command]
pub fn cancel_clone() {
    CANCEL.store(true, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::{BLOCK, CHUNK, copy_image};
    use serde_json::json;
    use std::io::Cursor;

    const SS: u64 = 512;

    fn layout() -> Value {
        json!([
            {"number": 0, "id": "SYS", "size": 1000 * SS, "sector": 512, "system": true, "readonly": false},
            {"number": 1, "id": "SRC", "size": 1000 * SS, "sector": 512, "system": false, "readonly": false},
            {"number": 2, "id": "BIG", "size": 2000 * SS, "sector": 512, "system": false, "readonly": false},
            {"number": 3, "id": "SMALL", "size": 999 * SS, "sector": 512, "system": false, "readonly": false},
            {"number": 4, "id": "4K", "size": 2000 * 4096, "sector": 4096, "system": false, "readonly": false},
            {"number": 5, "id": "RO", "size": 2000 * SS, "sector": 512, "system": false, "readonly": true},
            {"number": 6, "id": "", "size": 0, "sector": 0, "system": true, "readonly": true, "responding": false}
        ])
    }

    #[test]
    fn only_a_safe_large_enough_target_is_accepted() {
        let l = layout();
        assert_eq!(
            check_pair(&l, 1, 2, "BIG", "erase"),
            Ok(Pair { freeze: true, source_size: 1000 * SS, target_size: 2000 * SS, sector: 512 })
        );
        // The Windows disk can be the source, staying online, but never the target.
        assert_eq!(check_pair(&l, 0, 2, "BIG", "ERASE").unwrap().freeze, false);
        assert!(check_pair(&l, 1, 0, "SYS", "ERASE").is_err());
        assert!(check_pair(&l, 1, 1, "SRC", "ERASE").is_err());
        assert!(check_pair(&l, 1, 3, "SMALL", "ERASE").is_err());
        assert!(check_pair(&l, 1, 4, "4K", "ERASE").is_err());
        assert!(check_pair(&l, 1, 5, "RO", "ERASE").is_err());
        assert!(check_pair(&l, 1, 2, "SMALL", "ERASE").is_err());
        assert!(check_pair(&l, 1, 2, "BIG", "yes").is_err());
        assert!(check_pair(&l, 1, 9, "BIG", "ERASE").is_err());
        assert_eq!(check_pair(&l, 1, 6, "", "ERASE"), Err("The target drive is not responding.".into()));
    }

    fn partition_layout() -> Value {
        json!([
            {"number": 0, "id": "SYS", "sector": 512, "system": true, "readonly": false, "responding": true,
             "partitions": [{"number": 3, "offset": 100 * SS, "size": 900 * SS, "type": "Basic", "letter": "C", "volume": "\\\\?\\Volume{c}\\", "locked": true}]},
            {"number": 1, "id": "SRC", "sector": 512, "system": false, "readonly": false, "responding": true,
             "partitions": [{"number": 1, "offset": 2048 * SS, "size": 1000 * SS, "type": "Basic", "letter": "E", "volume": "\\\\?\\Volume{e}\\", "locked": false},
                            {"number": 2, "offset": 4096 * SS, "size": 3000 * SS, "type": "Basic", "letter": "", "volume": "", "locked": false}]},
            {"number": 2, "id": "DST", "sector": 512, "system": false, "readonly": false, "responding": true,
             "partitions": [{"number": 1, "offset": 2048 * SS, "size": 2000 * SS, "type": "Basic", "letter": "F", "volume": "\\\\?\\Volume{f}\\", "locked": false},
                            {"number": 2, "offset": 8192 * SS, "size": 500 * SS, "type": "Basic", "letter": "", "volume": "", "locked": false},
                            {"number": 3, "offset": 9000 * SS, "size": 5000 * SS, "type": "Recovery", "letter": "", "volume": "", "locked": false}]},
            {"number": 3, "id": "4K", "sector": 4096, "system": false, "readonly": false, "responding": true,
             "partitions": [{"number": 1, "offset": 1 << 20, "size": 1 << 30, "type": "Basic", "letter": "", "volume": "", "locked": false}]}
        ])
    }

    fn partition_request(source: (u32, u64, u64), target: (u32, &str, u64, u64)) -> PartitionRequest {
        PartitionRequest {
            source: source.0,
            source_partition: source.1,
            source_offset: source.2,
            target: target.0,
            target_id: target.1.into(),
            target_partition: target.2,
            target_offset: target.3,
            confirm: "Erase".into(),
            verify: true,
        }
    }

    #[test]
    fn a_partition_goes_only_onto_a_large_enough_ordinary_partition() {
        let l = partition_layout();
        let pair = check_partitions(&l, &partition_request((1, 1, 2048 * SS), (2, "DST", 1, 2048 * SS))).unwrap();
        assert_eq!(pair.size, 1000 * SS);
        assert_eq!(pair.target_size, 2000 * SS);
        assert_eq!(pair.source_volume.as_deref(), Some("\\\\?\\Volume{e}\\"));
        assert!(!pair.live);
        assert_eq!(pair.title, "E: (Disk 1 partition 1) → F: (Disk 2 partition 1)");
        // Too small, protected, on the Windows disk, stale, wrong id, unconfirmed.
        assert!(check_partitions(&l, &partition_request((1, 2, 4096 * SS), (2, "DST", 1, 2048 * SS))).unwrap_err().contains("smaller"));
        assert!(check_partitions(&l, &partition_request((1, 1, 2048 * SS), (2, "DST", 3, 9000 * SS))).unwrap_err().contains("protected"));
        assert!(check_partitions(&l, &partition_request((1, 1, 2048 * SS), (0, "SYS", 3, 100 * SS))).unwrap_err().contains("Windows"));
        assert!(check_partitions(&l, &partition_request((1, 1, 999), (2, "DST", 1, 2048 * SS))).is_err());
        assert!(check_partitions(&l, &partition_request((1, 1, 2048 * SS), (2, "SRC", 1, 2048 * SS))).is_err());
        let mut r = partition_request((1, 1, 2048 * SS), (2, "DST", 1, 2048 * SS));
        r.confirm = "yes".into();
        assert!(check_partitions(&l, &r).is_err());
        // Another partition on the same disk is fine; the same partition is not.
        assert!(check_partitions(&l, &partition_request((1, 1, 2048 * SS), (1, "SRC", 2, 4096 * SS))).is_ok());
        assert!(check_partitions(&l, &partition_request((1, 1, 2048 * SS), (1, "SRC", 1, 2048 * SS))).is_err());
    }

    #[test]
    fn the_windows_partition_is_copied_live_and_sector_sizes_must_not_grow() {
        let l = partition_layout();
        let pair = check_partitions(&l, &partition_request((0, 3, 100 * SS), (2, "DST", 1, 2048 * SS))).unwrap();
        assert!(pair.live);
        assert!(check_partitions(&l, &partition_request((1, 1, 2048 * SS), (3, "4K", 1, 1 << 20))).unwrap_err().contains("sectors"));
    }

    #[test]
    fn a_partition_window_copies_only_its_own_range() {
        let mut source = Cursor::new((0..=255u8).cycle().take(64 * 1024).collect::<Vec<u8>>());
        let mut target = Cursor::new(vec![0xEEu8; 64 * 1024]);
        let mut from = Window { inner: &mut source, start: 4096 };
        let mut to = Window { inner: &mut target, start: 16384 };
        to.seek(SeekFrom::Start(0)).unwrap();
        assert!(copy_image(&mut from, &mut to, 8192, |_, _| {}, |_, _| {}, || false).unwrap());
        assert_eq!(verify(&mut from, &mut to, 8192, |_, _| {}, || false).unwrap(), Some(0));
        let (s, t) = (source.into_inner(), target.into_inner());
        assert_eq!(t[16384..16384 + 8192], s[4096..4096 + 8192]);
        assert!(t[..16384].iter().chain(&t[16384 + 8192..]).all(|b| *b == 0xEE));
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    const ENTRIES: u64 = 32; // 128 entries of 128 bytes

    /// A small GPT disk with one partition filled with 0xAB.
    fn gpt_disk(sectors: u64) -> Vec<u8> {
        let mut disk = vec![0u8; (sectors * SS) as usize];
        let last = sectors - 1;
        disk[450] = 0xEE;
        put32(&mut disk, 446 + 12, (last) as u32);
        disk[510..512].copy_from_slice(&[0x55, 0xAA]);

        let mut entries = vec![0u8; (ENTRIES * SS) as usize];
        entries[..16].fill(0x11); // type
        entries[16..32].fill(0x22); // unique id
        put64(&mut entries, 32, 34);
        put64(&mut entries, 40, 60);
        let at = |lba: u64| (lba * SS) as usize;
        disk[at(34)..at(61)].fill(0xAB);

        let mut header = vec![0u8; SS as usize];
        header[..8].copy_from_slice(GPT_SIGNATURE);
        put32(&mut header, 8, 0x0001_0000);
        put32(&mut header, 12, 92);
        put64(&mut header, 24, 1);
        put64(&mut header, 32, last);
        put64(&mut header, 40, 34);
        put64(&mut header, 48, last - ENTRIES - 1);
        header[56..72].fill(0x33);
        put64(&mut header, 72, 2);
        put32(&mut header, 80, 128);
        put32(&mut header, 84, 128);
        put32(&mut header, 88, crc32(&entries));
        let mut backup = header.clone();
        put64(&mut backup, 24, last);
        put64(&mut backup, 32, 1);
        put64(&mut backup, 72, last - ENTRIES);
        for h in [&mut header, &mut backup] {
            let crc = crc32(&h[..92]);
            put32(h, 16, crc);
        }
        disk[at(1)..at(2)].copy_from_slice(&header);
        disk[at(2)..at(2 + ENTRIES)].copy_from_slice(&entries);
        disk[at(last - ENTRIES)..at(last)].copy_from_slice(&entries);
        disk[at(last)..].copy_from_slice(&backup);
        disk
    }

    fn header_at(disk: &[u8], lba: u64) -> &[u8] {
        let h = &disk[(lba * SS) as usize..((lba + 1) * SS) as usize];
        let mut copy = h[..92].to_vec();
        copy[16..20].fill(0);
        assert_eq!(&h[..8], GPT_SIGNATURE, "no header at LBA {lba}");
        assert_eq!(crc32(&copy), le32(h, 16), "bad header CRC at LBA {lba}");
        h
    }

    fn clone_to(source: &[u8], target_sectors: u64, new_id: Option<[u8; 16]>) -> Vec<u8> {
        let mut src = Cursor::new(source.to_vec());
        let mut dst = Cursor::new(vec![0xEEu8; (target_sectors * SS) as usize]);
        let total = source.len() as u64;
        assert!(copy_image(&mut src, &mut dst, total, |_, _| {}, |_, _| {}, || false).unwrap());
        assert_eq!(verify(&mut src, &mut dst, total, |_, _| {}, || false).unwrap(), Some(0));
        assert_eq!(finish(&mut dst, SS, target_sectors * SS, new_id).unwrap(), Table::Gpt);
        dst.into_inner()
    }

    #[test]
    fn a_gpt_clone_to_a_larger_disk_moves_the_backup_table() {
        let source = gpt_disk(100);
        let disk = clone_to(&source, 200, Some([0x44; 16]));
        let primary = header_at(&disk, 1);
        let backup = header_at(&disk, 199);
        assert_eq!(le64(primary, 32), 199);
        assert_eq!(le64(primary, 48), 199 - ENTRIES - 1);
        assert_eq!(le64(backup, 24), 199);
        assert_eq!(le64(backup, 32), 1);
        assert_eq!(le64(backup, 72), 199 - ENTRIES);
        assert_eq!(&primary[56..72], &[0x44; 16]);
        assert_eq!(&backup[56..72], &[0x44; 16]);
        let entries = |lba: u64| &disk[(lba * SS) as usize..((lba + ENTRIES) * SS) as usize];
        assert_eq!(entries(2), entries(199 - ENTRIES));
        assert_eq!(crc32(entries(2)), le32(primary, 88));
        // The partition keeps its type and extent but gets a new unique GUID.
        let (old, new) = (&source[2 * SS as usize..], entries(2));
        assert_eq!(new[..16], old[..16]);
        assert_ne!(new[16..32], old[16..32]);
        assert_eq!(new[32..128], old[32..128]);
        assert!(new[128..].iter().all(|b| *b == 0));
        // The old backup header is gone, the data is intact, the MBR covers the disk.
        assert!(disk[99 * SS as usize..100 * SS as usize].iter().all(|b| *b == 0));
        assert!(disk[34 * SS as usize..61 * SS as usize].iter().all(|b| *b == 0xAB));
        assert_eq!(le32(&disk, 446 + 12), 199);
    }

    #[test]
    fn a_same_size_clone_keeps_the_table_and_id() {
        let source = gpt_disk(100);
        let disk = clone_to(&source, 100, None);
        assert_eq!(disk, source);
    }

    #[test]
    fn an_mbr_disk_only_gets_a_new_signature() {
        let mut source = vec![0u8; 100 * SS as usize];
        source[510..512].copy_from_slice(&[0x55, 0xAA]);
        put32(&mut source, 440, 0x1234_5678);
        let mut dst = Cursor::new(source.clone());
        assert_eq!(finish(&mut dst, SS, 100 * SS, Some([9; 16])).unwrap(), Table::Mbr);
        let disk = dst.into_inner();
        assert_eq!(le32(&disk, 440), 0x0909_0909);
        assert_eq!(disk[..440], source[..440]);
    }

    #[test]
    fn a_blank_disk_is_left_alone() {
        let mut dst = Cursor::new(vec![0u8; 100 * SS as usize]);
        assert_eq!(finish(&mut dst, SS, 100 * SS, Some([9; 16])).unwrap(), Table::Unknown);
        assert!(dst.into_inner().iter().all(|b| *b == 0));
    }

    /// Clones real disks, start to finish. Run elevated, on spare or virtual disks only:
    /// set DEWAKO_CLONE_SOURCE and DEWAKO_CLONE_TARGET to disk numbers, then
    /// `cargo test real_disk_clone -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_disk_clone() {
        let number = |name: &str| std::env::var(name).expect(name).parse::<u32>().unwrap();
        let (source, target) = (number("DEWAKO_CLONE_SOURCE"), number("DEWAKO_CLONE_TARGET"));
        let layout = crate::disks::list();
        let id = layout
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["number"].as_u64() == Some(target.into()))
            .and_then(|d| d["id"].as_str())
            .unwrap()
            .to_string();
        start_clone(source, target, id, "ERASE".into(), true, true).unwrap();
        let (clock, mut phase) = (std::time::Instant::now(), String::new());
        while let Some(p) = clone_status().filter(|p| p.running) {
            if p.phase != phase {
                println!("{:>6.1}s {}", clock.elapsed().as_secs_f64(), p.phase);
                phase = p.phase;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        println!("{:>6.1}s done", clock.elapsed().as_secs_f64());
        let p = clone_status().unwrap();
        println!("{}", p.message);
        assert_eq!(p.done, p.total);
        assert_eq!((p.bad_bytes, p.mismatched), (0, 0));
        assert!(p.message.starts_with("Finished."));
    }

    /// Clones the first data partition of one real disk onto the first data partition of
    /// another. Run elevated, on spare or virtual disks only, with DEWAKO_CLONE_SOURCE
    /// and DEWAKO_CLONE_TARGET set: `cargo test real_partition_clone -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_partition_clone() {
        let number = |name: &str| std::env::var(name).expect(name).parse::<u32>().unwrap();
        let (source, target) = (number("DEWAKO_CLONE_SOURCE"), number("DEWAKO_CLONE_TARGET"));
        let layout = crate::disks::layout();
        let first = |disk: u32| {
            let d = find_disk(&layout, disk).unwrap();
            let p = d["partitions"].as_array().unwrap().iter().find(|p| p["type"] == "Basic").unwrap();
            (d["id"].as_str().unwrap().to_string(), p["number"].as_u64().unwrap(), p["offset"].as_u64().unwrap())
        };
        let ((_, sp, so), (tid, tp, to)) = (first(source), first(target));
        let request = PartitionRequest {
            source, source_partition: sp, source_offset: so, target, target_id: tid,
            target_partition: tp, target_offset: to, confirm: "ERASE".into(), verify: true,
        };
        start_partition_clone(request).unwrap();
        let clock = std::time::Instant::now();
        while clone_status().is_some_and(|p| p.running) {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let p = clone_status().unwrap();
        println!("{:.1}s {}: {}", clock.elapsed().as_secs_f64(), p.title, p.message);
        assert_eq!(p.done, p.total);
        assert_eq!((p.bad_bytes, p.mismatched), (0, 0));
        assert!(p.message.starts_with("Finished."));
    }

    /// A drive that fails any read touching `bad`.
    struct Faulty {
        data: Cursor<Vec<u8>>,
        bad: u64,
    }
    impl Read for Faulty {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let start = self.data.position();
            if (start..start + buffer.len() as u64).contains(&self.bad) {
                return Err(std::io::Error::other("bad sector"));
            }
            self.data.read(buffer)
        }
    }
    impl Seek for Faulty {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.data.seek(to)
        }
    }

    #[test]
    fn verify_counts_differences_and_skips_unreadable_source_blocks() {
        let total = CHUNK + 2 * BLOCK;
        let mut target = Cursor::new(vec![5u8; total]);
        let mut good = Cursor::new(vec![5u8; total]);
        assert_eq!(verify(&mut good, &mut target, total as u64, |_, _| {}, || false).unwrap(), Some(0));
        target.get_mut()[CHUNK + 10] = 6;
        assert_eq!(verify(&mut good, &mut target, total as u64, |_, _| {}, || false).unwrap(), Some(1));
        // The unreadable block holds zeros on the target; it is not counted.
        target.get_mut()[100..BLOCK].fill(0);
        let mut faulty = Faulty { data: Cursor::new(vec![5u8; total]), bad: 200 };
        assert_eq!(verify(&mut faulty, &mut target, total as u64, |_, _| {}, || false).unwrap(), Some(1));
        assert_eq!(verify(&mut good, &mut target, total as u64, |_, _| {}, || true).unwrap(), None);
    }
}
