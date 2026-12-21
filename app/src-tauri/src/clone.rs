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
    /// "smart", "exact" or "update".
    pub(crate) mode: String,
    pub(crate) source_size: u64,
    pub(crate) target_size: u64,
    pub(crate) sector: u64,
    /// Bytes written to the target; less than `done` in an update.
    pub(crate) written: u64,
    /// Bytes a second over the last few seconds, and on average in this phase.
    pub(crate) speed: u64,
    pub(crate) average: u64,
    pub(crate) elapsed_ms: u64,
    /// How the disks are being read and written, for the screen.
    pub(crate) io: String,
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
    needed: Option<u64>,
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
    match needed {
        // A copy of the used space only has to hold the partitions.
        Some(needed) if target_size < needed => {
            return Err(format!(
                "The target ({} GB) is smaller than the source's partitions need ({} GB).",
                target_size / 1_000_000_000,
                needed.div_ceil(1_000_000_000)
            ));
        }
        None if target_size < source_size => {
            return Err(format!(
                "The target ({} GB) is smaller than the source ({} GB). An exact copy needs a target at least as large.",
                target_size / 1_000_000_000,
                source_size.div_ceil(1_000_000_000)
            ));
        }
        _ => {}
    }
    if !confirm.trim().eq_ignore_ascii_case("erase") {
        return Err("The clone was not confirmed.".into());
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

pub(crate) fn crc32(data: &[u8]) -> u32 {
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

/// A disk's identifiers as they are before an update overwrites its partition table.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Saved {
    pub(crate) signature: u32,
    pub(crate) disk: [u8; 16],
    /// (first LBA, partition GUID) of each GPT partition.
    pub(crate) parts: Vec<(u64, [u8; 16])>,
}

/// Reads the identifiers of the partition table on `disk`, if it has one.
pub(crate) fn saved_ids<T: Read + Seek>(disk: &mut T, sector: u64) -> Saved {
    let ss = sector as usize;
    let mut saved = Saved::default();
    let mut mbr = vec![0u8; ss];
    if read_at(disk, 0, &mut mbr).is_err() || mbr[510..512] != [0x55, 0xAA] {
        return saved;
    }
    saved.signature = le32(&mbr, 440);
    let mut header = vec![0u8; ss];
    if read_at(disk, sector, &mut header).is_err() || &header[..8] != GPT_SIGNATURE {
        return saved;
    }
    saved.disk.copy_from_slice(&header[56..72]);
    let (lba, count, size) = (le64(&header, 72), le32(&header, 80) as usize, le32(&header, 84) as usize);
    if !(128..=4096).contains(&size) || count > 1024 {
        return saved;
    }
    let mut entries = vec![0u8; (count * size).div_ceil(ss) * ss];
    if read_at(disk, lba * sector, &mut entries).is_ok() {
        for e in entries.chunks(size).take(count) {
            if e[..16].iter().any(|b| *b != 0) {
                saved.parts.push((le64(e, 32), e[16..32].try_into().unwrap()));
            }
        }
    }
    saved
}

/// Gives GPT partitions new places in the primary table: each (old first LBA, new first
/// LBA, sectors) moves the entry that starts at the old LBA. IDs, types and names stay.
/// The CRCs are recomputed; `finish` then writes the backup table at the disk's end.
pub(crate) fn move_entries<T: Read + Write + Seek>(disk: &mut T, sector: u64, moves: &[(u64, u64, u64)]) -> std::io::Result<()> {
    let ss = sector as usize;
    let mut header = vec![0u8; ss];
    read_at(disk, sector, &mut header)?;
    if &header[..8] != GPT_SIGNATURE {
        return Err(std::io::Error::other("the destination has no GPT partition table"));
    }
    let (lba, count, size) = (le64(&header, 72), le32(&header, 80) as usize, le32(&header, 84) as usize);
    if !(128..=4096).contains(&size) || count == 0 || count > 1024 {
        return Err(std::io::Error::other("the GPT partition entries are not valid"));
    }
    let bytes = count * size;
    let mut entries = vec![0u8; bytes.div_ceil(ss) * ss];
    read_at(disk, lba * sector, &mut entries)?;
    let mut found = 0;
    for entry in entries[..bytes].chunks_mut(size) {
        if entry[..16].iter().all(|b| *b == 0) {
            continue;
        }
        let first = le64(entry, 32);
        if let Some((_, to, sectors)) = moves.iter().find(|m| m.0 == first) {
            put64(entry, 32, *to);
            put64(entry, 40, to + sectors - 1);
            found += 1;
        }
    }
    if found != moves.len() {
        return Err(std::io::Error::other(format!("{} of {} partitions were found in the table", found, moves.len())));
    }
    put32(&mut header, 88, crc32(&entries[..bytes]));
    let header_size = (le32(&header, 12) as usize).clamp(92, ss);
    header[16..20].fill(0);
    let crc = crc32(&header[..header_size]);
    put32(&mut header, 16, crc);
    write_at(disk, lba * sector, &entries)?;
    write_at(disk, sector, &header)?;
    Ok(())
}

/// What `finish` did, for the closing message.
#[derive(Debug, PartialEq)]
pub(crate) enum Table {
    Gpt,
    Mbr,
    /// No partition table that could be checked, so nothing was changed.
    Unknown,
}

/// Puts the GPT backup header and partition entries at the real end of the target
/// (they were copied to where the source disk ended), refreshes the protective MBR,
/// and optionally gives the disk a new ID so Windows can keep both disks online.
pub(crate) fn finish<T: Read + Write + Seek>(
    disk: &mut T,
    sector: u64,
    target_size: u64,
    new_id: Option<[u8; 16]>,
    keep: Option<&Saved>,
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
        let signature = match (keep, new_id) {
            (Some(saved), _) if saved.signature != 0 => Some(saved.signature),
            (_, Some(id)) => Some(le32(&id, 0).max(1)),
            _ => None,
        };
        if let Some(signature) = signature {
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
    if let Some(saved) = keep.filter(|s| s.disk != [0; 16]) {
        // An update keeps the IDs the target had, so Windows sees the same disk.
        primary[56..72].copy_from_slice(&saved.disk);
        let size = le32(&primary, 84) as usize;
        for entry in entries[..entry_bytes as usize].chunks_mut(size) {
            if entry[..16].iter().any(|b| *b != 0) {
                let first = le64(entry, 32);
                let id = saved.parts.iter().find(|(lba, _)| *lba == first).map_or_else(random_guid, |p| p.1);
                entry[16..32].copy_from_slice(&id);
            }
        }
        put32(&mut primary, 88, crc32(&entries[..entry_bytes as usize]));
    } else if let Some(id) = new_id {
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
    #[cfg(test)]
    crate::disks::test_pause();
    let disk = OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!(r"\\.\PhysicalDrive{id}"))
        .map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => "Cloning needs administrator rights.".into(),
            _ => format!("Could not open the {what} disk: {e}"),
        })?;
    crate::disks::authorize(&disk, id)?;
    Ok(disk)
}

