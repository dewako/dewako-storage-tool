//! File systems recognised from their own structures, validated, and their cluster
//! allocation read: NTFS, FAT12, FAT16, FAT32 and exFAT. BitLocker volumes are
//! recognised so they can be protected, not opened.
//!
//! Everything here only reads. On a volume Windows has mounted, the raw sectors can
//! lag behind what the file system has cached, so mismatches found there (mirrors,
//! FAT copies) are reported as warnings, not as damage.
use super::device::Device;
use super::{le16, le32, le64, Issue};
use serde::Serialize;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FsKind {
    #[serde(rename = "NTFS")]
    Ntfs,
    #[serde(rename = "FAT12")]
    Fat12,
    #[serde(rename = "FAT16")]
    Fat16,
    #[serde(rename = "FAT32")]
    Fat32,
    #[serde(rename = "exFAT")]
    ExFat,
    #[serde(rename = "BitLocker")]
    BitLocker,
    #[serde(rename = "Unknown")]
    Unknown,
}

impl FsKind {
    pub fn name(self) -> &'static str {
        match self {
            FsKind::Ntfs => "NTFS",
            FsKind::Fat12 => "FAT12",
            FsKind::Fat16 => "FAT16",
            FsKind::Fat32 => "FAT32",
            FsKind::ExFat => "exFAT",
            FsKind::BitLocker => "BitLocker",
            FsKind::Unknown => "Unknown",
        }
    }
    pub fn from_name(name: &str) -> FsKind {
        match name.to_ascii_uppercase().as_str() {
            "NTFS" => FsKind::Ntfs,
            "FAT12" => FsKind::Fat12,
            "FAT16" | "FAT" => FsKind::Fat16,
            "FAT32" => FsKind::Fat32,
            "EXFAT" => FsKind::ExFat,
            "BITLOCKER" => FsKind::BitLocker,
            _ => FsKind::Unknown,
        }
    }
    pub fn is_fat(self) -> bool {
        matches!(self, FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32)
    }
}

/// A region of the volume that the file system keeps in place.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Fixed {
    pub name: String,
    pub first: u64,
    pub count: u64,
}

/// Which clusters are in use.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Allocation {
    pub clusters: u64,
    pub used: u64,
    pub last_used: Option<u64>,
    /// Used clusters in each of up to 128 equal slices of the volume, for estimates and
    /// for the allocation map on screen.
    pub bins: Vec<u64>,
    pub bin_clusters: u64,
    /// Metadata the file system does not move (NTFS), with where it lies.
    pub fixed: Vec<Fixed>,
    /// Where the data area's cluster 0 starts, in bytes from the volume start (FAT and
    /// exFAT number data clusters from 2 within it; NTFS clusters start at 0).
    pub heap: u64,
    /// "raw" when read from the sectors here, "driver" when the file system reported it.
    pub source: String,
}

impl Allocation {
    /// From a bitmap where bit `c` (least significant first) marks cluster `c` used.
    /// Bits past `clusters` are ignored. Counts a byte at a time.
    pub fn from_bits(bits: &[u8], clusters: u64, _first: u64) -> Allocation {
        // Bins of whole bytes, so each byte falls in exactly one.
        let bin_clusters = (clusters.div_ceil(128).max(1)).div_ceil(8) * 8;
        let mut a = Allocation { clusters, bin_clusters, bins: vec![0; clusters.div_ceil(bin_clusters) as usize], ..Allocation::default() };
        let full = (clusters / 8) as usize;
        let tail = (clusters % 8) as u32;
        for (i, &byte) in bits.iter().take(full + usize::from(tail > 0)).enumerate() {
            let byte = if i == full { byte & ((1u8 << tail) - 1) } else { byte };
            if byte == 0 {
                continue;
            }
            let n = u64::from(byte.count_ones());
            a.used += n;
            a.bins[(i as u64 * 8 / bin_clusters) as usize] += n;
            a.last_used = Some(i as u64 * 8 + 7 - u64::from(byte.leading_zeros()));
        }
        a
    }

    /// Used clusters from `cluster` on, estimated from the bins where the boundary
    /// falls inside one.
    #[cfg(test)]
    pub fn used_from(&self, cluster: u64) -> u64 {
        let b = (cluster / self.bin_clusters) as usize;
        let mut sum: u64 = self.bins.iter().skip(b + 1).sum();
        if let Some(&partial) = self.bins.get(b) {
            let into = cluster - b as u64 * self.bin_clusters;
            sum += partial * (self.bin_clusters - into.min(self.bin_clusters)) / self.bin_clusters;
        }
        sum
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct FsInfo {
    pub kind: FsKind,
    pub serial: String,
    /// The file system's own sector size.
    pub sector: u64,
    pub cluster: u64,
    pub clusters: u64,
    /// How many bytes of the partition the file system covers.
    pub size: u64,
    /// The volume's own record of where its partition starts, in sectors (NTFS and FAT
    /// "hidden sectors", exFAT "partition offset"); 0 when not kept.
    pub start_field: u64,
    pub encrypted: bool,
    pub issues: Vec<Issue>,
    pub allocation: Option<Allocation>,
    /// The smallest size the file system could have with its data where it is now,
    /// in bytes; with NTFS, which moves files itself when shrinking, an estimate of the
    /// smallest size it can shrink to.
    pub min_size: Option<u64>,
    /// Milliseconds spent reading the allocation, apart from validation.
    pub allocation_ms: f64,
}

impl FsInfo {
    fn new(kind: FsKind) -> FsInfo {
        FsInfo {
            kind,
            serial: String::new(),
            sector: 0,
            cluster: 0,
            clusters: 0,
            size: 0,
            start_field: 0,
            encrypted: false,
            issues: Vec::new(),
            allocation: None,
            min_size: None,
            allocation_ms: 0.0,
        }
    }
    pub fn has_errors(&self) -> bool {
        self.issues.iter().any(|i| i.severity == super::Severity::Error)
    }
}

/// A view of one partition of a device, with offsets from the partition start.
pub struct Part<'a> {
    pub dev: &'a dyn Device,
    pub offset: u64,
    pub length: u64,
}

impl Part<'_> {
    pub fn read(&self, at: u64, length: usize) -> std::io::Result<Vec<u8>> {
        if at + length as u64 > self.length {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "past the end of the partition"));
        }
        self.dev.read_span(self.offset + at, length)
    }
}

