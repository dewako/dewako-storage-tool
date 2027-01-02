//! Whether an archive may be restored to a disk, and the record that says so.
//!
//! The result of checking an archive is kept beside it, in `NAME.dsb.verify`, never
//! inside it: checking does not change the archive. A record is tied to that archive's
//! header and trailer (the trailer holds the root hash of every record) and signed with
//! the archive's key when it is encrypted. An archive is restored to a disk only when its
//! record says every chunk passed and nothing has failed or been left unfinished since.
//! There is no override. Browsing, extracting and salvage do not come through here.
//!
//! A record that cannot be rewritten keeps what it said last. So "a check has started" is
//! written, and flushed, before anything is looked at, and where that cannot be done nothing
//! is checked and nothing is restored: an older pass must never outlive a failure.
//!
//! One program at a time works on a record: the app and `dsb` can be pointed at the same
//! backup. It is locked from before a check looks at anything until what it found is
//! written, so no result is ever written over one the writer did not see.
//!
//! An archive that is not encrypted has no key: its record is protected against damage
//! and mix-ups, not against someone who can rewrite files, who could as well rewrite the
//! archive itself.
use super::archive::{Archive, Completeness, ScanReport};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Check {
    /// Records, checksums, the root hash and the trailer.
    Structure,
    /// The structure, and every chunk authenticated, decompressed and hash-checked.
    Chunks,
    /// Restored into a disposable virtual disk (files: a folder) and validated there.
    RestoreTest,
}

impl Check {
    fn name(self) -> &'static str {
        if self == Check::RestoreTest { "restore test" } else { "check" }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Outcome {
    /// Started; stays if the check is cancelled or the program stops.
    Checking,
    Passed,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    outcome: Outcome,
    at: u64,
    detail: String,
    tool: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    format: u32,
    archive: String,
    header: String,
    /// Empty when the archive had no trailer: such a record never allows anything.
    trailer: String,
    checks: BTreeMap<Check, Entry>,
    mac: String,
}

enum Found {
    Nothing,
    Damaged,
    /// About another archive, or another version of this one.
    Other,
    /// The record, and whether its signature holds.
    Record(Record, bool),
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `NAME.dsb.verify`, beside the archive's first part.
pub fn record_path(a: &Archive) -> PathBuf {
    let first = a.paths().swap_remove(0);
    match super::archive::base_of(&first) {
        Ok((dir, base, _)) => dir.join(format!("{base}.verify")),
        Err(_) => PathBuf::from(format!("{}.verify", first.display())),
    }
}

fn blank(a: &Archive) -> Record {
    Record {
        format: 1,
        archive: hex(&a.header.archive_id),
        header: hex(blake3::hash(&a.header.encode()).as_bytes()),
        trailer: a.trailer.as_ref().map(|t| hex(blake3::hash(&t.encode()).as_bytes())).unwrap_or_default(),
        checks: BTreeMap::new(),
        mac: String::new(),
    }
}

/// None when the archive is encrypted and locked: nothing can be signed or trusted then.
fn signature(a: &Archive, r: &Record) -> Option<String> {
    let body = serde_json::to_vec(&Record { mac: String::new(), ..r.clone() }).ok()?;
    match (&a.keys, a.header.encrypted()) {
        (Some(k), true) => Some(hex(&k.mac(&body))),
        (None, true) => None,
        _ => Some(hex(blake3::hash(&body).as_bytes())),
    }
}

fn load(a: &Archive) -> Found {
    let now = blank(a);
    // An archive without a trailer is never allowed; its record only says what failed.
    let same = |r: &Record| r.archive == now.archive && r.header == now.header && (now.trailer.is_empty() || r.trailer == now.trailer);
    let r = match std::fs::read(record_path(a)) {
        Ok(text) => match serde_json::from_slice::<Record>(&text) {
            Ok(r) if r.format == 1 => r,
            _ => return Found::Damaged,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Found::Nothing,
        Err(_) => return Found::Damaged,
    };
    if !same(&r) {
        return Found::Other;
    }
    let trusted = signature(a, &r).is_some_and(|s| s == r.mac);
    Found::Record(r, trusted)
}

/// Beside the record: the backup did not open, or not whole. It is a file of its own, which
/// needs no lock, so a check that had already started cannot write over it; only the start
/// of a later check of every chunk removes it.
fn flag_path(record: &Path) -> PathBuf {
    PathBuf::from(format!("{}.failed", record.display()))
}

/// Takes back the pass of a finished backup that could not be opened, or not whole: a
/// failure that may not show again the next time is still a failure. `path` is any file
/// name of the backup. Without a record there is nothing to take back.
pub fn failed_to_open(path: &Path, why: &str) -> Result<(), String> {
    let (folder, base, partial) = super::archive::base_of(path)?;
    let record = folder.join(format!("{base}.verify"));
    if partial || !record.is_file() {
        return Ok(());
    }
    let flag = flag_path(&record);
    authorize(&flag)?;
    std::fs::File::create(&flag).and_then(|mut f| f.write_all(sentence(why).as_bytes()).and_then(|()| f.sync_all())).map_err(|e| e.to_string())
}

/// Whether an encrypted archive's header and trailer still authenticate under its keys.
pub fn authentic(a: &Archive) -> bool {
    match (&a.keys, &a.trailer, a.header.encrypted()) {
        (Some(k), Some(t), true) => k.mac(&a.header.authenticated()) == a.header.mac && k.mac(&t.body()) == t.mac,
        _ => true,
    }
}

/// Why nothing is checked or restored where the record cannot be written.
fn cannot_save(a: &Archive, why: &str) -> String {
    let name = record_path(a).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    format!(
        "The result of a check cannot be saved beside this backup ({name}: {}), so it cannot be checked or restored from here. Copy the backup to a folder that can be written and check it there, or use Salvage.",
        why.trim_end_matches('.')
    )
}

/// A new file name beside the record, not shared with any other writer.
fn scratch(path: &Path) -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    PathBuf::from(format!("{}.{}-{}.tmp", path.display(), std::process::id(), N.fetch_add(1, Relaxed)))
}

fn authorize(path: &Path) -> Result<(), String> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    crate::disks::authorize_path(&folder.to_string_lossy())
}

/// Whether the record could be written now, without touching it.
fn writable(path: &Path) -> Result<(), String> {
    authorize(path)?;
    if path.exists() {
        std::fs::OpenOptions::new().write(true).open(path).map_err(|e| e.to_string())?;
    }
    let tmp = scratch(path);
    let made = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(b"?").and_then(|()| f.sync_all()));
    let _ = std::fs::remove_file(&tmp);
    made.map_err(|e| e.to_string())
}

