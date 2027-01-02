//! The Backup, Archives and Restore screens' commands, and the jobs behind them.
//!
//! One job runs at a time (a backup, a restore, a check, an extraction, a restore test
//! or a mount), never alongside a clone. Progress comes from real byte counts. Every
//! backup and restore keeps a journal in `%LOCALAPPDATA%\Dewako Storage Tool\backup-jobs`
//! so it can be continued after an interruption. Continuing always re-checks: a backup
//! re-reads and re-hashes what it already archived, a restore reads back what it
//! already wrote. Nothing destructive is ever replayed blindly.
//!
//! Passwords and keys are never logged, journaled or put in a status: the journal keeps
//! the request with its secrets removed.
use super::archive::{Archive, Completeness, Sealed, Secrets};
use super::capture::{self, Choice, Opener, Performance, Stats};
use super::codec::Compression;
use super::crypto;
use super::files;
use super::format::IndexEntry;
use super::manifest::{FileEntry, FileRange, Manifest, Method, PartEntry, Results, SourceDisk};
use super::restore::{self, Mapping, RestorePlan, Scope};
use super::source::{self, Selection, Volume};
use super::verification::{self, Check};
use super::salvage;
use super::{vhd, vss, Job, TOOL};
use crate::storage::device::{Device, Disk};
use crate::storage::fs::{self as sfs, FsKind};
use crate::storage::table;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const MIB: u64 = 1 << 20;

/// A size for a message: MB below 10 GB (so small volumes do not read "0 GB"), else GB.
fn size_text(bytes: u64) -> String {
    if bytes < 10_000_000_000 {
        format!("{} MB", bytes.div_ceil(1_000_000).max(u64::from(bytes > 0)))
    } else {
        format!("{} GB", bytes / 1_000_000_000)
    }
}

// ================================================================ jobs

#[derive(Serialize, Clone, Default)]
pub struct JobStatus {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub running: bool,
    pub finished: bool,
    pub cancelled: bool,
    pub stage: String,
    pub done: u64,
    pub total: u64,
    /// Bytes per second over the current stage, from real counts.
    pub rate: f64,
    pub elapsed_ms: u64,
    pub log: Vec<String>,
    pub error: Option<String>,
    pub result: Option<Value>,
}

static JOB: Mutex<Option<JobStatus>> = Mutex::new(None);
static STAGE_START: Mutex<Option<Instant>> = Mutex::new(None);
pub static CANCEL: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);

fn job(f: impl FnOnce(&mut JobStatus)) {
    let mut g = JOB.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(j) = g.as_mut() {
        f(j);
    }
}

pub fn note(t: impl Into<String>) {
    let t = t.into();
    job(|j| j.log.push(t));
}

pub fn stage(s: &str) {
    note(s);
    *STAGE_START.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
    job(|j| {
        j.stage = s.into();
        j.done = 0;
        j.total = 0;
        j.rate = 0.0;
    });
}

pub fn progress(done: u64, total: u64) {
    let secs = STAGE_START.lock().unwrap_or_else(|p| p.into_inner()).map_or(0.0, |t| t.elapsed().as_secs_f64());
    job(|j| {
        j.done = done;
        j.total = total;
        j.rate = if secs > 0.5 { done as f64 / secs } else { 0.0 };
    });
}

struct Busy;
impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.store(false, Relaxed);
    }
}

fn spawn(kind: &str, title: String, f: impl FnOnce() -> Result<Value, String> + Send + 'static) -> Result<String, String> {
    if crate::clone::running() {
        return Err("A clone is running. Wait for it to finish.".into());
    }
    if BUSY.swap(true, Relaxed) {
        return Err("Another backup, restore or check is running. Wait for it or cancel it.".into());
    }
    let busy = Busy;
    CANCEL.store(false, Relaxed);
    let id = vhd::hex(&crypto::random::<6>());
    crate::environment::log("operation-start", json!({ "operation": id, "type": kind, "title": title }));
    let (log_id, log_kind) = (id.clone(), kind.to_string());
    *JOB.lock().unwrap_or_else(|p| p.into_inner()) =
        Some(JobStatus { id: id.clone(), kind: kind.into(), title, running: true, ..Default::default() });
    std::thread::spawn(move || {
        let _busy = busy;
        let started = Instant::now();
        // (The release build aborts on a panic, so job code returns errors instead.)
        let r = f();
        let cancelled = CANCEL.load(Relaxed);
        crate::environment::log("operation-end", json!({
            "operation": log_id, "type": log_kind,
            "status": match &r { Ok(_) => "finished", Err(_) if cancelled => "cancelled", Err(_) => "failed" },
            "error": r.as_ref().err(),
            "result": r.as_ref().ok().map(crate::environment::without_secrets),
            "seconds": started.elapsed().as_secs_f64(),
        }));
        job(|j| {
            j.running = false;
            j.cancelled = cancelled && r.is_err();
            j.elapsed_ms = started.elapsed().as_millis() as u64;
            match r {
                Ok(v) => {
                    j.finished = true;
                    j.result = Some(v);
                    j.stage = "Done".into();
                }
                Err(e) => {
                    j.log.push(format!("Stopped: {e}"));
                    j.error = Some(e);
                }
            }
        });
    });
    Ok(id)
}

fn cancelled() -> bool {
    CANCEL.load(Relaxed)
}

#[tauri::command]
pub fn backup_job() -> Option<JobStatus> {
    JOB.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

#[tauri::command]
pub fn backup_job_cancel() {
    CANCEL.store(true, Relaxed);
    note("Cancel requested.");
}

// ================================================================ journals

fn journal_dir() -> Result<PathBuf, String> {
    let base = match std::env::var("DEWAKO_JOURNAL_DIR") {
        Ok(d) => PathBuf::from(d),
        // Installed Windows: %LOCALAPPDATA%\Dewako Storage Tool; WinPE: the chosen disk.
        Err(_) => crate::environment::data_dir()?,
    };
    let d = base.join("backup-jobs");
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    Ok(d)
}

fn safe_id(id: &str) -> Result<&str, String> {
    if id.is_empty() || id.len() > 40 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("Not a job id.".into());
    }
    Ok(id)
}

fn journal_save<T: Serialize>(id: &str, data: &T) -> Result<(), String> {
    let d = journal_dir()?;
    let tmp = d.join(format!("{}.new", safe_id(id)?));
    let text = serde_json::to_vec_pretty(data).map_err(|e| e.to_string())?;
    {
        use std::io::Write;
        let mut f = File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(&text).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp, d.join(format!("{id}.json"))).map_err(|e| e.to_string())
}

fn journal_load<T: for<'a> Deserialize<'a>>(id: &str) -> Result<T, String> {
    let p = journal_dir()?.join(format!("{}.json", safe_id(id)?));
    serde_json::from_slice(&std::fs::read(&p).map_err(|_| "That interrupted job is no longer recorded.".to_string())?).map_err(|e| format!("The job record is damaged: {e}"))
}

fn journal_delete(id: &str) {
    if let (Ok(d), Ok(id)) = (journal_dir(), safe_id(id)) {
        let _ = std::fs::remove_file(d.join(format!("{id}.json")));
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct BackupJournal {
    pub kind: String,
    pub id: String,
    pub created: u64,
    /// The request with password and recovery key removed.
    pub request: BackupRequest,
    pub partial: String,
    pub plan_hash: String,
    pub pieces_done: usize,
    pub logical: u64,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct RestoreJournal {
    pub kind: String,
    pub id: String,
    pub created: u64,
    pub request: RestoreRequest,
    pub new_id: Option<String>,
    pub digest: String,
    pub chunks_done: usize,
    pub target_model: String,
}

#[tauri::command]
pub fn backup_interrupted() -> Vec<Value> {
    let Ok(d) = journal_dir() else { return vec![] };
    let mut out = Vec::new();
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let Ok(v) = serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap_or_default()) else { continue };
        if e.path().extension().is_some_and(|x| x == "json") {
            let mut v = v;
            if v["kind"] == "backup" {
                let partial = unfinished_file(Path::new(v["partial"].as_str().unwrap_or("")));
                v["partial_exists"] = json!(partial.exists());
                v["partial"] = json!(partial.display().to_string());
            }
            out.push(v);
        }
    }
    out.sort_by_key(|v| std::cmp::Reverse(v["created"].as_u64().unwrap_or(0)));
    out
}

/// The first part of an unfinished backup, from the name its journal holds. That is the
/// `.partial` one older versions wrote; this version's parts end in `.unverified`, and an
/// older version reading the journal then finds nothing to continue.
pub(super) fn unfinished_file(partial: &Path) -> PathBuf {
    let held = partial.with_extension("unverified");
    if !partial.exists() && held.exists() { held } else { partial.to_path_buf() }
}

fn is_unfinished(path: &Path) -> bool {
    path.extension().is_some_and(|x| x == "partial" || x == "unverified")
}

/// Deletes the unfinished files of the backup whose journal names `partial`, and their
/// verification record. A finished archive of the same name, and its record, stay.
pub(super) fn delete_unfinished(partial: &Path) -> Result<(), String> {
    let partial = unfinished_file(partial);
    if !is_unfinished(&partial) {
        return Ok(());
    }
    if let Ok(a) = Archive::open(&partial) {
        // Later parts that already have their final names are this archive's too, as long
        // as no finished first part stands beside them.
        let published = super::archive::base_of(&partial).is_ok_and(|(dir, base, _)| dir.join(base).is_file());
        for p in a.paths() {
            if is_unfinished(&p) || !published {
                std::fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            }
        }
    } else if partial.exists() {
        std::fs::remove_file(&partial).map_err(|e| e.to_string())?;
    }
    // Its record, unless a finished archive of the same name owns it.
    if let Ok((dir, base, _)) = super::archive::base_of(&partial) {
        if !dir.join(&base).exists() {
            let _ = std::fs::remove_file(dir.join(format!("{base}.verify")));
        }
    }
    Ok(())
}

/// Forgets an interrupted job. For a backup, `delete_partial` also deletes its
/// incomplete `.partial` or `.unverified` files (only files of that archive, by name).
#[tauri::command]
pub fn backup_forget(id: String, delete_partial: bool) -> Result<(), String> {
    if BUSY.load(Relaxed) {
        return Err("Wait for the running job to finish.".into());
    }
    let v: Value = journal_load(&id)?;
    if delete_partial && v["kind"] == "backup" {
        delete_unfinished(Path::new(v["partial"].as_str().unwrap_or("")))?;
    }
    journal_delete(&id);
    Ok(())
}

// ================================================================ disks

pub fn layout_disk(n: u32) -> Result<Value, String> {
    crate::disks::layout()
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["number"].as_u64() == Some(u64::from(n)))
        .cloned()
        .ok_or_else(|| "That disk is no longer connected.".to_string())
}

/// The drive's physical sector size (IOCTL_STORAGE_QUERY_PROPERTY, access alignment).
pub fn physical_sector(n: u32) -> u64 {
    let Ok(h) = crate::disks::sys::query_handle(&format!(r"\\.\PhysicalDrive{n}")) else { return 0 };
    let mut q = [0u8; 12];
    q[..4].copy_from_slice(&6u32.to_le_bytes()); // StorageAccessAlignmentProperty
    match crate::disks::sys::ioctl(&h, 0x002D_1400, &q, 64) {
        Ok(o) if o.len() >= 24 => u64::from(u32::from_le_bytes(o[20..24].try_into().unwrap())),
        _ => 0,
    }
}

/// Disks for the wizards: the partition view plus serial, bus and sector sizes.
#[tauri::command(async)]
pub fn backup_disks() -> Value {
    let list = crate::disks::list();
    let mut out = crate::disks::layout();
    for d in out.as_array_mut().into_iter().flatten() {
        let n = d["number"].as_u64().unwrap_or(0);
        if let Some(l) = list.as_array().into_iter().flatten().find(|x| x["number"].as_u64() == Some(n)) {
            d["serial"] = l["serial"].clone();
            d["bus"] = l["bus"].clone();
        }
        if d["responding"] != false {
            d["physical_sector"] = json!(physical_sector(n as u32));
        }
    }
    out
}

#[tauri::command]
pub fn backup_capabilities() -> Value {
    json!({ "capabilities": super::capability::CAPABILITIES, "rows": super::capability::registry() })
}

