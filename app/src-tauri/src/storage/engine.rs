//! The Windows side of the storage engine: analysing a disk, running a validated plan
//! stage by stage through the disk and volume drivers, and acting on interrupted
//! operations. The commands the Partitions tab calls are at the end.
use super::capability::{self, Support};
use super::device::{Device, Disk};
use super::fs::{self, FsInfo, FsKind, Part};
use super::opjournal::{self, Assessment, DiskIdentity, PartSnapshot, Record};
use super::planner::{self, Op, Plan, VDisk, VPart};
use super::relocate::{self, MoveState};
use super::table::{self, Table};
use super::{Issue, Severity, MIB};
use crate::disks::sys;
use crate::native::{self, Target};
use serde::Serialize;
use serde_json::Value;
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
const FSCTL_GET_VOLUME_BITMAP: u32 = 0x0009_006F;
const FSCTL_GET_NTFS_VOLUME_DATA: u32 = 0x0009_0064;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()).collect()
}

pub(crate) fn geometry(file: &File) -> Result<(u64, u64), String> {
    let g = sys::ioctl(file, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256).map_err(|e| format!("Could not read the disk size: {e}."))?;
    Ok((u64::from(super::le32(&g, 20)), super::le64(&g, 24)))
}

/// Opens a disk for reading only.
pub(crate) fn open_read(number: u32) -> Result<Disk, String> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(format!(r"\\.\PhysicalDrive{number}"))
        .map_err(|e| crate::disks::disk_error("Could not open the disk", &e))?;
    let (sector, length) = geometry(&file)?;
    Ok(Disk { file, length, sector })
}

/// Opens a disk to write data, with every write going through the drive's cache.
pub(crate) fn open_write(number: u32) -> Result<Disk, String> {
    use std::os::windows::fs::OpenOptionsExt;
    #[cfg(test)]
    crate::disks::test_pause();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(3)
        .custom_flags(0x8000_0000) // FILE_FLAG_WRITE_THROUGH
        .open(format!(r"\\.\PhysicalDrive{number}"))
        .map_err(|e| crate::disks::disk_error("Could not open the disk", &e))?;
    crate::disks::authorize(&file, number)?;
    let (sector, length) = geometry(&file)?;
    Ok(Disk { file, length, sector })
}

// ---------------------------------------------------------------- analysis

#[derive(Serialize, Clone, Default, Debug)]
pub struct Timings {
    /// Listing disks and volumes through the drivers.
    pub discovery_ms: f64,
    /// Reading and validating the partition table.
    pub table_ms: f64,
    /// Validating every file system, allocation excluded.
    pub filesystems_ms: f64,
    /// Reading cluster allocation (raw, and from the NTFS driver where mounted).
    pub allocation_ms: f64,
    pub total_ms: f64,
}

#[derive(Serialize, Clone)]
pub struct PartAnalysis {
    pub entry: table::Entry,
    pub number: u32,
    pub letter: String,
    pub volume: String,
    pub label: String,
    pub windows_fs: String,
    pub locked: bool,
    pub fs: FsInfo,
    pub capabilities: Vec<Support>,
}

#[derive(Serialize, Clone)]
pub struct Analysis {
    pub disk: u32,
    pub model: String,
    pub table: Table,
    pub partitions: Vec<PartAnalysis>,
    pub timings: Timings,
    pub vdisk: VDisk,
}

/// The cluster bitmap as the NTFS driver has it now.
fn driver_bitmap(volume: &str, clusters: u64) -> Option<Vec<u8>> {
    use std::os::windows::fs::OpenOptionsExt;
    let handle = std::fs::OpenOptions::new().read(true).share_mode(3).open(volume.trim_end_matches('\\')).ok()?;
    let data = sys::ioctl(&handle, FSCTL_GET_NTFS_VOLUME_DATA, &[], 128).ok()?;
    if super::le64(&data, 16) != clusters {
        return None;
    }
    let out = sys::ioctl(&handle, FSCTL_GET_VOLUME_BITMAP, &0u64.to_le_bytes(), 16 + clusters.div_ceil(8) as usize + 64).ok()?;
    (out.len() > 16).then(|| out[16..].to_vec())
}

pub fn analyze_disk(number: u32) -> Result<Analysis, String> {
    let started = Instant::now();
    let layout = crate::disks::layout();
    let d = layout
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["number"].as_u64() == Some(u64::from(number)))
        .cloned()
        .ok_or("That disk is no longer connected.")?;
    if d["responding"] == false {
        return Err("This disk is not responding.".into());
    }
    let mut timings = Timings { discovery_ms: ms(started), ..Timings::default() };
    let t = Instant::now();
    let dev = open_read(number)?;
    let table = table::read_table(&dev).map_err(|e| format!("Could not read the partition table: {e}."))?;
    timings.table_ms = ms(t);
    let json_parts = d["partitions"].as_array().cloned().unwrap_or_default();
    let mut partitions = Vec::new();
    for entry in &table.entries {
        let j = json_parts.iter().find(|p| p["offset"].as_u64() == Some(entry.offset)).cloned().unwrap_or(Value::Null);
        let volume = j["volume"].as_str().unwrap_or("").to_string();
        let t = Instant::now();
        let mut info = fs::analyze(&Part { dev: &dev, offset: entry.offset, length: entry.length }, !volume.is_empty(), true);
        let mut alloc = info.allocation_ms;
        // While NTFS has the volume mounted, its own bitmap is current; the sectors
        // may lag behind it.
        if info.kind == FsKind::Ntfs && !volume.is_empty() {
            let t2 = Instant::now();
            if let Some(bits) = driver_bitmap(&volume, info.clusters) {
                let fixed = info.allocation.as_ref().map(|a| a.fixed.clone()).unwrap_or_default();
                let map = fs::Allocation::from_bits(&bits, info.clusters, 0);
                fs::set_ntfs_allocation(&mut info, map, fixed, true);
            }
            alloc += ms(t2);
        }
        timings.allocation_ms += alloc;
        timings.filesystems_ms += ms(t) - alloc;
        partitions.push(PartAnalysis {
            number: j["number"].as_u64().unwrap_or(0) as u32,
            letter: j["letter"].as_str().unwrap_or("").to_string(),
            label: j["label"].as_str().unwrap_or("").to_string(),
            // Windows names what it mounts; anything else is named from its own signatures.
            windows_fs: match j["fs"].as_str().unwrap_or("") {
                "" if info.kind == FsKind::Unknown => dev
                    .read_span(entry.offset, (fs::FOREIGN_HEAD as u64).min(entry.length) as usize)
                    .ok()
                    .and_then(|head| fs::foreign_name(&head))
                    .unwrap_or("")
                    .to_string(),
                name => name.to_string(),
            },
            locked: j["locked"].as_bool().unwrap_or(true),
            capabilities: capability::ALL.iter().map(|&c| capability::support(info.kind, c)).collect(),
            entry: entry.clone(),
            volume,
            fs: info,
        });
    }
    let vdisk = vdisk(&d, &table, &partitions);
    timings.total_ms = ms(started);
    Ok(Analysis { disk: number, model: d["model"].as_str().unwrap_or("").to_string(), table, partitions, timings, vdisk })
}

/// Whether a mounted volume holds an installed Windows or its startup files.
fn holds_windows(volume: &str) -> bool {
    !volume.is_empty() && [r"Windows\System32\ntoskrnl.exe", "bootmgr", r"Boot\BCD"].iter().any(|f| std::path::Path::new(&format!("{volume}{f}")).is_file())
}