/// Writes `text` as the record and makes sure it is what the disk now holds: to a new file
/// which is flushed, renamed over the old one, flushed again and read back.
fn save(path: &Path, text: &[u8]) -> Result<(), String> {
    authorize(path)?;
    let tmp = scratch(path);
    let written = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(text).and_then(|()| f.sync_all()))
        .and_then(|()| {
            // A virus scanner can hold the old record open for a moment.
            let mut done = std::fs::rename(&tmp, path);
            for _ in 0..5 {
                if done.is_ok() || path.is_dir() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                done = std::fs::rename(&tmp, path);
            }
            done
        })
        .and_then(|()| {
            let mut f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
            f.sync_all()?;
            let mut back = Vec::new();
            f.read_to_end(&mut back)?;
            if back == text { Ok(()) } else { Err(std::io::Error::other("it did not read back as written")) }
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(|e| e.to_string())
}

const BUSY: &str = "Another program is checking or restoring this backup. Wait for it to finish, then try again.";

/// The right to rewrite a record: a file beside it that no one else can open while this is
/// held, and that Windows removes when it is closed, however the program ends.
struct Lock(#[allow(dead_code)] std::fs::File);

fn lock(a: &Archive) -> Result<Lock, String> {
    let record = record_path(a);
    authorize(&record).map_err(|e| cannot_save(a, &e))?;
    let path = PathBuf::from(format!("{}.lock", record.display()));
    let mut how = std::fs::OpenOptions::new();
    how.write(true).create(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        how.share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    let mut tries = 0;
    loop {
        let e = match how.open(&path) {
            Ok(file) => return Ok(Lock(file)),
            Err(e) => e,
        };
        // A virus scanner can hold a file just made, or just removed, for a moment.
        tries += 1;
        if tries < 5 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        }
        // Held by someone: refused for sharing, or being removed as they let it go.
        let there = !matches!(std::fs::metadata(&path), Err(m) if m.kind() == std::io::ErrorKind::NotFound);
        return Err(match e.raw_os_error() {
            Some(32) => BUSY.into(),
            Some(5) if there => BUSY.into(),
            _ => cannot_save(a, &e.to_string()),
        });
    }
}

/// Puts one check's state into the archive's record. Only the holder of the lock calls it.
fn put(a: &Archive, check: Check, outcome: Outcome, detail: &str) -> Result<(), String> {
    // Without the key nothing can be signed, so a pass is never written. What is written
    // then (started, failed) only ever blocks.
    if a.locked() && outcome == Outcome::Passed {
        return Ok(());
    }
    let mut r = blank(a);
    if let Found::Record(old, trusted) = load(a) {
        // From a record that cannot be trusted only what speaks against the archive is kept.
        r.checks = old.checks.into_iter().filter(|(_, e)| trusted || e.outcome != Outcome::Passed).collect();
    }
    r.checks.insert(check, Entry { outcome, at: crate::journal::now(), detail: detail.into(), tool: super::TOOL.into() });
    // A check of every chunk covers the structure.
    if check == Check::Chunks && outcome == Outcome::Passed {
        r.checks.remove(&Check::Structure);
    }
    r.mac = signature(a, &r).unwrap_or_default();
    let text = serde_json::to_vec_pretty(&r).map_err(|e| e.to_string())?;
    save(&record_path(a), &text).map_err(|e| cannot_save(a, &e))
}

/// A check that has started, and the record locked for it. Dropped without an answer, the
/// record goes on saying that the check was started, which blocks.
pub struct Started {
    check: Check,
    /// What the record held before, to put back if the check turns out to say nothing: a
    /// cancelled read, or one without the key that found nothing wrong.
    before: Option<Vec<u8>>,
    _lock: Lock,
}

/// Marks a check as started, before it looks at anything. Until it is answered, the archive
/// is not restorable. Fails where the record cannot be written, or another program holds
/// it: the check must then not run, or what it found could be forgotten.
pub fn begin(a: &Archive, check: Check) -> Result<Started, String> {
    start(a, check, lock(a)?)
}

fn start(a: &Archive, check: Check, lock: Lock) -> Result<Started, String> {
    let before = match std::fs::read(record_path(a)) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(cannot_save(a, &e.to_string())),
    };
    put(a, check, Outcome::Checking, "")?;
    // This check reads everything again, so it answers an earlier failure to open. One seen
    // from here on is its own, and stays whatever this check finds.
    if check == Check::Chunks {
        match std::fs::remove_file(flag_path(&record_path(a))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(cannot_save(a, &e.to_string())),
            _ => {}
        }
    }
    Ok(Started { check, before, _lock: lock })
}

impl Started {
    /// Records how the check ended. Where it cannot be written, the record goes on saying
    /// that the check was started.
    pub fn record(self, a: &Archive, result: Result<(), &str>) -> Result<(), String> {
        match result {
            Ok(()) => put(a, self.check, Outcome::Passed, ""),
            Err(e) => put(a, self.check, Outcome::Failed, e),
        }
    }

    /// Puts back what was there before the check. Where that fails the record goes on
    /// saying "started", which blocks.
    fn withdraw(self, a: &Archive) -> Result<(), String> {
        let path = record_path(a);
        match &self.before {
            Some(text) => save(&path, text),
            None => std::fs::remove_file(&path).map_err(|e| e.to_string()),
        }
        .map_err(|e| cannot_save(a, &e))
    }
}

/// Checks the structure, or every chunk, and records the outcome. A cancelled check
/// stays recorded as unfinished. The archive itself is not changed.
pub fn check(a: &mut Archive, check: Check, progress: &mut dyn FnMut(u64, u64), cancelled: &dyn Fn() -> bool) -> Result<ScanReport, String> {
    let chunks = check == Check::Chunks;
    // A finished archive whose trailer no longer reads has failed, and that goes on record
    // like any other failure. Otherwise nothing can be checked: structure() says why.
    let lost_trailer = a.trailer.is_none() && !a.partial && a.completeness == Completeness::Incomplete;
    if (a.trailer.is_none() && !lost_trailer) || (chunks && a.locked()) {
        return a.structure(progress, cancelled, chunks);
    }
    let started = begin(a, check)?;
    let r = a.structure(progress, cancelled, chunks);
    // A result that cannot be written leaves "started" on record; restorable() says so.
    let _ = match &r {
        Ok(_) if a.locked() => started.withdraw(a),
        Ok(_) => started.record(a, Ok(())),
        Err(e) if !cancelled() => started.record(a, Err(e)),
        Err(_) => Ok(()),
    };
    r
}

/// The first failed or unfinished check in a record, in words.
fn against(r: &Record) -> Option<String> {
    let bad = |o: Outcome| r.checks.iter().find(|(_, e)| e.outcome == o);
    if let Some((c, e)) = bad(Outcome::Failed) {
        let next = if *c == Check::RestoreTest { "a restore test passes" } else { "Check every chunk passes" };
        return Some(format!("A {} of this backup failed: {} It cannot be restored to a disk unless {next}.", c.name(), sentence(&e.detail)));
    }
    bad(Outcome::Checking).map(|(c, _)| format!("A {} of this backup was interrupted and never finished. Run it again before restoring.", c.name()))
}

fn sentence(s: &str) -> String {
    if s.ends_with('.') { s.into() } else { format!("{s}.") }
}

/// Whether this archive may be restored to a disk, or why not. The archive must be
/// unlocked. Every restore to a disk asks this first.
pub fn restorable(a: &mut Archive) -> Result<(), String> {
    if a.completeness == Completeness::MissingParts {
        return Err(format!("Parts of this archive are missing: {:?}. It cannot be restored to a disk.", a.missing_parts));
    }
    if a.partial || a.completeness != Completeness::Complete {
        let why = match load(a) {
            Found::Record(r, _) => against(&r).map(|w| format!(" {w}")).unwrap_or_default(),
            _ => String::new(),
        };
        return Err(format!("This backup was not completed or did not pass its check. It cannot be restored to a disk. Salvage can recover data from it.{why}"));
    }
    if a.locked() {
        return Err("The archive is encrypted. Unlock it first.".into());
    }
    // Keys unlocked earlier in the session: the file may have changed since.
    if !authentic(a) {
        return Err("The archive was altered: its authentication failed. It cannot be restored to a disk.".into());
    }
    // The record has to be writable too: what a later check finds must be able to replace it.
    let said = recorded(a);
    match writable(&record_path(a)) {
        Ok(()) => said,
        Err(e) => Err(match said {
            Ok(()) => cannot_save(a, &e),
            Err(why) => format!("{} {why}", cannot_save(a, &e)),
        }),
    }
}

/// What the record beside an archive says about restoring it.
fn recorded(a: &Archive) -> Result<(), String> {
    let name = record_path(a).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let again = "Run Check every chunk before restoring.";
    match std::fs::read(flag_path(&record_path(a))) {
        Ok(why) => return Err(format!("This backup could not be opened in full earlier: {} {again}", String::from_utf8_lossy(&why))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Whether this backup failed to open earlier cannot be read ({e}). {again}")),
    }
    match load(a) {
        Found::Nothing => Err(format!("This backup has no verification record beside it ({name}). Run Check every chunk before restoring.")),
        Found::Damaged => Err(format!("The verification record beside this backup ({name}) is damaged. Run Check every chunk before restoring.")),
        Found::Other => Err(format!("The verification record ({name}) belongs to another version of this archive. Run Check every chunk before restoring.")),
        Found::Record(r, trusted) => {
            // A record signed wrongly says nothing. One left unsigned was written by a
            // check without the password, and only ever adds a failure.
            let altered = format!("The verification record beside this backup ({name}) is damaged or was altered. Run Check every chunk before restoring.");
            if !trusted && !r.mac.is_empty() {
                return Err(altered);
            }
            match against(&r) {
                Some(why) => Err(why),
                None if !trusted => Err(altered),
                None if r.checks.get(&Check::Chunks).is_some_and(|e| e.outcome == Outcome::Passed) => Ok(()),
                None => Err("Not every chunk of this backup has been checked. Run Check every chunk before restoring.".into()),
            }
        }
    }
}

/// The last check before the first write: the archive is read through, so one that was
/// changed or damaged after it passed is refused with the destination untouched. The pass
/// is taken back before the first byte is read, so what is found cannot be lost.
pub fn before_writing(a: &mut Archive, progress: &mut dyn FnMut(u64, u64), cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    // Locked first: what the record says must still be so when the read is marked started.
    let held = lock(a)?;
    restorable(a)?;
    let started = start(a, Check::Structure, held)?;
    match a.structure(progress, cancelled, false) {
        Ok(_) => started.record(a, Ok(())),
        // Only the cancellation itself says nothing. A read that failed while Stop was being
        // pressed is still a failure.
        Err(e) if e == "Cancelled." => {
            let _ = started.withdraw(a);
            Err(e)
        }
        Err(e) => {
            let _ = started.record(a, Err(&e));
            Err(format!("The archive is damaged or was changed since it was checked, so nothing was written: {e}"))
        }
    }
}