// ================================================================ sources

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SourceRequest {
    pub disk: u32,
    pub disk_id: String,
    pub whole_disk: bool,
    /// Partition offsets picked (partition backups).
    #[serde(default)]
    pub parts: Vec<u64>,
    /// Partitions left out of a whole-disk backup.
    #[serde(default)]
    pub excluded: Vec<u64>,
    /// "auto", "used" or "every".
    pub method: String,
    /// Partitions this app cannot read the file system of are captured sector by sector.
    pub raw_allowed: bool,
    /// "auto", "vss" or "offline".
    pub live: String,
    /// When a volume to be locked is held open by other programs: unmount it anyway
    /// (their open files there stop working) instead of failing. Off unless chosen.
    #[serde(default)]
    pub force_dismount: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct VolPlan {
    pub offset: u64,
    pub letter: String,
    pub volume: String,
    pub fs: String,
    /// "vss", "lock", "open" (a Windows boot partition read without a lock) or "unmounted".
    pub mode: String,
    pub consistency: String,
}

const LOCKED_CONSISTENCY: &str = "consistent (volume locked: nothing could write to it during the backup)";
const UNMOUNTED_CONSISTENCY: &str = "consistent (not mounted: nothing could write to it)";
/// A Windows boot partition (the EFI system partition, FAT) is not NTFS, so it has no
/// VSS snapshot, and Windows keeps it from being locked. It is read as it is: Windows
/// writes it only when boot settings or boot files change, and read-back compares it.
pub const OPEN_CONSISTENCY: &str = "not locked (Windows boot partition, in use by Windows; it changes only when boot settings or files are updated, so avoid that during the backup; read-back verification compares it again)";

fn choice_of(method: &str) -> Result<Choice, String> {
    Ok(match method {
        "auto" => Choice::Auto,
        "used" => Choice::UsedSpace,
        "every" => Choice::EverySector,
        _ => return Err("Unknown capture method.".into()),
    })
}

/// How each picked, mounted partition is kept still while it is read.
fn plan_volumes(disk: &Value, table: &table::Table, dev: &dyn Device, req: &SourceRequest) -> Result<Vec<VolPlan>, String> {
    if !["auto", "vss", "offline"].contains(&req.live.as_str()) {
        return Err("Unknown live-backup mode.".into());
    }
    // WinPE has no VSS, and no Windows runs from these disks: every volume is locked.
    let winpe_req;
    let req = if crate::environment::is_winpe() && req.live != "offline" {
        if req.live == "vss" {
            return Err("Live snapshots (VSS) do not exist in the recovery environment. Choose offline mode: nothing runs from these disks here, so every volume can be locked.".into());
        }
        winpe_req = SourceRequest { live: "offline".into(), ..req.clone() };
        &winpe_req
    } else {
        req
    };
    let mut out = Vec::new();
    for e in &table.entries {
        let picked = if req.whole_disk { !req.excluded.contains(&e.offset) } else { req.parts.contains(&e.offset) };
        if !picked {
            continue;
        }
        let j = disk["partitions"].as_array().into_iter().flatten().find(|p| p["offset"].as_u64() == Some(e.offset)).cloned().unwrap_or(Value::Null);
        let volume = j["volume"].as_str().unwrap_or("").to_string();
        let letter = j["letter"].as_str().unwrap_or("").to_string();
        let raw = dev.read_span(e.offset, 512).map(|b| sfs::detect(&b)).unwrap_or(FsKind::Unknown);
        let fs = raw.name().to_string();
        let name = if letter.is_empty() { format!("partition {}", j["number"]) } else { format!("{letter}:") };
        let locked = j["locked"].as_bool().unwrap_or(false);
        let mounted = !volume.is_empty() && !j["fs"].as_str().unwrap_or("").is_empty();
        let (mode, consistency) = if !mounted {
            ("unmounted", UNMOUNTED_CONSISTENCY.to_string())
        } else if raw == FsKind::BitLocker {
            if locked {
                return Err(format!("{name} is BitLocker-encrypted and holds Windows. Its encrypted sectors cannot be captured consistently while Windows runs from it. Back it up from the recovery environment, or back up its files instead."));
            }
            ("lock", LOCKED_CONSISTENCY.to_string())
        } else if raw == FsKind::Ntfs && req.live != "offline" {
            ("vss", vss::CONSISTENCY.to_string())
        } else if locked && raw != FsKind::Ntfs {
            // The EFI system partition and other non-NTFS boot partitions: no snapshot is
            // possible and no lock is allowed, so they are read as they are.
            ("open", OPEN_CONSISTENCY.to_string())
        } else if req.live == "vss" {
            return Err(format!("{name} holds {fs}. Live snapshots (VSS) here work for NTFS only; choose offline mode for it."));
        } else if locked {
            return Err(format!("{name} holds Windows or its boot files and cannot be locked. Use live mode (VSS) for NTFS, or back it up from the recovery environment."));
        } else {
            ("lock", LOCKED_CONSISTENCY.to_string())
        };
        out.push(VolPlan { offset: e.offset, letter, volume, fs, mode: mode.into(), consistency });
    }
    Ok(out)
}

pub struct Prepared {
    pub built: source::Built,
    pub source: SourceDisk,
    pub open: Opener,
    pub volumes: Vec<VolPlan>,
    /// Deleted when dropped.
    #[allow(dead_code)]
    pub shadows: Vec<vss::Shadow>,
    /// Released when dropped.
    #[allow(dead_code)]
    pub locks: Vec<File>,
}

/// The model recorded in an archive for its source disk: what Windows reported, never the name
/// shown on screens (which a person may have changed).
fn source_model(disk: &Value) -> String {
    crate::disks::windows_model(disk).to_string()
}

fn source_disk(n: u32, disk: &Value, dev: &dyn Device, t: &table::Table) -> SourceDisk {
    let list = crate::disks::list();
    let l = list.as_array().into_iter().flatten().find(|x| x["number"].as_u64() == Some(u64::from(n))).cloned().unwrap_or(Value::Null);
    let bus = l["bus"].as_str().unwrap_or("").to_string();
    SourceDisk {
        number: n,
        model: source_model(disk),
        vendor: String::new(),
        serial: l["serial"].as_str().unwrap_or("").to_string(),
        size: dev.len(),
        logical_sector: dev.sector(),
        physical_sector: physical_sector(n),
        style: format!("{:?}", t.style).to_uppercase(),
        table_id: t.disk_id.clone(),
        removable: bus == "USB",
        bus,
    }
}

/// Opens the source, takes snapshots or locks if `live`, and works out every extent.
/// With `live` false (an estimate), nothing is snapshotted or locked.
pub fn prepare_disk(req: &SourceRequest, live: bool) -> Result<Prepared, String> {
    let disk = layout_disk(req.disk)?;
    if disk["responding"] == false {
        return Err("The source disk is not responding.".into());
    }
    if req.disk_id.is_empty() || disk["id"] != req.disk_id.as_str() {
        return Err("The source disk changed. Refresh and choose it again.".into());
    }
    let dev = crate::storage::engine::open_read(req.disk)?;
    let t = table::read_table(&dev).map_err(|e| format!("Could not read the partition table: {e}"))?;
    let volumes = plan_volumes(&disk, &t, &dev, req)?;
    let mut shadows = Vec::new();
    let mut locks = Vec::new();
    let mut devices = vec![String::new()];
    let mut snaps: Vec<(u64, Disk)> = Vec::new();
    if live {
        for v in &volumes {
            if cancelled() {
                return Err("Cancelled.".into());
            }
            match v.mode.as_str() {
                "vss" => {
                    note(format!("Making a VSS snapshot of {}…", if v.letter.is_empty() { &v.volume } else { &v.letter }));
                    let s = vss::create(&v.volume)?;
                    let d = vss::open_device(&s.device, dev.sector())?;
                    devices.push(s.device.clone());
                    snaps.push((v.offset, d));
                    shadows.push(s);
                }
                "lock" => {
                    let what = if v.letter.is_empty() { "a volume".to_string() } else { format!("{}:", v.letter) };
                    note(format!("Locking {what} for the backup…"));
                    // Programs asked to let go (Explorer, the indexer) often need a moment.
                    let mut last = String::new();
                    let mut got = None;
                    for _ in 0..10 {
                        match crate::disks::lock_volume(&v.volume, false) {
                            Ok(h) => {
                                got = Some(h);
                                break;
                            }
                            Err(e) => last = e,
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    if got.is_none() && req.force_dismount {
                        note(format!("{what} is in use by other programs; unmounting it as you chose."));
                        got = Some(crate::disks::lock_volume(&v.volume, true).map_err(|e| format!("{what} {e}"))?);
                    }
                    locks.push(got.ok_or_else(|| {
                        format!("{what} {last} Programs such as Explorer, the search indexer or antivirus may be using it. Close them, choose \"Unmount even if in use\", or leave it out.")
                    })?);
                }
                _ => {}
            }
        }
    }
    let vols: Vec<Volume> = snaps.iter().enumerate().map(|(i, (o, d))| Volume { part_offset: *o, source: i + 1, dev: d, consistency: vss::CONSISTENCY.into() }).collect();
    let sel = Selection { whole_disk: req.whole_disk, parts: req.parts.clone(), excluded: req.excluded.clone() };
    let vp = volumes.clone();
    let consistency = move |o: u64| vp.iter().find(|v| v.offset == o).map_or(UNMOUNTED_CONSISTENCY.to_string(), |v| v.consistency.clone());
    let parts_json = disk["partitions"].clone();
    let letters = move |o: u64| {
        let j = parts_json.as_array().into_iter().flatten().find(|p| p["offset"].as_u64() == Some(o)).cloned().unwrap_or(Value::Null);
        (j["letter"].as_str().unwrap_or("").to_string(), j["label"].as_str().unwrap_or("").to_string())
    };
    let built = source::build(&dev, &t, &sel, choice_of(&req.method)?, req.raw_allowed, &vols, &consistency, &letters)?;
    let src = source_disk(req.disk, &disk, &dev, &t);
    let n = req.disk;
    let sector = dev.sector();
    let devices = Arc::new(devices);
    let open: Opener = Arc::new(move |i| {
        if i == capture::ZERO_SOURCE {
            Ok(Box::new(capture::ZeroDevice { length: u64::MAX, sector }) as Box<dyn Device>)
        } else if i == 0 {
            crate::storage::engine::open_read(n).map(|d| Box::new(d) as Box<dyn Device>)
        } else {
            let p = devices.get(i).ok_or("No such source.")?;
            vss::open_device(p, sector).map(|d| Box::new(d) as Box<dyn Device>)
        }
    });
    drop(vols);
    Ok(Prepared { built, source: src, open, volumes, shadows, locks })
}

/// A file selection, read through VSS snapshots of NTFS volumes when asked.
pub struct PreparedFiles {
    pub collected: files::Collected,
    pub open: Opener,
    pub shadows: Vec<vss::Shadow>,
    pub consistency: Vec<String>,
}

fn drive_root(p: &str) -> Option<String> {
    let b = p.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')).then(|| format!("{}:\\", (b[0] as char).to_ascii_uppercase()))
}

pub fn prepare_files(roots: &[String], live: &str) -> Result<PreparedFiles, String> {
    if roots.is_empty() {
        return Err("Pick at least one file or folder.".into());
    }
    // WinPE has no VSS. Nothing runs from the offline volumes, so reading them as they are is
    // consistent unless something in the recovery environment itself writes to them.
    if crate::environment::is_winpe() {
        if live == "vss" {
            return Err("Live snapshots (VSS) do not exist in the recovery environment. Choose \"read live\": nothing runs from these volumes here.".into());
        }
        if live == "auto" {
            return prepare_files(roots, "none");
        }
    }
    let mut shadows = Vec::new();
    let mut map: HashMap<String, String> = HashMap::new();
    let mut consistency = Vec::new();
    for r in roots {
        if !Path::new(r).exists() {
            return Err(format!("{r} does not exist."));
        }
        let Some(root) = drive_root(r) else {
            consistency.push(format!("{r}: read live (not a local drive; files changing during the backup may be captured mid-change)"));
            continue;
        };
        if map.contains_key(&root) || live == "none" {
            continue;
        }
        let fs = crate::disks::sys::volume(&root).map(|v| v.1).unwrap_or_default();
        if fs == "NTFS" {
            note(format!("Making a VSS snapshot of {root}…"));
            let s = vss::create(&root)?;
            map.insert(root.clone(), s.device.clone());
            consistency.push(format!("{root}: {}", vss::CONSISTENCY));
            shadows.push(s);
        } else if live == "vss" {
            return Err(format!("{root} holds {fs}; live snapshots (VSS) work for NTFS only. Choose \"read live\" for it."));
        } else {
            consistency.push(format!("{root}: read live ({fs} cannot be snapshotted; files changing during the backup may be captured mid-change)"));
        }
    }
    if live == "none" {
        consistency.push("Files read live: files changing during the backup may be captured mid-change.".into());
    }
    let m2 = map.clone();
    let read_from = move |p: &Path| -> PathBuf {
        let s = p.to_string_lossy().to_string();
        match drive_root(&s).and_then(|r| m2.get(&r).map(|d| (r, d))) {
            Some((r, dev)) => PathBuf::from(format!("{dev}\\{}", &s[r.len()..])),
            None => p.to_path_buf(),
        }
    };
    let paths: Vec<PathBuf> = roots.iter().map(PathBuf::from).collect();
    let mut c = files::collect(&paths, &read_from)?;
    // A file that cannot be opened now is listed as skipped, not failed later.
    let mut ok = Vec::new();
    for (n, p) in std::mem::take(&mut c.sources) {
        match File::open(&p) {
            Ok(_) => ok.push((n, p)),
            Err(e) => {
                let ent = &mut c.entries[n as usize];
                c.bytes -= ent.size;
                ent.skipped = Some(format!("could not be opened: {e}"));
            }
        }
    }
    c.sources = ok;
    let sources: Arc<HashMap<usize, PathBuf>> = Arc::new(c.sources.iter().map(|(n, p)| (*n as usize + 1, p.clone())).collect());
    let open: Opener = Arc::new(move |i| {
        let p = sources.get(&i).ok_or("No such file.")?;
        files::FileDev::open(p).map(|d| Box::new(d) as Box<dyn Device>)
    });
    Ok(PreparedFiles { collected: c, open, shadows, consistency })
}

// ================================================================ backup

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct BackupRequest {
    /// "disk" (a whole disk or chosen partitions) or "files".
    pub kind: String,
    pub source: Option<SourceRequest>,
    #[serde(default)]
    pub files: Vec<String>,
    /// For files: "auto" (VSS for NTFS), "vss" or "none".
    #[serde(default)]
    pub files_live: String,
    pub destination: String,
    /// Part size in MiB; 0 for one file.
    pub split_mb: u64,
    pub description: String,
    pub tags: Vec<String>,
    pub compression: Compression,
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
    #[serde(default, skip_serializing)]
    pub recovery_key: Option<String>,
    /// "auto", "max", "balanced", "low" or "custom".
    pub perf_mode: String,
    pub perf: Option<Performance>,
    /// "skip" or "stop".
    pub on_error: String,
    /// "structure", "chunks", "readback" or "none".
    pub verify: String,
    pub restore_test: bool,
    pub restore_test_folder: Option<String>,
}

fn free_memory() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(b: *mut u8) -> i32;
    }
    let mut b = [0u8; 64];
    b[..4].copy_from_slice(&64u32.to_le_bytes());
    // SAFETY: MEMORYSTATUSEX is 64 bytes with its length set.
    if unsafe { GlobalMemoryStatusEx(b.as_mut_ptr()) } != 0 { u64::from_le_bytes(b[16..24].try_into().unwrap()) } else { 4 << 30 }
}

pub fn performance(mode: &str, custom: Option<Performance>, on_error: &str) -> Result<Performance, String> {
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    let free = free_memory();
    let mut p = Performance::automatic(cpus, free);
    match mode {
        "auto" => {}
        "max" => {
            p.workers = cpus.clamp(1, 32);
            p.readers = 4;
            p.window = (p.workers * 6).min(256);
        }
        "balanced" => {
            p.workers = (cpus / 2).max(1);
            p.readers = 2;
            p.window = p.workers * 4;
        }
        "low" => {
            p.workers = 1;
            p.readers = 1;
            p.window = 3;
            p.background = true;
        }
        "custom" => p = custom.ok_or("Custom settings are missing.")?,
        _ => return Err("Unknown performance mode.".into()),
    }
    p.window = p.window.max(p.workers + 1);
    if !["skip", "stop"].contains(&on_error) {
        return Err("Unknown bad-sector policy.".into());
    }
    p.on_error = on_error.into();
    p.check()?;
    if p.memory() > free / 2 {
        return Err(format!("These settings need about {} MB of memory; {} MB is free. Lower the window, workers or chunk size.", p.memory() >> 20, free >> 20));
    }
    Ok(p)
}

#[derive(Serialize)]
pub struct Estimate {
    pub parts: Vec<PartEntry>,
    pub volumes: Vec<VolPlan>,
    pub bytes: u64,
    pub limitations: Vec<String>,
    pub source: SourceDisk,
    pub files: u64,
    pub folders: u64,
    pub skipped: Vec<String>,
    pub memory: u64,
    pub perf: Option<Performance>,
}

/// What a backup with these settings would capture. Reads only; makes no snapshot.
#[tauri::command(async)]
pub fn backup_estimate(source: Option<SourceRequest>, files: Vec<String>, perf_mode: String, perf: Option<Performance>, on_error: String) -> Result<Estimate, String> {
    let p = performance(&perf_mode, perf, &on_error).ok();
    if let Some(req) = source {
        let pr = prepare_disk(&req, false)?;
        Ok(Estimate {
            parts: pr.built.parts.clone(),
            volumes: pr.volumes.clone(),
            bytes: pr.built.bytes,
            limitations: pr.built.limitations.clone(),
            source: pr.source.clone(),
            files: 0,
            folders: 0,
            skipped: vec![],
            memory: p.as_ref().map_or(0, |p| p.memory()),
            perf: p,
        })
    } else {
        let paths: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
        let c = files::collect(&paths, &|p| p.to_path_buf())?;
        Ok(Estimate {
            parts: vec![],
            volumes: vec![],
            bytes: c.bytes,
            limitations: vec![],
            source: SourceDisk::default(),
            files: c.entries.iter().filter(|e| !e.dir).count() as u64,
            folders: c.entries.iter().filter(|e| e.dir).count() as u64,
            skipped: c.entries.iter().filter_map(|e| e.skipped.as_ref().map(|s| format!("{}: {s}", e.path))).collect(),
            memory: p.as_ref().map_or(0, |p| p.memory()),
            perf: p,
        })
    }
}

#[derive(Serialize)]
pub struct Destination {
    pub folder_exists: bool,
    pub exists: bool,
    pub free: Option<u64>,
    pub fs: String,
    pub disk: Option<u32>,
    pub same_disk: bool,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

fn free_space(folder: &Path) -> Option<u64> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(p: *const u16, avail: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    use std::os::windows::ffi::OsStrExt;
    let w: Vec<u16> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut a, mut t, mut f) = (0, 0, 0);
    // SAFETY: NUL-terminated path; three integer outputs.
    (unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut a, &mut t, &mut f) } != 0).then_some(a)
}

/// The disk and partition offset a path's drive letter is on.
fn disk_of(path: &str) -> Option<(u32, u64)> {
    let letter = drive_root(path)?[..1].to_string();
    for d in crate::disks::layout().as_array().into_iter().flatten() {
        for p in d["partitions"].as_array().into_iter().flatten() {
            if p["letter"].as_str().is_some_and(|l| l.eq_ignore_ascii_case(&letter)) {
                return Some((d["number"].as_u64()? as u32, p["offset"].as_u64()?));
            }
        }
    }
    None
}

/// Checks where an archive would go: free space against the (uncompressed) bytes,
/// and whether it is on the disk being backed up.
#[tauri::command(async)]
pub fn backup_destination(path: String, source_disk: Option<u32>, locked_parts: Vec<u64>, bytes: u64) -> Destination {
    let p = PathBuf::from(&path);
    let folder = p.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut d = Destination { folder_exists: folder.is_dir(), exists: false, free: free_space(&folder), fs: String::new(), disk: None, same_disk: false, warnings: vec![], errors: vec![] };
    if !path.to_ascii_lowercase().ends_with(".dsb") {
        d.errors.push("The archive name must end in .dsb.".into());
    }
    if !d.folder_exists {
        d.errors.push("The folder does not exist.".into());
    }
    if let Ok((dir, base, _)) = super::archive::base_of(&p) {
        d.exists = [&base, &format!("{base}.partial"), &format!("{base}.unverified"), &format!("{base}.002")].into_iter().any(|n| dir.join(n).exists());
    }
    if d.exists {
        d.errors.push("An archive with that name is already there. Choose another name; archives never replace files.".into());
    }
    if let Some(root) = drive_root(&path) {
        d.fs = crate::disks::sys::volume(&root).map(|v| v.1).unwrap_or_default();
    }
    if let Some((disk, offset)) = disk_of(&path) {
        d.disk = Some(disk);
        if Some(disk) == source_disk {
            d.same_disk = true;
            d.warnings.push("The archive would be on the same physical disk it backs up. If that disk fails, the backup is lost with it. Use another disk if you can.".into());
            if locked_parts.contains(&offset) {
                d.errors.push("The archive cannot go on a volume that is locked for this backup.".into());
            }
        }
    }
    if let Some(free) = d.free {
        if bytes > free {
            d.warnings.push(format!(
                "{} is free and up to {} will be read. Compression usually makes the archive smaller, but data that does not compress may not fit.",
                size_text(free),
                size_text(bytes)
            ));
        }
    }
    if d.fs == "FAT32" {
        d.warnings.push("FAT32 cannot hold files of 4 GB or more: split the archive into parts of at most 4000 MB.".into());
    }
    d
}

#[tauri::command]
pub fn backup_password_strength(password: String) -> Value {
    let p = Zeroizing::new(password);
    let (score, label) = crypto::strength(&p);
    json!({ "score": score, "label": label })
}

#[tauri::command]
pub fn backup_new_recovery_key() -> String {
    crypto::recovery_text(&crypto::new_key())
}

/// Saves text (a recovery key, exported metadata) to a new file; never replaces one.
#[tauri::command]
pub fn backup_save_text(path: String, text: String) -> Result<(), String> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e| format!("{path}: {e}"))?;
    f.write_all(text.as_bytes()).and_then(|_| f.sync_all()).map_err(|e| e.to_string())
}

fn secrets(req: &BackupRequest) -> Result<Option<Secrets>, String> {
    let Some(pw) = req.password.as_ref().filter(|p| !p.is_empty()) else {
        if req.recovery_key.is_some() {
            return Err("A recovery key needs a password too.".into());
        }
        return Ok(None);
    };
    let recovery = match &req.recovery_key {
        Some(t) if !t.trim().is_empty() => Some(crypto::recovery_parse(t)?),
        _ => None,
    };
    Ok(Some(Secrets { password: Some(Zeroizing::new(pw.clone())), recovery, kdf: crypto::Kdf::DEFAULT }))
}

fn split_bytes(mb: u64) -> Result<u64, String> {
    if mb == 0 {
        return Ok(0);
    }
    let b = mb.checked_mul(MIB).ok_or("The part size is too large.")?;
    if b < super::archive::MIN_SPLIT {
        return Err(format!("Parts must be at least {} MB.", super::archive::MIN_SPLIT >> 20));
    }
    Ok(b)
}

