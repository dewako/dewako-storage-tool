//! The persistent record of every operation that changes a disk, and the decisions made
//! from it after an interruption.
//!
//! A record is written before each stage begins and after it ends, through a temporary
//! file that replaces the old one, so a crash never leaves half a record. It holds the
//! operation, the disk's identity, the table before and the table expected after, the
//! stage reached, the work done, and whether the result was verified.
//!
//! After an interruption, `assess` compares the record with the disk as it is now and
//! decides what is safe: resume, finish, restore a table entry, or only report. It never
//! offers to roll back: the operations here cannot guarantee a rollback, so none is
//! claimed.
use super::fs::FsKind;
use super::planner::Op;
use super::relocate::MoveState;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct DiskIdentity {
    pub number: u32,
    /// The app's identity: serial, size and table ID.
    pub id: String,
    pub windows_id: String,
    pub size: u64,
    pub sector: u64,
    pub model: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct PartSnapshot {
    pub number: u32,
    pub offset: u64,
    pub length: u64,
    pub type_id: String,
    pub unique: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Record {
    pub id: String,
    /// The plan it belongs to, and its place there.
    pub plan: String,
    pub step: usize,
    pub steps: usize,
    pub op: Option<Op>,
    pub summary: String,
    pub target: String,
    pub disk: DiskIdentity,
    /// The partition the operation works on, before and as expected after.
    pub before: Option<PartSnapshot>,
    pub after: Option<PartSnapshot>,
    /// The whole table before the operation.
    pub table_before: Vec<PartSnapshot>,
    /// A move takes the partition out of the table while its data is copied, so that
    /// Windows mounts nothing there if the computer stops; this is its entry, as hex,
    /// to put back at the new place.
    pub raw_entry: String,
    /// Drive letters the volume had, to give back after a move.
    pub letters: Vec<String>,
    /// The file system on the partition, as analysed before.
    pub fs: String,
    /// "planned", then per operation: "fs-shrunk", "copying", "copied", "boot-updated",
    /// "table-written", "fs-extended", "fs-written"; and finally "verified".
    pub stage: String,
    /// "running", "paused", "finished", "failed" or "resolved".
    pub state: String,
    pub moved: Option<MoveState>,
    /// "", "passed" or what failed.
    pub verification: String,
    pub started: u64,
    pub updated: u64,
    pub message: String,
    pub log: Vec<String>,
}

impl Record {
    pub fn open(&self) -> bool {
        matches!(self.state.as_str(), "running" | "paused" | "failed")
    }
    pub fn note(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.log.push(format!("{} {text}", super::super::journal::now()));
        if self.log.len() > 200 {
            self.log.remove(0);
        }
    }
}

fn folder() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("DEWAKO_OPERATIONS_DIR") {
        return Some(PathBuf::from(dir).join("operations"));
    }
    // Installed Windows: %LOCALAPPDATA%\Dewako Storage Tool; WinPE: the chosen disk.
    Some(crate::environment::data_dir().ok()?.join("operations"))
}

/// Writes the record durably: a temporary file, flushed, then renamed over the old one.
pub fn save(record: &mut Record) -> Result<(), String> {
    record.updated = super::super::journal::now();
    let dir = folder().ok_or("There is no folder for the operation journal.")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create the journal folder: {e}."))?;
    let path = dir.join(format!("{}.json", record.id));
    let temporary = dir.join(format!("{}.json.new", record.id));
    let text = serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?;
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&temporary).map_err(|e| format!("Could not write the journal: {e}."))?;
        file.write_all(&text).map_err(|e| format!("Could not write the journal: {e}."))?;
        file.sync_all().map_err(|e| format!("Could not flush the journal: {e}."))?;
    }
    std::fs::rename(&temporary, &path).map_err(|e| format!("Could not write the journal: {e}."))
}

pub fn load_all() -> Vec<Record> {
    let Some(dir) = folder() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut out: Vec<Record> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice(&b).ok())
        .collect();
    out.sort_by_key(|r| (r.started, r.step));
    out
}

