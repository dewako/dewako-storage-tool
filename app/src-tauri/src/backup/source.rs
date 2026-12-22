//! Turns a disk, its partition table and the user's choices into the list of extents to
//! capture and the manifest's partition entries. Works on any `Device`, so the same code
//! plans real disks, VSS snapshots and test images.
use super::capability;
use super::capture::{self, Choice, Extent};
use super::format::NO_PART;
use super::manifest::{Exclusion, Method, PartEntry};
use crate::storage::device::Device;
use crate::storage::fs::{self, FsKind, Part};
use crate::storage::table::Table;

/// A partition read from somewhere other than the disk itself: a VSS snapshot volume.
pub struct Volume<'a> {
    pub part_offset: u64,
    pub source: usize,
    pub dev: &'a dyn Device,
    pub consistency: String,
}

pub struct Selection {
    pub whole_disk: bool,
    /// Offsets of the partitions picked (ignored for a whole disk: all are in it).
    pub parts: Vec<u64>,
    /// Partitions the user left out of a whole-disk backup on purpose.
    pub excluded: Vec<u64>,
}

pub struct Built {
    pub parts: Vec<PartEntry>,
    pub extents: Vec<Extent>,
    pub disk_ranges: Vec<(u64, u64)>,
    pub limitations: Vec<String>,
    pub bytes: u64,
}