/// Recognises the file system on a partition from its boot sector.
pub fn detect(boot: &[u8]) -> FsKind {
    if boot.len() < 512 {
        return FsKind::Unknown;
    }
    match &boot[3..11] {
        b"NTFS    " => return FsKind::Ntfs,
        b"EXFAT   " => return FsKind::ExFat,
        b"-FVE-FS-" => return FsKind::BitLocker,
        _ => {}
    }
    if boot[510] != 0x55 || boot[511] != 0xAA {
        return FsKind::Unknown;
    }
    let bps = u64::from(le16(boot, 11));
    let spc = u64::from(boot[13]);
    if ![512, 1024, 2048, 4096].contains(&bps) || spc == 0 || !spc.is_power_of_two() || le16(boot, 14) == 0 || boot[16] == 0 {
        return FsKind::Unknown;
    }
    match fat_geometry(boot) {
        Some(g) if g.clusters < 4085 => FsKind::Fat12,
        Some(g) if g.clusters < 65525 => FsKind::Fat16,
        Some(_) => FsKind::Fat32,
        None => FsKind::Unknown,
    }
}

/// Reads, validates and (with `allocation`) maps the file system on a partition.
/// `live` says Windows has it mounted.
pub fn analyze(part: &Part, live: bool, allocation: bool) -> FsInfo {
    let boot = match part.read(0, 512.min(part.length as usize)) {
        Ok(b) if b.len() == 512 => b,
        Ok(_) => return FsInfo::new(FsKind::Unknown),
        Err(e) => {
            let mut f = FsInfo::new(FsKind::Unknown);
            f.issues.push(Issue::error("fs-unreadable", format!("The first sector could not be read: {e}.")));
            return f;
        }
    };
    let mut info = match detect(&boot) {
        FsKind::Ntfs => ntfs(part, &boot, live, allocation),
        FsKind::ExFat => exfat(part, &boot, allocation),
        k if k.is_fat() => fat(part, &boot, k, live, allocation),
        FsKind::BitLocker => {
            let mut f = FsInfo::new(FsKind::BitLocker);
            f.encrypted = true;
            f.issues.push(Issue::info("encrypted", "This volume is encrypted with BitLocker; it is protected from changes here."));
            f
        }
        _ => FsInfo::new(FsKind::Unknown),
    };
    if info.size > part.length {
        info.issues.push(Issue::error(
            "fs-larger-than-partition",
            format!(
                "The file system says it is {} bytes, larger than its partition ({} bytes). Writing near its end would damage the next partition.",
                info.size, part.length
            ),
        ));
    } else if info.kind != FsKind::Unknown && info.size > 0 && part.length - info.size >= super::MIB {
        info.issues.push(Issue::info(
            "fs-smaller-than-partition",
            format!("{} at the end of the partition is not used by the file system.", super::size(part.length - info.size)),
        ));
    }
    if live {
        for i in &mut info.issues {
            if i.code.ends_with("-differs") && i.severity == super::Severity::Error {
                i.severity = super::Severity::Warning;
                i.message.push_str(" (Windows has this volume mounted, so its sectors may be mid-update.)");
            }
        }
    }
    info
}

// ---- NTFS ----

