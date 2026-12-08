//! What this app can really do with each file system, and how.
//!
//! The planner refuses any operation whose entry here is not `Supported`, so this table
//! is the single place that decides what the screen offers. An entry is marked
//! supported only when the implementation behind it is complete and covered by tests
//! (see docs/PARTITION-ENGINE.md for the test that backs each one).
use super::fs::FsKind;
use serde::Serialize;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Detection,
    Validation,
    AllocationAnalysis,
    Shrink,
    Expand,
    Move,
    MetadataPreservation,
    Verification,
    Recovery,
}

pub const ALL: [Capability; 9] = [
    Capability::Detection,
    Capability::Validation,
    Capability::AllocationAnalysis,
    Capability::Shrink,
    Capability::Expand,
    Capability::Move,
    Capability::MetadataPreservation,
    Capability::Verification,
    Capability::Recovery,
];

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Supported,
    Unsupported,
}

#[derive(Serialize, Clone, Debug)]
pub struct Support {
    pub capability: Capability,
    pub level: Level,
    /// How it is done, or why it is not offered.
    pub how: &'static str,
    /// Whether Windows can keep the volume mounted while it runs.
    pub online: bool,
}

const fn yes(capability: Capability, online: bool, how: &'static str) -> Support {
    Support { capability, level: Level::Supported, how, online }
}
const fn no(capability: Capability, how: &'static str) -> Support {
    Support { capability, level: Level::Unsupported, how, online: false }
}

/// The registry entry for one file system and capability.
pub fn support(fs: FsKind, c: Capability) -> Support {
    use Capability::*;
    match (fs, c) {
        (FsKind::Ntfs, Detection) => yes(c, true, "Boot sector and file records read from the disk."),
        (FsKind::Ntfs, Validation) => yes(c, true, "Boot sector against its backup, the first file records against $MFTMirr, the file table and bitmap against the volume size."),
        (FsKind::Ntfs, AllocationAnalysis) => yes(c, true, "Cluster bitmap from the NTFS driver while mounted, or from $Bitmap on the disk, with the metadata NTFS keeps in place ($MFT start, $MFTMirr, $LogFile, $Boot)."),
        (FsKind::Ntfs, Shrink) => yes(c, true, "Online, through the NTFS driver: it stops allocating past the new end, files in the way are relocated with FSCTL_MOVE_FILE (NTFS logs every move in its own journal), and the shrink is committed only if nothing is left there. Otherwise it is cancelled and nothing has changed."),
        (FsKind::Ntfs, Expand) => yes(c, true, "Online: the partition grows into free space directly after it, then the NTFS driver extends the file system (FSCTL_EXTEND_VOLUME)."),
        (FsKind::Ntfs, Move) => yes(c, false, "Offline: the volume is locked and dismounted, its sectors are copied to the new place in an order that never overwrites data not yet copied, every chunk is verified, the boot sector's partition start is updated, then the partition table. Needs files on it closed; not possible for the Windows volume."),
        (FsKind::Ntfs, MetadataPreservation) => yes(c, true, "Shrink and expand are done by NTFS itself; a move copies every sector, so all metadata, permissions, streams and the journal move unchanged."),
        (FsKind::Ntfs, Verification) => yes(c, true, "After each operation: the partition table is read back and compared with the plan, and the file system at its place is validated again."),
        (FsKind::Ntfs, Recovery) => yes(c, true, "Every stage is journaled first; an interrupted move resumes from its last verified point."),

        (k, Detection) if k.is_fat() || k == FsKind::ExFat => yes(c, true, "Boot sector read from the disk; FAT12, FAT16 and FAT32 told apart by cluster count."),
        (FsKind::ExFat, Validation) => yes(c, true, "Boot region checksum, the backup boot region, the layout against the volume size, and the allocation bitmap entry."),
        (k, Validation) if k.is_fat() => yes(c, true, "Boot sector geometry, FAT32 backup boot sector and FSInfo, every FAT copy against the first, and the media byte."),
        (k, AllocationAnalysis) if k.is_fat() => yes(c, true, "Every FAT entry read from the disk."),
        (FsKind::ExFat, AllocationAnalysis) => yes(c, true, "The allocation bitmap read from the disk."),
        (FsKind::ExFat, Shrink) => yes(c, false, "Offline: the volume is locked and dismounted; clusters past the new end are copied into free clusters lower down and read back, then an undo record of every metadata sector about to change is saved, both boot sectors are made unmountable, and the FAT, directories, allocation bitmap and boot regions are rewritten. Refused on a dirty volume, TexFAT, vendor allocations or any inconsistency found while reading it."),
        (FsKind::ExFat, Expand) => yes(c, false, "Offline: the partition grows into free space directly after it, then the file system is rebuilt for the larger cluster count; when the FAT needs more room, the cluster heap start moves and every cluster number is rewritten. Windows cannot extend exFAT."),
        (k, Shrink) if k.is_fat() => no(c, "Not offered: shrinking FAT means rewriting the FAT, which this app does not do yet."),
        (k, Expand) if k.is_fat() => no(c, "Not offered: growing FAT means rebuilding the FAT for more clusters, which this app does not do yet. Windows cannot extend it either."),
        (k, Move) if k.is_fat() || k == FsKind::ExFat => yes(c, false, "Offline: the same verified sector copy as NTFS. FAT and exFAT address everything relative to the volume start; the boot sector's record of the partition start is updated (exFAT boot checksums resealed)."),
        (k, MetadataPreservation) if k.is_fat() || k == FsKind::ExFat => yes(c, false, "A move copies every sector unchanged."),
        (k, Verification) if k.is_fat() || k == FsKind::ExFat => yes(c, true, "The partition table read back and the file system validated again at its new place."),
        (FsKind::ExFat, Recovery) => yes(c, false, "An interrupted move resumes from its last verified point; an interrupted resize is rolled back exactly from its undo record (Partitions screen or Interrupted jobs)."),
        (k, Recovery) if k.is_fat() => yes(c, false, "An interrupted move resumes from its last verified point."),

        (FsKind::BitLocker, Detection) => yes(c, true, "Recognised by its boot sector."),
        (FsKind::BitLocker, _) => no(c, "Encrypted volumes are protected: suspend or remove BitLocker in Windows first."),
        (FsKind::Unknown, _) => no(c, "This file system is not recognised, so nothing but delete and format is offered."),
        _ => no(c, "Not offered."),
    }
}