pub fn build(
    dev: &dyn Device,
    table: &Table,
    sel: &Selection,
    choice: Choice,
    raw_allowed: bool,
    volumes: &[Volume],
    consistency_default: &dyn Fn(u64) -> String,
    letters: &dyn Fn(u64) -> (String, String),
) -> Result<Built, String> {
    let mut parts = Vec::new();
    let mut extents = Vec::new();
    let mut limitations = Vec::new();
    let block = 4096u64.max(dev.sector());
    for (i, e) in table.entries.iter().enumerate() {
        let index = i as u16;
        let picked = if sel.whole_disk { !sel.excluded.contains(&e.offset) } else { sel.parts.contains(&e.offset) };
        let vol = volumes.iter().find(|v| v.part_offset == e.offset);
        let (rdev, roff, source): (&dyn Device, u64, usize) = match vol {
            Some(v) => (v.dev, 0, v.source),
            None => (dev, e.offset, 0),
        };
        let info = fs::analyze(&Part { dev: rdev, offset: roff, length: e.length.min(rdev.len().saturating_sub(roff)) }, vol.is_some(), false);
        let fs_name = match info.kind {
            FsKind::Unknown => {
                let mut r = capture::DevRead { dev: rdev, pos: 0 };
                crate::fastcopy::identify(&mut r, roff, e.length.min(rdev.len().saturating_sub(roff))).name.to_string()
            }
            k => k.name().to_string(),
        };
        let (letter, label) = letters(e.offset);
        let mut entry = PartEntry {
            index,
            number: i as u32 + 1,
            offset: e.offset,
            length: e.length,
            type_id: e.type_id.clone(),
            kind: e.kind.clone(),
            unique: e.unique.clone(),
            name: e.name.clone(),
            attributes: e.attributes,
            active: e.active,
            logical: e.logical,
            letter,
            label,
            fs: fs_name.clone(),
            fs_sector: info.sector,
            fs_size: info.size,
            support: capability::label(capability::status_of(&fs_name)).into(),
            method: Method::Excluded,
            captured: 0,
            consistency: vol.map_or_else(|| consistency_default(e.offset), |v| v.consistency.clone()),
            notes: info.issues.iter().filter(|x| x.severity != crate::storage::Severity::Info).map(|x| x.message.clone()).collect(),
            exclusions: Vec::new(),
        };
        if !picked {
            entry.notes.push(if sel.whole_disk { "Left out of the backup at your choice.".into() } else { "Not selected.".into() });
            entry.consistency = String::new();
            parts.push(entry);
            continue;
        }
        let used = if matches!(info.kind, FsKind::Ntfs | FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 | FsKind::ExFat) && !info.has_errors() {
            capture::used_space(rdev, roff, e.length.min(rdev.len().saturating_sub(roff)))
        } else {
            None
        };
        if info.has_errors() && info.kind != FsKind::Unknown {
            entry.notes.push(format!("{} has errors, so its used space is not trusted.", info.kind.name()));
        }
        capture::decide(&mut entry, used.as_ref(), choice, raw_allowed);
        let ranges: Vec<(u64, u64)> = match entry.method {
            Method::UsedSpace => {
                let rel: Vec<(u64, u64)> = used.unwrap().into_iter().map(|(s, l)| (s - roff, l)).collect();
                capture::merge(rel, block, e.length)
            }
            Method::EverySector => vec![(0, e.length)],
            Method::Excluded => vec![],
        };
        // A snapshot of an NTFS volume holds, inside the volume, the files in which Windows keeps
        // the snapshot's own storage. They change while the snapshot exists, so what is read from
        // them cannot be verified. They are found exactly from the volume's file table (an error
        // if that cannot be proved) and stored as zeros, and listed.
        let mut zeroed: Vec<(u64, u64)> = Vec::new();
        if vol.is_some() && info.kind == FsKind::Ntfs && entry.method != Method::Excluded {
            let storage = crate::undelete::shadow_storage(&mut capture::DevRead { dev: rdev, pos: 0 }).map_err(|why| {
                format!(
                    "The files in which Windows keeps the snapshot's own storage on {} could not be identified exactly ({why}). They change while the snapshot exists, so this volume cannot be backed up live and verified. Back it up from the recovery environment (offline mode) instead.",
                    if entry.letter.is_empty() { format!("partition {}", entry.number) } else { format!("{}:", entry.letter) }
                )
            })?;
            for f in &storage.files {
                for &(s, l) in &f.ranges {
                    let l = l.min(e.length.saturating_sub(s));
                    if l > 0 {
                        entry.exclusions.push(Exclusion {
                            what: format!("System Volume Information\\{}", f.name),
                            offset: s,
                            length: l,
                            why: "Windows' own storage for the snapshot: it changes while the snapshot exists, so it cannot be captured or verified. Stored as zeros.".into(),
                        });
                    }
                }
            }
            zeroed = storage.ranges.iter().map(|&(s, l)| (s, l.min(e.length.saturating_sub(s)))).filter(|r| r.1 > 0).collect();
            if !entry.exclusions.is_empty() {
                let total: u64 = zeroed.iter().map(|r| r.1).sum();
                let text = format!(
                    "The snapshot's own storage ({} MiB in {} range(s)) is stored as zeros, not as it was: this is not a sector-for-sector image of the volume.",
                    total.div_ceil(1 << 20),
                    entry.exclusions.len()
                );
                entry.consistency = format!("{} {text}", entry.consistency);
                entry.notes.push(text.clone());
                limitations.push(format!("{}: {text}", if entry.letter.is_empty() { format!("partition {}", entry.number) } else { format!("{}:", entry.letter) }));
            }
        }
        // Data ranges exclude the stored-as-zeros ones; those are added back as extents of their own.
        let kept = capture::subtract(&ranges, &zeroed);
        let zero_ranges = capture::intersect(&ranges, &zeroed);
        let mut items: Vec<(u64, u64, bool)> = kept.into_iter().map(|(s, l)| (s, l, false)).chain(zero_ranges.into_iter().map(|(s, l)| (s, l, true))).collect();
        items.sort_unstable();
        for (s, l, zero) in items {
            let l = l.min(e.length - s);
            if zero {
                extents.push(Extent { offset: e.offset + s, length: l, part: index, source: capture::ZERO_SOURCE, source_offset: 0 });
                entry.captured += l;
                continue;
            }
            if vol.is_some() && s + l > rdev.len() {
                let inside = rdev.len().saturating_sub(s).min(l);
                if inside > 0 {
                    extents.push(Extent { offset: e.offset + s, length: inside, part: index, source, source_offset: s });
                }
                extents.push(Extent { offset: e.offset + s + inside, length: l - inside, part: index, source: 0, source_offset: e.offset + s + inside });
            } else {
                extents.push(Extent { offset: e.offset + s, length: l, part: index, source, source_offset: roff + s });
            }
            entry.captured += l;
        }
        parts.push(entry);
    }
    // Disk areas outside partitions: the table and boot code at least, always.
    let all: Vec<(u64, u64)> = table.entries.iter().map(|e| (e.offset, e.length)).chain(table.containers.iter().copied()).collect();
    let mut disk_ranges = if sel.whole_disk {
        capture::disk_ranges(dev.len(), &table.entries.iter().map(|e| (e.offset, e.length)).collect::<Vec<_>>(), choice == Choice::EverySector)
    } else {
        let first = table.entries.iter().map(|e| e.offset).min().unwrap_or(1 << 20).min(1 << 20);
        vec![(0, first)]
    };
    // Extended-partition boot records (EBRs) sit inside the container, outside any
    // logical partition: keep the sector before each logical partition.
    for e in table.entries.iter().filter(|e| e.logical) {
        if e.offset >= dev.sector() {
            disk_ranges.push((e.offset - dev.sector(), dev.sector()));
        }
    }
    let _ = all;
    disk_ranges = capture::merge(disk_ranges, dev.sector(), dev.len());
    // Never let a disk range overlap a partition's captured data twice.
    let mut disk_extents: Vec<Extent> = Vec::new();
    for (s, l) in &disk_ranges {
        let mut cuts = vec![(*s, *l)];
        for e in &table.entries {
            cuts = cuts
                .into_iter()
                .flat_map(|(a, n)| {
                    let (b, m) = (e.offset, e.length);
                    if a + n <= b || b + m <= a {
                        vec![(a, n)]
                    } else {
                        let mut v = vec![];
                        if a < b {
                            v.push((a, b - a));
                        }
                        if a + n > b + m {
                            v.push((b + m, a + n - b - m));
                        }
                        v
                    }
                })
                .collect();
        }
        for (a, n) in cuts {
            disk_extents.push(Extent { offset: a, length: n, part: NO_PART, source: 0, source_offset: a });
        }
    }
    let disk_ranges: Vec<(u64, u64)> = disk_extents.iter().map(|e| (e.offset, e.length)).collect();
    let mut all_extents = disk_extents;
    all_extents.extend(extents);
    all_extents.sort_by_key(|e| e.offset);
    if table.style == crate::storage::table::Style::Raw {
        limitations.push("The disk has no partition table: it is captured sector by sector.".into());
        if all_extents.is_empty() {
            all_extents.push(Extent { offset: 0, length: dev.len(), part: NO_PART, source: 0, source_offset: 0 });
        }
    }
    let bytes = all_extents.iter().map(|e| e.length).sum();
    Ok(Built { parts, extents: all_extents, disk_ranges, limitations, bytes })
}