fn ntfs(part: &Part, boot: &[u8], live: bool, allocation: bool) -> FsInfo {
    let mut f = FsInfo::new(FsKind::Ntfs);
    let bps = u64::from(le16(boot, 11));
    let spc_raw = boot[13];
    let spc = if spc_raw > 0x80 { 1u64 << (256 - u32::from(spc_raw)) } else { u64::from(spc_raw) };
    if ![512, 1024, 2048, 4096].contains(&bps) || spc == 0 || !spc.is_power_of_two() {
        f.issues.push(Issue::error("ntfs-geometry", "The NTFS boot sector has an invalid sector or cluster size."));
        return f;
    }
    if boot[510] != 0x55 || boot[511] != 0xAA {
        f.issues.push(Issue::error("ntfs-signature", "The NTFS boot sector has no signature."));
    }
    let total = le64(boot, 0x28);
    f.sector = bps;
    f.cluster = bps * spc;
    f.clusters = total / spc;
    f.size = (total + 1) * bps; // the backup boot sector follows the last counted sector
    f.start_field = u64::from(le32(boot, 0x1C));
    f.serial = format!("{:016X}", le64(boot, 0x48));
    let record_size = match boot[0x40] as i8 {
        n if n < 0 => 1u64 << (-i32::from(n)),
        n => n as u64 * f.cluster,
    };
    let (mft, mirror) = (le64(boot, 0x30), le64(boot, 0x38));
    if !(512..=65536).contains(&record_size) || !record_size.is_power_of_two() {
        f.issues.push(Issue::error("ntfs-record-size", "The NTFS boot sector gives an invalid file record size."));
        return f;
    }
    if mft >= f.clusters || mirror >= f.clusters {
        f.issues.push(Issue::error("ntfs-mft-outside", "The NTFS file table lies outside the volume."));
        return f;
    }
    // The backup boot sector, in the sector after the last one NTFS counts.
    match part.read(total * bps, bps as usize) {
        Ok(backup) if backup[..512] == boot[..512] => {}
        Ok(_) => f.issues.push(Issue::error(
            "ntfs-backup-boot-differs",
            "The NTFS backup boot sector differs from the boot sector.",
        )),
        Err(_) => f.issues.push(Issue::error("ntfs-backup-boot-missing", "The NTFS backup boot sector could not be read.")),
    }
    let rs = record_size as usize;
    // $MFTMirr holds copies of the first four file records.
    let mirrored = 4 * rs;
    let records = part.read(mft * f.cluster, 16 * rs);
    let mirror_copy = part.read(mirror * f.cluster, mirrored);
    let (Ok(records), Ok(mirror_copy)) = (records, mirror_copy) else {
        f.issues.push(Issue::error("ntfs-mft-unreadable", "The NTFS file table could not be read."));
        return f;
    };
    if records[..mirrored] != mirror_copy[..] {
        f.issues.push(Issue::error("ntfs-mirror-differs", "The first file records differ from their mirror ($MFTMirr)."));
    }
    let record = |n: usize| -> Option<crate::volresize::Facts> {
        let mut r = records.get(n * rs..(n + 1) * rs)?.to_vec();
        crate::volresize::unfix(&mut r, bps as usize).then_some(())?;
        crate::volresize::facts(&r, n as u64)
    };
    let names = ["$MFT", "$MFTMirr", "$LogFile", "$Volume", "$AttrDef", "(root)", "$Bitmap", "$Boot"];
    let mut facts = Vec::new();
    for (n, name) in names.iter().enumerate() {
        match record(n) {
            Some(r) => facts.push(r),
            None => {
                f.issues.push(Issue::error("ntfs-record-damaged", format!("File record {n} ({name}) is damaged.")));
                return f;
            }
        }
    }
    let data = |n: usize| facts[n].streams.iter().find(|(k, name, _)| *k == 0x80 && name.is_empty()).map(|s| s.2.clone());
    let mut fixed = Vec::new();
    for (n, label) in [(0usize, "$MFT (first records)"), (1, "$MFTMirr"), (2, "$LogFile"), (7, "$Boot")] {
        let runs = data(n).unwrap_or_default();
        let runs: Vec<_> = if n == 0 { runs.into_iter().take(1).collect() } else { runs };
        for (_, lcn, count) in runs {
            if let Some(lcn) = lcn {
                let count = if n == 0 { count.min((16 * record_size).div_ceil(f.cluster)) } else { count };
                fixed.push(Fixed { name: label.into(), first: lcn, count });
            }
        }
    }
    if !allocation {
        return f;
    }
    let alloc_started = std::time::Instant::now();
    let Some(bitmap_runs) = data(6) else {
        f.issues.push(Issue::error("ntfs-bitmap-missing", "The NTFS cluster bitmap ($Bitmap) has no data."));
        return f;
    };
    let mut bits = Vec::with_capacity(f.clusters.div_ceil(8) as usize);
    let want = f.clusters.div_ceil(8) as usize;
    for (_, lcn, count) in bitmap_runs {
        if bits.len() >= want {
            break;
        }
        let bytes = (count * f.cluster).min((want - bits.len()) as u64) as usize;
        match lcn {
            Some(lcn) => match part.read(lcn * f.cluster, bytes) {
                Ok(b) => bits.extend(b),
                Err(e) => {
                    f.issues.push(Issue::error("ntfs-bitmap-unreadable", format!("The cluster bitmap could not be read: {e}.")));
                    return f;
                }
            },
            None => bits.extend(std::iter::repeat_n(0, bytes)),
        }
    }
    let map = Allocation::from_bits(&bits, f.clusters, 0);
    set_ntfs_allocation(&mut f, map, fixed, live);
    f.allocation_ms = alloc_started.elapsed().as_secs_f64() * 1000.0;
    f
}

/// Records NTFS allocation and the estimated smallest size: the used space with some
/// room to spare, and never below the end of metadata NTFS keeps in place.
pub fn set_ntfs_allocation(f: &mut FsInfo, mut a: Allocation, fixed: Vec<Fixed>, live: bool) {
    let fixed_end = fixed.iter().map(|x| x.first + x.count).max().unwrap_or(0);
    a.fixed = fixed;
    a.source = if live { "driver".into() } else { "raw".into() };
    let used = a.used * f.cluster;
    // Room for the file table and log to keep working, as Windows also leaves.
    let spare = (used / 10).clamp(32 << 20, 1 << 30);
    let floor = (used + spare).max(fixed_end * f.cluster) + f.sector;
    f.min_size = Some(floor.div_ceil(super::MIB) * super::MIB);
    f.allocation = Some(a);
}

// ---- FAT12, FAT16, FAT32 ----

struct FatGeometry {
    bps: u64,
    reserved: u64,
    fats: u64,
    fat_sectors: u64,
    root_sectors: u64,
    total: u64,
    data_start: u64,
    clusters: u64,
}

fn fat_geometry(boot: &[u8]) -> Option<FatGeometry> {
    let bps = u64::from(le16(boot, 11));
    let spc = u64::from(boot[13]);
    let reserved = u64::from(le16(boot, 14));
    let fats = u64::from(boot[16]);
    let root_entries = u64::from(le16(boot, 17));
    let total = match le16(boot, 19) {
        0 => u64::from(le32(boot, 32)),
        n => u64::from(n),
    };
    let fat_sectors = match le16(boot, 22) {
        0 => u64::from(le32(boot, 36)),
        n => u64::from(n),
    };
    if bps == 0 || spc == 0 || fat_sectors == 0 || total == 0 {
        return None;
    }
    let root_sectors = (root_entries * 32).div_ceil(bps);
    let data_start = reserved + fats * fat_sectors + root_sectors;
    let clusters = total.checked_sub(data_start)? / spc;
    Some(FatGeometry { bps, reserved, fats, fat_sectors, root_sectors, total, data_start, clusters })
}

