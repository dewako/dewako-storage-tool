//! What backup and restore can really do with each file system. The wizard shows this
//! table, and a partition is captured "used space only" only where it says so; every
//! status here is backed by a test named in docs/BACKUP.md.
use serde::Serialize;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    FullySupported,
    PartiallySupported,
    RawBackupOnly,
    Unsupported,
}

#[derive(Serialize, Clone, Debug)]
pub struct Row {
    pub fs: &'static str,
    /// One status and explanation per capability, in `CAPABILITIES` order.
    pub cells: Vec<(Status, &'static str)>,
    pub summary: Status,
}

pub const CAPABILITIES: [&str; 10] = [
    "Detection",
    "Validation",
    "Allocated cluster enumeration",
    "Metadata capture",
    "Live snapshot (VSS)",
    "Backup",
    "Restore",
    "Resize on restore",
    "Encryption compatibility",
    "Verification",
];

use Status::*;

pub fn registry() -> Vec<Row> {
    let common_fat = |name: &'static str| Row {
        fs: name,
        cells: vec![
            (FullySupported, "Boot sector; FAT12/16/32 told apart by cluster count."),
            (FullySupported, "Geometry, FAT copies, FAT32 backup boot sector and FSInfo."),
            (FullySupported, "Every FAT entry read; free clusters are not stored."),
            (FullySupported, "Reserved sectors, every FAT copy and (FAT12/16) the root directory are always stored whole."),
            (Unsupported, "Windows VSS does not snapshot FAT volumes: a live FAT volume is captured offline (locked) instead."),
            (FullySupported, "Used space or every sector."),
            (FullySupported, "Whole disk, or into an existing partition at least as large (boot sector start field updated)."),
            (Unsupported, "Not resized: restored at its original size."),
            (FullySupported, "Archive encryption is independent of the file system."),
            (FullySupported, "Chunk hashes; the restored file system is validated."),
        ],
        summary: FullySupported,
    };
    vec![
        Row {
            fs: "NTFS",
            cells: vec![
                (FullySupported, "Boot sector and $MFT records."),
                (FullySupported, "Boot sector against its backup, $MFTMirr against $MFT, sizes."),
                (FullySupported, "$Bitmap read from the volume (or its VSS snapshot); free clusters are not stored."),
                (FullySupported, "All metadata files are allocated clusters and are stored; the backup boot sector after the last cluster is stored too."),
                (PartiallySupported, "Crash-consistent snapshot through Windows VSS (no application writers are involved, so open databases are as after a power cut)."),
                (FullySupported, "Used space or every sector."),
                (FullySupported, "Whole disk, or into an existing partition at least as large as the file system."),
                (PartiallySupported, "Not shrunk. Into a larger partition it can be extended afterwards (Partitions tab)."),
                (FullySupported, "Compressed, sparse, EFS-encrypted files, hard links and reparse points are kept as they are, because clusters are copied, not files."),
                (FullySupported, "Chunk hashes; the restored file system is validated."),
            ],
            summary: FullySupported,
        },
        common_fat("FAT32"),
        common_fat("FAT16"),
        common_fat("FAT12"),
        Row {
            fs: "exFAT",
            cells: vec![
                (FullySupported, "Boot region."),
                (FullySupported, "Boot checksum, backup boot region, layout, allocation bitmap entry."),
                (FullySupported, "Allocation bitmap read; free clusters are not stored."),
                (FullySupported, "Boot regions and the FAT are always stored whole."),
                (Unsupported, "Windows VSS does not snapshot exFAT volumes: captured offline (locked) instead."),
                (FullySupported, "Used space or every sector."),
                (FullySupported, "Whole disk, or into an existing partition (partition offset updated, checksums resealed)."),
                (Unsupported, "Not resized."),
                (FullySupported, "Independent of the file system."),
                (FullySupported, "Chunk hashes; the restored file system is validated."),
            ],
            summary: FullySupported,
        },
        Row {
            fs: "BitLocker",
            cells: vec![
                (FullySupported, "Recognised by its boot sector."),
                (Unsupported, "Contents are encrypted; nothing inside can be checked."),
                (Unsupported, "Used space cannot be read through the encryption."),
                (RawBackupOnly, "Every sector, so BitLocker's own metadata is kept."),
                (Unsupported, "Not snapshotted: back it up offline, or unlock and back up the volume's files."),
                (RawBackupOnly, "Every sector; it stays BitLocker-encrypted inside the archive."),
                (RawBackupOnly, "Sector by sector to the same size; it needs its BitLocker key to open."),
                (Unsupported, "Not resized."),
                (FullySupported, "The archive's encryption wraps BitLocker's."),
                (PartiallySupported, "Chunk hashes only; the volume itself cannot be validated."),
            ],
            summary: RawBackupOnly,
        },
        Row {
            fs: "Other / unknown (ReFS, ext4, LDM, Storage Spaces, …)",
            cells: vec![
                (PartiallySupported, "Named where recognised (ReFS, ext, APFS, …) but not interpreted."),
                (Unsupported, "Not validated."),
                (Unsupported, "Not read."),
                (RawBackupOnly, "Every sector, or excluded at your choice (always listed)."),
                (Unsupported, "Not snapshotted by this app."),
                (RawBackupOnly, "Every sector."),
                (RawBackupOnly, "Sector by sector to the same place or an equal or larger partition; dynamic disks and Storage Spaces are not validated after restore."),
                (Unsupported, "Not resized."),
                (FullySupported, "Independent of the file system."),
                (PartiallySupported, "Chunk hashes only."),
            ],
            summary: RawBackupOnly,
        },
    ]
}

/// The summary status for a file system name.
pub fn status_of(fs: &str) -> Status {
    registry().into_iter().find(|r| r.fs == fs).map_or(RawBackupOnly, |r| r.summary)
}

pub fn label(s: Status) -> &'static str {
    match s {
        FullySupported => "fully supported",
        PartiallySupported => "partially supported",
        RawBackupOnly => "raw backup only",
        Unsupported => "unsupported",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_row_has_every_capability() {
        for r in super::registry() {
            assert_eq!(r.cells.len(), super::CAPABILITIES.len(), "{}", r.fs);
        }
        assert_eq!(super::status_of("NTFS"), super::Status::FullySupported);
        assert_eq!(super::status_of("ReFS"), super::Status::RawBackupOnly);
    }
}