#[cfg(test)]
pub fn supported(fs: FsKind, c: Capability) -> bool {
    support(fs, c).level == Level::Supported
}

#[derive(Serialize)]
pub struct Row {
    pub fs: FsKind,
    pub capabilities: Vec<Support>,
}

/// The whole registry, for the screen and the documentation.
pub fn registry() -> Vec<Row> {
    [FsKind::Ntfs, FsKind::Fat12, FsKind::Fat16, FsKind::Fat32, FsKind::ExFat, FsKind::BitLocker, FsKind::Unknown]
        .into_iter()
        .map(|fs| Row { fs, capabilities: ALL.iter().map(|&c| support(fs, c)).collect() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_implemented_operations_are_supported() {
        assert!(supported(FsKind::Ntfs, Capability::Shrink));
        assert!(supported(FsKind::Ntfs, Capability::Expand));
        assert!(supported(FsKind::Ntfs, Capability::Move));
        // exFAT resizes offline through exfatresize; FAT does not resize at all.
        assert_eq!(support(FsKind::ExFat, Capability::Shrink).level, Level::Supported);
        assert_eq!(support(FsKind::ExFat, Capability::Expand).level, Level::Supported);
        for k in [FsKind::Fat12, FsKind::Fat16, FsKind::Fat32, FsKind::ExFat] {
            assert_eq!(supported(k, Capability::Shrink), k == FsKind::ExFat, "{k:?}");
            assert_eq!(supported(k, Capability::Expand), k == FsKind::ExFat, "{k:?}");
            assert!(supported(k, Capability::Move), "{k:?}");
            assert!(supported(k, Capability::Validation), "{k:?}");
        }
        for c in ALL {
            assert!(!supported(FsKind::Unknown, c));
            assert_eq!(supported(FsKind::BitLocker, c), c == Capability::Detection);
        }
        assert_eq!(registry().len(), 7);
        assert!(!support(FsKind::Ntfs, Capability::Move).online);
    }
}