fn fat(part: &Part, boot: &[u8], kind: FsKind, live: bool, allocation: bool) -> FsInfo {
    let mut f = FsInfo::new(kind);
    let Some(g) = fat_geometry(boot) else {
        f.issues.push(Issue::error("fat-geometry", "The FAT boot sector's geometry is invalid."));
        return f;
    };
    let spc = u64::from(boot[13]);
    f.sector = g.bps;
    f.cluster = g.bps * spc;
    f.clusters = g.clusters;
    f.size = g.total * g.bps;
    f.start_field = u64::from(le32(boot, 28));
    let serial_at = if kind == FsKind::Fat32 { 67 } else { 39 };
    f.serial = format!("{:08X}", le32(boot, serial_at));
    if kind == FsKind::Fat32 {
        if g.root_sectors != 0 {
            f.issues.push(Issue::error("fat32-root-entries", "A FAT32 volume must not have a fixed root directory."));
        }
        let backup = u64::from(le16(boot, 50));
        if backup != 0 && backup != 0xFFFF {
            match part.read(backup * g.bps, 512) {
                Ok(b) if b == boot[..512] => {}
                _ => f.issues.push(Issue::error("fat32-backup-boot-differs", "The FAT32 backup boot sector differs from the boot sector.")),
            }
        } else {
            f.issues.push(Issue::warning("fat32-no-backup-boot", "This FAT32 volume keeps no backup boot sector."));
        }
        let info_sector = u64::from(le16(boot, 48));
        if info_sector != 0 && info_sector != 0xFFFF {
            match part.read(info_sector * g.bps, 512) {
                Ok(i) if le32(&i, 0) == 0x4161_5252 && le32(&i, 484) == 0x6141_7272 => {}
                _ => f.issues.push(Issue::warning("fat32-fsinfo", "The FAT32 FSInfo sector is invalid; Windows rebuilds it.")),
            }
        }
    }
    // The FAT copies must agree; the first entry carries the media byte.
    let fat_bytes = g.fat_sectors * g.bps;
    let mut first_fat = Vec::new();
    let piece = 4u64 << 20;
    let mut at = 0;
    while at < fat_bytes {
        let n = piece.min(fat_bytes - at) as usize;
        let Ok(a) = part.read(g.reserved * g.bps + at, n) else {
            f.issues.push(Issue::error("fat-unreadable", "The FAT could not be read."));
            return f;
        };
        for copy in 1..g.fats {
            match part.read((g.reserved + copy * g.fat_sectors) * g.bps + at, n) {
                Ok(b) if b == a => {}
                _ if f.issues.iter().any(|i| i.code == "fat-copies-differ") => {}
                _ => f.issues.push(Issue::error("fat-copies-differ", format!("FAT copy {} differs from the first.", copy + 1))),
            }
        }
        first_fat.extend(a);
        at += n as u64;
    }
    if first_fat.first() != Some(&boot[21]) {
        f.issues.push(Issue::warning("fat-media", "The first FAT entry does not match the boot sector's media byte."));
    }
    let entry = |n: u64| -> u64 {
        match kind {
            FsKind::Fat12 => {
                let at = (n + n / 2) as usize;
                let v = u64::from(le16(&first_fat, at));
                if n % 2 == 1 { v >> 4 } else { v & 0xFFF }
            }
            FsKind::Fat16 => u64::from(le16(&first_fat, 2 * n as usize)),
            _ => u64::from(le32(&first_fat, 4 * n as usize) & 0x0FFF_FFFF),
        }
    };
    let entry_bytes = match kind {
        FsKind::Fat12 => 1.5,
        FsKind::Fat16 => 2.0,
        _ => 4.0,
    };
    if ((g.clusters + 2) as f64 * entry_bytes).ceil() > fat_bytes as f64 {
        f.issues.push(Issue::error("fat-too-small", "The FAT is too small for the number of clusters."));
        return f;
    }
    if !allocation {
        return f;
    }
    let alloc_started = std::time::Instant::now();
    // Bit i of the map stands for cluster i + 2, as in exFAT.
    let mut bits = vec![0u8; g.clusters.div_ceil(8) as usize];
    for c in 0..g.clusters {
        if entry(c + 2) != 0 {
            bits[(c / 8) as usize] |= 1 << (c % 8);
        }
    }
    let mut a = Allocation::from_bits(&bits, g.clusters, 0);
    a.heap = g.data_start * g.bps - 2 * f.cluster;
    a.source = "raw".into();
    let end_of_used = a.last_used.map_or(g.data_start * g.bps, |c| g.data_start * g.bps + (c + 1) * f.cluster);
    f.min_size = Some(end_of_used);
    f.allocation = Some(a);
    f.allocation_ms = alloc_started.elapsed().as_secs_f64() * 1000.0;
    let _ = live;
    f
}

// ---- exFAT ----

fn exfat_checksum(sectors: &[u8], bps: usize) -> u32 {
    let mut sum = 0u32;
    for (i, &b) in sectors[..11 * bps].iter().enumerate() {
        if i == 106 || i == 107 || i == 112 {
            continue;
        }
        sum = sum.rotate_right(1).wrapping_add(u32::from(b));
    }
    sum
}

/// Rewrites the checksum sector of an exFAT boot region (12 sectors) in place.
pub fn exfat_reseal(region: &mut [u8], bps: usize) {
    let sum = exfat_checksum(region, bps);
    for word in region[11 * bps..12 * bps].chunks_exact_mut(4) {
        word.copy_from_slice(&sum.to_le_bytes());
    }
}