/// Offline until the next restart at most: Windows unmounts the disk's volumes, so
/// nothing else writes to it, and raw writes are let through.
fn take_offline(disk: &File, what: &str) -> Result<(), String> {
    crate::disks::set_offline(disk, true)
        .map_err(|e| format!("Could not take the {what} disk offline: {e}"))
}

/// Windows refuses while another disk has the same ID.
fn bring_online(disk: &File) -> bool {
    // Windows reads the new partition table while the disk is still offline, so it
    // builds the volumes from it as the disk comes online, even when the table's style
    // changed; reading it only once online left a converted disk without volumes.
    let _ = crate::disks::reread(disk);
    let online = crate::disks::set_offline(disk, false).is_ok();
    let _ = crate::disks::reread(disk);
    online
}

/// Measures transfer speed from the bytes really done: over the last few seconds, and
/// on average since the phase began.
struct Meter {
    started: std::time::Instant,
    samples: std::collections::VecDeque<(std::time::Instant, u64)>,
}

impl Meter {
    fn new() -> Self {
        Meter { started: std::time::Instant::now(), samples: Default::default() }
    }
    /// (bytes a second now, bytes a second on average, milliseconds so far).
    fn tick(&mut self, done: u64) -> (u64, u64, u64) {
        let now = std::time::Instant::now();
        self.samples.push_back((now, done));
        while self.samples.len() > 2 && now - self.samples[0].0 > std::time::Duration::from_secs(3) {
            self.samples.pop_front();
        }
        let rate = |bytes: u64, seconds: f64| if seconds > 0.05 { (bytes as f64 / seconds) as u64 } else { 0 };
        let (t0, d0) = self.samples[0];
        let elapsed = (now - self.started).as_secs_f64();
        // A phase that ends within the first moments still gets its true average.
        let average = if elapsed > 0.0 { (done as f64 / elapsed) as u64 } else { 0 };
        (rate(done - d0, (now - t0).as_secs_f64()), average, (elapsed * 1000.0) as u64)
    }
}

