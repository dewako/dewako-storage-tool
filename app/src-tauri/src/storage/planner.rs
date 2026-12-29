//! A virtual copy of a disk's layout and a queue of operations on it.
//!
//! Nothing here touches a disk. `simulate` applies the queued operations one by one to
//! the virtual layout, checking each against the layout as the operations before it
//! leave it: bounds, overlaps, alignment, table limits, what the file system supports,
//! the smallest size its data allows, protected and in-use partitions, drive letters.
//! The result is the layout after every step and every problem found; a plan with any
//! error is never executed.
use super::capability::{self, Capability};
use super::fs::FsKind;
use super::{size, Issue, Severity, MIB};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct VPart {
    /// Stable within a plan: "p<offset>" for a partition that exists, the Create
    /// operation's own key for a planned one.
    pub key: String,
    /// Windows' partition number; 0 for one the plan creates.
    pub number: u32,
    pub offset: u64,
    pub length: u64,
    /// "Basic data", "EFI system", "Recovery"...
    pub kind: String,
    /// A data partition Windows treats as ordinary; anything else is protected.
    pub ordinary: bool,
    pub fs: String,
    pub label: String,
    pub letter: String,
    /// In use by Windows itself (its own volume, boot files, page file).
    pub locked: bool,
    pub encrypted: bool,
    pub logical: bool,
    /// The file system validated without errors.
    pub fs_ok: bool,
    /// The smallest length its data allows (NTFS: estimated; NTFS has the last word).
    pub min_length: Option<u64>,
    /// Used bytes in each equal slice of the partition, for estimates.
    pub bins: Vec<u64>,
    pub bin_bytes: u64,
    pub planned: bool,
    /// It holds an installed Windows or its startup files.
    #[serde(default)]
    pub windows: bool,
    /// Windows on it is hibernated, or was shut down with Fast Startup: the saved
    /// session expects the disk exactly as it left it.
    #[serde(default)]
    pub hibernated: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct VDisk {
    pub number: u32,
    /// The app's disk identity (serial, size, table ID) and Windows' table ID.
    pub id: String,
    pub windows_id: String,
    pub model: String,
    pub style: String,
    pub sector: u64,
    pub size: u64,
    pub usable: (u64, u64),
    pub capacity: usize,
    pub system: bool,
    pub readonly: bool,
    /// The partition table validated without errors.
    pub table_ok: bool,
    pub parts: Vec<VPart>,
    /// Space no new partition may take: MBR extended containers.
    pub reserved: Vec<(u64, u64)>,
    /// Drive letters in use anywhere on the computer.
    pub used_letters: Vec<String>,
    /// Why the disk is only read (a dynamic disk, a Storage Spaces member), or "".
    #[serde(default)]
    pub managed: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Create { key: String, offset: u64, length: u64, fs: String, label: String },
    Delete { key: String },
    Format { key: String, fs: String, label: String },
    Resize { key: String, length: u64 },
    Move { key: String, offset: u64 },
    Label { key: String, label: String },
    Letter { key: String, letter: String },
    Unletter { key: String },
}

impl Op {
    pub fn key(&self) -> &str {
        match self {
            Op::Create { key, .. }
            | Op::Delete { key }
            | Op::Format { key, .. }
            | Op::Resize { key, .. }
            | Op::Move { key, .. }
            | Op::Label { key, .. }
            | Op::Letter { key, .. }
            | Op::Unletter { key } => key,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Op::Create { .. } => "create",
            Op::Delete { .. } => "delete",
            Op::Format { .. } => "format",
            Op::Resize { .. } => "resize",
            Op::Move { .. } => "move",
            Op::Label { .. } => "label",
            Op::Letter { .. } => "letter",
            Op::Unletter { .. } => "unletter",
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Step {
    pub summary: String,
    /// The exact partition: disk, number, position, size, letter, label.
    pub target: String,
    pub destructive: bool,
    /// Aimed at a protected (not ordinary) partition: needs the stronger confirmation.
    pub protected: bool,
    /// Whether it would need a restart. Operations that would are refused in this
    /// version, which has no offline environment to run them in.
    pub reboot: bool,
    /// "online": the volume stays usable; "offline": it is locked and unmounted while
    /// the step runs.
    pub mode: &'static str,
    pub consequences: Vec<String>,
    /// Bytes this step reads or writes in bulk: data moved by a move or shrink.
    pub moves: u64,
    pub issues: Vec<Issue>,
}

#[derive(Serialize, Clone, Debug)]
pub struct Plan {
    pub valid: bool,
    pub steps: Vec<Step>,
    /// The layout after each step.
    pub layouts: Vec<VDisk>,
    pub issues: Vec<Issue>,
    pub protected: bool,
    pub reboot: bool,
}

fn letter_ok(l: &str) -> bool {
    l.len() == 1 && ("D"..="Z").contains(&l.to_ascii_uppercase().as_str())
}

pub fn label_issue(fs: &str, label: &str) -> Option<String> {
    let max = if fs == "NTFS" { 32 } else { 11 };
    let allowed = |c: char| c.is_alphanumeric() || " _-".contains(c);
    if label.chars().count() > max || !label.chars().all(allowed) {
        return Some(format!("Use up to {max} letters, numbers, spaces, - or _ for the label."));
    }
    if fs == "FAT32" && !label.is_ascii() {
        return Some("A FAT32 label can use only English letters A-Z, digits, spaces, - or _.".into());
    }
    None
}

fn describe(disk: &VDisk, p: &VPart) -> String {
    let name = match (p.letter.as_str(), p.label.as_str()) {
        ("", "") => p.kind.clone(),
        ("", l) => l.to_string(),
        (d, "") => format!("{d}:"),
        (d, l) => format!("{d}: {l}"),
    };
    let number = if p.planned { "new partition".into() } else { format!("partition {}", p.number) };
    format!(
        "{name} ({number}, {} {}, at {} MB, {}) on disk {}: {}",
        size(p.length),
        if p.fs.is_empty() { "no file system" } else { &p.fs },
        p.offset >> 20,
        p.kind,
        disk.number,
        disk.model
    )
}

/// Whether [offset, offset+length) is free on `disk`, ignoring the partition `except`.
fn collides(disk: &VDisk, offset: u64, length: u64, except: &str) -> Option<String> {
    for p in disk.parts.iter().filter(|p| p.key != except) {
        if offset < p.offset + p.length && p.offset < offset + length {
            return Some(format!("it would overlap {}", if p.letter.is_empty() { p.kind.clone() } else { format!("{}:", p.letter) }));
        }
    }
    for &(o, l) in &disk.reserved {
        if offset < o + l && o < offset + length {
            return Some("it would overlap the extended partition".into());
        }
    }
    None
}

fn bounds(disk: &VDisk, offset: u64, length: u64) -> Option<String> {
    if offset < disk.usable.0 || offset + length > disk.usable.1 {
        return Some("it would go outside the disk's usable space".into());
    }
    if disk.style == "MBR" && (offset + length) / disk.sector > u64::from(u32::MAX) {
        return Some("MBR cannot address space past 2 TB".into());
    }
    None
}

/// Applies `ops` to `base` in order and checks every step.
pub fn simulate(base: &VDisk, ops: &[Op]) -> Plan {
    let mut disk = base.clone();
    let mut plan = Plan { valid: true, steps: Vec::new(), layouts: Vec::new(), issues: Vec::new(), protected: false, reboot: false };
    if disk.system {
        plan.issues.push(Issue::error(
            "disk-system",
            if crate::environment::is_winpe() {
                "This is the disk the recovery media runs from, so it is locked."
            } else {
                "This disk holds Windows or its boot files, so it is locked. Start the computer from the recovery media to change it."
            },
        ));
    }
    if disk.readonly {
        plan.issues.push(Issue::error("disk-readonly", "This disk is read-only."));
    }
    if !disk.managed.is_empty() {
        plan.issues.push(Issue::error("disk-managed", disk.managed.clone()));
    }
    if !disk.table_ok {
        plan.issues.push(Issue::error("table-damaged", "The partition table has errors (see the analysis), so nothing will be changed until it is repaired."));
    }
    if disk.style != "GPT" && disk.style != "MBR" {
        plan.issues.push(Issue::error("disk-raw", "Initialise the disk first."));
    }
    let mut deleted: Vec<String> = Vec::new();
    for op in ops {
        let step = apply(&mut disk, op, &mut deleted);
        plan.protected |= step.protected;
        plan.reboot |= step.reboot;
        plan.steps.push(step);
        plan.layouts.push(disk.clone());
    }
    if ops.is_empty() {
        plan.issues.push(Issue::info("plan-empty", "No operations are queued."));
    }
    plan.valid = plan.issues.iter().chain(plan.steps.iter().flat_map(|s| &s.issues)).all(|i| i.severity != Severity::Error)
        && !ops.is_empty();
    plan
}

fn step(summary: String, target: String) -> Step {
    Step {
        summary,
        target,
        destructive: false,
        protected: false,
        reboot: false,
        mode: "online",
        consequences: Vec::new(),
        moves: 0,
        issues: Vec::new(),
    }
}

fn apply(disk: &mut VDisk, op: &Op, deleted: &mut Vec<String>) -> Step {
    let key = op.key().to_string();
    if let Op::Create { offset, length, fs, label, .. } = op {
        let mut s = step(format!("Create a {} {fs} partition at {} MB", size(*length), offset >> 20), format!("Free space on disk {}: {}", disk.number, disk.model));
        macro_rules! err {
            ($code:expr, $m:expr $(,)?) => {
                {
                let m: String = $m;
                s.issues.push(Issue::error($code, m))
            }
            };
        }
        if disk.parts.iter().any(|p| p.key == key) || deleted.contains(&key) || key.is_empty() {
            err!("create-key", "This planned partition's key is already used.".into());
        }
        if !["NTFS", "exFAT", "FAT32"].contains(&fs.as_str()) {
            err!("create-fs", "Choose NTFS, exFAT or FAT32.".into());
        }
        if fs == "FAT32" && *length >= 2 << 40 {
            err!("create-fat32-size", "FAT32 works only up to 2 TB.".into());
        }
        if offset % MIB != 0 || length % MIB != 0 {
            err!("create-alignment", "New partitions start and end on 1 MB boundaries.".into());
        }
        if *length < 8 * MIB {
            err!("create-small", "The smallest new partition is 8 MB.".into());
        }
        if let Some(why) = bounds(disk, *offset, *length).or_else(|| collides(disk, *offset, *length, "")) {
            err!("create-place", format!("It cannot go there: {why}."));
        }
        let primaries = disk.parts.iter().filter(|p| !p.logical).count() + disk.reserved.len();
        if disk.style == "MBR" && primaries >= 4 {
            err!("create-table-full", "An MBR disk holds at most four primary partitions.".into());
        }
        if disk.style == "GPT" && disk.parts.len() >= disk.capacity {
            err!("create-table-full", "The partition table has no room for another partition.".into());
        }
        if let Some(m) = label_issue(fs, label) {
            err!("label", m);
        }
        s.consequences.push("The file system is written into free space first, then the partition is added. Nothing that exists changes.".into());
        if s.issues.is_empty() {
            disk.parts.push(VPart {
                key,
                offset: *offset,
                length: *length,
                kind: "Basic data".into(),
                ordinary: true,
                fs: fs.clone(),
                label: label.clone(),
                fs_ok: true,
                min_length: Some(16 * MIB),
                planned: true,
                ..VPart::default()
            });
            disk.parts.sort_by_key(|p| p.offset);
        }
        return s;
    }
    let Some(index) = disk.parts.iter().position(|p| p.key == key) else {
        let mut s = step(format!("{} a partition", op.name()), key.clone());
        let why = if deleted.contains(&key) { "it is deleted earlier in the plan" } else { "it is not on this disk" };
        s.issues.push(Issue::error("no-partition", format!("This operation's partition is gone: {why}.")));
        return s;
    };
    let p = disk.parts[index].clone();
    let target = describe(disk, &p);
    let fs = FsKind::from_name(&p.fs);
    let mut s = step(String::new(), target);
    macro_rules! issue {
        ($code:expr, $m:expr $(,)?) => {
            {
                let m: String = $m;
                s.issues.push(Issue::error($code, m))
            }
        };
    }
    if p.locked {
        issue!(
            "partition-locked",
            "Windows is using this partition. Changing it would need a restart into an offline environment, which this version does not provide."
                .into(),
        );
        s.reboot = true;
    }
    if p.hibernated && matches!(op, Op::Resize { .. } | Op::Move { .. }) {
        issue!("hibernated", HIBERNATED.into());
    }
    match op {
        Op::Delete { .. } => {
            s.summary = "Delete".into();
            s.destructive = true;
            s.protected = !p.ordinary;
            if p.logical {
                issue!("logical", "Logical partitions inside an extended partition cannot be deleted here.".into());
            }
            s.consequences.push("The partition and every file on it are lost.".into());
            if !p.ordinary {
                s.consequences.push(format!("This is a protected {} partition: a computer or recovery tool that relies on it may stop working.", p.kind));
            }
            if s.issues.is_empty() {
                if !p.letter.is_empty() {
                    disk.used_letters.retain(|l| !l.eq_ignore_ascii_case(&p.letter));
                }
                disk.parts.remove(index);
                deleted.push(key);
            }
        }
        Op::Format { fs: new_fs, label, .. } => {
            s.summary = format!("Format as {new_fs}");
            s.destructive = true;
            s.protected = !p.ordinary;
            if !["NTFS", "exFAT", "FAT32"].contains(&new_fs.as_str()) {
                issue!("format-fs", "Choose NTFS, exFAT or FAT32.".into());
            }
            if new_fs == "FAT32" && p.length >= 2 << 40 {
                issue!("format-fat32-size", "FAT32 works only up to 2 TB.".into());
            }
            if let Some(m) = label_issue(new_fs, label) {
                issue!("label", m);
            }
            s.consequences.push("Every file on it is lost; the partition keeps its place and size.".into());
            if !p.ordinary {
                s.consequences.push(format!("This protected {} partition becomes an ordinary data partition.", p.kind));
            }
            if s.issues.is_empty() {
                let q = &mut disk.parts[index];
                q.fs = new_fs.clone();
                q.label = label.clone();
                q.kind = "Basic data".into();
                q.ordinary = true;
                q.encrypted = false;
                q.fs_ok = true;
                q.min_length = Some(16 * MIB);
                q.bins.clear();
            }
        }
        Op::Resize { length, .. } => {
            let grow = *length > p.length;
            s.summary = format!("{} from {} to {}", if grow { "Grow" } else { "Shrink" }, size(p.length), size(*length));
            let need = if grow { Capability::Expand } else { Capability::Shrink };
            let sup = capability::support(fs, need);
            if sup.level != capability::Level::Supported {
                issue!("unsupported", format!("{} {}", p.fs, sup.how.trim_start_matches("Not offered: ")));
            }
            if p.encrypted {
                issue!("encrypted", "Encrypted volumes are protected.".into());
            }
            if !p.fs_ok {
                issue!("fs-errors", "The file system has errors. Repair it first with chkdsk /f in an installed Windows.".into());
            }
            if p.logical {
                issue!("logical", "Logical partitions inside an extended partition cannot be resized here.".into());
            }
            if *length == p.length {
                issue!("resize-same", "That is its size now.".into());
            }
            if length % disk.sector != 0 || (p.offset + length) % MIB != 0 {
                issue!("resize-alignment", "The new end must fall on a 1 MB boundary.".into());
            }
            if grow {
                if let Some(why) = bounds(disk, p.offset, *length).or_else(|| collides(disk, p.offset, *length, &key)) {
                    issue!("resize-room", format!("It cannot grow that far: {why}. A partition grows only into free space directly after it."));
                }
                s.consequences.push(if fs == FsKind::ExFat {
                    "The partition grows into the free space after it, then the volume is taken offline and its exFAT tables are rebuilt for the new size.".into()
                } else {
                    "The partition grows into the free space after it, then NTFS extends into it. Files stay where they are.".into()
                });
            } else {
                match p.min_length {
                    Some(min) if *length < min => issue!(
                        "resize-too-small",
                        format!("Its files need about {}, so the smallest size possible is about {}.", size(min.saturating_sub(64 * MIB)), size(min)),
                    ),
                    None => issue!("allocation-unknown", "How much of it is in use could not be read, so it cannot be shrunk.".into()),
                    _ => {}
                }
                s.moves = used_past(&p, *length);
                s.consequences.push(if fs == FsKind::ExFat {
                    format!(
                        "The volume is taken offline; the data in the space given up ({} estimated) is copied lower down and checked, then the exFAT tables are rewritten. An undo record is kept until it is done.",
                        size(s.moves)
                    )
                } else {
                    format!(
                        "NTFS moves the files in the space given up ({} estimated) into free space lower down, then shrinks. If anything cannot be moved, nothing changes.",
                        size(s.moves)
                    )
                });
            }
            if s.issues.is_empty() {
                disk.parts[index].length = *length;
                if !disk.parts[index].bins.is_empty() && !grow {
                    let keep = (*length / disk.parts[index].bin_bytes.max(1)) as usize;
                    let moved = s.moves;
                    let q = &mut disk.parts[index];
                    q.bins.truncate(keep.max(1));
                    if let Some(first) = q.bins.first_mut() {
                        *first += moved;
                    }
                }
            }
        }
        Op::Move { offset, .. } => {
            s.summary = format!("Move from {} MB to {} MB", p.offset >> 20, offset >> 20);
            s.mode = "offline";
            let sup = capability::support(fs, Capability::Move);
            if sup.level != capability::Level::Supported {
                issue!("unsupported", format!("{}: {}", if p.fs.is_empty() { "No file system" } else { &p.fs }, sup.how));
            }
            if p.planned {
                issue!("move-planned", "This partition is created by the plan: create it at the new place instead.".into());
            }
            if p.encrypted {
                issue!("encrypted", "Encrypted volumes are protected.".into());
            }
            if !p.fs_ok {
                issue!("fs-errors", "The file system has errors. Repair it first with chkdsk /f in an installed Windows.".into());
            }
            if p.logical {
                issue!("logical", "Logical partitions inside an extended partition cannot be moved here.".into());
            }
            if p.kind == "Recovery" {
                // Often the only thing between C: and free space. Its type, IDs and
                // attributes move with its table entry.
                s.protected = true;
                s.consequences.push("Windows notes where its recovery environment is. After this move, open a command prompt as administrator in Windows and run \"reagentc /disable\", then \"reagentc /enable\".".into());
            } else if !p.ordinary {
                issue!("protected", format!("Protected {} partitions are not moved.", p.kind));
            }
            if p.windows && disk.style == "MBR" {
                issue!("move-windows-mbr", "Windows starts from this partition, and on an MBR disk its startup record holds the partition's position: moved, it would no longer start.".into());
            } else if p.windows {
                s.consequences.push("Windows is on this partition. On a GPT disk its startup record finds it by ID, not by position, so it should still start; have a backup all the same.".into());
            }
            if *offset == p.offset {
                issue!("move-same", "It is already there.".into());
            }
            if offset % MIB != 0 {
                issue!("move-alignment", "Partitions are moved to 1 MB boundaries.".into());
            }
            if let Some(why) = bounds(disk, *offset, p.length).or_else(|| collides(disk, *offset, p.length, &key)) {
                issue!("move-place", format!("It cannot go there: {why}."));
            }
            s.moves = p.length;
            s.consequences.push(format!(
                "{} is unmounted while its {} are copied: close every file on it first. Each piece is read back as it is written; if the computer stops, the move resumes from its last checked point when the app starts again.",
                if p.letter.is_empty() { "The volume".to_string() } else { format!("{}:", p.letter) },
                size(p.length)
            ));
            s.consequences.push("Back up first: until the move finishes, the volume is only usable through this app's recovery.".into());
            if s.issues.is_empty() {
                disk.parts[index].offset = *offset;
                disk.parts.sort_by_key(|p| p.offset);
            }
        }
        Op::Label { label, .. } => {
            s.summary = format!("Change label to \"{label}\"");
            if p.fs.is_empty() || matches!(fs, FsKind::Unknown | FsKind::BitLocker) {
                issue!("label-fs", "This partition has no file system to label.".into());
            }
            if let Some(m) = label_issue(&p.fs, label) {
                issue!("label", m);
            }
            if s.issues.is_empty() {
                disk.parts[index].label = label.clone();
            }
        }
        Op::Letter { letter, .. } => {
            let letter = letter.to_ascii_uppercase();
            s.summary = format!("Give drive letter {letter}:");
            if !letter_ok(&letter) {
                issue!("letter", "Choose a drive letter from D to Z.".into());
            } else if disk.used_letters.iter().any(|l| l.eq_ignore_ascii_case(&letter)) {
                issue!("letter-used", format!("{letter}: is already in use."));
            }
            if s.issues.is_empty() {
                let old = std::mem::replace(&mut disk.parts[index].letter, letter.clone());
                disk.used_letters.retain(|l| !l.eq_ignore_ascii_case(&old));
                disk.used_letters.push(letter);
            }
        }
        Op::Unletter { .. } => {
            s.summary = format!("Remove drive letter {}:", p.letter);
            if p.letter.is_empty() {
                issue!("no-letter", "This partition has no drive letter.".into());
            }
            if s.issues.is_empty() {
                disk.used_letters.retain(|l| !l.eq_ignore_ascii_case(&p.letter));
                disk.parts[index].letter.clear();
            }
        }
        Op::Create { .. } => unreachable!(),
    }
    s
}

pub const HIBERNATED: &str = "Windows on this partition is hibernated, or was shut down with Fast Startup, and expects it unchanged. Start Windows, hold Shift while choosing Shut down, then try again.";

/// Space a partition can go in, MiB aligned: (offset, length), in disk order.
pub fn free_regions(d: &VDisk) -> Vec<(u64, u64)> {
    let taken: Vec<(u64, u64)> = d.parts.iter().map(|p| (p.offset, p.length)).chain(d.reserved.iter().copied()).collect();
    super::table::gaps(d.usable, &taken, MIB)
}

fn find<'a>(d: &'a VDisk, key: &str) -> Result<&'a VPart, String> {
    d.parts.iter().find(|p| p.key == key).ok_or_else(|| "That partition is not on this disk.".into())
}

/// The operations that grow a partition into the nearest free space after it, first
/// moving the partitions in between to the far end of that space.
pub fn extend_into_free(d: &VDisk, key: &str) -> Result<Vec<Op>, String> {
    let p = find(d, key)?;
    let end = p.offset + p.length;
    let (at, length) = free_regions(d)
        .into_iter()
        .find(|r| r.0 + r.1 > end)
        .ok_or("There is no unallocated space after this partition. Make some by shrinking or deleting a partition after it.")?;
    if d.reserved.iter().any(|r| r.0 >= end && r.0 < at) {
        return Err("An extended partition lies between this one and the free space, and it cannot be moved.".into());
    }
    let mut between: Vec<&VPart> = d.parts.iter().filter(|q| q.offset >= end && q.offset < at).collect();
    between.sort_by_key(|q| q.offset);
    let mut limit = at + length;
    let mut ops = Vec::new();
    for q in between.into_iter().rev() {
        limit = limit.checked_sub(q.length).ok_or("There is not enough room to move the partitions in between.")? / MIB * MIB;
        if limit <= q.offset {
            return Err("There is not enough unallocated space to move the partitions in between.".into());
        }
        ops.push(Op::Move { key: q.key.clone(), offset: limit });
    }
    ops.push(Op::Resize { key: key.into(), length: limit - p.offset });
    Ok(ops)
}

/// A move to the far end of the free space directly after a partition (`later`), or to
/// the start of the free space directly before it.
pub fn move_to_edge(d: &VDisk, key: &str, later: bool) -> Result<Op, String> {
    let p = find(d, key)?;
    let end = p.offset + p.length;
    // Free regions start and end on 1 MB boundaries, partitions need not.
    let region = free_regions(d).into_iter().find(|r| {
        if later { r.0 >= end && r.0 - end < MIB } else { r.0 + r.1 <= p.offset && p.offset - (r.0 + r.1) < MIB }
    });
    let Some((at, length)) = region else {
        return Err(format!("There is no unallocated space directly {} this partition.", if later { "after" } else { "before" }));
    };
    Ok(Op::Move { key: key.into(), offset: if later { (at + length - p.length) / MIB * MIB } else { at } })
}

/// Used bytes past `length` from the start of `p`, from its allocation map.
fn used_past(p: &VPart, length: u64) -> u64 {
    if p.bins.is_empty() || p.bin_bytes == 0 {
        return 0;
    }
    let mut sum = 0u64;
    for (i, &used) in p.bins.iter().enumerate() {
        let (start, end) = (i as u64 * p.bin_bytes, (i as u64 + 1) * p.bin_bytes);
        if start >= length {
            sum += used;
        } else if end > length {
            sum += used * (end - length) / p.bin_bytes;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(key: &str, offset: u64, length: u64, fs: &str, letter: &str) -> VPart {
        VPart {
            key: key.into(),
            number: 1,
            offset,
            length,
            kind: "Basic data".into(),
            ordinary: true,
            fs: fs.into(),
            letter: letter.into(),
            fs_ok: true,
            min_length: Some(100 * MIB),
            bins: vec![10 * MIB; 10],
            bin_bytes: length / 10,
            ..VPart::default()
        }
    }

    fn disk() -> VDisk {
        VDisk {
            number: 3,
            id: "serial|1|{x}".into(),
            windows_id: "{x}".into(),
            model: "Test disk".into(),
            style: "GPT".into(),
            sector: 512,
            size: 2048 * MIB,
            usable: (17408, 2048 * MIB - 16896),
            capacity: 128,
            table_ok: true,
            parts: vec![part("p1", MIB, 500 * MIB, "NTFS", "F"), part("p2", 1001 * MIB, 300 * MIB, "exFAT", "G")],
            used_letters: vec!["C".into(), "F".into(), "G".into()],
            ..VDisk::default()
        }
    }

    fn errors(p: &Plan) -> Vec<&'static str> {
        p.issues.iter().chain(p.steps.iter().flat_map(|s| &s.issues)).filter(|i| i.severity == Severity::Error).map(|i| i.code).collect()
    }

    fn create(key: &str, offset_mb: u64, mb: u64, fs: &str) -> Op {
        Op::Create { key: key.into(), offset: offset_mb * MIB, length: mb * MIB, fs: fs.into(), label: "New".into() }
    }

    #[test]
    fn a_plan_builds_on_its_own_earlier_steps() {
        let ops = vec![
            Op::Resize { key: "p1".into(), length: 200 * MIB },
            create("n1", 201, 700, "NTFS"),
            Op::Letter { key: "n1".into(), letter: "h".into() },
            Op::Move { key: "p2".into(), offset: 1500 * MIB },
            Op::Resize { key: "n1".into(), length: 1200 * MIB },
        ];
        let p = simulate(&disk(), &ops);
        assert!(p.valid, "{:?}", errors(&p));
        let last = p.layouts.last().unwrap();
        let n1 = last.parts.iter().find(|q| q.key == "n1").unwrap();
        assert_eq!((n1.offset, n1.length, n1.letter.as_str()), (201 * MIB, 1200 * MIB, "H"));
        assert_eq!(last.parts.iter().find(|q| q.key == "p2").unwrap().offset, 1500 * MIB);
        assert_eq!(p.steps[3].mode, "offline");
        assert_eq!(p.steps[3].moves, 300 * MIB);
        // Shrinking 500 MB with 10 MB used in each tenth to 200 MB moves the top 6 tenths.
        assert_eq!(p.steps[0].moves, 60 * MIB);
        assert!(!p.reboot);
    }

    #[test]
    fn order_matters_and_bad_orders_are_invalid() {
        // Growing into space that a later move frees is invalid until reordered.
        let grow = Op::Resize { key: "p1".into(), length: 1100 * MIB };
        let make_room = Op::Move { key: "p2".into(), offset: 1500 * MIB };
        let wrong = simulate(&disk(), &[grow.clone(), make_room.clone()]);
        assert!(!wrong.valid);
        assert!(errors(&wrong).contains(&"resize-room"));
        // Grows only into the free space directly after: 501..1001 MB and nothing past 1001.
        let right = simulate(&disk(), &[make_room, Op::Resize { key: "p1".into(), length: 1400 * MIB }]);
        assert!(right.valid, "{:?}", errors(&right));
    }

    #[test]
    fn deleted_partitions_cannot_be_used_later() {
        let p = simulate(&disk(), &[Op::Delete { key: "p2".into() }, Op::Label { key: "p2".into(), label: "x".into() }]);
        assert!(errors(&p).contains(&"no-partition"));
        assert!(p.steps[0].destructive);
        // Its letter is free again.
        let p = simulate(&disk(), &[Op::Delete { key: "p2".into() }, Op::Letter { key: "p1".into(), letter: "G".into() }]);
        assert!(p.valid, "{:?}", errors(&p));
    }

    #[test]
    fn unsupported_and_unsafe_operations_are_refused() {
        let cases: Vec<(Op, &str)> = vec![
            (Op::Resize { key: "p1".into(), length: 50 * MIB }, "resize-too-small"),
            (Op::Resize { key: "p1".into(), length: 400 * MIB + 512 }, "resize-alignment"),
            (Op::Move { key: "p1".into(), offset: 900 * MIB }, "move-place"),
            (Op::Move { key: "p1".into(), offset: 2 * MIB + 4096 }, "move-alignment"),
            (Op::Move { key: "p1".into(), offset: 1800 * MIB }, "move-place"),
            (create("n1", 600, 500, "NTFS"), "create-place"),
            (create("n1", 1, 10, "NTFS"), "create-place"),
            (create("n1", 600, 4, "NTFS"), "create-small"),
            (create("n1", 600, 50, "ext4"), "create-fs"),
            (Op::Letter { key: "p1".into(), letter: "G".into() }, "letter-used"),
            (Op::Letter { key: "p1".into(), letter: "A".into() }, "letter"),
            (Op::Label { key: "p2".into(), label: "TWELVE CHARS".into() }, "label"),
        ];
        for (op, code) in cases {
            let p = simulate(&disk(), std::slice::from_ref(&op));
            assert!(!p.valid && errors(&p).contains(&code), "{op:?} gave {:?}", errors(&p));
        }
        // exFAT resizes offline through exfatresize; FAT still does not resize.
        let shrink = Op::Resize { key: "p2".into(), length: 200 * MIB };
        let p = simulate(&disk(), std::slice::from_ref(&shrink));
        assert!(!errors(&p).contains(&"unsupported"), "{:?}", errors(&p));
        let mut d = disk();
        d.parts[1].fs = "FAT32".into();
        let p = simulate(&d, std::slice::from_ref(&shrink));
        assert!(!p.valid && errors(&p).contains(&"unsupported"), "{:?}", errors(&p));
    }

    #[test]
    fn protected_locked_encrypted_and_system() {
        let mut d = disk();
        d.parts[0].ordinary = false;
        d.parts[0].kind = "Recovery".into();
        let p = simulate(&d, &[Op::Delete { key: "p1".into() }]);
        assert!(p.valid && p.protected);
        d.parts[0].kind = "EFI system".into();
        assert!(errors(&simulate(&d, &[Op::Move { key: "p1".into(), offset: 400 * MIB }])).contains(&"protected"));

        let mut d = disk();
        d.parts[0].locked = true;
        let p = simulate(&d, &[Op::Resize { key: "p1".into(), length: 400 * MIB }]);
        assert!(errors(&p).contains(&"partition-locked"));
        assert!(p.reboot, "in-use partitions would need a restart, which is refused");

        let mut d = disk();
        d.parts[0].encrypted = true;
        d.parts[0].fs = "BitLocker".into();
        assert!(!simulate(&d, &[Op::Resize { key: "p1".into(), length: 400 * MIB }]).valid);

        let mut d = disk();
        d.system = true;
        assert!(errors(&simulate(&d, &[Op::Label { key: "p1".into(), label: "x".into() }])).contains(&"disk-system"));
        let mut d = disk();
        d.table_ok = false;
        assert!(errors(&simulate(&d, &[Op::Label { key: "p1".into(), label: "x".into() }])).contains(&"table-damaged"));
    }

    #[test]
    fn recovery_partitions_move_only_with_the_stronger_confirmation() {
        let mut d = disk();
        d.parts[0].ordinary = false;
        d.parts[0].kind = "Recovery".into();
        let p = simulate(&d, &[Op::Move { key: "p1".into(), offset: 400 * MIB }]);
        assert!(p.valid && p.protected, "{:?}", errors(&p));
        assert!(p.steps[0].consequences.iter().any(|c| c.contains("reagentc")));
        d.parts[0].ordinary = true;
        d.parts[0].kind = "Basic data".into();
        assert!(!simulate(&d, &[Op::Move { key: "p1".into(), offset: 400 * MIB }]).protected);
    }

    #[test]
    fn windows_partitions_stay_put_on_mbr_and_when_hibernated() {
        let up = [Op::Move { key: "p1".into(), offset: 400 * MIB }];
        let mut d = disk();
        d.parts[0].windows = true;
        assert!(simulate(&d, &up).valid, "GPT finds it by ID");
        d.style = "MBR".into();
        assert!(errors(&simulate(&d, &up)).contains(&"move-windows-mbr"));
        let mut d = disk();
        d.parts[0].hibernated = true;
        assert!(errors(&simulate(&d, &up)).contains(&"hibernated"));
        assert!(errors(&simulate(&d, &[Op::Resize { key: "p1".into(), length: 400 * MIB }])).contains(&"hibernated"));
        assert!(simulate(&d, &[Op::Label { key: "p1".into(), label: "x".into() }]).valid);
    }

    #[test]
    fn managed_disks_are_refused() {
        let mut d = disk();
        d.managed = "This is a dynamic disk.".into();
        assert!(errors(&simulate(&d, &[Op::Delete { key: "p1".into() }])).contains(&"disk-managed"));
    }

    #[test]
    fn extending_moves_the_partitions_in_the_way() {
        // Windows' usual layout: C:, then recovery straight after it, then free space.
        let mut d = disk();
        d.parts[1].offset = 501 * MIB;
        d.parts[1].length = 300 * MIB + 512 * 7;
        let ops = extend_into_free(&d, "p1").unwrap();
        let last = (2048 * MIB - 16896) / MIB * MIB;
        let to = (last - d.parts[1].length) / MIB * MIB;
        assert_eq!(ops, vec![Op::Move { key: "p2".into(), offset: to }, Op::Resize { key: "p1".into(), length: to - MIB }]);
        let p = simulate(&d, &ops);
        assert!(p.valid, "{:?}", errors(&p));
        // Nothing in between: only the resize, up to the next partition.
        let ops = extend_into_free(&disk(), "p1").unwrap();
        assert_eq!(ops, vec![Op::Resize { key: "p1".into(), length: 1000 * MIB }]);
        assert!(simulate(&disk(), &ops).valid);
        // No space after the last one; an extended partition in between.
        let mut full = disk();
        full.parts[1].length = last - 1001 * MIB;
        assert!(extend_into_free(&full, "p2").is_err());
        let mut d = disk();
        d.reserved = vec![(501 * MIB, 500 * MIB)];
        assert!(extend_into_free(&d, "p1").unwrap_err().contains("extended partition"));
    }

    #[test]
    fn moves_to_either_edge_of_the_free_space() {
        assert_eq!(move_to_edge(&disk(), "p1", true).unwrap(), Op::Move { key: "p1".into(), offset: 501 * MIB });
        assert_eq!(move_to_edge(&disk(), "p2", false).unwrap(), Op::Move { key: "p2".into(), offset: 501 * MIB });
        let p = simulate(&disk(), &[move_to_edge(&disk(), "p2", true).unwrap()]);
        assert!(p.valid, "{:?}", errors(&p));
        assert!(move_to_edge(&disk(), "p1", false).is_err());
    }

    #[test]
    fn mbr_limits() {
        let mut d = disk();
        d.style = "MBR".into();
        d.capacity = 4;
        d.reserved = vec![(1400 * MIB, 200 * MIB)];
        assert!(simulate(&d, &[create("n1", 600, 100, "FAT32")]).valid);
        assert!(errors(&simulate(&d, &[create("n1", 600, 100, "FAT32"), create("n2", 800, 100, "NTFS")])).contains(&"create-table-full"));
        assert!(errors(&simulate(&d, &[Op::Move { key: "p2".into(), offset: 1450 * MIB }])).contains(&"move-place"));
    }

    #[test]
    fn a_failed_step_leaves_the_layout_unchanged() {
        let p = simulate(&disk(), &[Op::Move { key: "p1".into(), offset: 1100 * MIB }]);
        assert!(!p.valid);
        assert_eq!(p.layouts[0], disk());
    }
}