fn exfat(part: &Part, boot: &[u8], allocation: bool) -> FsInfo {
    let mut f = FsInfo::new(FsKind::ExFat);
    let (bps_shift, spc_shift) = (u32::from(boot[108]), u32::from(boot[109]));
    if !(9..=12).contains(&bps_shift) || bps_shift + spc_shift > 25 {
        f.issues.push(Issue::error("exfat-geometry", "The exFAT boot sector has an invalid sector or cluster size."));
        return f;
    }
    let bps = 1u64 << bps_shift;
    f.sector = bps;
    f.cluster = bps << spc_shift;
    f.start_field = le64(boot, 64);
    f.size = le64(boot, 72) * bps;
    let (fat_offset, fat_length) = (u64::from(le32(boot, 80)), u64::from(le32(boot, 84)));
    let heap = u64::from(le32(boot, 88));
    f.clusters = u64::from(le32(boot, 92));
    let root = u64::from(le32(boot, 96));
    f.serial = format!("{:08X}", le32(boot, 100));
    let region = |at: u64| part.read(at * bps, 12 * bps as usize);
    let main = match region(0) {
        Ok(r) => r,
        Err(_) => {
            f.issues.push(Issue::error("exfat-unreadable", "The exFAT boot region could not be read."));
            return f;
        }
    };
    let sum = exfat_checksum(&main, bps as usize);
    if main[11 * bps as usize..12 * bps as usize].chunks_exact(4).any(|w| le32(w, 0) != sum) {
        f.issues.push(Issue::error("exfat-checksum", "The exFAT boot region checksum is wrong."));
    }
    // VolumeFlags (106-107) and PercentInUse (112) change in the main boot sector only;
    // the checksum leaves them out, and so does this comparison.
    let masked = |r: &[u8]| {
        let mut r = r.to_vec();
        r[106] = 0;
        r[107] = 0;
        r[112] = 0;
        r
    };
    match region(12) {
        Ok(b) if masked(&b) == masked(&main) => {}
        _ => f.issues.push(Issue::error("exfat-backup-differs", "The exFAT backup boot region differs from the main one.")),
    }
    if heap + f.clusters * (f.cluster / bps) > f.size / bps || fat_offset + fat_length > heap {
        f.issues.push(Issue::error("exfat-layout", "The exFAT layout does not fit in the volume."));
        return f;
    }
    let Ok(fat) = part.read(fat_offset * bps, ((f.clusters + 2) * 4).min(fat_length * bps) as usize) else {
        f.issues.push(Issue::error("exfat-unreadable", "The exFAT FAT could not be read."));
        return f;
    };
    let heap_bytes = heap * bps;
    let cluster_at = |c: u64| heap_bytes + (c - 2) * f.cluster;
    let next = |c: u64| -> Option<u64> {
        let at = (4 * c) as usize;
        let v = u64::from(le32(fat.get(at..at + 4)?, 0));
        (2..f.clusters + 2).contains(&v).then_some(v)
    };
    // The root directory, along its cluster chain, holds the allocation bitmap entry.
    let mut chain = vec![root];
    while let Some(n) = next(*chain.last().unwrap()) {
        if chain.len() > 4096 || chain.contains(&n) {
            break;
        }
        chain.push(n);
    }
    let mut bitmap = None;
    'dirs: for &c in &chain {
        if !(2..f.clusters + 2).contains(&c) {
            break;
        }
        let Ok(dir) = part.read(cluster_at(c), f.cluster as usize) else { break };
        for e in dir.chunks_exact(32) {
            match e[0] {
                0x00 => break 'dirs,
                0x81 => {
                    bitmap = Some((u64::from(le32(e, 20)), le64(e, 24)));
                    break 'dirs;
                }
                _ => {}
            }
        }
    }
    let Some((first, length)) = bitmap else {
        f.issues.push(Issue::error("exfat-no-bitmap", "The exFAT allocation bitmap entry is missing."));
        return f;
    };
    if length < f.clusters.div_ceil(8) || !(2..f.clusters + 2).contains(&first) {
        f.issues.push(Issue::error("exfat-bitmap", "The exFAT allocation bitmap entry is invalid."));
        return f;
    }
    if !allocation {
        return f;
    }
    let alloc_started = std::time::Instant::now();
    // The bitmap's own clusters, along the FAT chain or, failing that, contiguous.
    let mut bits = Vec::new();
    let mut c = first;
    let want = f.clusters.div_ceil(8) as usize;
    while bits.len() < want {
        let n = (f.cluster as usize).min(want - bits.len());
        match part.read(cluster_at(c), n) {
            Ok(b) => bits.extend(b),
            Err(_) => {
                f.issues.push(Issue::error("exfat-bitmap", "The exFAT allocation bitmap could not be read."));
                return f;
            }
        }
        c = next(c).unwrap_or(c + 1);
    }
    let mut a = Allocation::from_bits(&bits, f.clusters, 0);
    a.heap = heap_bytes - 2 * f.cluster;
    a.source = "raw".into();
    // A shrink moves clusters lower down, so what counts is how many are in use, plus
    // some room, rounded up to a whole MB.
    let need = heap_bytes + (a.used + 16 + a.used / 100) * f.cluster;
    f.min_size = Some(need.div_ceil(super::MIB) * super::MIB);
    f.allocation = Some(a);
    f.allocation_ms = alloc_started.elapsed().as_secs_f64() * 1000.0;
    f
}

/// The byte offsets, within a volume, of the fields that record where its partition
/// starts, with their widths; and for exFAT, the boot regions whose checksum covers it.
pub fn start_field_places(kind: FsKind, boot: &[u8], fs_size: u64) -> Vec<(u64, usize)> {
    match kind {
        FsKind::Ntfs => {
            let bps = u64::from(le16(boot, 11));
            vec![(0x1C, 4), (fs_size - bps + 0x1C, 4)]
        }
        FsKind::Fat12 | FsKind::Fat16 => vec![(0x1C, 4)],
        FsKind::Fat32 => {
            let bps = u64::from(le16(boot, 11));
            let backup = u64::from(le16(boot, 50));
            let mut v = vec![(0x1C, 4)];
            if backup != 0 && backup != 0xFFFF {
                v.push((backup * bps + 0x1C, 4));
            }
            v
        }
        FsKind::ExFat => {
            let bps = 1u64 << boot[108];
            vec![(64, 8), (12 * bps + 64, 8)]
        }
        _ => Vec::new(),
    }
}