pub fn load(id: &str) -> Option<Record> {
    load_all().into_iter().find(|r| r.id == id)
}

/// Keeps the newest `keep` closed records and removes older ones.
pub fn prune(keep: usize) {
    let Some(dir) = folder() else { return };
    let mut closed: Vec<Record> = load_all().into_iter().filter(|r| !r.open()).collect();
    closed.sort_by_key(|r| std::cmp::Reverse(r.updated));
    for r in closed.into_iter().skip(keep) {
        let _ = std::fs::remove_file(dir.join(format!("{}.json", r.id)));
    }
}

pub fn new_id() -> String {
    let g = crate::clone::random_guid();
    g.iter().map(|b| format!("{b:02x}")).collect::<String>()[..16].to_string()
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Assessment {
    /// "resume", "verify", "restore-entry", "nothing-changed", "done", "disk-missing",
    /// "disk-changed" or "manual".
    pub decision: &'static str,
    pub explanation: String,
    /// What the screen may offer: "resume", "verify", "restore-entry", "dismiss".
    pub actions: Vec<&'static str>,
    /// Whether the volume is safe to use as it is now.
    pub safe: bool,
}

fn a(decision: &'static str, safe: bool, actions: &[&'static str], explanation: impl Into<String>) -> Assessment {
    Assessment { decision, explanation: explanation.into(), actions: actions.to_vec(), safe }
}