#[tauri::command]
pub fn backup_start(request: BackupRequest) -> Result<String, String> {
    // Everything that can be checked without touching the source, before starting.
    let perf = performance(&request.perf_mode, request.perf.clone(), &request.on_error)?;
    request.compression.check()?;
    let split = split_bytes(request.split_mb)?;
    let secrets = secrets(&request)?;
    if !["none", "structure", "chunks", "readback"].contains(&request.verify.as_str()) {
        return Err("Unknown verification level.".into());
    }
    if request.restore_test && request.kind == "disk" && request.restore_test_folder.as_deref().unwrap_or("").is_empty() {
        return Err("Choose a folder for the restore test's temporary virtual disk.".into());
    }
    let path = PathBuf::from(&request.destination);
    if let Some(folder) = path.parent() {
        crate::disks::authorize_path(&folder.to_string_lossy())?;
    }
    let title = format!("Backup to {}", path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    let mut stored = request.clone();
    stored.password = None;
    stored.recovery_key = None;
    spawn("backup", title, move || {
        let id = vhd::hex(&crypto::random::<6>());
        run_backup(&id, stored, secrets, perf, split, None)
    })
}

/// Runs a backup (fresh, or continued when `resume` names a partial archive and the
/// unlock password).
fn run_backup(id: &str, req: BackupRequest, secrets: Option<Secrets>, perf: Performance, split: u64, resume: Option<(PathBuf, Option<String>)>) -> Result<Value, String> {
    let path = PathBuf::from(&req.destination);
    // Kept (zeroized when dropped) to check the archive after writing it.
    let unlock_pw: Option<Zeroizing<String>> =
        secrets.as_ref().and_then(|s| s.password.clone()).or_else(|| resume.as_ref().and_then(|r| r.1.clone().map(Zeroizing::new)));
    let encrypted = secrets.is_some();
    stage("Preparing the source");
    let (manifest_base, pieces, open, keep): (Manifest, Vec<capture::Extent>, Opener, Box<dyn std::any::Any + Send>) = if req.kind == "files" {
        let live = if req.files_live.is_empty() { "auto" } else { req.files_live.as_str() };
        let pf = prepare_files(&req.files, live)?;
        let chunk = u64::from(perf.chunk_size);
        let pieces = capture::pieces(&files::extents(&pf.collected), chunk);
        let m = Manifest {
            format: "DSB 1.0".into(),
            tool: TOOL.into(),
            created: crate::journal::now(),
            kind: "files".into(),
            description: req.description.clone(),
            tags: req.tags.clone(),
            source: SourceDisk::default(),
            partitions: vec![],
            disk_ranges: vec![],
            method: "files".into(),
            compression: req.compression,
            encryption: if encrypted { "XChaCha20-Poly1305, key from Argon2id".into() } else { "none".into() },
            chunk_size: perf.chunk_size,
            mode: req.perf_mode.clone(),
            files: pf.collected.entries.clone(),
            file_roots: req.files.clone(),
            limitations: pf.consistency.clone(),
            plan_hash: capture::plan_hash(&pieces),
        };
        note(format!("{} files, {} MB to read.", pf.collected.sources.len(), pf.collected.bytes >> 20));
        let open = pf.open.clone();
        (m, pieces, open, Box::new(pf.shadows))
    } else {
        let sreq = req.source.as_ref().ok_or("No source chosen.")?;
        let pr = prepare_disk(sreq, true)?;
        if let Some((disk, offset)) = disk_of(&req.destination) {
            if disk == sreq.disk && pr.volumes.iter().any(|v| v.offset == offset && v.mode == "lock") {
                return Err("The archive cannot go on a volume that is locked for this backup.".into());
            }
        }
        let pieces = capture::pieces(&pr.built.extents, u64::from(perf.chunk_size));
        let m = Manifest {
            format: "DSB 1.0".into(),
            tool: TOOL.into(),
            created: crate::journal::now(),
            kind: if sreq.whole_disk { "disk".into() } else { "partitions".into() },
            description: req.description.clone(),
            tags: req.tags.clone(),
            source: pr.source.clone(),
            partitions: pr.built.parts.clone(),
            disk_ranges: pr.built.disk_ranges.clone(),
            method: sreq.method.clone(),
            compression: req.compression,
            encryption: if encrypted { "XChaCha20-Poly1305, key from Argon2id".into() } else { "none".into() },
            chunk_size: perf.chunk_size,
            mode: req.perf_mode.clone(),
            files: vec![],
            file_roots: vec![],
            limitations: pr.built.limitations.clone(),
            plan_hash: capture::plan_hash(&pieces),
        };
        for p in &m.partitions {
            note(format!(
                "Partition {} ({}, {} MB): {}{}",
                p.number,
                p.fs,
                p.length >> 20,
                match p.method {
                    Method::UsedSpace => "used space",
                    Method::EverySector => "every sector",
                    Method::Excluded => "not captured",
                },
                if p.consistency.is_empty() { String::new() } else { format!(", {}", p.consistency) }
            ));
        }
        let open = pr.open.clone();
        (m, pieces, open, Box::new(pr))
    };
    let total: u64 = pieces.iter().map(|p| p.length).sum();
    let partial = PathBuf::from(format!("{}.partial", path.display()));
    let mut jr = BackupJournal {
        kind: "backup".into(),
        id: id.to_string(),
        created: crate::journal::now(),
        request: req.clone(),
        partial: partial.display().to_string(),
        plan_hash: manifest_base.plan_hash.clone(),
        pieces_done: 0,
        logical: 0,
    };
    jr.request.password = None;
    jr.request.recovery_key = None;
    journal_save(id, &jr)?;
    let stats = Arc::new(Stats::default());
    let watching = Arc::new(AtomicBool::new(true));
    let watcher = {
        let (s, w) = (stats.clone(), watching.clone());
        std::thread::spawn(move || {
            while w.load(Relaxed) {
                progress(s.original_written.load(Relaxed), total);
                std::thread::sleep(Duration::from_millis(300));
            }
        })
    };
    stage(if resume.is_some() { "Continuing the backup" } else { "Backing up" });
    let mut cp = |_: &Path, c: super::archive::Checkpoint, n: usize| {
        jr.pieces_done = n;
        jr.logical = c.logical;
        let _ = journal_save(id, &jr);
    };
    let result = match &resume {
        None => super::backup(
            Job { path: &path, split, secrets, manifest: manifest_base.clone(), pieces: pieces.clone(), perf: perf.clone(), open: open.clone(), stats: stats.clone(), cancel: &CANCEL },
            &mut cp,
        ),
        Some((p, pw)) => super::resume(p, pw.as_deref(), &pieces, &manifest_base.plan_hash, &perf, open.clone(), stats.clone(), &CANCEL, &mut |s, d, t| {
            let _ = s;
            progress(d, t)
        }, &mut cp),
    };
    watching.store(false, Relaxed);
    let _ = watcher.join();
    let (sealed, results) = match result {
        Ok(r) => r,
        Err(e) => {
            drop(keep);
            let at = unfinished_file(&partial);
            return Err(if at.exists() {
                format!("{e} The incomplete archive was kept as {} and is never treated as a backup. Continue it from Backup → Interrupted, or delete it there.", at.display())
            } else {
                e
            });
        }
    };
    note(format!(
        "Archive written: {} MB read, {} MB stored, {} unreadable range(s).",
        results.original_bytes >> 20,
        results.stored_bytes >> 20,
        results.unreadable.len()
    ));
    let exclusions: Vec<Value> = manifest_base
        .partitions
        .iter()
        .flat_map(|p| {
            p.exclusions.iter().map(move |x| json!({ "partition": p.number, "what": x.what, "offset": x.offset, "length": x.length, "stored_as": "zeros", "why": x.why }))
        })
        .collect();
    let finished = verify_then_publish(sealed, &req, unlock_pw.as_deref().map(String::as_str), exclusions, &pieces, &open, &results, keep).map_err(|e| {
        format!("{e} The archive was kept as {} and is never treated as a backup. Continue it from Backup → Interrupted, or delete it there.", unfinished_file(&partial).display())
    })?;
    journal_delete(id);
    Ok(json!({ "paths": finished.paths, "results": results, "verification": finished.verification, "restore_test": finished.restore_test }))
}

/// A backup that passed what was asked of it.
pub(super) struct Finished {
    pub(super) paths: Vec<PathBuf>,
    pub(super) verification: Value,
    pub(super) restore_test: Value,
}

/// Verifies a sealed archive while the snapshot or lock still holds the source (`keep`),
/// runs the restore test, and only then writes the trailer and the final names. Anything
/// that fails or is cancelled leaves an incomplete archive.
#[allow(clippy::too_many_arguments)]
pub(super) fn verify_then_publish(
    sealed: Sealed,
    req: &BackupRequest,
    unlock_pw: Option<&str>,
    exclusions: Vec<Value>,
    pieces: &[capture::Extent],
    open: &Opener,
    results: &Results,
    keep: Box<dyn std::any::Any + Send>,
) -> Result<Finished, String> {
    let total: u64 = pieces.iter().map(|p| p.length).sum();
    // Verification, while the snapshot or lock still holds the source still.
    let mut verification = json!({ "level": req.verify });
    if !exclusions.is_empty() {
        verification["exclusions"] = json!(exclusions);
        verification["image"] = json!("live snapshot: not a sector-for-sector image; the snapshot's own storage is stored as zeros and listed under exclusions");
    }
    verification["requested"] = json!(req.verify);
    let mut compared: Option<ReadBack> = None;
    if req.verify != "none" {
        let mut a = sealed.archive()?;
        if a.header.encrypted() {
            if let Some(pw) = unlock_pw {
                stage("Unlocking the new archive to check it");
                a.unlock_password(pw)?;
            }
        }
        let chunks = req.verify != "structure" && (a.keys.is_some() || !a.header.encrypted());
        stage(if chunks { "Checking every chunk (authentication, decompression, content hash)" } else { "Checking the archive structure" });
        let check = if chunks { Check::Chunks } else { Check::Structure };
        let r = verification::check(&mut a, check, &mut |d, t| progress(d, t), &cancelled)?;
        verification["structure"] = json!(format!("{} records, root hash and trailer match", r.records));
        if chunks {
            verification["chunks"] = json!(format!("{} chunks authenticated and their content hashes matched", r.chunks));
        } else if req.verify != "structure" {
            verification["chunks"] = json!("not checked: the archive's key was not kept for checking");
        }
        if req.verify == "readback" {
            stage("Comparing the archive with the source");
            let idx = a.index()?;
            let coverage = match read_back(&idx, pieces, open, &results.unreadable, &results.unreadable_files, total) {
                Ok(c) => c,
                Err(e) => {
                    // The archive holds what was read, but not what the source holds.
                    // Should this not be saved, the archive is still not a finished one.
                    let _ = verification::begin(&a, Check::Chunks).and_then(|s| s.record(&a, Err(&format!("read-back: {e}"))));
                    return Err(e);
                }
            };
            verification["readback"] = json!(coverage.text());
            verification["readback_coverage"] = json!(coverage);
            compared = Some(coverage);
        }
        verification["level"] = json!(achieved_level(&req.verify, chunks, compared.as_ref()));
    }
    drop(keep); // snapshots deleted, locks released
    let mut test = Value::Null;
    if req.restore_test {
        let mut a = sealed.archive()?;
        if a.header.encrypted() {
            a.unlock_password(unlock_pw.ok_or("The restore test needs the password.")?)?;
        }
        let folder = req.restore_test_folder.clone().map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        test = restore_test_run(&mut a, &folder)?;
    }
    let paths = sealed.publish()?;
    Ok(Finished { paths, verification, restore_test: test })
}

/// The verification level a backup actually reached, which may be less than the one asked for:
/// chunks are not checked without the archive's key, and a read-back that did not compare every
/// byte has not reached "readback".
pub(super) fn achieved_level(requested: &str, chunks_checked: bool, readback: Option<&ReadBack>) -> String {
    if requested == "none" || requested == "structure" {
        return requested.to_string();
    }
    let below = if chunks_checked { "chunks" } else { "structure" };
    match readback {
        Some(r) if r.complete() && chunks_checked => "readback".to_string(),
        Some(r) if !r.complete() => format!("{below} (read-back incomplete)"),
        _ => below.to_string(),
    }
}

/// What a read-back actually compared. Every piece is in exactly one of `matched`, `zeroed` or
/// `partial`, so the three add up to `pieces`; a piece that differed, or that the backup could
/// read and the read-back could not, is an error and never reaches this count.
#[derive(Default, Debug, Clone, PartialEq, Serialize)]
pub struct ReadBack {
    pub pieces: u64,
    pub bytes: u64,
    /// Read again from the source and equal to what the archive recorded.
    pub matched_pieces: u64,
    pub matched_bytes: u64,
    /// Stored as zeros on purpose (see the exclusions): compared with zeros, not with the source.
    pub zeroed_pieces: u64,
    pub zeroed_bytes: u64,
    /// Hold ranges listed as unreadable when backing up. Everything else in them was read again
    /// and matched.
    pub partial_pieces: u64,
    pub partial_bytes: u64,
    /// The bytes in those ranges: stored as zeros, and compared with nothing.
    pub listed_bytes: u64,
}

impl ReadBack {
    /// Whether every byte was compared (with the source, or with zeros where zeros were meant).
    pub fn complete(&self) -> bool {
        self.partial_pieces == 0
    }

    /// What the result says about the read-back. It claims that every chunk matched only when
    /// every byte was compared.
    pub fn text(&self) -> String {
        let zeroed = if self.zeroed_pieces > 0 {
            format!(
                "{} chunk(s) ({}) are stored as zeros on purpose (the listed exclusions) and were compared with zeros, not with the source",
                self.zeroed_pieces,
                size_text(self.zeroed_bytes)
            )
        } else {
            String::new()
        };
        if self.complete() {
            return if self.zeroed_pieces == 0 {
                format!(
                    "every chunk's content matched the source (read again from the snapshot or locked volume): {} chunk(s), {}",
                    self.matched_pieces,
                    size_text(self.matched_bytes)
                )
            } else {
                format!(
                    "every chunk's content matched the source (read again from the snapshot or locked volume), except the listed exclusions: {} chunk(s), {} matched; {zeroed}",
                    self.matched_pieces,
                    size_text(self.matched_bytes)
                )
            };
        }
        let mut t = format!(
            "NOT every byte was compared with the source. Of {} chunk(s) ({}), {} ({}) matched the source",
            self.pieces,
            size_text(self.bytes),
            self.matched_pieces,
            size_text(self.matched_bytes)
        );
        if !zeroed.is_empty() {
            t += &format!("; {zeroed}");
        }
        t + &format!(
            "; {} chunk(s) ({}) hold ranges listed as unreadable when backing up: {} byte(s) of them are stored as zeros and were not compared, and everything else in those chunks matched the source.",
            self.partial_pieces,
            size_text(self.partial_bytes),
            self.listed_bytes
        )
    }
}

/// Reads every piece again from its source and compares it with what the archive recorded for
/// it, and returns what was compared. The ranges listed as unreadable when backing up were stored
/// as zeros: they are not read, zeros are put in their place, and the piece must then match. So a
/// difference anywhere outside them fails the read-back, and so does a byte outside them that can
/// no longer be read. A piece stored as zeros on purpose has the zero source, so it is compared
/// with zeros.
///
/// Which ranges belong to a piece depends on what it is a piece of. A piece of a disk has its
/// place on the disk as `offset` and is matched against `unreadable`. A piece of a file has the
/// file's number there, not a place: it is matched only against `unreadable_files`, the ranges of
/// that same file, by the place in the file. A range of one file never excuses another.
pub(super) fn read_back(
    idx: &[IndexEntry],
    pieces: &[capture::Extent],
    open: &Opener,
    unreadable: &[(u64, u64)],
    unreadable_files: &[FileRange],
    total: u64,
) -> Result<ReadBack, String> {
    let mut devs: HashMap<usize, Box<dyn Device>> = HashMap::new();
    let mut done = 0u64;
    let mut seen = ReadBack::default();
    for (p, e) in pieces.iter().zip(idx.iter()) {
        if cancelled() {
            return Err("Cancelled during verification; the archive itself is complete.".into());
        }
        if !devs.contains_key(&p.source) {
            devs.insert(p.source, open(p.source)?);
        }
        seen.pieces += 1;
        seen.bytes += p.length;
        let of_a_file = p.part == super::files::FILE_PART;
        // Where the piece starts, as the listed ranges count, and those of them that fall in it,
        // by their place in the piece.
        let base = if of_a_file { p.source_offset } else { p.offset };
        let inside = |start: u64, length: u64| start < base + p.length && base < start + length;
        let within = |start: u64, length: u64| {
            let from = start.saturating_sub(base);
            (from, (start + length - base).min(p.length) - from)
        };
        let mut listed: Vec<(u64, u64)> = if of_a_file {
            unreadable_files.iter().filter(|r| r.file == p.offset && inside(r.offset, r.length)).map(|r| within(r.offset, r.length)).collect()
        } else {
            unreadable.iter().filter(|(s, l)| inside(*s, *l)).map(|&(s, l)| within(s, l)).collect()
        };
        listed.sort_unstable();
        // Zeros stay where the listed ranges are; everything else is read again.
        let mut data = vec![0u8; p.length as usize];
        let mut compared = 0u64;
        for (from, length) in capture::subtract(&[(0, p.length)], &listed) {
            let into = &mut data[from as usize..(from + length) as usize];
            if let Err(at) = capture::read_again(devs[&p.source].as_ref(), p.source_offset + from, into) {
                return Err(if of_a_file {
                    format!(
                        "Read-back could not read file number {} of the selection again at byte {} of that file, though the backup read it: the archive was not compared with the file there, so the backup is not verified.",
                        p.offset,
                        base + from + at
                    )
                } else {
                    format!("Read-back could not read byte {} of the source again, though the backup read it: the archive was not compared with the source there, so the backup is not verified.", base + from + at)
                });
            }
            compared += length;
        }
        if blake3::hash(&data).as_bytes() != &e.prelude.hash {
            return Err(if of_a_file {
                format!(
                    "Read-back found a difference in file number {} of the selection, at byte {} of that file: the archive does not match the file there.",
                    p.offset, p.source_offset
                )
            } else {
                format!("Read-back found a difference at byte {} of the source: the archive does not match the source there.", p.offset)
            });
        }
        if !listed.is_empty() {
            seen.partial_pieces += 1;
            seen.partial_bytes += p.length;
            seen.listed_bytes += p.length - compared;
        } else if p.source == capture::ZERO_SOURCE {
            seen.zeroed_pieces += 1;
            seen.zeroed_bytes += p.length;
        } else {
            seen.matched_pieces += 1;
            seen.matched_bytes += p.length;
        }
        done += p.length;
        progress(done, total);
    }
    Ok(seen)
}

#[tauri::command]
pub fn backup_resume(id: String, password: Option<String>) -> Result<String, String> {
    let jr: BackupJournal = journal_load(&id)?;
    let req = jr.request.clone();
    let perf = performance(&req.perf_mode, req.perf.clone(), &req.on_error)?;
    let split = split_bytes(req.split_mb)?;
    let partial = unfinished_file(Path::new(&jr.partial));
    if !partial.exists() {
        return Err("The incomplete archive is no longer there; it cannot be continued.".into());
    }
    if let Some(folder) = partial.parent() {
        crate::disks::authorize_path(&folder.to_string_lossy())?;
    }
    let id2 = id.clone();
    spawn("backup", format!("Continue backup {}", partial.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()), move || {
        run_backup(&id2, req, None, perf, split, Some((partial, password)))
    })
}

// ================================================================ archives

/// Unlocked archives' keys, by archive (base path, lower-case). Kept in memory only.
static UNLOCKED: Mutex<Option<HashMap<String, crypto::Keys>>> = Mutex::new(None);

fn archive_key(path: &Path) -> Result<String, String> {
    let (dir, base, _) = super::archive::base_of(path)?;
    Ok(dir.join(base).to_string_lossy().to_lowercase())
}

/// A failure to open or read a finished archive: its earlier pass is taken back, and the
/// message says so where that could not be done.
fn not_opened(path: &Path, why: String) -> String {
    match verification::failed_to_open(path, &why) {
        Ok(()) => why,
        Err(e) => format!("{why} Its earlier check result could not be taken back ({e}): run Check every chunk before restoring it."),
    }
}

/// Opens an archive for any use.
fn opened(path: &Path) -> Result<Archive, String> {
    let mut a = Archive::open(path).map_err(|e| not_opened(path, e))?;
    if !a.partial && a.completeness != Completeness::Complete {
        let found = format!("It was not whole. {}", a.problems.join(" "));
        let said = not_opened(path, found.clone());
        if said != found {
            a.problems.push(said);
        }
    }
    Ok(a)
}

/// Opens an archive with its keys if it was unlocked in this session.
pub fn open_archive(path: &Path, need_keys: bool) -> Result<Archive, String> {
    let mut a = opened(path)?;
    if a.header.encrypted() {
        let k = UNLOCKED.lock().unwrap().as_ref().and_then(|m| m.get(&archive_key(path).ok()?).cloned());
        match k {
            Some(k) => a.keys = Some(k),
            None if need_keys => return Err("The archive is encrypted. Unlock it first.".into()),
            None => {}
        }
        if !verification::authentic(&a) {
            not_opened(path, "Its authentication failed.".into());
        }
    }
    Ok(a)
}

#[derive(Serialize)]
pub struct ArchiveInfo {
    pub path: String,
    pub parts: Vec<(PathBuf, u64)>,
    pub size: u64,
    pub completeness: Completeness,
    pub missing_parts: Vec<u32>,
    pub problems: Vec<String>,
    pub partial: bool,
    pub version: String,
    pub archive_id: String,
    pub created: u64,
    pub encrypted: bool,
    pub unlocked: bool,
    pub key_slots: Vec<String>,
    pub chunk_size: u32,
    pub split: u64,
    pub public: Value,
    pub manifest: Option<Manifest>,
    pub results: Option<Value>,
    pub chunks: Option<u64>,
    pub original_bytes: Option<u64>,
    pub notes: Vec<String>,
    /// Why a disk or partition archive cannot be restored to a disk now. None when it
    /// can, when it holds files, or when it is still locked.
    pub restore_blocked: Option<String>,
}

fn info(path: &Path, a: &mut Archive) -> ArchiveInfo {
    let parts = a.parts_len();
    let mut notes = Vec::new();
    let unlocked = !a.locked();
    let manifest = if unlocked {
        match a.manifest_raw().and_then(|r| serde_json::from_slice::<Manifest>(&r).map_err(|e| e.to_string())) {
            Ok(m) => Some(m),
            Err(e) => {
                notes.push(format!("The manifest cannot be read: {e}"));
                None
            }
        }
    } else {
        None
    };
    let results = if unlocked && a.trailer.is_some() { a.results_raw().ok().and_then(|r| serde_json::from_slice(&r).ok()) } else { None };
    if a.completeness == Completeness::Incomplete {
        notes.push("This archive is incomplete (interrupted, failed its check, or still being written). It is not a backup and cannot be restored to a disk; Salvage can recover data from it.".into());
    }
    if !a.header.encrypted() {
        notes.push("This archive is not encrypted: anyone with the file can read its data.".into());
    }
    let files = manifest.as_ref().is_some_and(|m| m.kind == "files");
    let restore_blocked = (unlocked && !files).then(|| verification::restorable(a).err()).flatten();
    ArchiveInfo {
        restore_blocked,
        path: path.display().to_string(),
        size: parts.iter().map(|p| p.1).sum(),
        parts,
        completeness: a.completeness.clone(),
        missing_parts: a.missing_parts.clone(),
        problems: a.problems.clone(),
        partial: a.partial,
        version: format!("{}.{}", a.header.major, a.header.minor),
        archive_id: vhd::hex(&a.header.archive_id),
        created: a.header.created,
        encrypted: a.header.encrypted(),
        unlocked,
        key_slots: a.header.slots.iter().map(|s| format!("{:?}", s.kind)).collect(),
        chunk_size: a.header.chunk_size,
        split: a.header.split,
        public: serde_json::from_slice(&a.header.public).unwrap_or(Value::Null),
        manifest,
        results,
        chunks: a.trailer.as_ref().map(|t| t.chunks),
        original_bytes: a.trailer.as_ref().map(|t| t.original_bytes),
        notes,
    }
}

#[tauri::command(async)]
pub fn archive_open(path: String) -> Result<ArchiveInfo, String> {
    let p = PathBuf::from(&path);
    let mut a = open_archive(&p, false)?;
    Ok(info(&p, &mut a))
}

/// Unlocks with the password or the recovery key; the keys stay in memory for this
/// session until `archive_lock`.
#[tauri::command(async)]
pub fn archive_unlock(path: String, secret: String, kind: String) -> Result<ArchiveInfo, String> {
    let secret = Zeroizing::new(secret);
    let p = PathBuf::from(&path);
    let mut a = opened(&p)?;
    if !a.header.encrypted() {
        return Ok(info(&p, &mut a));
    }
    let unlock = |a: &mut Archive| match kind.as_str() {
        "password" => a.unlock_password(&secret),
        "recovery" => a.unlock_recovery(&secret),
        _ => Err("Unknown unlock method.".to_string()),
    };
    if let Err(e) = unlock(&mut a) {
        // A damaged trailer must not keep the data from salvage. Restoring checks the
        // trailer again with these keys and refuses.
        if a.trailer.is_none() || !e.contains("trailer") {
            return Err(e);
        }
        not_opened(&p, e);
        a.ignore_trailer();
        unlock(&mut a)?;
    }
    let keys = a.keys.clone().ok_or("Unlocking failed.")?;
    UNLOCKED.lock().unwrap().get_or_insert_with(HashMap::new).insert(archive_key(&p)?, keys);
    Ok(info(&p, &mut a))
}

#[tauri::command]
pub fn archive_lock(path: String) -> Result<(), String> {
    if let Some(m) = UNLOCKED.lock().unwrap().as_mut() {
        m.remove(&archive_key(Path::new(&path))?);
    }
    Ok(())
}

/// "structure": framing, every record's checksum, the records' root hash, trailer and
/// (when unlocked) the header and trailer authentication. "chunks": also every chunk
/// authenticated, decompressed and hash-checked.
#[tauri::command]
pub fn archive_validate(path: String, level: String) -> Result<String, String> {
    let p = PathBuf::from(&path);
    let chunks = match level.as_str() {
        "structure" => false,
        "chunks" => true,
        _ => return Err("Unknown check.".into()),
    };
    let mut a = open_archive(&p, chunks)?;
    spawn("validate", format!("Check {}", p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()), move || {
        match a.completeness {
            Completeness::MissingParts => return Err(format!("Parts are missing: {:?}. {}", a.missing_parts, a.problems.join(" "))),
            Completeness::Incomplete if a.partial => return Err("The archive is incomplete: it has no valid trailer, so it is not a finished backup.".into()),
            // A finished name without a readable trailer goes on to the check, which records it.
            _ => {}
        }
        stage(if chunks { "Checking every chunk" } else { "Checking the structure" });
        let check = if chunks { Check::Chunks } else { Check::Structure };
        let r = verification::check(&mut a, check, &mut |d, t| progress(d, t), &cancelled)?;
        let image = a.manifest_raw().ok().and_then(|r| serde_json::from_slice::<Manifest>(&r).ok()).is_some_and(|m| m.kind != "files");
        let after = match verification::restorable(&mut a) {
            _ if !image => String::new(),
            Ok(()) => " It can be restored to a disk.".into(),
            Err(why) => format!(" Restore to a disk: {why}"),
        };
        Ok(json!({
            "level": level,
            "records": r.records,
            "chunks": r.chunks,
            "original": r.original,
            "authenticated": a.keys.is_some(),
            "after": after,
            "summary": if chunks {
                format!("Valid: {} records; all {} chunks authenticated, decompressed and matched their content hashes.", r.records, r.chunks)
            } else {
                format!("Structure valid: {} records, every record checksum, the records' root hash and the trailer match{}.", r.records,
                    if a.keys.is_some() { "; header and trailer authenticated" } else if a.header.encrypted() { " (unlock to also authenticate the header and trailer)" } else { "" })
            } + &after,
        }))
    })
}

#[tauri::command(async)]
pub fn archive_export_metadata(path: String, dest: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    let mut a = open_archive(&p, false)?;
    let i = info(&p, &mut a);
    let text = serde_json::to_string_pretty(&i).map_err(|e| e.to_string())?;
    backup_save_text(dest, text)
}

#[tauri::command(async)]
pub fn archive_files(path: String) -> Result<Vec<FileEntry>, String> {
    let mut a = open_archive(Path::new(&path), true)?;
    let m: Manifest = serde_json::from_slice(&a.manifest_raw()?).map_err(|e| e.to_string())?;
    if m.kind != "files" {
        return Err("This is a disk or partition archive: mount a partition to browse its files.".into());
    }
    Ok(m.files)
}

#[tauri::command]
pub fn archive_extract(path: String, wanted: Vec<String>, dest: String, overwrite: bool) -> Result<String, String> {
    let mut a = open_archive(Path::new(&path), true)?;
    if a.completeness != Completeness::Complete {
        return Err("Files can only be extracted from a complete archive.".into());
    }
    spawn("extract", format!("Extract to {dest}"), move || {
        let m: Manifest = serde_json::from_slice(&a.manifest_raw()?).map_err(|e| e.to_string())?;
        let idx = a.index()?;
        stage("Extracting");
        let r = files::extract(&mut a, &m.files, &idx, &wanted, Path::new(&dest), overwrite, &CANCEL, &mut |d, t| progress(d, t))?;
        Ok(serde_json::to_value(r).map_err(|e| e.to_string())?)
    })
}

/// Writes what can still be read from an archive into a new folder: never to a disk.
#[tauri::command]
pub fn archive_salvage(path: String, dest: String) -> Result<String, String> {
    let mut a = open_archive(Path::new(&path), true)?;
    spawn("salvage", format!("Salvage into {dest}"), move || {
        stage("Salvaging what can still be read");
        let r = salvage::salvage(&mut a, Path::new(&dest), &CANCEL, &mut |d, t| progress(d, t))?;
        let mut v = serde_json::to_value(&r).map_err(|e| e.to_string())?;
        v["summary"] = json!(format!(
            "Salvaged {} chunk(s) into {}. This data is unverified.{}",
            r.chunks,
            r.folder.display(),
            r.missing.map_or(" How much is missing cannot be told.".to_string(), |n| format!(" {n} chunk(s) are missing."))
        ));
        Ok(v)
    })
}

// ---------------------------------------------------------------- browse a partition

struct Mounted {
    /// Detached and deleted when dropped.
    #[allow(dead_code)]
    disk: vhd::TempDisk,
    root: String,
    archive: String,
    part: u16,
}

static MOUNT: Mutex<Option<Mounted>> = Mutex::new(None);

fn temp_folder() -> PathBuf {
    std::env::temp_dir().join("Dewako Storage Tool")
}

/// Restores one partition of an image archive into a temporary virtual disk, then
/// attaches that disk read-only so its files can be browsed and copied out. The
/// archive is never changed and no real disk is written.
#[tauri::command]
pub fn archive_mount(path: String, part: u16) -> Result<String, String> {
    if MOUNT.lock().unwrap().is_some() {
        return Err("A partition is already open for browsing. Close it first.".into());
    }
    let mut a = open_archive(Path::new(&path), true)?;
    spawn("mount", "Open a partition for browsing".into(), move || {
        let m: Manifest = serde_json::from_slice(&a.manifest_raw()?).map_err(|e| e.to_string())?;
        let p = m.part(part).ok_or("No such partition in the archive.")?.clone();
        if p.method == Method::Excluded {
            return Err("That partition is not in the archive.".into());
        }
        let kind = FsKind::from_name(&p.fs);
        if !matches!(kind, FsKind::Ntfs | FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 | FsKind::ExFat) {
            return Err(format!("{} partitions cannot be browsed; restore it instead.", p.fs));
        }
        let sector = m.source.logical_sector.max(512);
        let idx = a.index()?;
        let size = MIB + p.length.div_ceil(MIB) * MIB + 2 * MIB;
        stage("Making a temporary virtual disk");
        let mut td = vhd::TempDisk::create(&temp_folder(), size, sector as u32)?;
        let phys = td.vhd.as_mut().unwrap().attach(false, false)?;
        let own = td.vhd.as_ref().unwrap().number()?;
        crate::disks::take_own_disk(own)?;
        let dev = vhd::open_rw(&phys)?;
        crate::disks::authorize(&dev.file, own)?;
        let len = p.length / sector * sector;
        table::build::try_gpt(&dev, &[(MIB, len, table::BASIC_DATA)]).map_err(|e| format!("Writing the temporary disk's partition table failed: {e}"))?;
        let mut rw = restore::DevRw { dev: &dev, pos: 0 };
        crate::clone::finish(&mut rw, sector, dev.len(), Some(crate::clone::random_guid()), None).map_err(|e| e.to_string())?;
        let scope = Scope::Partitions { map: vec![Mapping { part, dest_offset: MIB, dest_length: len }] };
        let plan = restore::plan(&m, &idx, &scope, dev.len(), sector)?;
        stage("Restoring the partition into it");
        restore::execute(&mut a, &plan, &dev, 0, None, &mut |d, t| progress(d, t), &mut |_| {}, &CANCEL)?;
        let _ = crate::disks::reread(&dev.file);
        drop(dev);
        stage("Attaching it read-only");
        let v = td.vhd.as_mut().unwrap();
        v.detach()?;
        v.attach(true, false)?;
        let n = v.number()?;
        let mut root = String::new();
        for _ in 0..40 {
            if let Ok(d) = layout_disk(n) {
                if let Some(vol) = d["partitions"].as_array().into_iter().flatten().find(|q| q["offset"].as_u64() == Some(MIB)).and_then(|q| q["volume"].as_str()).filter(|s| !s.is_empty()) {
                    root = vol.to_string();
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if root.is_empty() {
            return Err("Windows did not list the partition on the temporary disk.".into());
        }
        // With automatic mounting off (a common setting), a new volume stays unmounted
        // until it has a mount point: give it a free letter, removed when closed.
        let letter = crate::disks::sys::unused_letter().ok_or("No free drive letter for the temporary volume.")?;
        let drive = format!("{letter}:\\");
        crate::disks::sys::add_mount(&drive, &root).map_err(|e| format!("Could not give the temporary volume a drive letter: {e}"))?;
        root = drive;
        // The volume appears before its file system is mounted: give it a moment.
        let mut readable = Err(String::new());
        for _ in 0..40 {
            readable = std::fs::read_dir(&root).map(|_| ()).map_err(|e| e.to_string());
            if readable.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if let Err(e) = readable {
            let _ = crate::disks::sys::remove_mount(&root);
            return Err(format!("Windows could not read the file system on the temporary disk ({e})."));
        }
        *MOUNT.lock().unwrap() = Some(Mounted { disk: td, root: root.clone(), archive: path.clone(), part });
        Ok(json!({ "root": root, "fs": p.fs, "label": p.label }))
    })
}

#[derive(Serialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub link: bool,
    pub size: u64,
    pub modified: i64,
}

fn mounted_root() -> Result<String, String> {
    MOUNT.lock().unwrap().as_ref().map(|m| m.root.clone()).ok_or_else(|| "No partition is open for browsing.".into())
}

fn inside(root: &str, p: &str) -> Result<(), String> {
    let rel = p.strip_prefix(root).ok_or("That path is outside the open partition.")?;
    if rel.split(['\\', '/']).any(|c| c == "..") {
        return Err("That path is outside the open partition.".into());
    }
    Ok(())
}

#[tauri::command(async)]
pub fn archive_browse(dir: String) -> Result<Vec<DirEntry>, String> {
    let root = mounted_root()?;
    let dir = if dir.is_empty() { root.clone() } else { dir };
    inside(&root, &dir)?;
    let mut out = Vec::new();
    for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        let Ok(md) = e.metadata() else { continue };
        use std::os::windows::fs::MetadataExt;
        let link = md.file_attributes() & 0x400 != 0;
        out.push(DirEntry {
            name: e.file_name().to_string_lossy().to_string(),
            path: e.path().to_string_lossy().to_string(),
            dir: md.is_dir(),
            link,
            size: if md.is_file() { md.len() } else { 0 },
            modified: md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64),
        });
    }
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

fn copy_tree(src: &Path, dest: &Path, overwrite: bool, done: &mut u64, skipped: &mut Vec<String>) -> Result<(), String> {
    if cancelled() {
        return Err("Cancelled.".into());
    }
    let md = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    use std::os::windows::fs::MetadataExt;
    if md.file_attributes() & 0x400 != 0 {
        skipped.push(format!("{}: a link, not followed", src.display()));
        return Ok(());
    }
    if md.is_dir() {
        std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        for e in std::fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            match files::safe_join(dest, &name) {
                Ok(d) => copy_tree(&e.path(), &d, overwrite, done, skipped)?,
                Err(m) => skipped.push(m),
            }
        }
    } else {
        if dest.exists() && !overwrite {
            skipped.push(format!("{}: already exists (not overwritten)", dest.display()));
            return Ok(());
        }
        let n = std::fs::copy(src, dest).map_err(|e| format!("{}: {e}", src.display()))?;
        *done += n;
        progress(*done, 0);
    }
    Ok(())
}

#[tauri::command]
pub fn archive_copy_out(items: Vec<String>, dest: String, overwrite: bool) -> Result<String, String> {
    let root = mounted_root()?;
    for i in &items {
        inside(&root, i)?;
    }
    spawn("extract", format!("Copy to {dest}"), move || {
        stage("Copying");
        let mut done = 0;
        let mut skipped = Vec::new();
        for i in &items {
            let name = Path::new(i).file_name().map(|n| n.to_string_lossy().to_string()).ok_or("Not a file.")?;
            let d = files::safe_join(Path::new(&dest), &name)?;
            copy_tree(Path::new(i), &d, overwrite, &mut done, &mut skipped)?;
        }
        Ok(json!({ "bytes": done, "skipped": skipped }))
    })
}

#[tauri::command]
pub fn archive_unmount() -> Result<(), String> {
    if BUSY.load(Relaxed) && backup_job().is_some_and(|j| j.kind == "extract" && j.running) {
        return Err("Wait for the copy to finish.".into());
    }
    if let Some(m) = MOUNT.lock().unwrap().take() {
        let _ = crate::disks::sys::remove_mount(&m.root);
        drop(m);
    }
    Ok(())
}

#[tauri::command]
pub fn archive_mounted() -> Option<Value> {
    MOUNT.lock().unwrap().as_ref().map(|m| json!({ "root": m.root, "archive": m.archive, "part": m.part }))
}

// ================================================================ restore

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RestoreRequest {
    pub archive: String,
    pub scope: Scope,
    pub target: u32,
    pub target_id: String,
    pub verify: bool,
    /// Give restored volumes free drive letters (Windows does not when its automatic
    /// mounting is off).
    #[serde(default)]
    pub assign_letters: bool,
}

#[derive(Serialize)]
pub struct PlanView {
    pub bytes: u64,
    pub chunks: usize,
    pub warnings: Vec<String>,
    pub patches: Vec<String>,
    pub finish_table: bool,
    pub target_model: String,
    pub target_size: u64,
    pub target_sector: u64,
    /// What will be overwritten on the destination.
    pub overwritten: Vec<String>,
    pub confirm: String,
}

fn confirm_phrase(req: &RestoreRequest) -> String {
    match req.scope {
        Scope::Partitions { .. } => format!("OVERWRITE DISK {}", req.target),
        _ => format!("ERASE DISK {}", req.target),
    }
}

/// Every safety check on the destination, against the disks as they are now.
fn check_target(req: &RestoreRequest, a: &Archive, m: &Manifest) -> Result<(Value, Vec<String>, Vec<String>), String> {
    let d = layout_disk(req.target)?;
    if d["responding"] == false {
        return Err("The destination is not responding.".into());
    }
    if req.target_id.is_empty() || d["id"] != req.target_id.as_str() {
        return Err("The destination disk changed. Refresh and choose it again.".into());
    }
    if d["readonly"].as_bool() != Some(false) {
        return Err("The destination disk is read-only.".into());
    }
    let parts = d["partitions"].as_array().cloned().unwrap_or_default();
    for p in a.paths() {
        if let Some((disk, _)) = disk_of(&p.to_string_lossy()) {
            if disk == req.target {
                return Err("The archive is on the destination disk. Restoring would overwrite the archive it reads from.".into());
            }
        }
    }
    let mut warnings = Vec::new();
    let mut over = Vec::new();
    let describe = |p: &Value| {
        format!(
            "partition {} ({} MB{}{}{})",
            p["number"],
            p["size"].as_u64().unwrap_or(0) >> 20,
            p["fs"].as_str().filter(|s| !s.is_empty()).map(|s| format!(", {s}")).unwrap_or_default(),
            p["letter"].as_str().filter(|s| !s.is_empty()).map(|s| format!(", {s}:")).unwrap_or_default(),
            p["label"].as_str().filter(|s| !s.is_empty()).map(|s| format!(" \"{s}\"")).unwrap_or_default()
        )
    };
    match &req.scope {
        Scope::Partitions { map } => {
            for x in map {
                let p = parts
                    .iter()
                    .find(|p| p["offset"].as_u64() == Some(x.dest_offset) && p["size"].as_u64() == Some(x.dest_length))
                    .ok_or("A chosen destination partition no longer exists as it was. Refresh and choose again.")?;
                if p["locked"].as_bool() != Some(false) {
                    return Err(format!("{} holds Windows or its boot files and cannot be overwritten.", describe(p)));
                }
                over.push(describe(p));
            }
        }
        _ => {
            if d["system"].as_bool() != Some(false) {
                return Err("The destination holds Windows or the boot files, so it cannot be overwritten.".into());
            }
            over = parts.iter().map(describe).collect();
            if over.is_empty() {
                over.push("the whole disk (it has no partitions now)".into());
            }
            if !m.source.table_id.is_empty() {
                if let Ok(dev) = crate::storage::engine::open_read(req.target) {
                    if table::read_table(&dev).is_ok_and(|t| t.disk_id.eq_ignore_ascii_case(&m.source.table_id)) {
                        warnings.push("The destination has the same disk ID as the backed-up disk: it may be that disk itself.".into());
                    }
                }
            }
            if let Scope::Disk { new_identity: false } | Scope::LayoutOnly { new_identity: false } = req.scope {
                warnings.push("Keeping the original disk ID: if the original disk is also connected, Windows keeps one of the two offline.".into());
            }
        }
    }
    Ok((d, warnings, over))
}

fn digest(plan: &RestorePlan) -> String {
    let mut h = blake3::Hasher::new();
    for w in &plan.writes {
        h.update(&w.dest.to_le_bytes());
        h.update(&w.entry.prelude.hash);
        h.update(&w.entry.prelude.length.to_le_bytes());
    }
    for (p, n, o, s, k) in &plan.patches {
        h.update(&p.to_le_bytes());
        h.update(&n.to_le_bytes());
        h.update(&o.to_le_bytes());
        h.update(&s.to_le_bytes());
        h.update(k.as_bytes());
    }
    for (o, l) in &plan.clear {
        h.update(&o.to_le_bytes());
        h.update(&l.to_le_bytes());
    }
    h.update(&[plan.finish_table as u8, plan.new_identity as u8]);
    h.finalize().to_hex().to_string()
}

/// The only way an archive reaches a restore to a disk: planning, starting and continuing
/// one all come through here, from the app, `dsb` and the recovery environment alike.
pub(super) fn load_for_restore(req: &RestoreRequest) -> Result<(Archive, Manifest, Vec<IndexEntry>), String> {
    let path = Path::new(&req.archive);
    let mut a = open_archive(path, true)?;
    verification::restorable(&mut a)?;
    let m: Manifest = a.manifest_raw().and_then(|r| serde_json::from_slice(&r).map_err(|e| format!("The manifest cannot be read: {e}"))).map_err(|e| not_opened(path, e))?;
    if m.kind == "files" {
        return Err("This archive holds files: extract them from the Archives screen.".into());
    }
    let idx = a.index().map_err(|e| not_opened(path, e))?;
    Ok((a, m, idx))
}

#[tauri::command(async)]
pub fn restore_plan(request: RestoreRequest) -> Result<PlanView, String> {
    let (a, m, idx) = load_for_restore(&request)?;
    let (d, mut warnings, over) = check_target(&request, &a, &m)?;
    let dev = crate::storage::engine::open_read(request.target)?;
    let plan = restore::plan(&m, &idx, &request.scope, dev.len(), dev.sector())?;
    warnings.extend(plan.warnings.clone());
    Ok(PlanView {
        bytes: plan.bytes + plan.fit.as_ref().map_or(0, |f| f.used),
        chunks: plan.writes.len() + plan.fit.as_ref().map_or(0, |f| idx.iter().filter(|e| e.prelude.part == f.part).count()),
        warnings,
        patches: plan.patches.iter().map(|(_, n, o, _, k)| format!("{k}: start moves from {} MB to {} MB; its boot sector is updated", o >> 20, n >> 20)).collect(),
        finish_table: plan.finish_table,
        target_model: d["model"].as_str().unwrap_or("").to_string(),
        target_size: dev.len(),
        target_sector: dev.sector(),
        overwritten: over,
        confirm: confirm_phrase(&request),
    })
}

#[tauri::command]
pub fn restore_start(request: RestoreRequest, confirm: String) -> Result<String, String> {
    if confirm.trim() != confirm_phrase(&request) {
        return Err(format!("Type {} exactly to confirm.", confirm_phrase(&request)));
    }
    // Checked now and again inside the job, just before writing.
    let (a, m, _) = load_for_restore(&request)?;
    check_target(&request, &a, &m)?;
    drop(a);
    let id = vhd::hex(&crypto::random::<6>());
    let title = format!("Restore to disk {}", request.target);
    spawn("restore", title, move || run_restore(&id, request, None))
}

#[tauri::command]
pub fn restore_resume(id: String) -> Result<String, String> {
    let jr: RestoreJournal = journal_load(&id)?;
    spawn("restore", format!("Continue restore to disk {}", jr.request.target), move || run_restore(&id, jr.request.clone(), Some(jr)))
}

/// Whether a disk whose app id is now `current` can be the destination of an interrupted
/// restore that started on `original`: the same hardware (serial and size), and a
/// partition table the restore itself may have left behind (the original one, none or a
/// zeroed one, or one of `written`: the table IDs the restore writes).
pub(crate) fn resumable_destination(original: &str, current: &str, written: &[&str]) -> bool {
    let split = |s: &str| s.rsplit_once('|').map(|(hw, t)| (hw.to_string(), t.to_string()));
    let (Some((hw0, t0)), Some((hw1, t1))) = (split(original), split(current)) else { return false };
    if hw0 != hw1 {
        return false;
    }
    t1.eq_ignore_ascii_case(&t0)
        || t1.chars().all(|c| c == '0')
        || written.iter().any(|w| !w.is_empty() && t1.eq_ignore_ascii_case(w))
}

pub(super) fn run_restore(id: &str, mut req: RestoreRequest, resume: Option<RestoreJournal>) -> Result<Value, String> {
    stage("Checking the archive and the destination");
    let (mut a, m, idx) = load_for_restore(&req)?;
    // Before the destination is looked at, let alone written: the archive is read through
    // once, so one that changed since it was checked is not half restored.
    stage("Checking the whole archive before writing");
    verification::before_writing(&mut a, &mut |d, t| progress(d, t), &cancelled)?;
    stage("Checking the destination");
    if let Some(j) = &resume {
        // The interrupted restore has already changed the destination's partition table,
        // so its id differs from the one chosen; accept only the changes it can have made.
        // The digest check and the read-back of written chunks below guard the rest.
        let current = layout_disk(req.target)?["id"].as_str().unwrap_or("").to_string();
        let written = [j.new_id.as_deref().unwrap_or(""), m.source.table_id.as_str()];
        if current != req.target_id {
            if !resumable_destination(&req.target_id, &current, &written) {
                return Err("The destination is not the disk the interrupted restore was writing to (another disk, or it was changed since). Start the restore again.".into());
            }
            req.target_id = current;
        }
    }
    let (d, warnings, _) = check_target(&req, &a, &m)?;
    for w in &warnings {
        note(w.clone());
    }
    let probe = crate::storage::engine::open_read(req.target)?;
    let plan = restore::plan(&m, &idx, &req.scope, probe.len(), probe.sector())?;
    drop(probe);
    if plan.fit.is_some() && resume.is_some() {
        return Err("A restore onto a smaller disk cannot be continued from where it stopped. Start it again from the Restore page.".into());
    }
    // A smaller destination: the shrinking partition is prepared first, before the
    // destination is touched, so a failure here changes nothing on it.
    // First choice: map the clusters while restoring, in one pass (`ntfsfit`); only a
    // layout that cannot be mapped with certainty goes through a temporary copy.
    let mut direct = None;
    let staged = match &plan.fit {
        Some(f) => {
            stage(&format!("Smaller disk: reading partition {}'s file table from the archive", f.number));
            let analysed = super::ntfsfit::analyze(&mut a, &idx, f)?;
            // For the integration checks: take the temporary-disk path on purpose.
            #[cfg(test)]
            let analysed = if std::env::var("GATE_NO_DIRECT").is_ok() { Err("forced by the test".to_string()) } else { analysed };
            match analysed {
                Ok(r) => {
                    note(format!(
                        "Partition {} is made smaller while restoring: {} MB of {} file(s) past the new end move below it.",
                        f.number,
                        r.moved_bytes() >> 20,
                        r.files_moved
                    ));
                    direct = Some(r);
                    None
                }
                Err(why) => {
                    note(format!("Partition {} cannot be made smaller while restoring ({why}); NTFS makes a temporary copy smaller instead.", f.number));
                    let folder = Path::new(&req.archive).parent().map(Path::to_path_buf).unwrap_or_else(temp_folder);
                    Some(stage_fit(&mut a, &m, &idx, f, &folder)?)
                }
            }
        }
        None => None,
    };
    let dg = digest(&plan);
    let new_id: Option<[u8; 16]> = match &resume {
        Some(j) => {
            if j.digest != dg {
                return Err("The archive or the destination changed since the restore was interrupted, so it cannot be continued safely. Start the restore again.".into());
            }
            j.new_id.as_ref().map(|h| {
                let mut b = [0u8; 16];
                for (i, c) in b.iter_mut().enumerate() {
                    *c = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap_or(0);
                }
                b
            })
        }
        None => plan.new_identity.then(crate::clone::random_guid),
    };
    let mut jr = RestoreJournal {
        kind: "restore".into(),
        id: id.into(),
        created: resume.as_ref().map_or(crate::journal::now(), |j| j.created),
        request: req.clone(),
        new_id: new_id.map(|b| vhd::hex(&b)),
        digest: dg,
        chunks_done: resume.as_ref().map_or(0, |j| j.chunks_done),
        target_model: d["model"].as_str().unwrap_or("").to_string(),
    };
    journal_save(id, &jr)?;
    // Unmount what will be overwritten; take a whole disk offline.
    stage("Unmounting the destination");
    let mut locks = Vec::new();
    let whole = !matches!(req.scope, Scope::Partitions { .. });
    for p in d["partitions"].as_array().into_iter().flatten() {
        let vol = p["volume"].as_str().unwrap_or("");
        let hit = match &req.scope {
            Scope::Partitions { map } => map.iter().any(|x| p["offset"].as_u64() == Some(x.dest_offset)),
            _ => true,
        };
        if hit && !vol.is_empty() {
            if !whole {
                // With automatic mounting off, a volume can be offline, and Windows then
                // refuses writes to its sectors even through the disk. Bring it online
                // so it can be unmounted and locked like any other.
                volume_online(vol);
            }
            locks.push(crate::disks::lock_volume(vol, true)?);
        }
    }
    let dev = crate::storage::engine::open_write(req.target)?;
    if whole {
        crate::disks::set_offline(&dev.file, true).map_err(|e| format!("Could not take the destination offline: {e}"))?;
    }
    let result = (|| -> Result<Value, String> {
        let first = jr.chunks_done.min(plan.writes.len());
        if first > 0 {
            stage("Checking what the interrupted restore wrote");
            restore::check_written(&plan, &dev, first, &CANCEL)?;
            note(format!("{first} chunks already on the destination were read back and matched; continuing after them."));
        }
        stage("Restoring");
        let mut done = restore::execute(&mut a, &plan, &dev, first, new_id, &mut |b, t| progress(b, t), &mut |n| {
            jr.chunks_done = n;
            let _ = journal_save(id, &jr);
        }, &CANCEL)?;
        note(format!("{} MB written.", done.written >> 20));
        if let (Some(r), Some(f)) = (&direct, &plan.fit) {
            stage(&format!("Restoring partition {} into {} MB", f.number, f.new_length >> 20));
            let w = super::ntfsfit::write(&mut a, &idx, f, r, &dev, req.verify, &mut |d, t| progress(d, t), &CANCEL)?;
            done.written += w;
            done.patched.insert(0, format!(
                "Partition {} was made smaller while restoring, from {} MB to {} MB ({} MB moved below the new end); the partitions after it moved up.",
                f.number,
                f.old_length >> 20,
                f.new_length >> 20,
                r.moved_bytes() >> 20
            ));
        }
        if let (Some(st), Some(f)) = (&staged, &plan.fit) {
            stage(&format!("Smaller disk: copying partition {} ({} MB) to the destination", f.number, f.new_length >> 20));
            let copied = copy_fit(st, &dev, f, req.verify)?;
            done.written += copied;
            done.patched.insert(0, format!(
                "Partition {} was made smaller to fit, from {} MB to {} MB; the partitions after it moved up.",
                f.number,
                f.old_length >> 20,
                f.new_length >> 20
            ));
            note(format!(
                "Partition {} was made smaller, from {} MB to {} MB, and {} MB of it copied{}.",
                f.number,
                f.old_length >> 20,
                f.new_length >> 20,
                copied >> 20,
                if req.verify { " and read back" } else { "" }
            ));
        }
        for p in &done.patched {
            note(p.clone());
        }
        let mut v = Value::Null;
        if req.verify {
            stage("Verifying the restored data");
            let ver = restore::verify(&m, &plan, &dev, &req.scope, &CANCEL, &mut |b, t| progress(b, t))?;
            note(ver.level.clone());
            v = serde_json::to_value(&ver).map_err(|e| e.to_string())?;
            if ver.level.starts_with("Verification FAILED") {
                return Err(format!("The restore finished but verification failed: {}", serde_json::to_string(&ver).unwrap_or_default()));
            }
        }
        Ok(json!({ "done": done, "verification": v, "warnings": warnings }))
    })();
    drop(locks);
    let _ = crate::disks::reread(&dev.file);
    if whole {
        let online = !crate::disks::must_stay_offline(req.target) && crate::disks::set_offline(&dev.file, false).is_ok();
        let _ = crate::disks::reread(&dev.file);
        if !online {
            note("Windows kept the destination offline (another disk may have the same ID). Bring it online in Disk Management.");
        }
    }
    crate::disks::forget(req.target);
    let mut r = result?;
    journal_delete(id);
    // Letters for the restored volumes, if asked; otherwise say what Windows did.
    let wanted: Vec<u64> = match &req.scope {
        Scope::Partitions { map } => map.iter().map(|x| x.dest_offset).collect(),
        _ => m.partitions.iter().filter(|p| p.method != Method::Excluded).map(|p| p.offset).collect(),
    };
    let mut letters = Vec::new();
    let mut unlettered = 0;
    for _ in 0..40 {
        let Ok(d) = layout_disk(req.target) else { break };
        let parts: Vec<Value> = d["partitions"].as_array().cloned().unwrap_or_default().into_iter().filter(|p| p["offset"].as_u64().is_some_and(|o| wanted.contains(&o))).collect();
        if parts.iter().all(|p| !p["volume"].as_str().unwrap_or("").is_empty()) || !whole {
            unlettered = 0;
            for p in parts {
                let vol = p["volume"].as_str().unwrap_or("").to_string();
                if vol.is_empty() || !p["letter"].as_str().unwrap_or("").is_empty() {
                    continue;
                }
                if req.assign_letters {
                    if let Some(l) = crate::disks::sys::unused_letter() {
                        let root = format!("{l}:\\");
                        match crate::disks::sys::add_mount(&root, &vol) {
                            Ok(()) => letters.push(format!("{l}: for the partition at {} MB", p["offset"].as_u64().unwrap_or(0) >> 20)),
                            Err(e) => note(format!("Could not give the partition at {} MB a letter: {e}", p["offset"].as_u64().unwrap_or(0) >> 20)),
                        }
                    }
                } else {
                    unlettered += 1;
                }
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    for l in &letters {
        note(format!("Drive letter {l}"));
    }
    if unlettered > 0 {
        note(format!("{unlettered} restored volume(s) have no drive letter (Windows' automatic mounting may be off on this PC). Assign letters in the Partitions tab or Disk Management."));
    }
    r["letters"] = json!(letters);
    Ok(r)
}

/// The shrinking partition of a restore onto a smaller disk, restored into a temporary
/// virtual disk and made smaller there by NTFS itself, ready to be copied.
struct Staged {
    // Dropped in this order: the volume lock, the device, then the virtual disk (deleted).
    _lock: std::fs::File,
    dev: crate::storage::device::Disk,
    _disk: vhd::TempDisk,
    /// Clusters in use, (first byte, bytes) from the partition start.
    extents: Vec<(u64, u64)>,
}

/// Restores the partition that has to shrink into a temporary virtual disk in `folder`
/// and shrinks its NTFS to the planned size. Nothing on the destination is touched.
fn stage_fit(a: &mut Archive, m: &Manifest, idx: &[IndexEntry], f: &restore::Fit, folder: &Path) -> Result<Staged, String> {
    let sector = m.source.logical_sector.max(512);
    if let Some(free) = free_space(folder) {
        let need = f.used + (1 << 30);
        if free < need {
            return Err(format!(
                "Fitting onto the smaller disk needs a working copy of about {} in {}, next to the archive; only {} is free there.",
                size_text(need),
                folder.display(),
                size_text(free)
            ));
        }
    }
    stage("Smaller disk: making a temporary virtual disk next to the archive");
    let size = MIB + f.old_length.div_ceil(MIB) * MIB + MIB;
    let mut td = vhd::TempDisk::create(folder, size, sector as u32)?;
    let phys = td.vhd.as_mut().unwrap().attach(false, false)?;
    let own = td.vhd.as_ref().unwrap().number()?;
    crate::disks::take_own_disk(own)?;
    let dev = vhd::open_rw(&phys)?;
    crate::disks::authorize(&dev.file, own)?;
    table::build::try_gpt(&dev, &[(MIB, f.old_length / sector * sector, table::BASIC_DATA)]).map_err(|e| format!("Writing the temporary disk's partition table failed: {e}"))?;
    let mut rw = restore::DevRw { dev: &dev, pos: 0 };
    crate::clone::finish(&mut rw, sector, dev.len(), Some(crate::clone::random_guid()), None).map_err(|e| e.to_string())?;
    let scope = Scope::Partitions { map: vec![Mapping { part: f.part, dest_offset: MIB, dest_length: f.old_length / sector * sector }] };
    let plan = restore::plan(m, idx, &scope, dev.len(), sector)?;
    stage(&format!("Smaller disk: restoring partition {} into the virtual disk", f.number));
    restore::execute(a, &plan, &dev, 0, None, &mut |d, t| progress(d, t), &mut |_| {}, &CANCEL)?;
    let _ = crate::disks::reread(&dev.file);
    drop(dev);
    let v = td.vhd.as_mut().unwrap();
    v.detach()?;
    v.attach(false, false)?;
    let n = v.number()?;
    crate::disks::take_own_disk(n)?;
    let mut volume = String::new();
    for _ in 0..80 {
        if let Ok(d) = layout_disk(n) {
            if let Some(vol) = d["partitions"].as_array().into_iter().flatten().find(|q| q["offset"].as_u64() == Some(MIB)).and_then(|q| q["volume"].as_str()).filter(|s| !s.is_empty()) {
                volume = vol.to_string();
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if volume.is_empty() {
        return Err("Windows did not mount the partition in the temporary virtual disk, so it could not be made smaller.".into());
    }
    volume_online(&volume);
    stage(&format!("Smaller disk: shrinking partition {} from {} MB to {} MB (NTFS moves files out of the way)", f.number, f.old_length >> 20, f.new_length >> 20));
    crate::volresize::shrink(&volume, f.new_length, &|t| stage(&format!("Smaller disk: {t}"))).map_err(|e| format!("Partition {} could not be made small enough: {e}", f.number))?;
    let (_, extents) = crate::volresize::used_extents(&volume)?;
    let lock = crate::disks::lock_volume(&volume, true)?;
    let phys = td.vhd.as_ref().unwrap().physical_path()?;
    let dev = vhd::open_rw(&phys)?;
    Ok(Staged { _lock: lock, dev, _disk: td, extents })
}

/// Copies the shrunk partition from the virtual disk to its place on the destination,
/// reading each piece back when `verify`, and updates its record of where it starts.
fn copy_fit(s: &Staged, dest: &dyn crate::storage::device::Device, f: &restore::Fit, verify: bool) -> Result<u64, String> {
    use crate::storage::device::Device;
    let piece = 8 * MIB;
    let mut pieces = Vec::new();
    // The used clusters, and the partition's last MiB, where NTFS keeps its backup boot sector.
    let tail = f.new_length.saturating_sub(MIB);
    for &(at, len) in s.extents.iter().chain(std::iter::once(&(tail, MIB))) {
        let end = (at + len).min(f.new_length);
        let mut x = at;
        while x < end {
            let n = piece.min(end - x);
            pieces.push((x, n));
            x += n;
        }
    }
    let total: u64 = pieces.iter().map(|p| p.1).sum();
    let mut done = 0;
    for (at, n) in pieces {
        if CANCEL.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("Cancelled. The destination is incomplete.".into());
        }
        let data = s.dev.read_vec(MIB + at, n as usize).map_err(|e| format!("Reading the temporary virtual disk failed: {e}"))?;
        let to = f.offset + at;
        dest.write_at(to, &data).map_err(|e| format!("Writing the destination at byte {to} ({} MB) failed: {e}.{}", to >> 20, crate::storage::device::hardware_hint(&e)))?;
        if verify {
            let back = dest.read_vec(to, n as usize).map_err(|e| format!("Reading the destination back failed: {e}"))?;
            if back != data {
                return Err(format!("Partition {} read back differently at byte {to}.", f.number));
            }
        }
        done += n;
        progress(done, total);
    }
    dest.flush().map_err(|e| e.to_string())?;
    crate::storage::fs::patch_start(dest, f.offset, MIB, f.new_length, FsKind::Ntfs)?;
    Ok(total)
}

/// IOCTL_VOLUME_ONLINE on a volume; harmless if it is online already.
fn volume_online(volume: &str) {
    use std::os::windows::fs::OpenOptionsExt;
    if let Ok(h) = std::fs::OpenOptions::new().read(true).write(true).share_mode(3).open(volume.trim_end_matches('\\')) {
        let _ = crate::disks::sys::ioctl(&h, 0x0056_C008, &[], 0);
    }
}

// ---------------------------------------------------------------- restore test

/// Restores the archive into a disposable virtual disk in `folder`, verifies it, and
/// deletes the virtual disk. A real disk is never written.
pub fn restore_test_run(a: &mut Archive, folder: &Path) -> Result<Value, String> {
    let mut started = None;
    let r = restore_test_into(a, folder, &mut started);
    // Only a test that got as far as restoring says anything about the archive: not one
    // that found no room, or could not make its virtual disk. A cancelled one stays
    // recorded as unfinished.
    if let Some(started) = started {
        match &r {
            Ok(_) => {
                if let Err(why) = started.record(a, Ok(())) {
                    note(why);
                }
            }
            // Where this cannot be saved the record goes on saying the test was started.
            Err(e) if !cancelled() => {
                let _ = started.record(a, Err(e));
            }
            Err(_) => {}
        }
    }
    r
}

/// The restore test itself. `started` is set once the archive's data is being restored.
fn restore_test_into(a: &mut Archive, folder: &Path, started: &mut Option<verification::Started>) -> Result<Value, String> {
    let m: Manifest = serde_json::from_slice(&a.manifest_raw()?).map_err(|e| e.to_string())?;
    let idx = a.index()?;
    if m.kind == "files" {
        stage("Restore test: extracting every file to a temporary folder");
        let dir = folder.join(format!("dewako-restore-test-{}", vhd::hex(&crypto::random::<6>())));
        *started = Some(verification::begin(a, Check::RestoreTest)?);
        let r = files::extract(a, &m.files, &idx, &[], &dir, false, &CANCEL, &mut |d, t| progress(d, t));
        let _ = std::fs::remove_dir_all(&dir);
        let r = r?;
        return Ok(json!({ "kind": "files", "files": r.files, "bytes": r.bytes, "skipped": r.skipped,
            "level": "Every file extracted; each chunk authenticated and hash-checked, and each file's length matched. The temporary copy was deleted." }));
    }
    let sector = m.source.logical_sector.max(512);
    let (scope, size) = if m.kind == "disk" {
        let need = m.partitions.iter().map(|p| p.offset + p.length).max().unwrap_or(0) + 34 * sector;
        (Scope::Disk { new_identity: true }, m.source.size.max(need))
    } else {
        let mut at = MIB;
        let mut map = Vec::new();
        for p in m.partitions.iter().filter(|p| p.method != Method::Excluded) {
            map.push(Mapping { part: p.index, dest_offset: at, dest_length: p.length });
            at += p.length.div_ceil(MIB) * MIB;
        }
        (Scope::Partitions { map }, at + MIB)
    };
    if let Some(free) = free_space(folder) {
        // A dynamic VHDX grows to what is written; allow for the data plus some room.
        let need: u64 = idx.iter().map(|e| u64::from(e.prelude.length)).sum::<u64>() + 256 * MIB;
        if free < need {
            return Err(format!("The restore test needs about {} free in {}; {} is free.", size_text(need), folder.display(), size_text(free)));
        }
    }
    stage("Restore test: making a disposable virtual disk");
    let mut td = vhd::TempDisk::create(folder, size, sector as u32)?;
    let phys = td.vhd.as_mut().unwrap().attach(false, false)?;
    let own = td.vhd.as_ref().unwrap().number()?;
    crate::disks::take_own_disk(own)?;
    let dev = vhd::open_rw(&phys)?;
    crate::disks::authorize(&dev.file, own)?;
    let plan = restore::plan(&m, &idx, &scope, dev.len(), dev.sector())?;
    stage("Restore test: restoring into the virtual disk");
    *started = Some(verification::begin(a, Check::RestoreTest)?);
    let t = Instant::now();
    let done = restore::execute(a, &plan, &dev, 0, plan.new_identity.then(crate::clone::random_guid), &mut |b, t| progress(b, t), &mut |_| {}, &CANCEL)?;
    let restore_ms = t.elapsed().as_millis() as u64;
    stage("Restore test: verifying");
    let ver = restore::verify(&m, &plan, &dev, &scope, &CANCEL, &mut |b, t| progress(b, t))?;
    drop(dev);
    drop(td);
    let ok = !ver.level.starts_with("Verification FAILED");
    note(format!("Restore test: {}", ver.level));
    if !ok {
        return Err(format!("The restore test failed: {}", serde_json::to_string(&ver).unwrap_or_default()));
    }
    Ok(json!({ "kind": m.kind, "written": done.written, "restore_ms": restore_ms, "verification": ver,
        "level": format!("{} The restore went into a disposable virtual disk, deleted afterwards.", ver.level) }))
}

#[tauri::command]
pub fn restore_test(path: String, folder: String) -> Result<String, String> {
    let mut a = open_archive(Path::new(&path), true)?;
    if a.completeness != Completeness::Complete {
        return Err("Only a complete archive can be tested.".into());
    }
    spawn("restore-test", "Restore test".into(), move || restore_test_run(&mut a, Path::new(&folder)))
}

/// Disks for the restore wizard, each with whether it may be a destination and why not.
#[tauri::command(async)]
pub fn restore_targets(archive: String) -> Value {
    let mut disks = backup_disks();
    let archive_disks: Vec<u32> = Archive::open(Path::new(&archive)).map(|a| a.paths().iter().filter_map(|p| disk_of(&p.to_string_lossy()).map(|d| d.0)).collect()).unwrap_or_default();
    for d in disks.as_array_mut().into_iter().flatten() {
        let n = d["number"].as_u64().unwrap_or(0) as u32;
        // Every reason, so a disk that both holds Windows and the archive says both.
        let mut reasons = Vec::new();
        if d["responding"] == false {
            reasons.push("not responding");
        }
        if d["readonly"].as_bool() != Some(false) {
            reasons.push("read-only");
        }
        if d["system"].as_bool() != Some(false) {
            reasons.push("holds Windows or its boot files");
        }
        if archive_disks.contains(&n) {
            reasons.push("holds the archive");
        }
        d["blocked"] = json!((!reasons.is_empty()).then(|| reasons.join("; ")));
    }
    disks
}

// ================================================================ benchmark

#[derive(Serialize)]
pub struct Bench {
    pub name: String,
    pub mb_s: f64,
    pub ratio: Option<f64>,
    pub note: String,
}

/// The data the benchmark compresses: up to 256 MiB read from the source disk, or, when
/// none is given or what was read is mostly empty (zeros measure nothing), a mixed
/// sample that is half text-like and half random. Says which in `label`.
fn sample_data(disk: Option<u32>) -> (Vec<u8>, Vec<Bench>, String) {
    let mut out = Vec::new();
    let size = 256 * MIB as usize;
    let mut why = String::new();
    if let Some(n) = disk {
        if let Ok(dev) = crate::storage::engine::open_read(n) {
            let mut buf = vec![0u8; size];
            let start = dev.len().min(4 << 30) / 2 / MIB * MIB;
            let t = Instant::now();
            let mut got = 0;
            while got < size && t.elapsed() < Duration::from_secs(8) {
                let k = (4 * MIB as usize).min(size - got);
                if dev.read_at(start + got as u64, &mut buf[got..got + k]).is_err() {
                    break;
                }
                got += k;
            }
            let s = t.elapsed().as_secs_f64();
            if got > 0 {
                buf.truncate(got);
                let virt = layout_disk(n).map(|d| crate::disks::windows_model(&d).contains("Virtual Disk")).unwrap_or(false);
                let mut note = format!("{} MiB from the middle of the first 4 GiB; read only", got >> 20);
                if virt {
                    note.push_str("; a virtual disk, so reads may come from the host's file cache");
                }
                out.push(Bench { name: format!("Read from disk {n} (sequential, 4 MiB, one stream)"), mb_s: got as f64 / MIB as f64 / s, ratio: None, note });
                let blocks = buf.chunks(4096).count().max(1);
                let empty = buf.chunks(4096).filter(|b| b.iter().all(|&x| x == 0)).count();
                if empty * 2 < blocks {
                    let label = format!("data read from disk {n} ({}% empty blocks)", empty * 100 / blocks);
                    return (buf, out, label);
                }
                why = format!(" (the area read from disk {n} was {}% empty, which measures nothing)", empty * 100 / blocks);
            }
        }
    }
    // Mixed sample: half compressible text-like data, half random.
    let mut x = 0x9E37_79B9u64;
    let words = b"the quick brown fox jumps over the lazy dog backup archive sector cluster ";
    let mut buf = Vec::with_capacity(size);
    while buf.len() < size / 2 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let w = (x % 10) as usize * 7;
        buf.extend_from_slice(&words[w..w + 7]);
    }
    while buf.len() < size {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        buf.extend_from_slice(&x.to_le_bytes());
    }
    (buf, out, format!("a mixed sample, half text-like and half random{why}"))
}

/// Measures, on this computer: reading the source, each compression setting (one
/// thread and all threads), encryption, hashing, the key derivation, and optionally
/// writing a temporary file in the destination folder (deleted afterwards).
#[tauri::command(async)]
pub fn backup_benchmark(disk: Option<u32>, write_folder: Option<String>) -> Result<Vec<Bench>, String> {
    let (data, mut out, label) = sample_data(disk);
    let chunk = 4 * MIB as usize;
    let chunks: Vec<&[u8]> = data.chunks(chunk).collect();
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    let settings = [
        ("LZ4", Compression { algorithm: super::codec::Algorithm::Lz4, level: 0, skip_random: false }),
        ("Zstandard 1", Compression { algorithm: super::codec::Algorithm::Zstd, level: 1, skip_random: false }),
        ("Zstandard 3", Compression { algorithm: super::codec::Algorithm::Zstd, level: 3, skip_random: false }),
        ("Zstandard 9", Compression { algorithm: super::codec::Algorithm::Zstd, level: 9, skip_random: false }),
        ("Zstandard 19 (high)", Compression { algorithm: super::codec::Algorithm::Zstd, level: 19, skip_random: false }),
    ];
    for (name, c) in settings {
        // Level 19 is slow: four chunks spread over the sample, so it sees the same mix.
        let sample: Vec<&[u8]> = if c.level >= 19 { chunks.iter().step_by((chunks.len() / 4).max(1)).take(4).copied().collect() } else { chunks.clone() };
        let bytes: usize = sample.iter().map(|c| c.len()).sum();
        let t = Instant::now();
        let stored: usize = sample.iter().map(|d| super::codec::encode(d, &c).1.len()).sum();
        let one = bytes as f64 / MIB as f64 / t.elapsed().as_secs_f64();
        let ratio = (stored > 0).then(|| bytes as f64 / stored as f64);
        out.push(Bench { name: format!("{name}, one thread"), mb_s: one, ratio, note: format!("{} MiB of {label}", bytes >> 20) });
        let t = Instant::now();
        std::thread::scope(|s| {
            for part in sample.chunks(sample.len().div_ceil(cpus).max(1)) {
                s.spawn(move || {
                    for d in part {
                        std::hint::black_box(super::codec::encode(d, &c));
                    }
                });
            }
        });
        out.push(Bench { name: format!("{name}, {cpus} threads"), mb_s: bytes as f64 / MIB as f64 / t.elapsed().as_secs_f64(), ratio: None, note: String::new() });
    }
    let key = crypto::new_key();
    let t = Instant::now();
    for (i, d) in chunks.iter().enumerate() {
        std::hint::black_box(crypto::seal(&key, &(i as u64).to_le_bytes(), d));
    }
    out.push(Bench { name: "XChaCha20-Poly1305 encryption, one thread".into(), mb_s: data.len() as f64 / MIB as f64 / t.elapsed().as_secs_f64(), ratio: None, note: String::new() });
    let t = Instant::now();
    for d in &chunks {
        std::hint::black_box(blake3::hash(d));
    }
    out.push(Bench { name: "BLAKE3 hashing, one thread".into(), mb_s: data.len() as f64 / MIB as f64 / t.elapsed().as_secs_f64(), ratio: None, note: String::new() });
    let t = Instant::now();
    let _ = crypto::password_key("benchmark", &[7; 32], crypto::Kdf::DEFAULT)?;
    out.push(Bench { name: "Argon2id key derivation (256 MiB, 3 passes, 4 lanes)".into(), mb_s: 0.0, ratio: None, note: format!("{} ms per unlock", t.elapsed().as_millis()) });
    if let Some(f) = write_folder.filter(|f| !f.is_empty()) {
        use std::io::Write;
        // At most half the free space, and at least 64 MiB to mean anything.
        let free = free_space(Path::new(&f)).unwrap_or(0);
        let len = data.len().min((free / 2 / (4 * MIB)) as usize * 4 * MIB as usize);
        if len < 64 * MIB as usize {
            out.push(Bench { name: format!("Write to {f}"), mb_s: 0.0, ratio: None, note: format!("not measured: {} MiB free there; at least 128 MiB is needed", free >> 20) });
        } else {
            let p = Path::new(&f).join(format!("dewako-benchmark-{}.tmp", vhd::hex(&crypto::random::<4>())));
            let r = (|| -> std::io::Result<f64> {
                let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&p)?;
                let t = Instant::now();
                for d in data[..len].chunks(chunk) {
                    file.write_all(d)?;
                }
                file.sync_all()?;
                Ok(len as f64 / MIB as f64 / t.elapsed().as_secs_f64())
            })();
            let _ = std::fs::remove_file(&p);
            match r {
                Ok(v) => out.push(Bench { name: format!("Write to {f} (then flushed)"), mb_s: v, ratio: None, note: format!("{} MiB temporary file, deleted", len >> 20) }),
                Err(e) => out.push(Bench { name: format!("Write to {f}"), mb_s: 0.0, ratio: None, note: format!("failed: {e}") }),
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::device::Memory;

    /// Three pieces of 64 KiB: data, a stretch stored as zeros on purpose, data. The source's
    /// real bytes under the zeroed stretch differ from zeros, as the snapshot's own storage does.
    fn readback_fixture() -> (Arc<Memory>, Vec<capture::Extent>, Vec<IndexEntry>) {
        use crate::backup::format::Prelude;
        const P: usize = 64 * 1024;
        let source = Arc::new(Memory::new(3 * P as u64, 512));
        {
            let mut d = source.data.lock().unwrap();
            for (i, b) in d.iter_mut().enumerate() {
                *b = ((i.wrapping_mul(2654435761) >> 13) as u8) | 1; // never zero
            }
        }
        let snap = source.snapshot();
        let piece = |i: usize, zero: bool| capture::Extent { offset: (i * P) as u64, length: P as u64, part: 0, source: if zero { capture::ZERO_SOURCE } else { 1 }, source_offset: (i * P) as u64 };
        let pieces = vec![piece(0, false), piece(1, true), piece(2, false)];
        let index = pieces
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let data: Vec<u8> = if p.source == capture::ZERO_SOURCE { vec![0; P] } else { snap[i * P..(i + 1) * P].to_vec() };
                IndexEntry { seq: i as u64, at: 0, record_len: 0, stored_len: 0, prelude: Prelude { source: p.offset, object_offset: 0, length: P as u32, encoding: 0, part: 0, hash: *blake3::hash(&data).as_bytes() } }
            })
            .collect();
        (source, pieces, index)
    }

    fn readback_opener(source: &Arc<Memory>) -> Opener {
        struct Shared(Arc<Memory>);
        impl Device for Shared {
            fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> {
                self.0.read_at(o, b)
            }
            fn write_at(&self, _: u64, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::Error::other("read only"))
            }
            fn flush(&self) -> std::io::Result<()> {
                Ok(())
            }
            fn len(&self) -> u64 {
                self.0.len()
            }
            fn sector(&self) -> u64 {
                512
            }
        }
        let source = source.clone();
        Arc::new(move |i| {
            if i == capture::ZERO_SOURCE {
                Ok(Box::new(capture::ZeroDevice { length: u64::MAX, sector: 512 }) as Box<dyn Device>)
            } else {
                Ok(Box::new(Shared(source.clone())) as Box<dyn Device>)
            }
        })
    }

    /// The model an archive records for its source is what Windows reported, not a name shown on screens.
    #[test]
    fn an_archive_records_the_windows_model_of_its_source_never_a_nickname() {
        let disk = json!({"number": 3, "model": "Travel drive", "windows_model": "JMS 578"});
        assert_eq!(source_model(&disk), "JMS 578");
        // An entry that does not carry it records nothing rather than the shown name.
        assert_eq!(source_model(&json!({"number": 3, "model": "Travel drive"})), "");
    }

    #[test]
    fn read_back_passes_when_only_the_zeroed_stretch_differs_and_fails_on_any_other_byte() {
        let (source, pieces, index) = readback_fixture();
        let open = readback_opener(&source);
        let total = pieces.iter().map(|p| p.length).sum();
        // The source under the zeroed stretch holds other bytes than zeros: nothing is compared there.
        read_back(&index, &pieces, &open, &[], &[], total).unwrap();
        // One changed byte anywhere in a data piece is found, and reported at its piece.
        for (position, piece_offset) in [(0usize, 0u64), (65535, 0), (2 * 65536, 2 * 65536), (3 * 65536 - 1, 2 * 65536)] {
            let before = source.data.lock().unwrap()[position];
            source.data.lock().unwrap()[position] ^= 0x40;
            let e = read_back(&index, &pieces, &open, &[], &[], total).unwrap_err();
            assert!(e.contains(&format!("byte {piece_offset} ")), "{e}");
            source.data.lock().unwrap()[position] = before;
        }
        read_back(&index, &pieces, &open, &[], &[], total).unwrap();
    }

    /// Like `readback_opener`, but a read that touches `broken` (offsets of the source) fails.
    fn readback_opener_failing(source: &Arc<Memory>, broken: (u64, u64)) -> Opener {
        struct Flaky(Arc<Memory>, (u64, u64));
        impl Device for Flaky {
            fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> {
                if o < self.1 .0 + self.1 .1 && self.1 .0 < o + b.len() as u64 {
                    return Err(std::io::Error::other("unreadable"));
                }
                self.0.read_at(o, b)
            }
            fn write_at(&self, _: u64, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::Error::other("read only"))
            }
            fn flush(&self) -> std::io::Result<()> {
                Ok(())
            }
            fn len(&self) -> u64 {
                self.0.len()
            }
            fn sector(&self) -> u64 {
                512
            }
        }
        let source = source.clone();
        Arc::new(move |i| {
            if i == capture::ZERO_SOURCE {
                Ok(Box::new(capture::ZeroDevice { length: u64::MAX, sector: 512 }) as Box<dyn Device>)
            } else {
                Ok(Box::new(Flaky(source.clone(), broken)) as Box<dyn Device>)
            }
        })
    }

    /// A read-back that compared everything says so, with what it compared; one that did not
    /// never says that every chunk matched.
    #[test]
    fn a_complete_read_back_claims_every_chunk_matched_and_counts_them() {
        const P: u64 = 64 * 1024;
        let (source, pieces, index) = readback_fixture();
        let open = readback_opener(&source);
        let total = pieces.iter().map(|p| p.length).sum();
        // With a stretch stored as zeros: two matched the source, one was compared with zeros.
        let rb = read_back(&index, &pieces, &open, &[], &[], total).unwrap();
        assert_eq!((rb.pieces, rb.matched_pieces, rb.zeroed_pieces, rb.partial_pieces, rb.listed_bytes), (3, 2, 1, 0, 0));
        assert_eq!((rb.bytes, rb.matched_bytes, rb.zeroed_bytes), (3 * P, 2 * P, P));
        assert!(rb.complete());
        let t = rb.text();
        assert!(t.starts_with("every chunk's content matched the source") && t.contains("except the listed exclusions") && t.contains("compared with zeros, not with the source"), "{t}");
        assert!(!t.contains("NOT every byte"), "{t}");
        // Without one: every chunk matched, and nothing is excepted.
        let (data_pieces, data_index): (Vec<_>, Vec<_>) = pieces.iter().zip(index.iter()).enumerate().filter(|(i, _)| *i != 1).map(|(_, (p, e))| (*p, *e)).unzip();
        let rb = read_back(&data_index, &data_pieces, &open, &[], &[], 2 * P).unwrap();
        assert_eq!((rb.pieces, rb.matched_pieces, rb.zeroed_pieces), (2, 2, 0));
        let t = rb.text();
        assert!(t.starts_with("every chunk's content matched the source") && !t.contains("except") && !t.contains("NOT every byte"), "{t}");
        // The numbers go to the result as they are.
        let j = json!(rb);
        assert_eq!((j["pieces"].as_u64(), j["matched_pieces"].as_u64(), j["partial_pieces"].as_u64(), j["listed_bytes"].as_u64()), (Some(2), Some(2), Some(0), Some(0)));
    }

    /// What the capture records for piece `i` when the stretches `ranges` of it (place in the
    /// piece, length) could not be read: zeros there.
    fn stored_with_zeros(source: &Memory, index: &mut [IndexEntry], i: usize, ranges: &[(usize, usize)]) {
        const P: usize = 64 * 1024;
        let mut data = source.snapshot()[i * P..(i + 1) * P].to_vec();
        for &(at, length) in ranges {
            data[at..at + length].fill(0);
        }
        index[i].prelude.hash = *blake3::hash(&data).as_bytes();
    }

    /// The backup read it, the read-back cannot: nothing was compared there, so it is a failure.
    #[test]
    fn read_back_fails_when_what_the_backup_read_cannot_be_read_again() {
        const P: u64 = 64 * 1024;
        let (source, pieces, mut index) = readback_fixture();
        let total = pieces.iter().map(|p| p.length).sum();
        let open = readback_opener_failing(&source, (2 * P + 10, 20));
        let e = read_back(&index, &pieces, &open, &[], &[], total).unwrap_err();
        assert!(e.contains("could not read byte 131072 ") && e.contains("not verified"), "{e}");
        // A listed range in the same piece excuses its own bytes only, not the sector that fails.
        stored_with_zeros(&source, &mut index, 2, &[(4096, 512)]);
        let e = read_back(&index, &pieces, &open, &[(2 * P + 4096, 512)], &[], total).unwrap_err();
        assert!(e.contains("could not read byte 131072 "), "{e}");
    }

    /// The listed ranges are neither read nor compared; every other byte of their pieces is.
    #[test]
    fn read_back_compares_everything_outside_the_listed_ranges_and_never_calls_that_complete() {
        const P: u64 = 64 * 1024;
        let (source, pieces, mut index) = readback_fixture();
        let open = readback_opener(&source);
        let total = pieces.iter().map(|p| p.length).sum();
        // Two ranges in piece 0, listed out of order.
        stored_with_zeros(&source, &mut index, 0, &[(29_696, 512), (40_960, 512)]);
        let listed = [(40_960, 512), (29_696, 512)];
        let rb = read_back(&index, &pieces, &open, &listed, &[], total).unwrap();
        assert_eq!((rb.pieces, rb.matched_pieces, rb.zeroed_pieces, rb.partial_pieces), (3, 1, 1, 1), "{rb:?}");
        assert_eq!((rb.partial_bytes, rb.listed_bytes), (P, 1024));
        assert!(!rb.complete());
        let t = rb.text();
        assert!(t.starts_with("NOT every byte was compared") && t.contains("1024 byte(s)") && t.contains("not compared"), "{t}");
        assert!(!t.contains("every chunk's content matched"), "{t}");
        assert_eq!(json!(rb)["listed_bytes"].as_u64(), Some(1024));
        // Still unreadable there, or different there: the same result, as it is not looked at.
        let still_bad = readback_opener_failing(&source, (29_696, 512));
        assert_eq!(read_back(&index, &pieces, &still_bad, &listed, &[], total).unwrap(), rb);
        source.data.lock().unwrap()[29_700] ^= 0x40;
        assert_eq!(read_back(&index, &pieces, &open, &listed, &[], total).unwrap(), rb);
        // Any byte outside them that differs fails, right up to their edges.
        for position in [1000, 29_695, 30_208, 40_959, 41_472, 65_535] {
            source.data.lock().unwrap()[position] ^= 0x40;
            let e = read_back(&index, &pieces, &open, &listed, &[], total).unwrap_err();
            assert!(e.contains("difference at byte 0 "), "{position}: {e}");
            source.data.lock().unwrap()[position] ^= 0x40;
        }
    }

    /// A range that runs from one piece into the next is taken out of both.
    #[test]
    fn a_listed_range_across_two_pieces_counts_in_both() {
        const P: u64 = 64 * 1024;
        let (source, pieces, mut index) = readback_fixture();
        let open = readback_opener(&source);
        let total = pieces.iter().map(|p| p.length).sum();
        stored_with_zeros(&source, &mut index, 2, &[(0, 512)]);
        let rb = read_back(&index, &pieces, &open, &[(2 * P - 512, 1024)], &[], total).unwrap();
        assert_eq!((rb.matched_pieces, rb.zeroed_pieces, rb.partial_pieces, rb.listed_bytes), (1, 0, 2, 1024), "{rb:?}");
    }

    /// The capture splits a failed read down to sectors; so does the read-back, so a drive that
    /// answers only small requests does not fail it.
    #[test]
    fn read_back_splits_a_failed_read_as_the_capture_does() {
        struct SmallOnly(Arc<Memory>);
        impl Device for SmallOnly {
            fn read_at(&self, o: u64, b: &mut [u8]) -> std::io::Result<()> {
                if b.len() > 4096 {
                    return Err(std::io::Error::other("too long"));
                }
                self.0.read_at(o, b)
            }
            fn write_at(&self, _: u64, _: &[u8]) -> std::io::Result<()> {
                Err(std::io::Error::other("read only"))
            }
            fn flush(&self) -> std::io::Result<()> {
                Ok(())
            }
            fn len(&self) -> u64 {
                self.0.len()
            }
            fn sector(&self) -> u64 {
                512
            }
        }
        let (source, pieces, index) = readback_fixture();
        let total = pieces.iter().map(|p| p.length).sum();
        let shared = source.clone();
        let open: Opener = Arc::new(move |_| Ok(Box::new(SmallOnly(shared.clone())) as Box<dyn Device>));
        // Without the zeroed piece, which has no drive behind it.
        let (data_pieces, data_index): (Vec<_>, Vec<_>) = pieces.iter().zip(index.iter()).enumerate().filter(|(i, _)| *i != 1).map(|(_, (p, e))| (*p, *e)).unzip();
        let rb = read_back(&data_index, &data_pieces, &open, &[], &[], total).unwrap();
        assert_eq!((rb.matched_pieces, rb.partial_pieces), (2, 0));
        assert!(rb.complete());
    }

    /// The level in the result is the one reached, not the one asked for.
    #[test]
    fn the_verification_level_is_the_one_reached() {
        let full = ReadBack { pieces: 1, matched_pieces: 1, ..Default::default() };
        let partial = ReadBack { pieces: 1, partial_pieces: 1, ..Default::default() };
        assert_eq!(achieved_level("none", false, None), "none");
        assert_eq!(achieved_level("structure", false, None), "structure");
        assert_eq!(achieved_level("chunks", true, None), "chunks");
        assert_eq!(achieved_level("chunks", false, None), "structure");
        assert_eq!(achieved_level("readback", true, Some(&full)), "readback");
        assert_eq!(achieved_level("readback", true, Some(&partial)), "chunks (read-back incomplete)");
    }

    #[test]
    fn a_zeroed_stretch_is_read_back_as_zeros_so_a_wrong_archive_is_found() {
        let (source, pieces, mut index) = readback_fixture();
        let open = readback_opener(&source);
        let total = pieces.iter().map(|p| p.length).sum();
        // If the archive held anything but zeros for the stretch, read-back says so.
        index[1].prelude.hash = *blake3::hash(&vec![1u8; 65536]).as_bytes();
        let e = read_back(&index, &pieces, &open, &[], &[], total).unwrap_err();
        assert!(e.contains("byte 65536 "), "{e}");
    }

    #[test]
    fn an_interrupted_restore_resumes_only_on_its_own_destination() {
        let original = "|10737418240|AAAA0000BBBB1111CCCC2222DDDD3333";
        let new_id = "0123456789abcdef0123456789abcdef";
        let source = "FA02C2DD32D77E43A10DF57CEC903A1B";
        // The table the restore wrote (new or the source's), a cleared one, or the old one.
        assert!(resumable_destination(original, "|10737418240|0123456789ABCDEF0123456789ABCDEF", &[new_id, source]));
        assert!(resumable_destination(original, &format!("|10737418240|{source}"), &[new_id, source]));
        assert!(resumable_destination(original, "|10737418240|00000000", &[new_id, source]));
        assert!(resumable_destination(original, "|10737418240|", &[new_id, source]));
        assert!(resumable_destination(original, original, &[]));
        // Another disk, another size, or a table the restore did not write.
        assert!(!resumable_destination(original, "SER1|10737418240|00000000", &[new_id, source]));
        assert!(!resumable_destination(original, "|21474836480|00000000", &[new_id, source]));
        assert!(!resumable_destination(original, "|10737418240|99999999999999999999999999999999", &[new_id, source]));
        assert!(!resumable_destination(original, "|10737418240|1234ABCD", &["", ""]));
        assert!(!resumable_destination("garbage", "|10737418240|00000000", &[new_id]));
    }

    #[test]
    fn sizes_in_messages_never_round_to_zero() {
        assert_eq!(size_text(0), "0 MB");
        assert_eq!(size_text(1), "1 MB");
        assert_eq!(size_text(715_000_000), "715 MB");
        assert_eq!(size_text(9_999_000_000), "9999 MB");
        assert_eq!(size_text(12_500_000_000), "12 GB");
    }

    /// Plans a whole-disk backup of DEWAKO_PLAN_DISK in auto mode and prints how each
    /// partition would be captured. Reads only: an estimate makes no snapshot, takes no
    /// lock and writes nothing, so it may be pointed at a real disk.
    #[test]
    #[ignore]
    fn real_disk_plan() {
        let n: u32 = std::env::var("DEWAKO_PLAN_DISK").expect("set DEWAKO_PLAN_DISK").parse().unwrap();
        let src = SourceRequest {
            disk: n,
            disk_id: layout_disk(n).unwrap()["id"].as_str().unwrap_or("").to_string(),
            whole_disk: true,
            parts: vec![],
            excluded: vec![],
            method: "auto".into(),
            raw_allowed: true,
            live: "auto".into(),
            force_dismount: false,
        };
        let e = backup_estimate(Some(src), vec![], "auto".into(), None, "zeros".into()).expect("plan");
        for v in &e.volumes {
            println!("{:>14} {:2} {:6} {:9} {}", v.offset, v.letter, v.fs, v.mode, v.consistency);
        }
        println!("{} MB to read", e.bytes >> 20);
    }

    /// Only ever a virtual disk.
    fn virtual_disk(n: u32) -> Value {
        let d = layout_disk(n).unwrap();
        assert!(crate::disks::windows_model(&d).contains("Virtual Disk"), "refusing to run on {}: only a virtual disk may be used", crate::disks::windows_model(&d));
        d
    }

    fn wait_job() -> JobStatus {
        loop {
            let j = backup_job().unwrap();
            if !j.running {
                return j;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// A snapshot of an NTFS volume is not still: Windows writes to the files that hold the snapshot's
    /// own storage while it exists. This takes the snapshot the way a backup does, provokes ordinary
    /// writes to the volume, reads the snapshot again, and requires that no cluster that a backup
    /// captures changes unless it lies inside the exclusions found from the file table, and that no
    /// captured extent touches the exclusions. (Free clusters that the volume starts using are not
    /// captured, so their changing does not matter; they are counted.)
    /// `DEWAKO_BACKUP_DISK=n`, run from `app/src-tauri`, on a new virtual disk with an NTFS volume.
    #[test]
    #[ignore]
    fn real_vss_exclusion_covers_everything_that_changes() {
        const BLOCK: u64 = 4096;
        let n: u32 = crate::disks::test_disk("DEWAKO_BACKUP_DISK");
        let d = virtual_disk(n);
        let req = SourceRequest {
            disk: n,
            disk_id: d["id"].as_str().unwrap().into(),
            whole_disk: true,
            parts: vec![],
            excluded: vec![],
            method: "auto".into(),
            raw_allowed: true,
            live: "auto".into(),
            force_dismount: true,
        };
        let pr = prepare_disk(&req, true).unwrap();
        let part = pr.built.parts.iter().find(|p| p.fs == "NTFS").expect("an NTFS partition").clone();
        assert!(!part.exclusions.is_empty(), "a snapshot always has storage files; none were found: {part:?}");
        let zones: Vec<(u64, u64)> = part.exclusions.iter().map(|x| (x.offset, x.length)).collect();
        println!("{} exclusion(s), {} MiB: {}", zones.len(), zones.iter().map(|z| z.1).sum::<u64>() >> 20, part.exclusions.iter().map(|x| format!("{}+{}", x.offset >> 10, x.length >> 10)).collect::<Vec<_>>().join(" "));
        // What is captured never touches an excluded byte, and what is excluded is stored as zeros.
        let (mut data, mut zero) = (Vec::new(), Vec::new());
        for e in pr.built.extents.iter().filter(|e| e.part == part.index) {
            let rel = (e.offset - part.offset, e.length);
            if e.source == capture::ZERO_SOURCE {
                zero.push(rel);
            } else {
                assert!(capture::intersect(&[rel], &zones).is_empty(), "a captured extent {rel:?} touches an excluded range");
                data.push(rel);
            }
        }
        assert!(zero.iter().all(|z| capture::subtract(&[*z], &zones).is_empty()), "a zero extent lies outside the exclusions");
        // The snapshot, read before and after ordinary writes to the live volume.
        let snapshot = (pr.open)(1).unwrap();
        let length = part.length.min(snapshot.len()) / BLOCK * BLOCK;
        let read = |dev: &dyn Device| -> Vec<blake3::Hash> {
            let mut out = Vec::new();
            for m in 0..length / (1 << 20) {
                let chunk = dev.read_vec(m << 20, 1 << 20).unwrap();
                out.extend(chunk.chunks(BLOCK as usize).map(blake3::hash));
            }
            out
        };
        let before = read(snapshot.as_ref());
        let letter = part.letter.trim_end_matches(':').to_string();
        for i in 0..12 {
            std::fs::write(format!("{letter}:\\activity-{i}.bin"), vec![(i + 1) as u8; 512 * 1024]).unwrap();
            std::thread::sleep(Duration::from_millis(500));
        }
        std::thread::sleep(Duration::from_secs(6));
        let after = read(snapshot.as_ref());
        let changed: Vec<u64> = (0..before.len()).filter(|i| before[*i] != after[*i]).map(|i| i as u64 * BLOCK).collect();
        let outside: Vec<u64> = changed.iter().copied().filter(|b| !capture::subtract(&[(*b, BLOCK)], &zones).is_empty()).collect();
        let captured: Vec<u64> = outside.iter().copied().filter(|b| !capture::intersect(&[(*b, BLOCK)], &data).is_empty()).collect();
        println!("{} of {} clusters changed while the snapshot existed: {} inside the exclusions, {} outside them in space that is not captured, {} outside them in space that IS captured", changed.len(), before.len(), changed.len() - outside.len(), outside.len() - captured.len(), captured.len());
        assert!(captured.is_empty(), "captured clusters that changed but are not excluded (byte offset in the volume): {captured:?}");
    }

    /// The benchmark as the wizard runs it: reads (only) from the test VHD, and writes
    /// its temporary file into DEWAKO_BENCH_FOLDER, which must be on the test VHD too.
    #[test]
    #[ignore]
    fn real_benchmark() {
        let n: u32 = crate::disks::test_disk("DEWAKO_BACKUP_DISK");
        virtual_disk(n);
        let folder = std::env::var("DEWAKO_BENCH_FOLDER").expect("DEWAKO_BENCH_FOLDER");
        let (disk, _) = disk_of(&folder).expect("folder not on a disk");
        assert_eq!(disk, n, "the benchmark folder must be on the test disk");
        let t = Instant::now();
        let r = backup_benchmark(Some(n), Some(folder)).unwrap();
        for b in &r {
            println!("BENCH {:<60} {:>8.0} MB/s {:>8} {}", b.name, b.mb_s, b.ratio.map_or(String::new(), |x| format!("{x:.2}x")), b.note);
        }
        println!("BENCH total {:.1} s", t.elapsed().as_secs_f64());
    }

    /// Run as administrator with DEWAKO_BACKUP_DISK set to an attached test VHD:
    /// live backup (VSS for NTFS, locks for FAT/exFAT), encrypted with a recovery key,
    /// read-back verification and a restore test; then a real restore through the
    /// restore path into a fresh VHDX, a browse mount, and a files backup.
    #[test]
    #[ignore]
    fn real_backup_and_restore() {
        let n: u32 = crate::disks::test_disk("DEWAKO_BACKUP_DISK");
        let d = virtual_disk(n);
        let dir = std::env::temp_dir().join("dewako-backup-real");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("DEWAKO_JOURNAL_DIR", dir.join("journal")) };
        let archive = dir.join("real.dsb");
        let req = BackupRequest {
            kind: "disk".into(),
            source: Some(SourceRequest {
                disk: n,
                disk_id: d["id"].as_str().unwrap().into(),
                whole_disk: true,
                parts: vec![],
                excluded: vec![],
                method: "auto".into(),
                raw_allowed: true,
                live: "auto".into(),
                force_dismount: true,
            }),
            files: vec![],
            files_live: String::new(),
            destination: archive.display().to_string(),
            split_mb: 0,
            description: "real VHD test".into(),
            tags: vec!["test".into()],
            compression: Compression::RECOMMENDED,
            password: None,
            recovery_key: None,
            perf_mode: "auto".into(),
            perf: None,
            on_error: "stop".into(),
            verify: "readback".into(),
            restore_test: true,
            restore_test_folder: Some(dir.display().to_string()),
        };
        let perf = performance("auto", None, "stop").unwrap();
        println!("performance: {perf:?}");
        let rk = crypto::new_key();
        let rk_text = crypto::recovery_text(&rk);
        let secrets = Some(Secrets { password: Some(Zeroizing::new("correct horse battery".into())), recovery: Some(rk), kdf: crypto::Kdf::DEFAULT });
        let t = Instant::now();
        let r = run_backup("test-backup", req, secrets, perf, 0, None).unwrap();
        println!("BACKUP {:.1} s\n{}", t.elapsed().as_secs_f64(), serde_json::to_string_pretty(&r).unwrap());

        // Unlock with the recovery key, check every chunk.
        assert!(archive_unlock(archive.display().to_string(), "wrong".into(), "password".into()).is_err());
        let i = archive_unlock(archive.display().to_string(), rk_text, "recovery".into()).unwrap();
        assert!(i.unlocked && i.completeness == Completeness::Complete);
        archive_validate(archive.display().to_string(), "chunks".into()).unwrap();
        let j = wait_job();
        println!("VALIDATE {} ms: {:?}", j.elapsed_ms, j.result.as_ref().map(|r| r["summary"].clone()).or(j.error.map(Value::String)));
        assert!(j.finished);

        // Restore the whole disk into a fresh virtual disk, through the real path.
        let mut target = vhd::Vhd::create(&dir.join("target.vhdx"), d["size"].as_u64().unwrap() + 512 * MIB, 512).unwrap();
        target.attach(false, false).unwrap();
        let m = target.number().unwrap();
        let mut td = Value::Null;
        for _ in 0..40 {
            if let Ok(x) = layout_disk(m) {
                td = x;
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        virtual_disk(m);
        let rreq = RestoreRequest {
            archive: archive.display().to_string(),
            scope: Scope::Disk { new_identity: true },
            target: m,
            target_id: td["id"].as_str().unwrap().into(),
            verify: true,
            assign_letters: true,
        };
        let plan = restore_plan(rreq.clone()).unwrap();
        println!("PLAN {} MB, {} chunks, warnings {:?}, overwrites {:?}", plan.bytes >> 20, plan.chunks, plan.warnings, plan.overwritten);
        assert!(restore_start(rreq.clone(), "yes".into()).is_err(), "needs the exact phrase");
        let t = Instant::now();
        let rr = run_restore("test-restore", rreq, None).unwrap();
        println!("RESTORE {:.1} s\n{}", t.elapsed().as_secs_f64(), serde_json::to_string_pretty(&rr).unwrap());
        let mut after = Value::Null;
        for _ in 0..40 {
            after = layout_disk(m).unwrap();
            if after["partitions"].as_array().unwrap().iter().all(|p| !p["fs"].as_str().unwrap_or("").is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        for p in after["partitions"].as_array().unwrap() {
            if let Some(l) = p["letter"].as_str().filter(|l| !l.is_empty()) {
                let n = std::fs::read_dir(format!("{l}:\\")).map(|r| r.count()).unwrap_or(0);
                println!("  {l}: holds {n} top-level entries");
                let _ = crate::disks::sys::remove_mount(&format!("{l}:\\"));
            }
        }
        for p in after["partitions"].as_array().unwrap() {
            println!("  restored partition {} at {} MB: fs {} label {} volume {}", p["number"], p["offset"].as_u64().unwrap() >> 20, p["fs"], p["label"], p["volume"]);
        }
        drop(target);

        // Browse a partition from the image archive.
        let mi: Manifest = serde_json::from_value(serde_json::to_value(archive_open(archive.display().to_string()).unwrap().manifest.unwrap()).unwrap()).unwrap();
        let ntfs = mi.partitions.iter().find(|p| p.fs == "NTFS").unwrap().index;
        archive_mount(archive.display().to_string(), ntfs).unwrap();
        let j = wait_job();
        println!("MOUNT {} ms: {:?} {:?}", j.elapsed_ms, j.result, j.error);
        if j.finished {
            let list = archive_browse(String::new()).unwrap();
            println!("  root holds {} entries: {:?}", list.len(), list.iter().take(8).map(|e| &e.name).collect::<Vec<_>>());
            archive_unmount().unwrap();
        }

        // A files backup through VSS.
        let src = std::env::current_dir().unwrap().join("src").join("backup");
        let freq = BackupRequest {
            kind: "files".into(),
            source: None,
            files: vec![src.display().to_string()],
            files_live: "auto".into(),
            destination: dir.join("files.dsb").display().to_string(),
            verify: "chunks".into(),
            restore_test: true,
            restore_test_folder: Some(dir.display().to_string()),
            ..serde_json::from_value::<BackupRequest>(serde_json::to_value(BackupRequestDefaults::get()).unwrap()).unwrap()
        };
        let r = run_backup("test-files", freq, None, performance("balanced", None, "stop").unwrap(), 0, None).unwrap();
        println!("FILES\n{}", serde_json::to_string_pretty(&r["restore_test"]).unwrap());
        archive_lock(archive.display().to_string()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A live (VSS) backup of a disk with an NTFS, an exFAT and a FAT32 volume, read back and
    /// restored into a new virtual disk; then the restored volumes are checked as a person would
    /// use them: they mount, every file reads back the same as on the source, `chkdsk` finds no
    /// problem, and Windows can make and delete shadow copies of the restored NTFS volume, twice,
    /// with the volume still clean afterwards. `DEWAKO_BACKUP_DISK=n`, run from `app/src-tauri`.
    #[test]
    #[ignore]
    fn real_vss_backup_restore_validation() {
        let n: u32 = crate::disks::test_disk("DEWAKO_BACKUP_DISK");
        let d = virtual_disk(n);
        let dir = std::env::temp_dir().join("dewako-vss-validation");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("DEWAKO_JOURNAL_DIR", dir.join("journal")) };
        let archive = dir.join("live.dsb");
        let req = BackupRequest {
            kind: "disk".into(),
            source: Some(SourceRequest { disk: n, disk_id: d["id"].as_str().unwrap().into(), whole_disk: true, parts: vec![], excluded: vec![], method: "auto".into(), raw_allowed: true, live: "auto".into(), force_dismount: true }),
            files: vec![],
            files_live: String::new(),
            destination: archive.display().to_string(),
            split_mb: 0,
            description: "live backup validation".into(),
            tags: vec![],
            compression: Compression::RECOMMENDED,
            password: None,
            recovery_key: None,
            perf_mode: "auto".into(),
            perf: None,
            on_error: "stop".into(),
            verify: "readback".into(),
            restore_test: false,
            restore_test_folder: None,
        };
        let perf = performance("auto", None, "stop").unwrap();
        let r = run_backup("validation-backup", req, None, perf, 0, None).unwrap();
        let v = &r["verification"];
        println!("VERIFICATION {}", serde_json::to_string_pretty(v).unwrap());
        assert!(v["exclusions"].as_array().is_some_and(|e| !e.is_empty()), "the live image must list its exclusions");
        assert!(v["image"].as_str().unwrap().contains("not a sector-for-sector image"));
        let manifest: Manifest = serde_json::from_value(serde_json::to_value(archive_open(archive.display().to_string()).unwrap().manifest.unwrap()).unwrap()).unwrap();
        let ntfs_entry = manifest.partitions.iter().find(|p| p.fs == "NTFS").unwrap();
        assert!(!ntfs_entry.exclusions.is_empty() && ntfs_entry.consistency.contains("not a sector-for-sector image") && manifest.limitations.iter().any(|l| l.contains("not a sector-for-sector image")));
        println!("MANIFEST exclusions on the NTFS partition: {:?}", ntfs_entry.exclusions.iter().map(|x| (&x.what[..40.min(x.what.len())], x.offset, x.length)).collect::<Vec<_>>());
        // Restore into a new virtual disk.
        let mut target = vhd::Vhd::create(&dir.join("restored.vhdx"), d["size"].as_u64().unwrap() + 512 * MIB, 512).unwrap();
        target.attach(false, false).unwrap();
        let m = target.number().unwrap();
        let mut td = Value::Null;
        for _ in 0..40 {
            if let Ok(x) = layout_disk(m) {
                td = x;
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        virtual_disk(m);
        let rreq = RestoreRequest { archive: archive.display().to_string(), scope: Scope::Disk { new_identity: true }, target: m, target_id: td["id"].as_str().unwrap().into(), verify: true, assign_letters: true };
        let rr = run_restore("validation-restore", rreq, None).unwrap();
        println!("RESTORE verification: {}", rr["verification"]);
        let mut after = Value::Null;
        for _ in 0..80 {
            after = layout_disk(m).unwrap();
            if after["partitions"].as_array().unwrap().iter().filter(|p| p["type"] == "Basic" || p["type"] == "IFS").all(|p| !p["fs"].as_str().unwrap_or("").is_empty() && !p["letter"].as_str().unwrap_or("").is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        // Windows mounts the restored volumes a little later and, with automatic mounting off, gives them no
        // letters: wait for each volume, and give it a letter the way the app does.
        for p in after["partitions"].as_array().unwrap() {
            if p["type"] != "Basic" && p["type"] != "IFS" {
                continue;
            }
            let target_part = crate::native::Target { disk: m, number: p["number"].as_u64().unwrap() as u32, offset: p["offset"].as_u64().unwrap(), windows_id: after["windows_id"].as_str().unwrap_or("").to_string() };
            let mut found = None;
            for _ in 0..240 {
                found = crate::native::volume_on(&target_part);
                if found.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            let (volume, letters) = found.unwrap_or_else(|| panic!("Windows never mounted the restored partition {}", p["number"]));
            if letters.is_empty() {
                let free = crate::disks::sys::unused_letter().expect("a free drive letter");
                crate::disks::sys::add_mount(&format!("{free}:\\"), &volume).unwrap();
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        let after = layout_disk(m).unwrap();
        let source_now = layout_disk(n).unwrap();
        let by_fs = |layout: &Value, fs: &str| -> String {
            layout["partitions"].as_array().unwrap().iter().find(|p| p["fs"] == fs).and_then(|p| p["letter"].as_str()).unwrap_or("").trim_end_matches(':').to_string()
        };
        let check = |letter: &str| {
            let out = std::process::Command::new("chkdsk.exe").arg(format!("{letter}:")).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            assert!(out.status.success(), "chkdsk {letter}: exit {:?}: {text}", out.status.code());
            assert!(text.contains("found no problems"), "chkdsk {letter}: {text}");
        };
        for fs in ["NTFS", "exFAT", "FAT32"] {
            let (src, dst) = (by_fs(&source_now, fs), by_fs(&after, fs));
            assert!(!src.is_empty() && !dst.is_empty(), "{fs}: source letter {src:?}, restored letter {dst:?}");
            let (mut files, mut bad) = (0, 0);
            for e in std::fs::read_dir(format!("{src}:\\data")).unwrap().flatten() {
                let name = e.file_name();
                if name.to_string_lossy().starts_with("activity-") || name.to_string_lossy().starts_with("later") {
                    continue;
                }
                files += 1;
                let (a, b) = (std::fs::read(e.path()).unwrap(), std::fs::read(format!("{dst}:\\data\\{}", name.to_string_lossy())).unwrap_or_default());
                bad += usize::from(a != b);
            }
            check(&dst);
            println!("RESTORED {fs} {dst}: {files} files compared with the source, {bad} differ; chkdsk found no problems");
            assert!(files > 0 && bad == 0, "{fs}: {bad} of {files} files differ");
        }
        // Windows' shadow copy service on the restored NTFS volume: make and delete, twice.
        let dst = by_fs(&after, "NTFS");
        let volume = after["partitions"].as_array().unwrap().iter().find(|p| p["fs"] == "NTFS").and_then(|p| p["volume"].as_str()).unwrap().to_string();
        for cycle in 1..=2 {
            let shadow = vss::create(&volume).unwrap();
            let device = vss::open_device(&shadow.device, 512).unwrap();
            let boot = device.read_vec(0, 512).unwrap();
            assert_eq!(&boot[3..11], b"NTFS    ", "the snapshot of the restored volume does not hold the volume");
            let list = std::fs::read_dir(format!("{dst}:\\data")).unwrap().count();
            drop(device);
            drop(shadow); // deleted
            println!("SNAPSHOT CYCLE {cycle}: made, read ({list} files on the volume), deleted");
            check(&dst);
        }
        drop(target);
        println!("VALIDATION PASSED");
    }

    /// A fresh virtual disk, attached; its number once Windows lists it.
    fn fresh_vhd(path: &Path, size: u64, sector: u32) -> (vhd::Vhd, u32) {
        let mut v = vhd::Vhd::create(path, size, sector).unwrap();
        v.attach(false, false).unwrap();
        let n = v.number().unwrap();
        for _ in 0..40 {
            if layout_disk(n).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        virtual_disk(n);
        (v, n)
    }

    fn format_on(dev: &Disk, parts: &[(u64, u64, &str)]) {
        table::build::gpt(dev, &parts.iter().map(|(o, l, _)| (*o, *l, table::BASIC_DATA)).collect::<Vec<_>>());
        let mut rw = restore::DevRw { dev, pos: 0 };
        crate::clone::finish(&mut rw, dev.sector(), dev.len(), Some(crate::clone::random_guid()), None).unwrap();
        for (o, l, k) in parts {
            let plan = match *k {
                "NTFS" => crate::ntfs::ntfs(*l, *o, dev.sector(), "N4K", 0x1122_3344_5566_7788).unwrap(),
                _ => crate::fsformat::exfat(*l, *o, dev.sector(), "E4K", 0x1234_5678).unwrap(),
            };
            let mut rw = restore::DevRw { dev, pos: 0 };
            crate::fsformat::write(&mut rw, *o, &plan).unwrap();
        }
        dev.flush().unwrap();
    }

    /// 4K-sector disks, partition-into-partition restore at new offsets, and a restore
    /// cancelled midway then continued from its journal. Virtual disks only.
    #[test]
    #[ignore]
    fn real_4kn_partitions_and_resume() {
        let dir = std::env::temp_dir().join("dewako-backup-4kn");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("DEWAKO_JOURNAL_DIR", dir.join("journal")) };
        let (src_v, sn) = fresh_vhd(&dir.join("src4k.vhdx"), 1024 * MIB, 4096);
        {
            let dev = vhd::open_rw(&src_v.physical_path().unwrap()).unwrap();
            assert_eq!(dev.sector(), 4096);
            format_on(&dev, &[(MIB, 300 * MIB, "NTFS"), (400 * MIB, 300 * MIB, "exFAT")]);
            // Some data that does not compress, in the exFAT partition's free clusters.
            let mut x = 0x2545_F491u64;
            let noise: Vec<u8> = (0..64 * MIB).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x as u8 }).collect();
            dev.write_at(600 * MIB, &noise).unwrap();
            dev.flush().unwrap();
            let _ = crate::disks::reread(&dev.file);
        }
        std::thread::sleep(Duration::from_secs(1));
        let d = virtual_disk(sn);
        let archive = dir.join("4kn.dsb");
        let req = BackupRequest {
            kind: "disk".into(),
            source: Some(SourceRequest { disk: sn, disk_id: d["id"].as_str().unwrap().into(), whole_disk: true, parts: vec![], excluded: vec![], method: "every".into(), raw_allowed: true, live: "auto".into(), force_dismount: true }),
            destination: archive.display().to_string(),
            split_mb: 64,
            compression: Compression { algorithm: super::super::codec::Algorithm::Lz4, level: 0, skip_random: true },
            verify: "chunks".into(),
            ..serde_json::from_value::<BackupRequest>(BackupRequestDefaults::get()).unwrap()
        };
        let t = Instant::now();
        let r = run_backup("t4k", req, None, performance("auto", None, "stop").unwrap(), 64 * MIB, None).unwrap();
        println!("4KN BACKUP {:.1} s: {} parts, {}", t.elapsed().as_secs_f64(), r["paths"].as_array().unwrap().len(), r["verification"]);
        let i = archive_open(archive.display().to_string()).unwrap();
        let m = i.manifest.unwrap();
        assert_eq!(m.source.logical_sector, 4096);
        println!("  partitions: {:?}", m.partitions.iter().map(|p| (p.number, p.fs.clone(), p.method.clone(), p.fs_sector)).collect::<Vec<_>>());

        // Into a second 4Kn disk whose partitions sit elsewhere.
        let (dst_v, dn) = fresh_vhd(&dir.join("dst4k.vhdx"), 1200 * MIB, 4096);
        {
            let dev = vhd::open_rw(&dst_v.physical_path().unwrap()).unwrap();
            table::build::gpt(&dev, &[(3 * MIB, 320 * MIB, table::BASIC_DATA), (500 * MIB, 320 * MIB, table::BASIC_DATA)]);
            let mut rw = restore::DevRw { dev: &dev, pos: 0 };
            crate::clone::finish(&mut rw, 4096, dev.len(), Some(crate::clone::random_guid()), None).unwrap();
            let _ = crate::disks::reread(&dev.file);
        }
        std::thread::sleep(Duration::from_secs(1));
        let dd = virtual_disk(dn);
        let ntfs = m.partitions.iter().find(|p| p.fs == "NTFS").unwrap().index;
        let ex = m.partitions.iter().find(|p| p.fs == "exFAT").unwrap().index;
        let rreq = RestoreRequest {
            archive: archive.display().to_string(),
            scope: Scope::Partitions { map: vec![Mapping { part: ntfs, dest_offset: 3 * MIB, dest_length: 320 * MIB }, Mapping { part: ex, dest_offset: 500 * MIB, dest_length: 320 * MIB }] },
            target: dn,
            target_id: dd["id"].as_str().unwrap().into(),
            verify: true,
            assign_letters: false,
        };
        let plan = restore_plan(rreq.clone()).unwrap();
        println!("4KN PLAN {} MB; {:?}", plan.bytes >> 20, plan.patches);
        // Start, cancel partway, continue.
        restore_start(rreq.clone(), plan.confirm.clone()).unwrap();
        loop {
            let j = backup_job().unwrap();
            if j.done > 150 * MIB || !j.running {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        backup_job_cancel();
        let j = wait_job();
        println!("CANCELLED: finished={} cancelled={} error={:?}", j.finished, j.cancelled, j.error);
        let open = backup_interrupted();
        let rj = open.iter().find(|v| v["kind"] == "restore").expect("an interrupted restore is recorded");
        println!("  journal: {} chunks done", rj["chunks_done"]);
        restore_resume(rj["id"].as_str().unwrap().into()).unwrap();
        let j = wait_job();
        println!("RESUMED: finished={} error={:?}\n  log: {:?}", j.finished, j.error, j.log.iter().rev().take(6).collect::<Vec<_>>());
        assert!(j.finished);
        let ver = &j.result.as_ref().unwrap()["verification"];
        println!("  verification: {}", ver["level"]);
        assert!(ver["filesystems"].as_array().unwrap().iter().all(|f| f[2] == true));
        drop(dst_v);
        drop(src_v);
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct BackupRequestDefaults;
    impl BackupRequestDefaults {
        fn get() -> Value {
            json!({ "kind": "disk", "source": null, "destination": "", "split_mb": 0, "description": "", "tags": [],
                "compression": Compression::RECOMMENDED, "perf_mode": "balanced", "perf": null, "on_error": "stop",
                "verify": "chunks", "restore_test": false, "restore_test_folder": null })
        }
    }
}