/// Updates the volume's own record of where its partition starts, wherever it held
/// the old start; a value of 0 or anything else is left as it is.
pub fn patch_start(dev: &dyn Device, new: u64, old: u64, length: u64, kind: FsKind) -> Result<(), String> {
    let s = dev.sector();
    let boot = dev.read_span(new, 512).map_err(|e| format!("Could not read the moved boot sector: {e}."))?;
    if detect(&boot) != kind {
        return Err(format!("The new place does not hold the {} file system.", kind.name()));
    }
    let info = analyze(&Part { dev, offset: new, length }, false, false);
    let (old_s, new_s) = (old / s, new / s);
    if kind == FsKind::ExFat {
        let bps = 1u64 << boot[108];
        for region in [0u64, 12] {
            let at = new + region * bps;
            let mut r = dev.read_span(at, 12 * bps as usize).map_err(|e| e.to_string())?;
            if super::le64(&r, 64) == old_s {
                r[64..72].copy_from_slice(&new_s.to_le_bytes());
                exfat_reseal(&mut r, bps as usize);
                write_span(dev, at, &r)?;
            }
        }
    } else {
        for (at, width) in start_field_places(kind, &boot, info.size) {
            let mut b = dev.read_span(new + at, width).map_err(|e| e.to_string())?;
            let value = if width == 4 { u64::from(super::le32(&b, 0)) } else { super::le64(&b, 0) };
            if value == old_s && (width == 8 || new_s <= u64::from(u32::MAX)) {
                b.copy_from_slice(&new_s.to_le_bytes()[..width]);
                write_span(dev, new + at, &b)?;
            }
        }
    }
    dev.flush().map_err(|e| format!("The drive could not flush its cache: {e}."))
}

/// Writes any byte range by reading, changing and writing the sectors around it.
pub fn write_span(dev: &dyn Device, at: u64, data: &[u8]) -> Result<(), String> {
    let s = dev.sector();
    let start = at / s * s;
    let end = (at + data.len() as u64).div_ceil(s) * s;
    let mut whole = dev.read_vec(start, (end - start) as usize).map_err(|e| e.to_string())?;
    whole[(at - start) as usize..(at - start) as usize + data.len()].copy_from_slice(data);
    dev.write_at(start, &whole).map_err(|e| format!("Could not write the boot sector: {e}."))
}

/// How many bytes from a partition's start `foreign_name` needs to see.
pub const FOREIGN_HEAD: usize = 72 * 1024;