/// Decides what to do about an interrupted operation, from its record and the disk as
/// it is now. `now` is the disk's identity and table, or None if it is not connected.
/// `probe` tells the file system found at a byte offset of the disk.
pub fn assess(r: &Record, now: Option<(&DiskIdentity, &[PartSnapshot])>, probe: &dyn Fn(u64, u64) -> FsKind) -> Assessment {
    let Some((identity, table)) = now else {
        return a("disk-missing", false, &["dismiss"], format!(
            "Disk {} ({}) is not connected. Connect it to decide what to do; nothing has been assumed.",
            r.disk.number, r.disk.model
        ));
    };
    let fs = FsKind::from_name(&r.fs);
    // A move changes no IDs; other operations may replace the table ID only on a
    // reformat of the whole disk, which is not done here.
    if identity.size != r.disk.size || !identity.windows_id.eq_ignore_ascii_case(&r.disk.windows_id) {
        return a("disk-changed", false, &["dismiss"], "The disk connected now is not the one the operation was working on, or its partition table was replaced. Nothing will be done to it.");
    }
    let at = |offset: u64| table.iter().find(|p| p.offset == offset);
    let same = |p: &PartSnapshot, q: &PartSnapshot| p.offset == q.offset && p.length == q.length;
    let (before, after) = (r.before.as_ref(), r.after.as_ref());
    match r.op.as_ref() {
        Some(Op::Move { .. }) => {
            let (Some(b), Some(x)) = (before, after) else {
                return a("manual", false, &["dismiss"], "The record is incomplete.");
            };
            if at(x.offset).is_some_and(|p| same(p, x)) {
                return if probe(x.offset, x.length) == fs {
                    a("verify", true, &["verify", "dismiss"], "The move finished and the partition table points at the new place. Verify it to close the record.")
                } else {
                    a("manual", false, &["dismiss"], format!(
                        "The partition table points at the new place, but no {} file system is found there. Do not write to this disk; recover files from it with the Recovery tab.",
                        r.fs
                    ))
                };
            }
            if at(b.offset).is_some_and(|p| same(p, b)) {
                return if r.stage == "planned" {
                    a("nothing-changed", true, &["dismiss"], "The move had not started: the partition is still in its old place and nothing was copied.")
                } else {
                    a("manual", false, &["dismiss"], "The partition is back in its old place in the table, put there by something other than this app, after part of it was copied. Do not use it; nothing will be done.")
                };
            }
            let (lo, hi) = (b.offset.min(x.offset), b.offset.max(x.offset) + b.length);
            if table.iter().any(|p| p.offset < hi && lo < p.offset + p.length) {
                return a("manual", false, &["dismiss"], "Another partition now uses the space the move works in. Nothing will be done.");
            }
            let Some(m) = r.moved.as_ref() else {
                return a("manual", false, &["dismiss"], "The partition left the table, but the record holds no copy progress. Nothing will be done.");
            };
            // The partition is out of the table while it moves. Where is its first sector?
            let boot_at = if m.up() || m.boundary == 0 { m.from } else { m.to };
            let finished_copy = m.finished();
            if finished_copy {
                return if probe(m.to, m.length) == fs {
                    a("resume", false, &["resume", "dismiss"], "All data was copied and checked; the boot sector and the partition table are left to update. Resume to finish.")
                } else {
                    a("manual", false, &["dismiss"], "The copy finished, but the new place does not hold the file system. Nothing will be done.")
                };
            }
            if probe(boot_at, m.length) != fs {
                return a("manual", false, &["dismiss"], format!(
                    "The move was interrupted at {} of {} MB, and the file system's first sector is not where the record says it should be. Nothing will be done; recover files with the Recovery tab.",
                    m.done() >> 20, m.length >> 20
                ));
            }
            a("resume", false, &["resume", "dismiss"], format!(
                "The move was interrupted after {} of {} MB were copied and checked. The data not yet copied is still in its old place, so the move can continue from there. Until it does, the volume cannot be used.",
                m.done() >> 20, m.length >> 20
            ))
        }
        Some(Op::Resize { .. }) => {
            let (Some(b), Some(x)) = (before, after) else { return a("manual", false, &["dismiss"], "The record is incomplete.") };
            let now = at(b.offset);
            let grow = x.length > b.length;
            match now {
                Some(p) if p.length == x.length && grow && r.stage == "table-written" => a("resume", true, &["resume", "dismiss"],
                    "The partition was enlarged, but the file system may not yet fill the new space. The volume is safe; resume to finish."),
                Some(p) if p.length == x.length => a("verify", true, &["verify", "dismiss"], "The resize finished. Verify it to close the record."),
                Some(p) if p.length == b.length && !grow && r.stage == "fs-shrunk" => a("resume", true, &["resume", "dismiss"],
                    "The file system was shrunk but the partition was not yet made smaller. The volume is safe as it is; resume to free the space."),
                // exFAT grows its file system first, into the free space after the partition.
                Some(p) if p.length == b.length && grow && r.stage == "fs-extended" => a("resume", false, &["resume", "dismiss"],
                    "exFAT was rebuilt for the larger size, but the partition was not yet enlarged, so Windows cannot mount it. Resume to enlarge the partition."),
                Some(p) if p.length == b.length => a("nothing-changed", true, &["dismiss"],
                    "The partition kept its size. If files were moved to make room, NTFS moved them safely; nothing else changed."),
                _ => a("manual", false, &["dismiss"], "The partition is not where the record expects it. Nothing will be done."),
            }
        }
        Some(Op::Create { .. }) => match after.and_then(|x| at(x.offset)) {
            Some(_) => a("verify", true, &["verify", "dismiss"], "The partition was created. Verify it to close the record."),
            None => a("nothing-changed", true, &["dismiss"], "The partition was not added to the table; anything written went into free space."),
        },
        Some(Op::Delete { .. }) => match before.and_then(|b| at(b.offset)) {
            Some(_) => a("nothing-changed", true, &["dismiss"], "The partition is still there; nothing was deleted."),
            None => a("done", true, &["dismiss"], "The partition was deleted."),
        },
        Some(Op::Format { fs: new_fs, .. }) => {
            let Some(b) = before else { return a("manual", false, &["dismiss"], "The record is incomplete.") };
            match at(b.offset) {
                Some(p) if probe(p.offset, p.length) == FsKind::from_name(new_fs) => a("verify", true, &["verify", "dismiss"], "The partition was formatted. Verify it to close the record."),
                Some(_) => a("manual", true, &["dismiss"], format!("The partition is there, but has no {new_fs} file system yet. Format it again.")),
                None if table.iter().all(|p| p.offset + p.length <= b.offset || b.offset + b.length <= p.offset) => {
                    a("restore-entry", false, &["restore-entry", "dismiss"], format!(
                        "The format removed the partition from the table and was interrupted before adding it back. Its space is still free{}. Restore the entry to put the partition back exactly where it was.",
                        if probe(b.offset, b.length) == FsKind::Unknown { "" } else { " and already holds the new file system" }
                    ))
                }
                None => a("manual", false, &["dismiss"], "The partition is gone and its space is now used by another one. Nothing will be done."),
            }
        }
        Some(Op::Label { .. } | Op::Letter { .. } | Op::Unletter { .. }) => a("done", true, &["dismiss"], "Names and letters cannot damage data. Check the result in the layout."),
        None => a("manual", false, &["dismiss"], "The record is incomplete."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MIB: u64 = 1 << 20;

    fn identity() -> DiskIdentity {
        DiskIdentity { number: 3, id: "s|1|{x}".into(), windows_id: "{x}".into(), size: 1 << 30, sector: 512, model: "Test".into() }
    }
    fn snap(offset: u64, length: u64) -> PartSnapshot {
        PartSnapshot { number: 2, offset, length, type_id: String::new(), unique: "u".into() }
    }
    fn record(op: Op, before: PartSnapshot, after: PartSnapshot) -> Record {
        Record {
            id: "r".into(),
            op: Some(op),
            disk: identity(),
            before: Some(before),
            after: Some(after),
            fs: "NTFS".into(),
            state: "running".into(),
            ..Record::default()
        }
    }

    #[test]
    fn interrupted_moves() {
        let op = Op::Move { key: "p".into(), offset: 300 * MIB };
        let mut r = record(op, snap(100 * MIB, 150 * MIB), snap(300 * MIB, 150 * MIB));
        let mut m = MoveState::new(100 * MIB, 300 * MIB, 150 * MIB);
        m.boundary = 40 * MIB; // moving up: 110 MB copied
        r.moved = Some(m.clone());
        r.stage = "copying".into();
        let old = [snap(100 * MIB, 150 * MIB)];
        let gone: [PartSnapshot; 0] = [];
        let ntfs_at = |at: u64| move |o: u64, _| if o == at { FsKind::Ntfs } else { FsKind::Unknown };
        let x = assess(&r, Some((&identity(), &gone)), &ntfs_at(100 * MIB));
        assert_eq!(x.decision, "resume", "{x:?}");
        assert!(!x.safe);
        // Boot sector gone from where it must be: no guess.
        assert_eq!(assess(&r, Some((&identity(), &gone)), &ntfs_at(999)).decision, "manual");
        // Put back in its old place by something else after copying began.
        assert_eq!(assess(&r, Some((&identity(), &old)), &ntfs_at(100 * MIB)).decision, "manual");
        // Another partition in the way.
        assert_eq!(assess(&r, Some((&identity(), &[snap(260 * MIB, 10 * MIB)])), &ntfs_at(100 * MIB)).decision, "manual");
        // Never started, or refused before anything changed (no progress recorded).
        r.stage = "planned".into();
        assert_eq!(assess(&r, Some((&identity(), &old)), &ntfs_at(100 * MIB)).decision, "nothing-changed");
        let unstarted = Record { moved: None, ..r.clone() };
        assert_eq!(assess(&unstarted, Some((&identity(), &old)), &ntfs_at(100 * MIB)).decision, "nothing-changed");
        r.stage = "copying".into();
        // Moving down: once anything is copied, the first sector is at the new place.
        let mut down = MoveState::new(300 * MIB, 100 * MIB, 150 * MIB);
        down.boundary = 10 * MIB;
        r.moved = Some(down);
        r.before = Some(snap(300 * MIB, 150 * MIB));
        r.after = Some(snap(100 * MIB, 150 * MIB));
        assert_eq!(assess(&r, Some((&identity(), &gone)), &ntfs_at(100 * MIB)).decision, "resume");
        // Table already at the new place.
        let new_down = [snap(100 * MIB, 150 * MIB)];
        assert_eq!(assess(&r, Some((&identity(), &new_down)), &ntfs_at(100 * MIB)).decision, "verify");
        // Another disk, or none.
        let mut other = identity();
        other.windows_id = "{y}".into();
        assert_eq!(assess(&r, Some((&other, &old)), &ntfs_at(0)).decision, "disk-changed");
        assert_eq!(assess(&r, None, &ntfs_at(0)).decision, "disk-missing");
        // Its first sector is nowhere the record allows.
        assert_eq!(assess(&r, Some((&identity(), &gone)), &ntfs_at(0)).decision, "manual");
    }

    #[test]
    fn interrupted_resizes_formats_and_others() {
        let ntfs = |_: u64, _: u64| FsKind::Ntfs;
        let mut r = record(Op::Resize { key: "p".into(), length: 100 * MIB }, snap(MIB, 200 * MIB), snap(MIB, 100 * MIB));
        r.stage = "fs-shrunk".into();
        assert_eq!(assess(&r, Some((&identity(), &[snap(MIB, 200 * MIB)])), &ntfs).decision, "resume");
        r.stage = "planned".into();
        assert_eq!(assess(&r, Some((&identity(), &[snap(MIB, 200 * MIB)])), &ntfs).decision, "nothing-changed");
        assert_eq!(assess(&r, Some((&identity(), &[snap(MIB, 100 * MIB)])), &ntfs).decision, "verify");

        let mut g = record(Op::Resize { key: "p".into(), length: 300 * MIB }, snap(MIB, 200 * MIB), snap(MIB, 300 * MIB));
        g.stage = "table-written".into();
        assert_eq!(assess(&g, Some((&identity(), &[snap(MIB, 300 * MIB)])), &ntfs).decision, "resume");

        let f = record(Op::Format { key: "p".into(), fs: "exFAT".into(), label: String::new() }, snap(MIB, 200 * MIB), snap(MIB, 200 * MIB));
        let exfat = |_: u64, _: u64| FsKind::ExFat;
        let x = assess(&f, Some((&identity(), &[])), &exfat);
        assert_eq!(x.decision, "restore-entry");
        assert!(x.explanation.contains("already holds"));
        assert_eq!(assess(&f, Some((&identity(), &[snap(50 * MIB, 50 * MIB)])), &exfat).decision, "manual");
        assert_eq!(assess(&f, Some((&identity(), &[snap(MIB, 200 * MIB)])), &exfat).decision, "verify");

        let l = record(Op::Label { key: "p".into(), label: "x".into() }, snap(MIB, MIB), snap(MIB, MIB));
        assert_eq!(assess(&l, Some((&identity(), &[])), &ntfs).decision, "done");
    }

    #[test]
    fn records_are_written_atomically_and_reloaded() {
        let dir = std::env::temp_dir().join(format!("dewako-opjournal-{}", std::process::id()));
        // SAFETY: only this test sets DEWAKO_OPERATIONS_DIR.
        unsafe { std::env::set_var("DEWAKO_OPERATIONS_DIR", &dir) };
        let mut r = record(Op::Delete { key: "p".into() }, snap(MIB, MIB), snap(MIB, MIB));
        r.id = new_id();
        r.started = 1;
        save(&mut r).unwrap();
        r.stage = "table-written".into();
        save(&mut r).unwrap();
        let back = load(&r.id).unwrap();
        assert_eq!(back.stage, "table-written");
        assert!(!dir.join("operations").join(format!("{}.json.new", r.id)).exists());
        r.state = "finished".into();
        save(&mut r).unwrap();
        prune(0);
        assert!(load(&r.id).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