/// Whether the Windows on a volume is hibernated or shut down with Fast Startup: its
/// hiberfil.sys then starts with "HIBR". Otherwise the header is blank or says "wake".
pub(crate) fn hibernated(volume: &str) -> bool {
    use std::io::Read;
    let mut head = [0u8; 4];
    !volume.is_empty()
        && File::open(format!("{volume}hiberfil.sys")).and_then(|mut f| f.read_exact(&mut head)).is_ok()
        && head.eq_ignore_ascii_case(b"hibr")
}

/// The first operation that would take away the volume its own journal is written to.
fn journal_in_the_way<'a>(base: &VDisk, ops: &'a [Op], dir: &std::path::Path) -> Option<&'a Op> {
    let drive = dir.to_string_lossy().chars().next()?.to_string();
    let home = base.parts.iter().find(|p| p.letter.eq_ignore_ascii_case(&drive))?;
    ops.iter().find(|op| {
        op.key() == home.key
            && match op {
                Op::Move { .. } | Op::Delete { .. } | Op::Format { .. } | Op::Letter { .. } | Op::Unletter { .. } => true,
                Op::Resize { .. } => home.fs != "NTFS", // NTFS stays mounted
                _ => false,
            }
    })
}

fn vdisk(d: &Value, table: &Table, parts: &[PartAnalysis]) -> VDisk {
    let j = |p: &PartAnalysis| {
        d["partitions"].as_array().into_iter().flatten().find(|q| q["offset"].as_u64() == Some(p.entry.offset)).cloned().unwrap_or(Value::Null)
    };
    VDisk {
        number: d["number"].as_u64().unwrap_or(0) as u32,
        id: d["id"].as_str().unwrap_or("").to_string(),
        windows_id: d["windows_id"].as_str().unwrap_or("").to_string(),
        model: d["model"].as_str().unwrap_or("").to_string(),
        style: d["style"].as_str().unwrap_or("").to_string(),
        sector: table.sector,
        size: d["size"].as_u64().unwrap_or(table.disk_size),
        usable: table.usable,
        capacity: table.capacity,
        system: d["system"].as_bool() != Some(false),
        readonly: d["readonly"].as_bool() != Some(false),
        table_ok: !table.has_errors(),
        reserved: table.containers.clone(),
        managed: d["managed"].as_str().unwrap_or("").to_string(),
        used_letters: sys::used_letters(),
        parts: parts
            .iter()
            .map(|p| {
                let kind_json = j(p)["type"].as_str().unwrap_or("").to_string();
                let a = p.fs.allocation.as_ref();
                VPart {
                    key: format!("p{}", p.entry.offset),
                    number: p.number,
                    offset: p.entry.offset,
                    length: p.entry.length,
                    kind: p.entry.kind.clone(),
                    ordinary: crate::partition::ordinary(&kind_json),
                    fs: if p.fs.kind == FsKind::Unknown { p.windows_fs.clone() } else { p.fs.kind.name().to_string() },
                    label: p.label.clone(),
                    letter: p.letter.clone(),
                    locked: p.locked,
                    encrypted: p.fs.encrypted,
                    logical: p.entry.logical,
                    fs_ok: !p.fs.has_errors(),
                    min_length: p.fs.min_size,
                    bins: a.map(|a| a.bins.iter().map(|b| b * p.fs.cluster).collect()).unwrap_or_default(),
                    bin_bytes: a.map_or(0, |a| a.bin_clusters * p.fs.cluster),
                    planned: false,
                    windows: holds_windows(&p.volume),
                    hibernated: p.fs.kind == FsKind::Ntfs && hibernated(&p.volume),
                }
            })
            .collect(),
    }
}

// ---------------------------------------------------------------- running plans

#[derive(Serialize, Clone, Default)]
pub struct Status {
    pub plan: String,
    pub disk: u32,
    pub running: bool,
    pub step: usize,
    pub steps: usize,
    pub summary: String,
    pub stage: String,
    pub progress: Option<relocate::Progress>,
    pub log: Vec<String>,
    pub error: Option<String>,
    pub finished: bool,
    pub paused: bool,
}

static STATUS: Mutex<Option<Status>> = Mutex::new(None);
static STOP: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);

fn status(f: impl FnOnce(&mut Status)) {
    let mut s = STATUS.lock().unwrap_or_else(|p| p.into_inner());
    f(s.get_or_insert_with(Status::default));
}

fn log(text: impl Into<String>) {
    let text = text.into();
    status(|s| s.log.push(text));
}