/// Names a file system this app does not open itself, from the signatures its public
/// specification puts near the partition start, or None. `head` is the partition's
/// first bytes (`FOREIGN_HEAD` of them for every check to apply; fewer are fine).
/// Only names are given: such partitions are copied whole and never changed here.
pub fn foreign_name(head: &[u8]) -> Option<&'static str> {
    let at = |offset: usize, sig: &[u8]| head.get(offset..offset + sig.len()) == Some(sig);
    let u16_at = |offset: usize| head.get(offset..offset + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |offset: usize| head.get(offset..offset + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    // ReFS: "ReFS" then four zero bytes where NTFS keeps its OEM name.
    if at(3, b"ReFS\0\0\0\0") {
        return Some("ReFS");
    }
    // LUKS 1 and 2: "LUKS" 0xBA 0xBE at the start.
    if at(0, b"LUKS\xBA\xBE") {
        return Some("LUKS (Linux encryption)");
    }
    // APFS container superblock: "NXSB" at offset 32 of block 0.
    if at(32, b"NXSB") {
        return Some("APFS");
    }
    // XFS superblock: "XFSB" at the start.
    if at(0, b"XFSB") {
        return Some("XFS");
    }
    // HFS+ / HFSX volume header at 1024; classic HFS ("BD"), possibly wrapping HFS+.
    if at(1024, b"H+") || at(1024, b"HX") {
        return Some("HFS+");
    }
    if at(1024, b"BD") {
        return Some(if at(1024 + 124, b"H+") { "HFS+" } else { "HFS" });
    }
    // ext2/3/4 superblock at 1024, magic 0xEF53 at 56; told apart by feature flags.
    if u16_at(1024 + 56) == Some(0xEF53) {
        let compat = u32_at(1024 + 92).unwrap_or(0);
        let incompat = u32_at(1024 + 96).unwrap_or(0);
        let ro_compat = u32_at(1024 + 100).unwrap_or(0);
        // extents, 64bit, flex_bg, ea_inode, dirdata, csum_seed, largedir, inline_data, encrypt;
        // huge_file, gdt_csum, dir_nlink, extra_isize, metadata_csum.
        let ext4 = incompat & 0x1_F6C0 != 0 || ro_compat & 0x0478 != 0;
        return Some(if ext4 { "ext4" } else if compat & 0x4 != 0 { "ext3" } else { "ext2" });
    }
    // F2FS superblock at 1024: magic 0xF2F52010.
    if u32_at(1024) == Some(0xF2F5_2010) {
        return Some("F2FS");
    }
    // Btrfs superblock at 64 KiB: "_BHRfS_M" at offset 0x40.
    if at(0x1_0040, b"_BHRfS_M") {
        return Some("Btrfs");
    }
    // Linux swap: the signature ends the first page (4, 8, 16 or 64 KiB pages).
    for page in [4096usize, 8192, 16384, 65536] {
        if at(page - 10, b"SWAPSPACE2") || at(page - 10, b"SWAP-SPACE") {
            return Some("Linux swap");
        }
    }
    // Optical formats: the volume recognition sequence from 32 KiB, one 2 KiB descriptor
    // after another ("NSR02"/"NSR03" for UDF, "CD001" for ISO 9660).
    let descriptors: Vec<usize> = (0..6).map(|i| 32768 + 2048 * i + 1).collect();
    if descriptors.iter().any(|&d| at(d, b"NSR02") || at(d, b"NSR03")) {
        return Some("UDF");
    }
    if at(32769, b"CD001") {
        return Some("ISO 9660");
    }
    None
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::storage::device::Memory;
    use crate::storage::MIB;

    #[test]
    fn other_file_systems_are_named_from_their_public_signatures() {
        let with = |parts: &[(usize, &[u8])]| {
            let mut head = vec![0u8; FOREIGN_HEAD];
            for (at, bytes) in parts {
                head[*at..*at + bytes.len()].copy_from_slice(bytes);
            }
            foreign_name(&head)
        };
        let magic = 0xEF53u16.to_le_bytes();
        assert_eq!(with(&[(1080, &magic)]), Some("ext2"));
        assert_eq!(with(&[(1080, &magic), (1024 + 92, &4u32.to_le_bytes())]), Some("ext3"));
        // has_journal plus extents and flex_bg, as mkfs.ext4 sets them.
        assert_eq!(with(&[(1080, &magic), (1024 + 92, &4u32.to_le_bytes()), (1024 + 96, &0x2C2u32.to_le_bytes())]), Some("ext4"));
        assert_eq!(with(&[(3, b"ReFS\0\0\0\0")]), Some("ReFS"));
        assert_eq!(with(&[(0, b"LUKS\xBA\xBE")]), Some("LUKS (Linux encryption)"));
        assert_eq!(with(&[(32, b"NXSB")]), Some("APFS"));
        assert_eq!(with(&[(0, b"XFSB")]), Some("XFS"));
        assert_eq!(with(&[(1024, b"H+")]), Some("HFS+"));
        assert_eq!(with(&[(1024, b"BD"), (1148, b"H+")]), Some("HFS+"));
        assert_eq!(with(&[(1024, b"BD")]), Some("HFS"));
        assert_eq!(with(&[(1024, &0xF2F5_2010u32.to_le_bytes())]), Some("F2FS"));
        assert_eq!(with(&[(0x10040, b"_BHRfS_M")]), Some("Btrfs"));
        assert_eq!(with(&[(4086, b"SWAPSPACE2")]), Some("Linux swap"));
        assert_eq!(with(&[(65526, b"SWAPSPACE2")]), Some("Linux swap"));
        assert_eq!(with(&[(32769, b"CD001")]), Some("ISO 9660"));
        assert_eq!(with(&[(32769, b"BEA01"), (34817, b"NSR02")]), Some("UDF"));
        assert_eq!(with(&[]), None);
        // A short read still names what fits and never panics.
        assert_eq!(foreign_name(&[0u8; 100]), None);
        let mut short = vec![0u8; 2048];
        short[1080..1082].copy_from_slice(&magic);
        assert_eq!(foreign_name(&short), Some("ext2"));
    }

    /// A partition image formatted by the app's own formatters.
    pub fn formatted(kind: &str, bytes: u64, offset: u64) -> Memory {
        let d = Memory::new(offset + bytes, 512);
        let plan = match kind {
            "NTFS" => crate::ntfs::ntfs(bytes, offset, 512, "Test", 0x1234_5678_9ABC_DEF0).unwrap(),
            "exFAT" => crate::fsformat::exfat(bytes, offset, 512, "Test", 0xABCD_1234).unwrap(),
            "FAT32" => crate::fsformat::fat32(bytes, offset, 512, "TEST", 0xABCD_1234).unwrap(),
            _ => unreachable!(),
        };
        let mut image = d.snapshot();
        let mut cursor = std::io::Cursor::new(&mut image);
        crate::fsformat::write(&mut cursor, offset, &plan).unwrap();
        *d.data.lock().unwrap() = image;
        d
    }

    /// A FAT12 or FAT16 volume, written here: no formatter in the app makes them.
    pub fn small_fat(bytes: u64, spc: u8, fat_sectors: u16, kind_text: &[u8; 8]) -> Memory {
        let d = Memory::new(bytes, 512);
        let mut b = vec![0u8; 512];
        b[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
        b[3..11].copy_from_slice(b"MSDOS5.0");
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = spc;
        b[14..16].copy_from_slice(&1u16.to_le_bytes());
        b[16] = 2;
        b[17..19].copy_from_slice(&512u16.to_le_bytes());
        let total = bytes / 512;
        if total < 65536 {
            b[19..21].copy_from_slice(&(total as u16).to_le_bytes());
        } else {
            b[32..36].copy_from_slice(&(total as u32).to_le_bytes());
        }
        b[21] = 0xF8;
        b[22..24].copy_from_slice(&fat_sectors.to_le_bytes());
        b[54..62].copy_from_slice(kind_text);
        b[510] = 0x55;
        b[511] = 0xAA;
        d.write_at(0, &b).unwrap();
        for copy in 0..2u64 {
            let at = 512 + copy * u64::from(fat_sectors) * 512;
            // Entries 0 and 1: 3 bytes in FAT12, 4 in FAT16.
            let reserved: &[u8] = if kind_text == b"FAT12   " { &[0xF8, 0xFF, 0xFF] } else { &[0xF8, 0xFF, 0xFF, 0xFF] };
            d.write_at(at, reserved).unwrap();
        }
        d
    }

    fn whole(d: &Memory) -> Part<'_> {
        Part { dev: d, offset: 0, length: d.len() }
    }

    fn codes(f: &FsInfo) -> Vec<&'static str> {
        f.issues.iter().map(|i| i.code).collect()
    }

    #[test]
    fn ntfs_from_the_app_formatter_is_valid_and_mapped() {
        let d = formatted("NTFS", 64 * MIB, MIB);
        let f = analyze(&Part { dev: &d, offset: MIB, length: 64 * MIB }, false, true);
        assert_eq!(f.kind, FsKind::Ntfs);
        assert!(!f.has_errors(), "{:?}", f.issues);
        assert_eq!(f.size, 64 * MIB);
        assert_eq!(f.start_field, MIB / 512);
        let a = f.allocation.as_ref().unwrap();
        assert!(a.used > 0 && a.used < a.clusters / 2, "{} of {}", a.used, a.clusters);
        assert!(a.fixed.iter().any(|x| x.name == "$Boot" && x.first == 0));
        assert!(a.fixed.iter().any(|x| x.name == "$MFTMirr"));
        assert!(f.min_size.unwrap() < 64 * MIB);
        assert_eq!(a.bins.iter().sum::<u64>(), a.used);
    }

    #[test]
    fn ntfs_damage_is_found() {
        let d = formatted("NTFS", 64 * MIB, 0);
        // Backup boot sector.
        d.data.lock().unwrap()[(64 * MIB - 512 + 0x30) as usize] ^= 1;
        assert!(codes(&analyze(&whole(&d), false, false)).contains(&"ntfs-backup-boot-differs"));
        // A mirrored file record.
        let d = formatted("NTFS", 64 * MIB, 0);
        let boot = d.read_vec(0, 512).unwrap();
        let mirror = le64(&boot, 0x38) * u64::from(le16(&boot, 11)) * u64::from(boot[13]);
        d.data.lock().unwrap()[mirror as usize + 100] ^= 1;
        let f = analyze(&whole(&d), false, false);
        assert!(codes(&f).contains(&"ntfs-mirror-differs"));
        // Mounted: a mirror mismatch may be in flight, so it is only a warning.
        let f = analyze(&whole(&d), true, false);
        assert!(!f.has_errors(), "{:?}", f.issues);
        // A file system claiming more than its partition.
        let d = formatted("NTFS", 64 * MIB, 0);
        let f = analyze(&Part { dev: &d, offset: 0, length: 32 * MIB }, false, false);
        assert!(codes(&f).contains(&"fs-larger-than-partition"), "{:?}", f.issues);
    }

    #[test]
    fn exfat_and_fat32_from_the_app_formatters() {
        for (kind, k) in [("exFAT", FsKind::ExFat), ("FAT32", FsKind::Fat32)] {
            let d = formatted(kind, 300 * MIB, MIB);
            let f = analyze(&Part { dev: &d, offset: MIB, length: 300 * MIB }, false, true);
            assert_eq!(f.kind, k);
            assert!(!f.has_errors(), "{kind}: {:?}", f.issues);
            let a = f.allocation.as_ref().unwrap();
            assert!(a.used >= 1 && a.used < 64, "{kind}: {} used", a.used);
            assert_eq!(f.start_field, MIB / 512, "{kind}");
            assert!(f.min_size.unwrap() < 300 * MIB);
        }
    }

    #[test]
    fn exfat_checksum_and_backup_are_checked() {
        let d = formatted("exFAT", 100 * MIB, 0);
        d.data.lock().unwrap()[100] ^= 1;
        let c = codes(&analyze(&whole(&d), false, false));
        assert!(c.contains(&"exfat-checksum") && c.contains(&"exfat-backup-differs"), "{c:?}");
        // The volume flags and percent in use may differ between the two.
        let d2 = formatted("exFAT", 100 * MIB, 0);
        d2.data.lock().unwrap()[106] = 2;
        d2.data.lock().unwrap()[112] = 37;
        assert!(!analyze(&whole(&d2), false, false).has_errors());
        // Resealed, the main region is valid again but still differs from the backup.
        let mut region = d.read_vec(0, 12 * 512).unwrap();
        exfat_reseal(&mut region, 512);
        d.write_at(0, &region).unwrap();
        let c = codes(&analyze(&whole(&d), false, false));
        assert!(!c.contains(&"exfat-checksum") && c.contains(&"exfat-backup-differs"), "{c:?}");
    }

    #[test]
    fn fat32_backup_boot_and_fat_copies() {
        let d = formatted("FAT32", 300 * MIB, 0);
        d.data.lock().unwrap()[6 * 512 + 3] ^= 1;
        assert!(codes(&analyze(&whole(&d), false, false)).contains(&"fat32-backup-boot-differs"));
        let d = formatted("FAT32", 300 * MIB, 0);
        let boot = d.read_vec(0, 512).unwrap();
        let second_fat = (u64::from(le16(&boot, 14)) + u64::from(le32(&boot, 36))) * 512;
        d.data.lock().unwrap()[second_fat as usize + 40] = 7;
        assert!(codes(&analyze(&whole(&d), false, false)).contains(&"fat-copies-differ"));
    }

    #[test]
    fn fat12_and_fat16_are_told_apart_by_cluster_count() {
        // 4 MB with 4 KB clusters: about 1000 clusters, FAT12.
        let d = small_fat(4 * MIB, 8, 3, b"FAT12   ");
        let f = analyze(&whole(&d), false, true);
        assert_eq!(f.kind, FsKind::Fat12, "{:?}", f.issues);
        assert!(!f.has_errors(), "{:?}", f.issues);
        assert_eq!(f.allocation.as_ref().unwrap().used, 0);
        // 64 MB with 2 KB clusters: about 32000 clusters, FAT16.
        let d = small_fat(64 * MIB, 4, 128, b"FAT16   ");
        // Mark clusters 2..=11 in use in both copies.
        for copy in 0..2u64 {
            let at = 512 + copy * 128 * 512;
            for c in 2..12u64 {
                d.write_at(at + 2 * c, &[0xFF, 0xFF]).unwrap();
            }
        }
        let f = analyze(&whole(&d), false, true);
        assert_eq!(f.kind, FsKind::Fat16);
        assert!(!f.has_errors(), "{:?}", f.issues);
        let a = f.allocation.unwrap();
        assert_eq!((a.used, a.last_used), (10, Some(9)));
    }

    #[test]
    fn bitlocker_and_unknown() {
        let mut b = vec![0u8; 512];
        b[3..11].copy_from_slice(b"-FVE-FS-");
        assert_eq!(detect(&b), FsKind::BitLocker);
        assert_eq!(detect(&[0u8; 512]), FsKind::Unknown);
    }

    #[test]
    fn used_from_estimates() {
        let mut bits = vec![0u8; 128];
        bits[..64].fill(0xFF); // the first half of 1024 clusters
        let a = Allocation::from_bits(&bits, 1024, 0);
        assert_eq!(a.used, 512);
        assert_eq!(a.used_from(512), 0);
        assert_eq!(a.used_from(256), 256);
        assert_eq!(a.used_from(0), 512);
    }
}