/// Starts the screen's figures for a new phase. Steps without a size of their own
/// (total 0) keep the last figures on screen.
fn begin(phase: &str, total: u64) {
    if let Some(p) = job().as_mut() {
        p.phase = phase.into();
        if total > 0 || p.total == 0 {
            (p.done, p.total, p.speed, p.average, p.elapsed_ms) = (0, total, 0, 0, 0);
        }
    }
}

/// The ID of the partition table on `disk` as Windows reads it: GPT disk GUID or MBR
/// signature.
#[cfg(windows)]
fn table_id(disk: &File) -> String {
    match crate::disks::sys::ioctl(disk, 0x0007_0050, &[], 64 * 1024) {
        Ok(l) if l.len() >= 48 && le32(&l, 0) == 1 => format!("{{{}}}", crate::disks::guid(&l[8..24])),
        Ok(l) if l.len() >= 48 && le32(&l, 0) == 0 => le32(&l, 8).to_string(),
        _ => String::new(),
    }
}
#[cfg(not(windows))]
fn table_id(_: &File) -> String {
    String::new()
}

/// How each partition of a disk is copied, for the report: "NTFS (used space)".
fn kinds_of(disk: &mut File, parts: &[(u64, u64)], smart: bool) -> String {
    parts
        .iter()
        .map(|&(start, length)| {
            let kind = crate::fastcopy::identify(disk, start, length);
            let how = if smart && kind.smart { "used space" } else { "every sector" };
            format!("{} ({how})", kind.name)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub fn start_clone(
    source: u32,
    target: u32,
    target_id: String,
    confirm: String,
    new_id: bool,
    verify: bool,
    mode: Option<String>,
    table: Option<String>,
    grow: Option<bool>,
    io: Option<String>,
) -> Result<(), String> {
    // In WinPE the journal must be on a real disk before anything is written.
    crate::environment::data_dir()?;
    let mode = mode.unwrap_or_else(|| "smart".into());
    let io = io.unwrap_or_else(|| "auto".into());
    if !["auto", "threads", "overlapped"].contains(&io.as_str()) {
        return Err("Unknown disk I/O choice.".into());
    }
    let table = table.unwrap_or_else(|| "keep".into());
    if !["smart", "exact", "update"].contains(&mode.as_str()) || !["keep", "gpt", "mbr"].contains(&table.as_str()) {
        return Err("Unknown clone mode.".into());
    }
    if mode != "smart" && table != "keep" {
        return Err("Converting the partition table needs a Smart clone.".into());
    }
    // An exact copy keeps the disk's identifiers too; that is what makes it exact.
    let new_id = new_id && mode != "exact";
    // Read straight from the drivers, so a stalled drive elsewhere cannot hold this up.
    let disks = crate::disks::list();
    let mut src = open_drive(source)?;
    let parts = partitions_of(&src);
    let needed = match (mode.as_str(), &parts) {
        ("exact", _) | (_, None) => None,
        (_, Some(parts)) => Some(parts.iter().map(|p| p.0 + p.1).max().unwrap_or(0) + (1 << 20)),
    };
    let pair = check_pair(&disks, source, target, &target_id, &confirm, needed)?;
    let disk = |n: u32| disks.as_array().into_iter().flatten().find(|d| d["number"].as_u64() == Some(n.into())).cloned();
    let (s, t) = (disk(source).unwrap_or_default(), disk(target).unwrap_or_default());
    let source_identity = s["id"].as_str().unwrap_or("").to_string();
    let target_hardware = format!("{}|{}", t["serial"].as_str().unwrap_or(""), t["size"]);

    // A table conversion is planned before anything is written, so it can be refused.
    let conversion = match table.as_str() {
        "keep" => None,
        to => {
            let plan = crate::migrate::read_table(&mut src, pair.sector)?;
            let notes = crate::migrate::check(&plan, pair.sector, pair.target_size, to == "gpt")?;
            Some((plan, to == "gpt", notes))
        }
    };

    // Hold the lock while setting up, so two clones cannot start together.
    let mut current = job();
    if current.as_ref().is_some_and(|p| p.running) {
        return Err("A clone is already running.".into());
    }
    let mut dst = open_disk(target, "target")?;
    let (keep, basis) = if mode == "update" {
        let basis = crate::journal::may_update(&source_identity, &target_hardware, &table_id(&dst))?;
        (Some(saved_ids(&mut dst, pair.sector)), basis)
    } else {
        (None, String::new())
    };
    // In the recovery environment a source that is already offline stays so afterwards:
    // it may be a held copy, which must not come online.
    let held = crate::environment::is_winpe() && crate::disks::is_offline(source);
    // Only its attributes change, so this is not a handle that writes data.
    let freeze = if pair.freeze && !held {
        Some(crate::disks::attribute_handle(source.into()).map_err(|e| format!("Could not open the source disk: {e}"))?)
    } else {
        None
    };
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
    let title = format!("Disk {source} → Disk {target}");
    *current = Some(Progress {
        running: true,
        phase: "Starting".into(),
        title: title.clone(),
        source,
        target,
        mode: mode.clone(),
        source_size: pair.source_size,
        target_size: pair.target_size,
        sector: pair.sector,
        ..Progress::default()
    });
    drop(current);
    let entry = crate::journal::Entry {
        operation: "disk".into(),
        mode: mode.clone(),
        title,
        source,
        target,
        source_identity,
        target_hardware,
        started: crate::journal::now(),
        updated: crate::journal::now(),
        state: "running".into(),
        ..Default::default()
    };
    crate::journal::write(&entry);

    std::thread::spawn(move || {
        let update = |change: &dyn Fn(&mut Progress)| {
            if let Some(p) = job().as_mut() {
                change(p);
            }
        };
        let cancelled = || CANCEL.load(Ordering::SeqCst);
        let journal = std::cell::RefCell::new(entry.clone());
        let mut last_note = std::time::Instant::now();
        let mut note_journal = |done: u64, total: u64| {
            if last_note.elapsed() > std::time::Duration::from_secs(2) {
                last_note = std::time::Instant::now();
                let mut j = journal.borrow_mut();
                (j.done, j.total, j.updated) = (done, total, crate::journal::now());
                crate::journal::write(&j);
            }
        };
        let result = (|| -> std::io::Result<String> {
            let smart = mode != "exact";
            // Only an offline source is mapped: a disk in use could fill space as it is copied.
            let (mut ranges, how) = match (smart, &freeze, &parts) {
                (true, Some(_), Some(parts)) => {
                    begin("Finding the used space", 0);
                    (crate::fastcopy::used_on_disk(&mut src, pair.source_size, parts), kinds_of(&mut src, parts, true))
                }
                (true, None, _) => (vec![(0, pair.source_size)], "every sector, since Windows is running from it".into()),
                _ => (vec![(0, pair.source_size)], "every sector".into()),
            };
            // A smaller target holds the partitions; past them is only unpartitioned space.
            ranges.retain(|r| r.0 < pair.target_size);
            let ranges = crate::fastcopy::tidy(ranges, pair.target_size.min(pair.source_size));
            // The partition tables, at the start and the end, get pieces of their own: the
            // last step rewrites them on the target, and Windows may already be correcting
            // a copied GPT header for a disk of another size.
            let first = parts.as_ref().and_then(|p| p.iter().map(|x| x.0).min()).unwrap_or(1 << 20);
            let head = first.min(1 << 20);
            let tail = pair.source_size - 33 * pair.sector;
            let ranges = crate::fastcopy::split(&ranges, &[head, tail]);
            let table_changes = new_id || conversion.is_some() || keep.is_some() || pair.target_size != pair.source_size;
            let total = crate::fastcopy::total(&ranges);
            let skipped = pair.source_size - total;
            begin(if mode == "update" { "Comparing and updating" } else { "Copying" }, total);
            let mut meter = Meter::new();
            let mut tick = |done: u64, bad: u64, written: u64| {
                let (speed, average, ms) = meter.tick(done);
                update(&|p| (p.done, p.bad_bytes, p.written, p.speed, p.average, p.elapsed_ms) = (done, bad, written, speed, average, ms));
                note_journal(done, total);
            };
            let mut announce = |text: String| update(&|p| p.io = text.clone());
            let disks = crate::diskio::Pair { source: &mut src, target: &mut dst, source_base: 0, target_base: 0, sector: pair.sector,
                source_path: Some(format!(r"\\.\PhysicalDrive{source}")), target_path: Some(format!(r"\\.\PhysicalDrive{target}")) };
            let (copied, io_report) = crate::diskio::copy(disks, &ranges, mode == "update", &io, &mut announce, &mut tick, &cancelled)?;
            let Some(copied) = copied else {
                return Ok("Cancelled. The target is incomplete and will not open correctly. Start the clone again \
                           with Update to copy only what is still missing."
                    .into());
            };
            dst.sync_all()?;
            let written: u64 = copied.written.iter().map(|&i| copied.pieces[i].1).sum();

            let mut note = String::new();
            if verify {
                // Unchanged pieces of an update were just compared, so only written ones are read again.
                let check: Vec<_> = copied
                    .written
                    .iter()
                    .map(|&i| copied.pieces[i])
                    .filter(|p| !table_changes || (p.0 >= head && p.0 < tail))
                    .collect();
                begin("Verifying", crate::fastcopy::total(&check.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>()));
                let mut meter = Meter::new();
                let mut tick = |done: u64, differ: u64, _| {
                    let (speed, average, ms) = meter.tick(done);
                    update(&|p| (p.done, p.mismatched, p.speed, p.average, p.elapsed_ms) = (done, differ, speed, average, ms));
                };
                let disks = crate::diskio::Pair { source: &mut src, target: &mut dst, source_base: 0, target_base: 0, sector: pair.sector,
                source_path: Some(format!(r"\\.\PhysicalDrive{source}")), target_path: Some(format!(r"\\.\PhysicalDrive{target}")) };
                let (differ, verify_report) = crate::diskio::verify(disks, &check, &io, &mut announce, &mut tick, &cancelled)?;
                note = match differ {
                    None => " Verification was cancelled.".into(),
                    Some(0) => " Verified: every written piece reads back the same (BLAKE3).".into(),
                    Some(n) => format!(" Verification found {n} bytes that differ."),
                };
                note += &verify_report.sentence("Verifying");
            }

            begin("Finishing", 0);
            let table_note = match &conversion {
                Some((plan, to_gpt, notes)) => {
                    crate::migrate::write(&mut crate::disks::Checked(&dst), plan, pair.sector, pair.target_size, *to_gpt, &mut random_guid)?;
                    let notes: String = notes.iter().map(|n| format!(" {n}")).collect();
                    format!(" The partition table was converted to {}, with new disk and partition IDs.{notes}",
                        if *to_gpt { "GPT" } else { "MBR" })
                }
                None => {
                    let id = new_id.then(random_guid);
                    let before = saved_ids(&mut crate::disks::Checked(&dst), pair.sector);
                    let mut text = match finish(&mut crate::disks::Checked(&dst), pair.sector, pair.target_size, id, keep.as_ref())? {
                        Table::Gpt if pair.target_size != pair.source_size => {
                            " The GPT backup table was moved to the end of the target.".to_string()
                        }
                        Table::Unknown => " No partition table was recognised, so it was copied as is.".into(),
                        _ => String::new(),
                    };
                    // New IDs would leave Windows' boot settings pointing at the old ones.
                    let after = saved_ids(&mut dst, pair.sector);
                    for n in crate::bootfix::retarget(&mut crate::disks::Checked(&dst), pair.sector, &before, &after)? {
                        text += &format!(" {n}");
                    }
                    text
                }
            };
            dst.sync_all()?;
            // The tables were rewritten, so they are checked by what they say instead: the
            // copy must list exactly the source's partitions.
            if verify && table_changes {
                let places = |t: &crate::migrate::Table| {
                    t.parts.iter().filter(|p| p.role != crate::migrate::Role::Msr).map(|p| (p.start, p.length)).collect::<Vec<_>>()
                };
                match (crate::migrate::read_table(&mut src, pair.sector), crate::migrate::read_table(&mut dst, pair.sector)) {
                    (Ok(a), Ok(b)) if places(&a) == places(&b) => note.push_str(" The partition table on the copy lists the same partitions."),
                    (Ok(_), Ok(_)) => return Err(std::io::Error::other("the partition table on the copy does not match the source's")),
                    (Ok(_), Err(e)) => return Err(std::io::Error::other(format!("the copy's partition table cannot be read: {e}"))),
                    (Err(_), _) => {}
                }
            }
            let what = match mode.as_str() {
                "update" => format!(
                    " Updated from {basis}: compared {}, wrote {} that had changed.",
                    size(total),
                    size(written)
                ),
                _ => format!(" Copied {}: {how}.", size(total)),
            } + &io_report.sentence(if mode == "update" { "Updating" } else { "Copying" });
            let same = if mode == "exact" {
                " The copy has the same disk IDs as the original: Windows keeps one of the two offline while both are connected."
            } else {
                ""
            };
            Ok(format!("Finished.{what}{note}{table_note}{same}{}", skipped_note(skipped)))
        })();
        drop(src);
        // The source first: with an unchanged ID, Windows then keeps the copy offline.
        if let Some(disk) = &freeze {
            bring_online(disk);
        }
        let _ = crate::disks::reread(&dst);
        let online = !crate::disks::must_stay_offline(target) && bring_online(&dst);
        let finished = result.as_ref().is_ok_and(|m| m.starts_with("Finished."));
        let mut entry = journal.into_inner();
        entry.target_table = table_id(&dst);
        // Let go of the target first: Windows will not change its volumes while it is open.
        drop(dst);
        let mut grown = String::new();
        let mut mounted = true;
        if finished && online && conversion.is_some() {
            begin("Waiting for Windows to mount the copy", 0);
            if let Err(e) = crate::native::show_volumes(target) {
                mounted = false;
                grown = format!(" Windows left the copy's volumes unmounted ({e}). The copy is written and verified, but its files cannot be opened until Windows mounts it.");
            }
        }
        if finished && grow == Some(true) && online {
            grown += &if mounted {
                begin("Growing the last partition", 0);
                match crate::native::grow_last(target) {
                    Ok(text) => format!(" {text}"),
                    Err(e) => format!(" The last partition was not grown: {e}"),
                }
            } else {
                " The last partition was not grown.".to_string()
            };
        }
        update(&|p| {
            p.running = false;
            let mut message = match &result {
                Ok(text) => format!("{text}{grown}"),
                Err(e) => format!("Stopped: {e}. The target is incomplete. Start the clone again with Update to copy only what is still missing."),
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
        let p = job().clone().unwrap_or_default();
        (entry.done, entry.total, entry.updated, entry.message) = (p.done, p.total, crate::journal::now(), p.message);
        entry.state = match &result {
            Ok(_) if finished => "finished",
            Ok(_) => "cancelled",
            Err(_) => "failed",
        }
        .into();
        crate::journal::write(&entry);
        if finished {
            crate::journal::remember(&entry);
        }
    });
    Ok(())
}

/// "33 MB" or "1.2 GB".
fn size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 { format!("{:.1} GB", bytes as f64 / 1e9) } else { format!("{} MB", bytes.div_ceil(1_000_000)) }
}

/// The last clone's journal when it never finished: the app or computer stopped
/// while it ran.
#[tauri::command]
pub fn clone_interrupted() -> Option<crate::journal::Entry> {
    if job().as_ref().is_some_and(|p| p.running) {
        return None;
    }
    crate::journal::read().filter(|j| j.state == "running")
}

/// Whether a clone is running, so the window is not closed under it.
pub fn running() -> bool {
    job().as_ref().is_some_and(|p| p.running)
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
    /// "smart" (the default) or "exact".
    #[serde(default)]
    mode: Option<String>,
    /// "auto" (the default), "threads" or "overlapped".
    #[serde(default)]
    io: Option<String>,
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
        return Err("The clone was not confirmed.".into());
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
    // In WinPE the journal must be on a real disk before anything is written.
    crate::environment::data_dir()?;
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
    let smart = request.mode.as_deref() != Some("exact");
    let io = request.io.clone().unwrap_or_else(|| "auto".into());
    if !["auto", "threads", "overlapped"].contains(&io.as_str()) {
        return Err("Unknown disk I/O choice.".into());
    }
    CANCEL.store(false, Ordering::SeqCst);
    *current = Some(Progress {
        running: true,
        phase: "Starting".into(),
        title: pair.title.clone(),
        source: request.source,
        target: request.target,
        mode: if smart { "smart" } else { "exact" }.into(),
        source_size: pair.size,
        target_size: pair.target_size,
        ..Progress::default()
    });
    drop(current);
    let mut entry = crate::journal::Entry {
        operation: "partition".into(),
        mode: if smart { "smart" } else { "exact" }.into(),
        title: pair.title.clone(),
        source: request.source,
        target: request.target,
        started: crate::journal::now(),
        updated: crate::journal::now(),
        state: "running".into(),
        ..Default::default()
    };
    crate::journal::write(&entry);

    std::thread::spawn(move || {
        let update = |change: &dyn Fn(&mut Progress)| {
            if let Some(p) = job().as_mut() {
                change(p);
            }
        };
        let cancelled = || CANCEL.load(Ordering::SeqCst);
        let result = (|| -> std::io::Result<String> {
            let mut from = Window { inner: &mut src, start: pair.source_offset };
            // Only a source nothing can write to is mapped: one in use could fill space as
            // it is copied.
            let still = !pair.live && (source_lock.is_some() || pair.source_volume.is_none());
            let kind = crate::fastcopy::identify(&mut from, 0, pair.size);
            let (ranges, how) = match (smart, still) {
                (true, true) => {
                    begin("Finding the used space", 0);
                    match crate::fastcopy::used_in_volume(&mut from, 0, pair.size) {
                        Some(used) => (crate::fastcopy::tidy(used, pair.size), format!("{}, used space only", kind.name)),
                        None => (vec![(0, pair.size)], format!("{}, every sector (no used-space map for it)", kind.name)),
                    }
                }
                (true, false) => (vec![(0, pair.size)], format!("{}, every sector, since it is in use", kind.name)),
                (false, _) => (vec![(0, pair.size)], format!("{}, every sector", kind.name)),
            };
            let total = crate::fastcopy::total(&ranges);
            let skipped = pair.size - total;
            begin("Copying", total);
            let mut meter = Meter::new();
            let mut last_note = std::time::Instant::now();
            let mut tick = |done: u64, bad: u64, written: u64| {
                let (speed, average, ms) = meter.tick(done);
                update(&|p| (p.done, p.bad_bytes, p.written, p.speed, p.average, p.elapsed_ms) = (done, bad, written, speed, average, ms));
                if last_note.elapsed() > std::time::Duration::from_secs(2) {
                    last_note = std::time::Instant::now();
                    (entry.done, entry.total, entry.updated) = (done, total, crate::journal::now());
                    crate::journal::write(&entry);
                }
            };
            drop(from);
            let mut announce = |text: String| update(&|p| p.io = text.clone());
            // Partitions start on 4 KB boundaries; areas that do not go through the thread pipeline.
            let disks = crate::diskio::Pair { source: &mut src, target: &mut dst, source_base: pair.source_offset, target_base: pair.target_offset, sector: 4096,
                source_path: Some(format!(r"\\.\PhysicalDrive{}", request.source)), target_path: Some(format!(r"\\.\PhysicalDrive{}", request.target)) };
            let (copied, io_report) = crate::diskio::copy(disks, &ranges, false, &io, &mut announce, &mut tick, &cancelled)?;
            let Some(copied) = copied else {
                return Ok("Cancelled. The target partition is incomplete and will not open correctly.".into());
            };
            dst.sync_all()?;
            let mut note = format!(" Copied {}: {how}.{}", size(total), io_report.sentence("Copying"));
            if request.verify {
                begin("Verifying", total);
                let mut meter = Meter::new();
                let mut tick = |done: u64, differ: u64, _| {
                    let (speed, average, ms) = meter.tick(done);
                    update(&|p| (p.done, p.mismatched, p.speed, p.average, p.elapsed_ms) = (done, differ, speed, average, ms));
                };
                let disks = crate::diskio::Pair { source: &mut src, target: &mut dst, source_base: pair.source_offset, target_base: pair.target_offset, sector: 4096,
                source_path: Some(format!(r"\\.\PhysicalDrive{}", request.source)), target_path: Some(format!(r"\\.\PhysicalDrive{}", request.target)) };
                let (differ, verify_report) = crate::diskio::verify(disks, &copied.pieces, &io, &mut announce, &mut tick, &cancelled)?;
                note.push_str(match differ {
                    None => " Verification was cancelled.",
                    Some(0) => " Verified: every piece reads back the same (BLAKE3).",
                    Some(_) => " Verification found bytes that differ.",
                });
                note.push_str(&verify_report.sentence("Verifying"));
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
        let p = job().clone().unwrap_or_default();
        (entry.done, entry.total, entry.updated, entry.message) = (p.done, p.total, crate::journal::now(), p.message.clone());
        entry.state = match &result {
            Ok(m) if m.starts_with("Finished.") => "finished",
            Ok(_) => "cancelled",
            Err(_) => "failed",
        }
        .into();
        crate::journal::write(&entry);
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
            check_pair(&l, 1, 2, "BIG", "erase", None),
            Ok(Pair { freeze: true, source_size: 1000 * SS, target_size: 2000 * SS, sector: 512 })
        );
        // The Windows disk can be the source, staying online, but never the target.
        assert_eq!(check_pair(&l, 0, 2, "BIG", "ERASE", None).unwrap().freeze, false);
        assert!(check_pair(&l, 1, 0, "SYS", "ERASE", None).is_err());
        assert!(check_pair(&l, 1, 1, "SRC", "ERASE", None).is_err());
        assert!(check_pair(&l, 1, 3, "SMALL", "ERASE", None).is_err());
        assert!(check_pair(&l, 1, 4, "4K", "ERASE", None).is_err());
        assert!(check_pair(&l, 1, 5, "RO", "ERASE", None).is_err());
        assert!(check_pair(&l, 1, 2, "SMALL", "ERASE", None).is_err());
        assert!(check_pair(&l, 1, 2, "BIG", "yes", None).is_err());
        assert!(check_pair(&l, 1, 9, "BIG", "ERASE", None).is_err());
        assert_eq!(check_pair(&l, 1, 6, "", "ERASE", None), Err("The target drive is not responding.".into()));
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
            mode: None,
            verify: true,
            io: None,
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
        assert_eq!(finish(&mut dst, SS, target_sectors * SS, new_id, None).unwrap(), Table::Gpt);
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
        assert_eq!(finish(&mut dst, SS, 100 * SS, Some([9; 16]), None).unwrap(), Table::Mbr);
        let disk = dst.into_inner();
        assert_eq!(le32(&disk, 440), 0x0909_0909);
        assert_eq!(disk[..440], source[..440]);
    }

    #[test]
    fn a_blank_disk_is_left_alone() {
        let mut dst = Cursor::new(vec![0u8; 100 * SS as usize]);
        assert_eq!(finish(&mut dst, SS, 100 * SS, Some([9; 16]), None).unwrap(), Table::Unknown);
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
        for n in [source, target] {
            crate::disks::require_disposable(n.into());
        }
        let layout = crate::disks::list();
        let id = layout
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["number"].as_u64() == Some(target.into()))
            .and_then(|d| d["id"].as_str())
            .unwrap()
            .to_string();
        start_clone(source, target, id, "ERASE".into(), true, true, None, None, None, std::env::var("DEWAKO_IO").ok()).unwrap();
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
        for n in [source, target] {
            crate::disks::require_disposable(n.into());
        }
        let layout = crate::disks::layout();
        let first = |disk: u32| {
            let d = find_disk(&layout, disk).unwrap();
            let p = d["partitions"].as_array().unwrap().iter().find(|p| p["type"] == "Basic").unwrap();
            (d["id"].as_str().unwrap().to_string(), p["number"].as_u64().unwrap(), p["offset"].as_u64().unwrap())
        };
        let ((_, sp, so), (tid, tp, to)) = (first(source), first(target));
        let request = PartitionRequest {
            source, source_partition: sp, source_offset: so, target, target_id: tid,
            target_partition: tp, target_offset: to, confirm: "ERASE".into(), verify: true, mode: None,
            io: std::env::var("DEWAKO_IO").ok(),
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