/// Releases the one-runner lock when dropped.
struct Runner;
impl Runner {
    fn take() -> Result<Runner, String> {
        if crate::clone::running() {
            return Err("A clone is running. Wait for it to finish.".into());
        }
        if RUNNING.swap(true, Ordering::SeqCst) {
            return Err("Another plan or recovery is still running.".into());
        }
        Ok(Runner)
    }
}
impl Drop for Runner {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// The partition table as the disk driver reports it now.
fn snapshot(layout: &[u8]) -> Vec<PartSnapshot> {
    let count = (native::le32(layout, 4) as usize).min((layout.len().saturating_sub(native::HEAD)) / native::ENTRY);
    (0..count)
        .map(|i| &layout[native::HEAD + native::ENTRY * i..native::HEAD + native::ENTRY * (i + 1)])
        .filter(|e| native::le64(e, 16) > 0)
        .filter(|e| native::gpt(layout) || ![0x05, 0x0F, 0x85].contains(&e[32]))
        .map(|e| PartSnapshot {
            number: native::le32(e, 24),
            offset: native::le64(e, 8),
            length: native::le64(e, 16),
            type_id: if native::gpt(layout) { table::guid(&e[32..48]) } else { format!("{:02x}", e[32]) },
            unique: if native::gpt(layout) { table::guid(&e[48..64]) } else { String::new() },
        })
        .collect()
}

/// The disk opened to have its table written, and the table as it is on that handle.
fn fresh_for_write(number: u32) -> Result<(File, Vec<u8>), String> {
    let disk = native::open_disk(number)?;
    let layout = native::read_layout(&disk)?;
    Ok((disk, layout))
}

/// For looking only: writing through this handle fails.
fn fresh(number: u32) -> Result<(File, Vec<u8>), String> {
    let disk = native::open_layout(number)?;
    let layout = native::read_layout(&disk)?;
    Ok((disk, layout))
}

/// What file system is at `offset` on the disk now.
fn probe(number: u32, offset: u64) -> FsKind {
    open_read(number).ok().and_then(|d| d.read_span(offset, 512).ok()).map_or(FsKind::Unknown, |b| fs::detect(&b))
}

fn execute(base: VDisk, ops: Vec<Op>, plan: Plan, id: String, runner: Runner) {
    std::thread::spawn(move || {
        let _runner = runner;
        let n = base.number;
        for (i, op) in ops.iter().enumerate() {
            let before = if i == 0 { &base } else { &plan.layouts[i - 1] };
            let after = &plan.layouts[i];
            status(|s| {
                s.step = i + 1;
                s.summary = plan.steps[i].summary.clone();
                s.stage = "starting".into();
                s.progress = None;
            });
            log(format!("Step {} of {}: {} — {}", i + 1, ops.len(), plan.steps[i].summary, plan.steps[i].target));
            let result = step(n, before, after, op, &id, i, ops.len(), &plan.steps[i].summary, &plan.steps[i].target)
                .and_then(|_| matches_plan(n, after).map_err(|e| format!("After this step the disk does not look as planned: {e}")));
            native::step(None);
            if let Err(e) = result {
                log(format!("Stopped: {e}"));
                crate::environment::log("operation-end", serde_json::json!({ "operation": id, "type": "partition-plan", "status": "failed", "step": i + 1, "error": e }));
                status(|s| {
                    s.error = Some(e);
                    s.running = false;
                    s.paused = STOP.load(Ordering::Relaxed);
                });
                crate::disks::forget(n);
                return;
            }
            log(format!("Step {} verified.", i + 1));
        }
        opjournal::prune(50);
        crate::environment::log("operation-end", serde_json::json!({ "operation": id, "type": "partition-plan", "status": "finished", "steps": ops.len() }));
        status(|s| {
            s.running = false;
            s.finished = true;
            s.stage = "done".into();
        });
    });
}

/// The disk's table holds exactly the planned partitions, at their planned places.
/// Logical MBR partitions, which plans never touch, are left out of the comparison.
fn matches_plan(n: u32, after: &VDisk) -> Result<(), String> {
    let (_, layout) = fresh(n)?;
    let logical: Vec<(u64, u64)> = after.parts.iter().filter(|p| p.logical).map(|p| (p.offset, p.length)).collect();
    let mut want: Vec<(u64, u64)> = after.parts.iter().filter(|p| !p.logical).map(|p| (p.offset, p.length)).collect();
    let mut got: Vec<(u64, u64)> = snapshot(&layout).iter().map(|p| (p.offset, p.length)).filter(|g| !logical.contains(g)).collect();
    want.sort();
    got.sort();
    if want != got {
        let mb = |v: &[(u64, u64)]| v.iter().map(|w| format!("{}+{}", w.0 >> 20, w.1 >> 20)).collect::<Vec<_>>().join(", ");
        return Err(format!("expected partitions at {} MB, found {} MB", mb(&want), mb(&got)));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn step(n: u32, before: &VDisk, after: &VDisk, op: &Op, plan: &str, index: usize, steps: usize, summary: &str, target_text: &str) -> Result<(), String> {
    let (_, layout) = fresh(n)?;
    let windows_id = native::layout_id(&layout);
    if !windows_id.eq_ignore_ascii_case(&before.windows_id) {
        return Err("The disk changed. Refresh and try again.".into());
    }
    let table_now = snapshot(&layout);
    let key = op.key();
    let p_before = before.parts.iter().find(|p| p.key == key);
    let p_after = after.parts.iter().find(|p| p.key == key);
    let snap = |p: &VPart| {
        let found = table_now.iter().find(|q| q.offset == p.offset);
        PartSnapshot {
            number: found.map_or(p.number, |q| q.number),
            offset: p.offset,
            length: p.length,
            type_id: found.map(|q| q.type_id.clone()).unwrap_or_default(),
            unique: found.map(|q| q.unique.clone()).unwrap_or_default(),
        }
    };
    let mut rec = Record {
        id: opjournal::new_id(),
        plan: plan.to_string(),
        step: index + 1,
        steps,
        op: Some(op.clone()),
        summary: summary.to_string(),
        target: target_text.to_string(),
        disk: DiskIdentity { number: n, id: before.id.clone(), windows_id: windows_id.clone(), size: before.size, sector: before.sector, model: before.model.clone() },
        before: p_before.map(snap),
        after: p_after.map(snap),
        table_before: table_now.clone(),
        fs: p_before.map(|p| p.fs.clone()).unwrap_or_default(),
        stage: "planned".into(),
        state: "running".into(),
        started: crate::journal::now(),
        ..Record::default()
    };
    rec.note("Recorded before any change.");
    opjournal::save(&mut rec)?;
    let target = match (&rec.before, op) {
        (_, Op::Create { .. }) => None,
        (Some(b), _) => {
            if !table_now.iter().any(|q| q.offset == b.offset && q.length == b.length) {
                return fail(&mut rec, "The partition changed. Refresh and try again.".into());
            }
            Some(Target { disk: n, number: b.number, offset: b.offset, windows_id: windows_id.clone() })
        }
        (None, _) => return fail(&mut rec, "The partition is not on the disk.".into()),
    };
    let result = run_op(&mut rec, op, target.as_ref(), p_before);
    match result.and_then(|_| verify(&rec)) {
        Ok(()) => {
            rec.verification = "passed".into();
            rec.stage = "verified".into();
            rec.state = "finished".into();
            rec.note("Verified.");
            opjournal::save(&mut rec)
        }
        Err(e) => fail(&mut rec, e),
    }
}

/// Records a failure. If the disk shows nothing changed, or the change is complete,
/// the record is closed; otherwise it stays open for the recovery panel.
fn fail(rec: &mut Record, e: String) -> Result<(), String> {
    rec.message = e.clone();
    rec.note(format!("Failed: {e}"));
    rec.state = if STOP.load(Ordering::Relaxed) && rec.stage == "copying" { "paused".into() } else { "failed".into() };
    let x = assess_now(rec);
    if rec.state == "failed" && matches!(x.decision, "nothing-changed" | "done") {
        rec.state = "resolved".into();
        rec.note(format!("Closed: {}", x.explanation));
    }
    let _ = opjournal::save(rec);
    Err(e)
}

fn stage(rec: &mut Record, name: &str) -> Result<(), String> {
    rec.stage = name.to_string();
    rec.note(format!("Stage: {name}"));
    status(|s| s.stage = name.to_string());
    opjournal::save(rec)
}

fn run_op(rec: &mut Record, op: &Op, target: Option<&Target>, p_before: Option<&VPart>) -> Result<(), String> {
    let n = rec.disk.number;
    match op {
        Op::Create { offset, length, fs, label, .. } => {
            native::create_at(n, &rec.disk.windows_id, *offset, *length, fs, label)?;
            stage(rec, "table-written")
        }
        Op::Delete { .. } => {
            native::delete(target.ok_or("No target.")?)?;
            stage(rec, "table-written")
        }
        Op::Format { fs, label, .. } => {
            native::format(target.ok_or("No target.")?, fs, label)?;
            stage(rec, "table-written")
        }
        Op::Resize { length, .. } => {
            let t = target.ok_or("No target.")?;
            native::resize_staged(t, *length, &mut |s| stage(rec, s))
        }
        Op::Move { .. } => move_partition(rec),
        Op::Label { label, .. } => {
            let (volume, _) = native::volume_on(target.ok_or("No target.")?).ok_or("This partition has no volume to label.")?;
            crate::disks::set_label(&volume, label)?;
            stage(rec, "done")
        }
        Op::Letter { letter, .. } => {
            native::set_letter(target.ok_or("No target.")?, &letter.to_ascii_uppercase())?;
            stage(rec, "done")
        }
        Op::Unletter { .. } => {
            let letter = p_before.map(|p| p.letter.clone()).unwrap_or_default();
            native::remove_letter(target.ok_or("No target.")?, &letter)?;
            stage(rec, "done")
        }
    }
}

/// Moves a partition, continuing from whatever stage `rec` records.
fn move_partition(rec: &mut Record) -> Result<(), String> {
    let n = rec.disk.number;
    let b = rec.before.clone().ok_or("The record is incomplete.")?;
    let x = rec.after.clone().ok_or("The record is incomplete.")?;
    let fs_kind = FsKind::from_name(&rec.fs);
    if rec.stage == "planned" {
        let disk = native::open_disk(n)?;
        let layout = native::read_layout(&disk)?;
        let target = Target { disk: n, number: b.number, offset: b.offset, windows_id: rec.disk.windows_id.clone() };
        let index = native::find(&layout, &target)?;
        if !native::gpt(&layout) && index >= 4 {
            return Err("Logical partitions cannot be moved here.".into());
        }
        // Nothing may have files open on it: the lock fails if anything does, and then
        // nothing has changed.
        let lock = match native::volume_on(&target) {
            Some((volume, letters)) => {
                native::step(Some("Locking the volume"));
                let handle = crate::disks::lock_volume(&volume, false)
                    .map_err(|_| format!("Files on {} are open. Close every program using it and try again.", letters.first().map_or("the volume".to_string(), |l| l.clone())))?;
                sys::ioctl(&handle, FSCTL_DISMOUNT_VOLUME, &[], 0).map_err(|e| format!("Could not unmount the volume: {e}."))?;
                rec.letters = letters;
                Some(handle)
            }
            None => None,
        };
        rec.raw_entry = hex(&native::entry_bytes(&layout, index));
        rec.moved = Some(MoveState::new(b.offset, x.offset, b.length));
        rec.note("Volume locked and unmounted; its table entry is kept in this record.");
        opjournal::save(rec)?;
        // Out of the table, Windows mounts nothing there while the data moves, even
        // after a restart.
        native::step(Some("Taking the partition out of the table"));
        native::write_layout(&disk, n, &native::without(&layout, index)?)?;
        stage(rec, "entry-removed")?;
        drop(lock);
    }
    let dev = open_write(n)?;
    if rec.stage == "entry-removed" || rec.stage == "copying" {
        // The space must still be free of any partition.
        let (_, layout) = fresh(n)?;
        let (lo, hi) = (b.offset.min(x.offset), b.offset.max(x.offset) + b.length);
        if snapshot(&layout).iter().any(|p| p.offset < hi && lo < p.offset + p.length) {
            return Err("Another partition now uses the space of the move. Nothing more will be done.".into());
        }
        stage(rec, "copying")?;
        native::step(Some("Moving the data"));
        let mut state = rec.moved.clone().ok_or("The record is incomplete.")?;
        STOP.store(false, Ordering::Relaxed);
        let (timer, copied_before) = (Instant::now(), state.copied);
        let outcome = {
            let mut record = |s: &MoveState| {
                rec.moved = Some(s.clone());
                opjournal::save(rec)
            };
            relocate::run(&dev, &mut state, &relocate::Settings::default(), &mut record, &mut |p| status(|s| s.progress = Some(p.clone())), &STOP)?
        };
        rec.moved = Some(state);
        if outcome == relocate::Outcome::Paused {
            rec.state = "paused".into();
            rec.note("Paused by the user.");
            opjournal::save(rec)?;
            return Err("Paused. The volume stays out of use until the move is resumed from the recovery panel.".into());
        }
        let copied = rec.moved.as_ref().map_or(0, |m| m.copied) - copied_before;
        let seconds = timer.elapsed().as_secs_f64();
        let line = format!(
            "Copied, read back and verified {} MB in {:.1} s ({:.0} MB/s including the verification pass).",
            copied >> 20,
            seconds,
            (copied >> 20) as f64 / seconds.max(1e-3)
        );
        log(line.clone());
        rec.note(line);
        stage(rec, "copied")?;
    }
    if rec.stage == "copied" {
        native::step(Some("Updating the boot sector"));
        fs::patch_start(&dev, x.offset, b.offset, b.length, fs_kind)?;
        stage(rec, "boot-updated")?;
    }
    if rec.stage == "boot-updated" {
        native::step(Some("Putting the partition back in the table"));
        let (disk, layout) = fresh_for_write(n)?;
        if !snapshot(&layout).iter().any(|p| p.offset == x.offset && p.length == x.length) {
            let entry = unhex(&rec.raw_entry);
            if entry.len() != native::ENTRY {
                return Err("The record does not hold the partition's table entry.".into());
            }
            let changed = native::with_entry(&layout, &entry, x.offset, rec.disk.sector).ok_or("The partition table has no room for the entry.")?;
            native::write_layout(&disk, n, &changed)?;
        }
        stage(rec, "table-written")?;
    }
    if rec.stage == "table-written" {
        let (disk, _) = fresh(n)?;
        let target = native::added_at(&disk, &Target { disk: n, number: 0, offset: x.offset, windows_id: rec.disk.windows_id.clone() })?;
        if !rec.letters.is_empty() {
            native::step(Some("Giving the drive letter back"));
            if let Err(e) = native::remount(&target, &rec.letters) {
                rec.note(format!("The letters could not be given back yet: {e}"));
            }
        }
    }
    Ok(())
}

/// Checks the result of an operation against the disk as it is now.
fn verify(rec: &Record) -> Result<(), String> {
    let n = rec.disk.number;
    let (_, layout) = fresh(n)?;
    let now = snapshot(&layout);
    let dev = open_read(n)?;
    let check_fs = |offset: u64, length: u64, want: &str| -> Result<(), String> {
        let info = fs::analyze(&Part { dev: &dev, offset, length }, true, false);
        if info.kind != FsKind::from_name(want) {
            return Err(format!("expected {want} at {} MB, found {}", offset >> 20, info.kind.name()));
        }
        if let Some(i) = info.issues.iter().find(|i| i.severity == Severity::Error) {
            return Err(i.message.clone());
        }
        Ok(())
    };
    let at = |offset: u64, length: u64| now.iter().any(|p| p.offset == offset && p.length == length);
    let x = rec.after.as_ref();
    match rec.op.as_ref() {
        Some(Op::Create { offset, length, fs, .. }) => {
            if !at(*offset, *length) {
                return Err("The new partition is not in the table.".into());
            }
            check_fs(*offset, *length, fs)
        }
        Some(Op::Delete { .. }) => match rec.before.as_ref() {
            Some(b) if now.iter().any(|p| p.offset == b.offset) => Err("The partition is still in the table.".into()),
            _ => Ok(()),
        },
        Some(Op::Format { fs, .. }) => {
            let b = rec.before.as_ref().ok_or("The record is incomplete.")?;
            if !at(b.offset, b.length) {
                return Err("The partition is not in the table.".into());
            }
            check_fs(b.offset, b.length, fs)
        }
        Some(Op::Resize { length, .. }) => {
            let x = x.ok_or("The record is incomplete.")?;
            if !at(x.offset, *length) {
                return Err("The partition does not have its new size.".into());
            }
            check_fs(x.offset, *length, &rec.fs)?;
            let info = fs::analyze(&Part { dev: &dev, offset: x.offset, length: *length }, true, false);
            let b = rec.before.as_ref().map_or(0, |b| b.length);
            if *length > b && info.size + MIB < *length {
                return Err("NTFS did not grow into the new space.".into());
            }
            Ok(())
        }
        Some(Op::Move { .. }) => {
            let x = x.ok_or("The record is incomplete.")?;
            if !at(x.offset, x.length) {
                return Err("The partition is not at its new place in the table.".into());
            }
            check_fs(x.offset, x.length, &rec.fs)?;
            let info = fs::analyze(&Part { dev: &dev, offset: x.offset, length: x.length }, true, false);
            if info.start_field != 0 && info.start_field != x.offset / dev.sector {
                return Err("The boot sector still records the old place.".into());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------- recovery

/// The disk an operation was on, found by its partition table ID: disk numbers can
/// change when drives are reconnected.
fn locate(rec: &Record) -> Option<(u32, DiskIdentity, Vec<PartSnapshot>)> {
    let mut numbers = vec![rec.disk.number];
    numbers.extend(sys::disk_numbers(64).into_iter().filter(|&d| d != rec.disk.number));
    for n in numbers {
        let Ok((disk, layout)) = fresh(n) else { continue };
        if !native::layout_id(&layout).eq_ignore_ascii_case(&rec.disk.windows_id) {
            continue;
        }
        let size = geometry(&disk).map(|g| g.1).unwrap_or(0);
        let identity = DiskIdentity { number: n, windows_id: native::layout_id(&layout), size, ..rec.disk.clone() };
        return Some((n, identity, snapshot(&layout)));
    }
    None
}

fn assess_now(rec: &Record) -> Assessment {
    match locate(rec) {
        Some((n, identity, table)) => opjournal::assess(rec, Some((&identity, &table)), &|offset, _| probe(n, offset)),
        None => opjournal::assess(rec, None, &|_, _| FsKind::Unknown),
    }
}

#[derive(Serialize)]
pub struct Open {
    pub record: Record,
    pub assessment: Assessment,
    /// True while this app is running it now.
    pub active: bool,
}

pub fn open_operations() -> Vec<Open> {
    let running = RUNNING.load(Ordering::SeqCst);
    let current = STATUS.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|s| s.plan.clone()).unwrap_or_default();
    opjournal::load_all()
        .into_iter()
        .filter(|r| r.open())
        .map(|r| {
            let active = running && r.plan == current && r.state == "running";
            let assessment = if active {
                Assessment { decision: "running", explanation: "Running now.".into(), actions: Vec::new(), safe: false }
            } else {
                assess_now(&r)
            };
            Open { record: r, assessment, active }
        })
        .collect()
}

fn recover(mut rec: Record, action: &str) -> Result<String, String> {
    let x = assess_now(&rec);
    if action != "dismiss" && !x.actions.contains(&action) {
        return Err(format!("That is not safe now: {}", x.explanation));
    }
    let (n, _, _) = locate(&rec).ok_or("The disk is not connected.")?;
    rec.disk.number = n;
    // Resuming or restoring writes the disk; only looking and closing the record do not.
    if !matches!(action, "verify" | "dismiss") {
        crate::disks::write_allowed(n)?;
    }
    match action {
        "verify" => {
            verify(&rec)?;
            rec.verification = "passed".into();
            rec.state = "finished".into();
            rec.note("Verified from the recovery panel.");
            opjournal::save(&mut rec)?;
            Ok("Verified: the operation is complete.".into())
        }
        "restore-entry" => {
            let b = rec.before.clone().ok_or("The record is incomplete.")?;
            let disk = native::open_disk(n)?;
            let layout = native::read_layout(&disk)?;
            if !native::layout_id(&layout).eq_ignore_ascii_case(&rec.disk.windows_id) {
                return Err("The disk changed. Refresh and try again.".into());
            }
            let sector = native::sector_size(&disk)?;
            let fs = match probe(n, b.offset) {
                FsKind::Fat32 => "FAT32",
                _ => "NTFS",
            };
            let changed = native::with_new(&layout, b.offset, b.length, fs, sector, crate::clone::random_guid())
                .ok_or("The partition table has no room for the entry.")?;
            native::write_layout(&disk, n, &changed)?;
            rec.state = "resolved".into();
            rec.note("Entry restored at its old place.");
            opjournal::save(&mut rec)?;
            Ok("The partition is back in the table at its old place.".into())
        }
        "resume" => {
            rec.state = "running".into();
            rec.note("Resumed from the recovery panel.");
            opjournal::save(&mut rec)?;
            let runner = Runner::take()?;
            STOP.store(false, Ordering::Relaxed);
            *STATUS.lock().unwrap_or_else(|p| p.into_inner()) = Some(Status {
                plan: rec.plan.clone(),
                disk: n,
                running: true,
                step: 1,
                steps: 1,
                summary: format!("Resume: {}", rec.summary),
                ..Status::default()
            });
            std::thread::spawn(move || {
                let _runner = runner;
                let result = resume(&mut rec).and_then(|_| verify(&rec));
                native::step(None);
                match result {
                    Ok(()) => {
                        rec.verification = "passed".into();
                        rec.stage = "verified".into();
                        rec.state = "finished".into();
                        rec.note("Resumed and verified.");
                        let _ = opjournal::save(&mut rec);
                        log("Resumed and verified.");
                        status(|s| {
                            s.running = false;
                            s.finished = true;
                        });
                    }
                    Err(e) => {
                        let _ = fail(&mut rec, e.clone());
                        log(format!("Stopped: {e}"));
                        status(|s| {
                            s.running = false;
                            s.error = Some(e);
                        });
                    }
                }
                crate::disks::forget(n);
            });
            Ok("Resuming.".into())
        }
        _ => {
            rec.state = "resolved".into();
            rec.note(format!("Dismissed by the user ({}).", x.decision));
            opjournal::save(&mut rec)?;
            Ok("Closed.".into())
        }
    }
}

fn resume(rec: &mut Record) -> Result<(), String> {
    let n = rec.disk.number;
    match rec.op.clone() {
        Some(Op::Move { .. }) => move_partition(rec),
        Some(Op::Resize { length, .. }) => {
            let b = rec.before.clone().ok_or("The record is incomplete.")?;
            let (disk, layout) = fresh_for_write(n)?;
            let target = Target { disk: n, number: b.number, offset: b.offset, windows_id: rec.disk.windows_id.clone() };
            let found = snapshot(&layout).into_iter().find(|p| p.offset == b.offset).ok_or("The partition is not in the table.")?;
            let target = Target { number: found.number, ..target };
            let sector = native::sector_size(&disk)?;
            if native::is_exfat(&disk, target.offset, sector) {
                // The exFAT resize skips whatever half is done already.
                drop(disk);
                return native::resize_staged(&target, length, &mut |s| stage(rec, s));
            }
            if rec.stage == "fs-shrunk" {
                let index = native::find(&layout, &target)?;
                let letters = native::volume_on(&target).map(|v| v.1).unwrap_or_default();
                native::write_layout(&disk, n, &native::with_length(&layout, index, length))?;
                stage(rec, "table-written")?;
                native::remount(&target, &letters)?;
                Ok(())
            } else {
                let sector = native::sector_size(&disk)?;
                let (volume, _) = native::wait_for_volume(&target, true)?;
                crate::disks::same_media(&disk).map_err(|e| format!("Could not grow the file system: {e}."))?;
                crate::volresize::extend(&volume, length / sector)?;
                stage(rec, "fs-extended")
            }
        }
        _ => Err("This operation cannot be resumed.".into()),
    }
}

// ---------------------------------------------------------------- commands

#[tauri::command(async)]
pub fn storage_analyze(disk: u32) -> Result<Analysis, String> {
    analyze_disk(disk)
}

#[tauri::command]
pub fn storage_capabilities() -> Vec<capability::Row> {
    capability::registry()
}

/// The plan applied to a layout the screen already has: instant, for the preview.
/// Nothing runs without `plan_validate`'s and `plan_execute`'s fresh analysis.
#[tauri::command]
pub fn plan_simulate(base: VDisk, ops: Vec<Op>) -> Plan {
    planner::simulate(&base, &ops)
}

#[tauri::command(async)]
pub fn plan_validate(disk: u32, ops: Vec<Op>) -> Result<Plan, String> {
    let t = Instant::now();
    let base = analyze_disk(disk)?.vdisk;
    let mut plan = planner::simulate(&base, &ops);
    plan.issues.push(Issue::info("timing", format!("Checked against a fresh analysis in {:.0} ms.", ms(t))));
    Ok(plan)
}

#[tauri::command(async)]
pub fn plan_execute(disk: u32, id: String, ops: Vec<Op>, confirm: String) -> Result<String, String> {
    // In WinPE the operation journal must be on a real disk before anything is written.
    crate::environment::data_dir()?;
    let runner = Runner::take()?;
    // Everything is checked again against the disk as it is now.
    let base = analyze_disk(disk)?.vdisk;
    if let Some(open) = opjournal::load_all().into_iter().find(|r| r.open() && r.disk.windows_id.eq_ignore_ascii_case(&base.windows_id)) {
        return Err(format!("An interrupted operation on this disk needs a decision first: {} ({}).", open.summary, open.target));
    }
    if base.id != id {
        return Err("The disk changed since the plan was made. Refresh and check the plan again.".into());
    }
    let plan = planner::simulate(&base, &ops);
    if !plan.valid {
        let first = plan.issues.iter().chain(plan.steps.iter().flat_map(|s| &s.issues)).find(|i| i.severity == Severity::Error);
        return Err(first.map_or("The plan is not valid.".to_string(), |i| i.message.clone()));
    }
    let typed = confirm.trim();
    let ok = if plan.protected { typed.eq_ignore_ascii_case("protected") } else { typed.eq_ignore_ascii_case("yes") || typed.eq_ignore_ascii_case("protected") };
    if !ok {
        return Err("The plan was not confirmed.".into());
    }
    if let Some(op) = journal_in_the_way(&base, &ops, &crate::environment::data_dir()?) {
        return Err(format!("Logs and operation journals are kept on the partition the plan would {}. They must stay readable while it runs: choose a log folder on another partition first.", op.name()));
    }
    let plan_id = opjournal::new_id();
    STOP.store(false, Ordering::Relaxed);
    *STATUS.lock().unwrap_or_else(|p| p.into_inner()) =
        Some(Status { plan: plan_id.clone(), disk, running: true, steps: ops.len(), ..Status::default() });
    crate::environment::log("operation-start", serde_json::json!({ "operation": plan_id, "type": "partition-plan", "disk": disk, "disk_id": base.windows_id, "steps": ops.len() }));
    execute(base, ops, plan, plan_id.clone(), runner);
    Ok(plan_id)
}

#[tauri::command]
pub fn plan_status() -> Option<Status> {
    let mut s = STATUS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if let (Some(s), Some((step, seconds))) = (s.as_mut(), native::current_step()) {
        s.stage = format!("{step} ({seconds} s)");
    }
    s
}

/// Asks a running move to stop at its next checked point. Other steps finish first.
#[tauri::command]
pub fn plan_pause() {
    STOP.store(true, Ordering::Relaxed);
}

#[tauri::command(async)]
pub fn operations_open() -> Vec<Open> {
    open_operations()
}

#[tauri::command(async)]
pub fn operation_recover(id: String, action: String) -> Result<String, String> {
    if RUNNING.load(Ordering::SeqCst) && action != "dismiss" {
        return Err("Wait for the running plan to finish.".into());
    }
    let rec = opjournal::load(&id).ok_or("That record is gone.")?;
    if !rec.open() {
        return Err("That operation is already closed.".into());
    }
    recover(rec, &action)
}

#[tauri::command(async)]
pub fn operations_history() -> Vec<Record> {
    let mut all = opjournal::load_all();
    all.sort_by_key(|r| std::cmp::Reverse(r.updated));
    all.truncate(30);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for_plan() -> Status {
        let started = Instant::now();
        loop {
            let s = plan_status().unwrap();
            if !s.running {
                return s;
            }
            assert!(started.elapsed().as_secs() < 900, "the plan did not finish: {:?}", s.log);
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    fn run(n: u32, ops: Vec<Op>) -> Status {
        let base = analyze_disk(n).unwrap().vdisk;
        let plan = planner::simulate(&base, &ops);
        assert!(plan.valid, "{:#?}", plan.steps.iter().flat_map(|s| &s.issues).chain(&plan.issues).collect::<Vec<_>>());
        let confirm = if plan.protected { "protected" } else { "yes" };
        let t = Instant::now();
        plan_execute(n, base.id, ops, confirm.into()).unwrap();
        let s = wait_for_plan();
        for line in &s.log {
            println!("    {line}");
        }
        println!("    ({:.1} s)", t.elapsed().as_secs_f64());
        s
    }

    fn part(n: u32, offset: u64) -> PartAnalysis {
        analyze_disk(n).unwrap().partitions.into_iter().find(|p| p.entry.offset == offset).unwrap_or_else(|| panic!("no partition at {} MB", offset >> 20))
    }

    /// Waits for Windows to mount the partition at `offset` with a letter.
    fn letter(n: u32, offset: u64) -> String {
        for _ in 0..240 {
            let p = part(n, offset);
            if !p.letter.is_empty() && !p.windows_fs.is_empty() {
                return format!("{}:\\", p.letter);
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        panic!("the partition at {} MB was not mounted with a letter", offset >> 20);
    }

    fn content(i: usize) -> Vec<u8> {
        (0..(i % 5 + 1) * 900_000).map(|b| (b * 31 + i * 7 + b / 977) as u8).collect()
    }

    fn fill(root: &str, files: usize) -> Vec<usize> {
        std::fs::create_dir_all(format!("{root}data")).unwrap();
        let mut kept = Vec::new();
        for i in 0..files {
            std::fs::write(format!("{root}data\\file{i}.bin"), content(i)).unwrap();
            kept.push(i);
        }
        // Free every third file, so files are left all over the volume.
        kept.retain(|i| i % 3 != 1 || std::fs::remove_file(format!("{root}data\\file{i}.bin")).is_err());
        kept
    }

    fn same(root: &str, files: &[usize]) {
        for &i in files {
            let got = std::fs::read(format!("{root}data\\file{i}.bin")).unwrap_or_else(|e| panic!("{root}data\\file{i}.bin: {e}"));
            assert!(got == content(i), "{root}data\\file{i}.bin changed");
        }
    }

    fn chkdsk(root: &str) {
        let out = std::process::Command::new("chkdsk").arg(&root[..2]).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "chkdsk {root}: {text}");
        println!("    chkdsk {} clean", &root[..2]);
    }

    /// The usual Windows layout on a virtual disk: C:, a recovery partition right after
    /// it, then free space. C: is extended over the recovery partition's old place, with
    /// the journal kept on C: itself, as on a computer with one disk. Every file must
    /// read back the same. Run elevated:
    /// `DEWAKO_EXTEND_DISK=n cargo test --release --lib real_extend_over_recovery -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_extend_over_recovery() {
        let n: u32 = std::env::var("DEWAKO_EXTEND_DISK").expect("DEWAKO_EXTEND_DISK").parse().unwrap();
        let a = analyze_disk(n).unwrap();
        assert!(a.model.contains("Virtual Disk"), "refusing to run on {}: only a virtual disk may be used", a.model);
        let find = |d: &VDisk, kind: &str| d.parts.iter().filter(|p| p.kind == kind).max_by_key(|p| p.length).expect(kind).clone();
        let (c, r) = (find(&a.vdisk, "Basic data"), find(&a.vdisk, "Recovery"));
        assert!(c.windows, "the stand-in Windows is recognised");
        let hash = |offset: u64| -> Vec<(String, blake3::Hash)> {
            let target = Target { disk: n, number: part(n, offset).number, offset, windows_id: a.vdisk.windows_id.clone() };
            let (volume, _) = native::volume_on(&target).expect("mounted");
            let mut files: Vec<_> = std::fs::read_dir(format!("{volume}data")).unwrap().map(|f| f.unwrap().path()).collect();
            files.sort();
            files.iter().map(|f| (f.file_name().unwrap().to_string_lossy().into(), blake3::hash(&std::fs::read(f).unwrap()))).collect()
        };
        let (files_c, files_r) = (hash(c.offset), hash(r.offset));
        assert!(files_c.len() > 10 && files_r.len() > 10);

        // With the logs on the partition that moves, the plan is refused before anything.
        let ops = planner::extend_into_free(&a.vdisk, &c.key).unwrap();
        println!("{ops:?}");
        if !r.letter.is_empty() {
            unsafe { std::env::set_var("DEWAKO_DATA_DIR", format!("{}:\\DewakoSuite", r.letter)) };
            let e = plan_execute(n, a.vdisk.id.clone(), ops.clone(), "protected".into()).unwrap_err();
            assert!(e.contains("log folder"), "{e}");
        }
        assert!(plan_execute(n, a.vdisk.id.clone(), ops.clone(), "yes".into()).unwrap_err().contains("not confirmed"));
        unsafe { std::env::set_var("DEWAKO_DATA_DIR", format!("{}:\\DewakoSuite", c.letter)) };
        plan_execute(n, a.vdisk.id.clone(), ops, "protected".into()).unwrap();
        let s = wait_for_plan();
        println!("{}", s.log.join("\n"));
        assert!(s.finished, "{:?}", s.error);
        assert!(std::path::Path::new(&format!("{}:\\DewakoSuite\\operations", c.letter)).is_dir(), "the journal was on the disk itself");

        let after = analyze_disk(n).unwrap();
        let (c2, r2) = (find(&after.vdisk, "Basic data"), find(&after.vdisk, "Recovery"));
        println!("C: {} -> {} MB; recovery at {} -> {} MB", c.length >> 20, c2.length >> 20, r.offset >> 20, r2.offset >> 20);
        assert!(c2.length > c.length && c2.letter == c.letter && r2.offset > r.offset && c2.offset + c2.length == r2.offset);
        let entry = |x: &Analysis, o: u64| x.partitions.iter().find(|p| p.entry.offset == o).unwrap().entry.clone();
        let (e1, e2) = (entry(&a, r.offset), entry(&after, r2.offset));
        assert_eq!((e1.type_id, e1.unique, e1.attributes, e1.name, e1.length), (e2.type_id, e2.unique, e2.attributes, e2.name, e2.length));
        assert_eq!(hash(c2.offset), files_c);
        assert_eq!(hash(r2.offset), files_r);
        chkdsk(&format!("{}:\\", c2.letter));
    }

    /// The whole engine on a disposable virtual disk of 4 GB, initialised as GPT and
    /// empty: a plan of creates, then a plan of moves both ways (overlapping and not),
    /// a shrink, a grow, a label; a move refused while a file is open; a move paused
    /// and resumed from the journal. chkdsk must stay clean and every file read back
    /// the same. Refuses any disk that is not a virtual disk. Run elevated:
    /// `DEWAKO_PLAN_DISK=n cargo test --release --lib real_plan_engine -- --ignored --nocapture --test-threads 1`
    #[test]
    #[ignore]
    fn real_plan_engine() {
        let n: u32 = std::env::var("DEWAKO_PLAN_DISK").expect("DEWAKO_PLAN_DISK").parse().unwrap();
        let a = analyze_disk(n).unwrap();
        assert!(a.model.contains("Virtual Disk"), "refusing to run on {}: only a virtual disk may be used", a.model);
        assert!(a.vdisk.style == "GPT" && !a.vdisk.system);
        // The boot sectors count the partition start in the disk's own sectors (512 or 4096).
        let sector = a.vdisk.sector;
        unsafe { std::env::set_var("DEWAKO_OPERATIONS_DIR", std::env::temp_dir().join("dewako-plan-test")) };
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("dewako-plan-test"));
        if !a.vdisk.parts.is_empty() {
            println!("Clearing the test disk");
            let ops = a.vdisk.parts.iter().map(|p| Op::Delete { key: p.key.clone() }).collect();
            assert!(run(n, ops).finished);
        }
        let create = |key: &str, at: u64, mb: u64, fs: &str| Op::Create { key: key.into(), offset: at * MIB, length: mb * MIB, fs: fs.into(), label: key.to_uppercase() };

        println!("Plan 1: three new partitions");
        let s = run(n, vec![create("a", 1, 300, "NTFS"), create("b", 400, 200, "exFAT"), create("c", 700, 280, "FAT32"), create("d", 1000, 1200, "exFAT")]);
        assert!(s.finished, "{:?}", s.error);
        let (ra, rb, rc, rd) = (letter(n, MIB), letter(n, 400 * MIB), letter(n, 700 * MIB), letter(n, 1000 * MIB));
        let fa = fill(&ra, 60);
        let fb = fill(&rb, 40);
        let fc = fill(&rc, 40);
        let fd = fill(&rd, 300);
        chkdsk(&ra);

        println!("A move is refused while a file on the volume is open, and nothing changes");
        {
            let _open = std::fs::File::open(format!("{rb}data\\file0.bin")).unwrap();
            let base = analyze_disk(n).unwrap().vdisk;
            let key = format!("p{}", 400 * MIB);
            plan_execute(n, base.id, vec![Op::Move { key, offset: 420 * MIB }], "yes".into()).unwrap();
            let s = wait_for_plan();
            assert!(s.error.as_deref().unwrap_or("").contains("open"), "{:?}", s.error);
            assert!(open_operations().is_empty(), "a refused move leaves nothing to recover");
            assert_eq!(part(n, 400 * MIB).entry.length, 200 * MIB);
        }
        same(&rb, &fb);

        println!("Plan 2: moves both ways, shrink, move, grow, label");
        let (pa, pb, pc) = (format!("p{}", MIB), format!("p{}", 400 * MIB), format!("p{}", 700 * MIB));
        // Make room above d by moving it up 600 MB... d stays; b goes above c.
        let s = run(n, vec![
            Op::Move { key: pc.clone(), offset: 650 * MIB },       // down, overlapping its old place
            Op::Move { key: pb.clone(), offset: 420 * MIB },       // up, overlapping
            Op::Resize { key: pa.clone(), length: 200 * MIB },     // NTFS shrink, files moved by NTFS
            Op::Move { key: pa.clone(), offset: 150 * MIB },       // up, overlapping, NTFS
            Op::Resize { key: pa.clone(), length: 270 * MIB },     // NTFS grow into the space below b
            Op::Label { key: pa.clone(), label: "Moved".into() },
        ]);
        assert!(s.finished, "{:?}", s.error);
        let ra = letter(n, 150 * MIB);
        let rb = letter(n, 420 * MIB);
        let rc = letter(n, 650 * MIB);
        same(&ra, &fa);
        same(&rb, &fb);
        same(&rc, &fc);
        chkdsk(&ra);
        let p = part(n, 150 * MIB);
        assert_eq!(p.entry.length, 270 * MIB);
        assert!(!p.fs.has_errors(), "{:?}", p.fs.issues);
        assert_eq!(p.fs.start_field, 150 * MIB / sector);
        assert_eq!(part(n, 650 * MIB).fs.start_field, 650 * MIB / sector);
        assert_eq!(part(n, 420 * MIB).fs.start_field, 420 * MIB / sector);
        assert!(open_operations().is_empty());

        println!("Plan 3: a 1.2 GB move paused part way and resumed from the journal");
        let pd = format!("p{}", 1000 * MIB);
        let base = analyze_disk(n).unwrap().vdisk;
        plan_execute(n, base.id, vec![Op::Move { key: pd, offset: 1100 * MIB }], "yes".into()).unwrap();
        loop {
            let s = plan_status().unwrap();
            if s.progress.as_ref().is_some_and(|p| p.done > 100 * MIB) || !s.running {
                plan_pause();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let s = wait_for_plan();
        if s.finished {
            println!("    the move finished before the pause took effect");
        } else {
            assert!(s.error.as_deref().unwrap_or("").contains("Paused"), "{:?}", s.error);
            let open = open_operations();
            assert_eq!(open.len(), 1);
            println!("    paused at {} MB: {}", open[0].record.moved.as_ref().unwrap().done() >> 20, open[0].assessment.explanation);
            assert_eq!(open[0].assessment.decision, "resume");
            assert!(!open[0].assessment.safe);
            // The partition is out of the table while it moves: Windows mounts nothing.
            assert!(analyze_disk(n).unwrap().partitions.iter().all(|p| p.entry.offset != 1000 * MIB && p.entry.offset != 1100 * MIB));
            operation_recover(open[0].record.id.clone(), "resume".into()).unwrap();
            let s = wait_for_plan();
            assert!(s.finished, "{:?} {:?}", s.error, s.log);
        }
        let rd = letter(n, 1100 * MIB);
        same(&rd, &fd);
        assert!(open_operations().is_empty());
        let history = operations_history();
        assert!(history.iter().all(|r| r.state == "finished" || r.state == "resolved"), "{:?}", history.iter().map(|r| (&r.summary, &r.state)).collect::<Vec<_>>());
        println!("All checks passed.");
    }

    /// Run by `real_crash_during_move` in a separate process, which kills it mid-move.
    #[test]
    #[ignore]
    fn real_move_child() {
        let Ok(offset) = std::env::var("DEWAKO_CHILD_MOVE") else { return };
        let n: u32 = std::env::var("DEWAKO_PLAN_DISK").unwrap().parse().unwrap();
        let (from, to): (u64, u64) = {
            let mut it = offset.split(',').map(|x| x.parse::<u64>().unwrap());
            (it.next().unwrap(), it.next().unwrap())
        };
        let base = analyze_disk(n).unwrap().vdisk;
        plan_execute(n, base.id, vec![Op::Move { key: format!("p{from}"), offset: to }], "yes".into()).unwrap();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// The app is killed in the middle of moving a volume; a new process finds the
    /// interrupted move in the journal and finishes it. Runs after `real_plan_engine`,
    /// on the same virtual disk, moving its 1.2 GB exFAT volume back down by 100 MB.
    /// `DEWAKO_PLAN_DISK=n cargo test --release --lib real_crash_during_move -- --ignored --nocapture --test-threads 1`
    #[test]
    #[ignore]
    fn real_crash_during_move() {
        let n: u32 = std::env::var("DEWAKO_PLAN_DISK").expect("DEWAKO_PLAN_DISK").parse().unwrap();
        let a = analyze_disk(n).unwrap();
        assert!(a.model.contains("Virtual Disk"), "refusing to run on {}: only a virtual disk may be used", a.model);
        let dir = std::env::temp_dir().join("dewako-crash-test");
        let _ = std::fs::remove_dir_all(&dir);
        unsafe { std::env::set_var("DEWAKO_OPERATIONS_DIR", &dir) };
        let (from, to) = (1100 * MIB, 1000 * MIB);
        let root = letter(n, from);
        let files: Vec<usize> = (0..300).filter(|i| std::path::Path::new(&format!("{root}data\\file{i}.bin")).exists()).collect();
        assert!(files.len() > 100);
        same(&root, &files);
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "storage::engine::tests::real_move_child", "--nocapture"])
            .env("DEWAKO_CHILD_MOVE", format!("{from},{to}"))
            .env("DEWAKO_OPERATIONS_DIR", &dir)
            .spawn()
            .unwrap();
        let started = Instant::now();
        let killed_at = loop {
            let progress = opjournal::load_all().into_iter().find_map(|r| r.moved.filter(|_| r.stage == "copying")).map(|m| m.done());
            if progress.is_some_and(|d| d >= 300 * MIB) {
                child.kill().unwrap();
                child.wait().unwrap();
                break progress.unwrap();
            }
            assert!(started.elapsed().as_secs() < 120, "the child never got far enough");
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        println!("    killed the app with {} MB recorded as copied", killed_at >> 20);
        let open = open_operations();
        assert_eq!(open.len(), 1, "one interrupted operation");
        let x = &open[0].assessment;
        println!("    assessment: {} — {}", x.decision, x.explanation);
        assert_eq!(x.decision, "resume");
        operation_recover(open[0].record.id.clone(), "resume".into()).unwrap();
        let s = wait_for_plan();
        for line in &s.log {
            println!("    {line}");
        }
        assert!(s.finished, "{:?}", s.error);
        let r = opjournal::load(&open[0].record.id).unwrap();
        let m = r.moved.unwrap();
        println!("    {} sessions, {} MB copied for a {} MB volume", m.sessions, m.copied >> 20, m.length >> 20);
        let root = letter(n, to);
        same(&root, &files);
        let p = part(n, to);
        assert!(!p.fs.has_errors(), "{:?}", p.fs.issues);
        assert_eq!(p.fs.start_field, to / a.vdisk.sector);
        assert!(open_operations().is_empty());
        println!("All checks passed.");
    }

    /// Analyses every disk, read-only, and prints how long each part took.
    /// `cargo test --release --lib analyze_all_disks -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn analyze_all_disks() {
        for d in crate::disks::layout().as_array().unwrap() {
            let n = d["number"].as_u64().unwrap() as u32;
            match analyze_disk(n) {
                Ok(a) => {
                    let t = &a.timings;
                    println!(
                        "disk {n} {:<28} {} {:>3} parts  discovery {:>6.1} ms  table {:>5.1} ms  file systems {:>7.1} ms  allocation {:>7.1} ms  total {:>7.1} ms",
                        a.model, a.vdisk.style, a.partitions.len(), t.discovery_ms, t.table_ms, t.filesystems_ms, t.allocation_ms, t.total_ms
                    );
                    for i in &a.table.issues {
                        println!("    table {:?} {}: {}", i.severity, i.code, i.message);
                    }
                    for p in &a.partitions {
                        let used = p.fs.allocation.as_ref().map_or(0, |x| x.used * p.fs.cluster);
                        println!(
                            "    {:>6} MB at {:>7} MB  {:<9} {:<10} used {:>7} MB  min {:>7} MB  alloc {:>6.1} ms  {}",
                            p.entry.length >> 20, p.entry.offset >> 20, p.fs.kind.name(), p.entry.kind, used >> 20,
                            p.fs.min_size.unwrap_or(0) >> 20, p.fs.allocation_ms,
                            p.fs.issues.iter().map(|i| format!("{:?}:{}", i.severity, i.code)).collect::<Vec<_>>().join(" ")
                        );
                    }
                }
                Err(e) => println!("disk {n}: {e}"),
            }
        }
    }

    /// Read-only: writes the screen's data for one disk to a JSON file, so the planner
    /// screen can be checked in a browser. DEWAKO_FIXTURE_DISK and DEWAKO_FIXTURE_OUT.
    #[test]
    #[ignore]
    fn dump_ui_fixture() {
        let n: u32 = std::env::var("DEWAKO_FIXTURE_DISK").unwrap().parse().unwrap();
        let a = analyze_disk(n).unwrap();
        let fat = a.vdisk.parts.iter().find(|p| p.fs == "FAT32").map(|p| p.key.clone()).unwrap_or_default();
        let ntfs = a.vdisk.parts.iter().find(|p| p.fs == "NTFS").map(|p| p.key.clone()).unwrap_or_default();
        let ops: Vec<Op> = serde_json::from_value(serde_json::json!([
            { "op": "resize", "key": ntfs, "length": 200u64 << 20 },
            { "op": "move", "key": fat, "offset": 360u64 << 20 },
            { "op": "label", "key": ntfs, "label": "Planned" },
        ]))
        .unwrap();
        let plans: Vec<_> = (0..=ops.len())
            .map(|k| serde_json::json!({ "ops": &ops[..k], "plan": planner::simulate(&a.vdisk, &ops[..k]) }))
            .collect();
        let out = serde_json::json!({
            "layout": crate::disks::layout(),
            "analysis": a,
            "capabilities": capability::registry(),
            "plans": plans,
        });
        std::fs::write(std::env::var("DEWAKO_FIXTURE_OUT").unwrap(), serde_json::to_string(&out).unwrap()).unwrap();
    }
}
