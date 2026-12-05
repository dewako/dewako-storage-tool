//! An NTFS 3.1 file system built by this app, as a list of writes, like the exFAT and
//! FAT32 ones in `fsformat`. It holds what Windows' own format writes: the boot
//! sector and its backup, the master file table (MFT) with its mirror, the log file
//! (left blank, which Windows initialises at the first mount), the volume, attribute
//! definition, cluster bitmap, bad cluster, security, up-case and extension files, and
//! the root directory indexing all of them.
use crate::fsformat::{pad, put16, put32, put64, upcase_table, Plan, MIB};

const RECORDS: u64 = 64; // MFT records formatted up front; the MFT grows from there
const INDEX_BLOCK: u64 = 4096;
const USN: u16 = 1;

// Attribute types.
const STANDARD_INFORMATION: u32 = 0x10;
const FILE_NAME: u32 = 0x30;
const VOLUME_NAME: u32 = 0x60;
const VOLUME_INFORMATION: u32 = 0x70;
const DATA: u32 = 0x80;
const INDEX_ROOT: u32 = 0x90;
const INDEX_ALLOCATION: u32 = 0xA0;
const BITMAP: u32 = 0xB0;

// Collation rules.
const COLLATE_FILE_NAME: u32 = 1;
const COLLATE_ULONG: u32 = 0x10;
const COLLATE_SID: u32 = 0x11;
const COLLATE_SECURITY_HASH: u32 = 0x12;
const COLLATE_ULONGS: u32 = 0x13;

// File attributes.
const HIDDEN_SYSTEM: u32 = 0x06;
const DIRECTORY_INDEX: u32 = 0x1000_0000;
const VIEW_INDEX: u32 = 0x2000_0000;

// MFT record flags.
const IN_USE: u16 = 1;
const IS_DIRECTORY: u16 = 2;
const IS_VIEW_INDEX: u16 = 8;
const EXTEND_FILE: u16 = 4; // set on the files in $Extend

const ROOT: u64 = 5;
const EXTEND: u64 = 11;
const SECURITY_SYSTEM: u32 = 0x100;
const SECURITY_ROOT: u32 = 0x101;

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn align8(n: usize) -> usize {
    n.div_ceil(8) * 8
}

/// The sequence number system files carry: their record number, and 1 for $MFT and
/// files after the first sixteen.
fn sequence(record: u64) -> u16 {
    if record == 0 || record >= 16 { 1 } else { record as u16 }
}

fn reference(record: u64) -> u64 {
    record | (u64::from(sequence(record)) << 48)
}

/// Protects a multi-sector structure: the last two bytes of each 512-byte block move
/// into the update sequence array and the update sequence number takes their place.
fn fix_up(buf: &mut [u8], usa_offset: usize) {
    let count = buf.len() / 512;
    put16(buf, usa_offset, USN);
    for i in 0..count {
        let end = (i + 1) * 512 - 2;
        let saved = [buf[end], buf[end + 1]];
        buf[usa_offset + 2 + 2 * i..usa_offset + 4 + 2 * i].copy_from_slice(&saved);
        put16(buf, end, USN);
    }
}

/// Mapping pairs for runs of (first cluster or None for sparse, length in clusters).
fn runs(list: &[(Option<u64>, u64)]) -> Vec<u8> {
    let signed_bytes = |v: i64| (1..=8).find(|&n| {
        let bits = 8 * n as u32;
        bits == 64 || (v >= -(1i64 << (bits - 1)) && v < (1i64 << (bits - 1)))
    }).unwrap();
    let mut out = Vec::new();
    let mut previous = 0i64;
    for &(lcn, length) in list {
        let length_bytes = signed_bytes(length as i64);
        let (delta, offset_bytes) = match lcn {
            Some(l) => {
                let d = l as i64 - previous;
                previous = l as i64;
                (d, signed_bytes(d))
            }
            None => (0, 0),
        };
        out.push((offset_bytes << 4 | length_bytes) as u8);
        out.extend_from_slice(&length.to_le_bytes()[..length_bytes]);
        out.extend_from_slice(&delta.to_le_bytes()[..offset_bytes]);
    }
    out.push(0);
    out
}

/// One MFT record, built attribute by attribute in type order.
struct Record {
    buf: Vec<u8>,
    used: usize,
    next_id: u16,
}

impl Record {
    fn new(size: usize, number: u64, flags: u16, links: u16) -> Record {
        let mut buf = vec![0u8; size];
        buf[..4].copy_from_slice(b"FILE");
        let usa_count = 1 + size / 512;
        put16(&mut buf, 4, 48);
        put16(&mut buf, 6, usa_count as u16);
        put16(&mut buf, 16, sequence(number));
        put16(&mut buf, 18, links);
        let first = align8(48 + 2 * usa_count);
        put16(&mut buf, 20, first as u16);
        put16(&mut buf, 22, flags);
        put32(&mut buf, 28, size as u32);
        put32(&mut buf, 44, number as u32);
        Record { buf, used: first, next_id: 0 }
    }

    fn header(&mut self, kind: u32, length: usize, resident: bool, name: &[u16], name_at: usize) -> usize {
        let at = self.used;
        assert!(at + length + 8 <= self.buf.len(), "MFT record overflow");
        let b = &mut self.buf[at..at + length];
        put32(b, 0, kind);
        put32(b, 4, length as u32);
        b[8] = u8::from(!resident);
        b[9] = name.len() as u8;
        put16(b, 10, if name.is_empty() { 0 } else { name_at as u16 });
        put16(b, 14, self.next_id);
        for (i, unit) in name.iter().enumerate() {
            put16(b, name_at + 2 * i, *unit);
        }
        self.next_id += 1;
        self.used += length;
        at
    }

    fn resident(&mut self, kind: u32, name: &str, value: &[u8], indexed: bool) {
        let name = utf16(name);
        let value_at = align8(24 + 2 * name.len());
        let length = align8(value_at + value.len());
        let at = self.header(kind, length, true, &name, 24);
        let b = &mut self.buf[at..at + length];
        put32(b, 16, value.len() as u32);
        put16(b, 20, value_at as u16);
        b[22] = u8::from(indexed);
        b[value_at..value_at + value.len()].copy_from_slice(value);
    }

    #[allow(clippy::too_many_arguments)]
    fn nonresident(&mut self, kind: u32, name: &str, list: &[(Option<u64>, u64)], allocated: u64, size: u64, initialised: u64) {
        let name = utf16(name);
        let pairs = runs(list);
        let runs_at = align8(64 + 2 * name.len());
        let length = align8(runs_at + pairs.len());
        let clusters: u64 = list.iter().map(|r| r.1).sum();
        let at = self.header(kind, length, false, &name, 64);
        let b = &mut self.buf[at..at + length];
        put64(b, 16, 0);
        put64(b, 24, clusters.wrapping_sub(1));
        put16(b, 32, runs_at as u16);
        put64(b, 40, allocated);
        put64(b, 48, size);
        put64(b, 56, initialised);
        b[runs_at..runs_at + pairs.len()].copy_from_slice(&pairs);
    }

    fn finish(mut self) -> Vec<u8> {
        let at = self.used;
        put32(&mut self.buf, at, 0xFFFF_FFFF);
        put32(&mut self.buf, 24, (at + 8) as u32);
        put16(&mut self.buf, 40, self.next_id);
        fix_up(&mut self.buf, 48);
        self.buf
    }
}

/// $STANDARD_INFORMATION for NTFS 3.x.
fn standard_information(time: u64, attributes: u32, security: u32) -> Vec<u8> {
    let mut v = vec![0u8; 72];
    for i in 0..4 {
        put64(&mut v, 8 * i, time);
    }
    put32(&mut v, 32, attributes);
    put32(&mut v, 52, security);
    v
}

/// A $FILE_NAME value, which is also the key of the file's directory index entry.
fn file_name(parent: u64, name: &str, allocated: u64, size: u64, attributes: u32, time: u64) -> Vec<u8> {
    let units = utf16(name);
    let mut v = vec![0u8; 66 + 2 * units.len()];
    put64(&mut v, 0, reference(parent));
    for i in 0..4 {
        put64(&mut v, 8 + 8 * i, time);
    }
    put64(&mut v, 40, allocated);
    put64(&mut v, 48, size);
    put32(&mut v, 56, attributes);
    v[64] = units.len() as u8;
    v[65] = 3; // Win32 and DOS name
    for (i, unit) in units.iter().enumerate() {
        put16(&mut v, 66 + 2 * i, *unit);
    }
    v
}

/// A directory index entry for `record`, keyed by its $FILE_NAME.
fn name_entry(record: u64, key: &[u8]) -> Vec<u8> {
    let length = align8(16 + key.len());
    let mut e = vec![0u8; length];
    put64(&mut e, 0, reference(record));
    put16(&mut e, 8, length as u16);
    put16(&mut e, 10, key.len() as u16);
    e[16..16 + key.len()].copy_from_slice(key);
    e
}

/// A view index entry (security, quota, object id indexes): a key and its data.
fn view_entry(key: &[u8], data: &[u8], filler: &[u8]) -> Vec<u8> {
    let data_at = 16 + key.len();
    let length = align8(data_at + data.len() + filler.len());
    let mut e = vec![0u8; length];
    put16(&mut e, 0, data_at as u16);
    put16(&mut e, 2, data.len() as u16);
    put16(&mut e, 8, length as u16);
    put16(&mut e, 10, key.len() as u16);
    e[16..data_at].copy_from_slice(key);
    e[data_at..data_at + data.len()].copy_from_slice(data);
    e[data_at + data.len()..data_at + data.len() + filler.len()].copy_from_slice(filler);
    e
}

/// The entry that ends every index node, pointing at a child block when `child` is set.
fn end_entry(child: Option<u64>) -> Vec<u8> {
    let length = if child.is_some() { 24 } else { 16 };
    let mut e = vec![0u8; length];
    put16(&mut e, 8, length as u16);
    if let Some(vcn) = child {
        put16(&mut e, 12, 3);
        put64(&mut e, 16, vcn);
    } else {
        put16(&mut e, 12, 2);
    }
    e
}

/// An $INDEX_ROOT value holding `entries` (end entry included).
fn index_root(indexed: u32, collation: u32, entries: &[u8], large: bool, cluster: u64) -> Vec<u8> {
    let mut v = vec![0u8; 32 + entries.len()];
    put32(&mut v, 0, indexed);
    put32(&mut v, 4, collation);
    put32(&mut v, 8, INDEX_BLOCK as u32);
    v[12] = if INDEX_BLOCK >= cluster { (INDEX_BLOCK / cluster) as u8 } else { (INDEX_BLOCK / 512) as u8 };
    put32(&mut v, 16, 16);
    put32(&mut v, 20, (16 + entries.len()) as u32);
    put32(&mut v, 24, (16 + entries.len()) as u32);
    put32(&mut v, 28, u32::from(large));
    v[32..].copy_from_slice(entries);
    v
}

/// An index allocation block (INDX) at `vcn` holding `entries` (end entry included).
fn index_block(vcn: u64, entries: &[u8]) -> Vec<u8> {
    let size = INDEX_BLOCK as usize;
    let mut b = vec![0u8; size];
    b[..4].copy_from_slice(b"INDX");
    let usa_count = 1 + size / 512;
    put16(&mut b, 4, 0x28);
    put16(&mut b, 6, usa_count as u16);
    put64(&mut b, 16, vcn);
    let first = align8(0x28 + 2 * usa_count);
    put32(&mut b, 24, (first - 24) as u32);
    put32(&mut b, 28, (first - 24 + entries.len()) as u32);
    put32(&mut b, 32, (size - 24) as u32);
    b[first..first + entries.len()].copy_from_slice(entries);
    fix_up(&mut b, 0x28);
    b
}

/// A security identifier: authority, then sub-authorities.
fn sid(authority: u8, subs: &[u32]) -> Vec<u8> {
    let mut s = vec![1, subs.len() as u8, 0, 0, 0, 0, 0, authority];
    subs.iter().for_each(|x| s.extend_from_slice(&x.to_le_bytes()));
    s
}

/// A self-relative security descriptor allowing (flags, access mask, SID) per ACE.
fn security_descriptor(owner: &[u8], group: &[u8], aces: &[(u8, u32, Vec<u8>)]) -> Vec<u8> {
    let mut acl = vec![2u8, 0, 0, 0, 0, 0, 0, 0];
    for (flags, mask, who) in aces {
        let size = 8 + who.len();
        acl.extend_from_slice(&[0, *flags]);
        acl.extend_from_slice(&(size as u16).to_le_bytes());
        acl.extend_from_slice(&mask.to_le_bytes());
        acl.extend_from_slice(who);
    }
    let acl_len = acl.len();
    put16(&mut acl, 2, acl_len as u16);
    put16(&mut acl, 4, aces.len() as u16);
    let mut sd = vec![0u8; 20];
    sd[0] = 1;
    put16(&mut sd, 2, 0x8004); // self-relative, DACL present
    let owner_at = 20;
    let group_at = owner_at + owner.len();
    let dacl_at = group_at + group.len();
    put32(&mut sd, 4, owner_at as u32);
    put32(&mut sd, 8, group_at as u32);
    put32(&mut sd, 16, dacl_at as u32);
    sd.extend_from_slice(owner);
    sd.extend_from_slice(group);
    sd.extend_from_slice(&acl);
    sd
}

fn security_hash(sd: &[u8]) -> u32 {
    sd.chunks_exact(4).fold(0u32, |h, w| h.rotate_left(3).wrapping_add(u32::from_le_bytes(w.try_into().unwrap())))
}

/// The attribute definition table, as NTFS 3.1 defines it.
fn attribute_definitions() -> Vec<u8> {
    let table: [(&str, u32, u32, u32, u64, u64); 15] = [
        ("$STANDARD_INFORMATION", 0x10, 0, 0x40, 0x30, 0x48),
        ("$ATTRIBUTE_LIST", 0x20, 0, 0x80, 0, u64::MAX),
        ("$FILE_NAME", 0x30, 0, 0x42, 0x44, 0x242),
        ("$OBJECT_ID", 0x40, 0, 0x40, 0, 0x100),
        ("$SECURITY_DESCRIPTOR", 0x50, 0, 0x80, 0, u64::MAX),
        ("$VOLUME_NAME", 0x60, 0, 0x40, 2, 0x100),
        ("$VOLUME_INFORMATION", 0x70, 0, 0x40, 0xC, 0xC),
        ("$DATA", 0x80, 0, 0, 0, u64::MAX),
        ("$INDEX_ROOT", 0x90, 0, 0x40, 0, u64::MAX),
        ("$INDEX_ALLOCATION", 0xA0, 0, 0x80, 0, u64::MAX),
        ("$BITMAP", 0xB0, 0, 0x80, 0, u64::MAX),
        ("$REPARSE_POINT", 0xC0, 0, 0x80, 0, 0x4000),
        ("$EA_INFORMATION", 0xD0, 0, 0x40, 8, 8),
        ("$EA", 0xE0, 0, 0, 0, 0x10000),
        ("$LOGGED_UTILITY_STREAM", 0x100, 0, 0x80, 0, 0x10000),
    ];
    let mut out = vec![0u8; 0xA00];
    for (i, (label, kind, collation, flags, min, max)) in table.iter().enumerate() {
        let e = &mut out[160 * i..160 * (i + 1)];
        for (j, unit) in utf16(label).iter().enumerate() {
            put16(e, 2 * j, *unit);
        }
        put32(e, 128, *kind);
        put32(e, 136, *collation);
        put32(e, 140, *flags);
        put64(e, 144, *min);
        put64(e, 152, *max);
    }
    out
}

/// The up-case table Windows itself uses for file names, which chkdsk compares the
/// volume's $UpCase with. Elsewhere (and in tests) Unicode's own mapping stands in.
fn system_upcase() -> Vec<u8> {
    #[cfg(windows)]
    if let Some(address) = crate::disks::sys::system_function("ntdll.dll", "RtlUpcaseUnicodeChar") {
        // SAFETY: RtlUpcaseUnicodeChar takes one UTF-16 unit and returns one, with no state.
        let upcase: extern "system" fn(u16) -> u16 = unsafe { std::mem::transmute(address) };
        return (0..=0xFFFFu16).flat_map(|unit| upcase(unit).to_le_bytes()).collect();
    }
    upcase_table()
}

/// Now, as NTFS counts time: 100 ns units since 1601.
fn now() -> u64 {
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64 / 100)
        .unwrap_or(0);
    unix + 116_444_736_000_000_000
}

/// An NTFS file system over `bytes` of a partition that starts `offset` bytes into a
/// disk with `sector`-byte sectors.
pub fn ntfs(bytes: u64, offset: u64, sector: u64, label: &str, serial: u64) -> Result<Plan, String> {
    ntfs_at(bytes, offset, sector, label, serial, now())
}

fn ntfs_at(bytes: u64, offset: u64, sector: u64, label: &str, serial: u64, time: u64) -> Result<Plan, String> {
    if !(512..=4096).contains(&sector) || !sector.is_power_of_two() {
        return Err(format!("{sector}-byte sectors are not supported."));
    }
    let label16 = utf16(label);
    if label16.len() > 32 {
        return Err("An NTFS label can have up to 32 characters.".into());
    }
    if bytes < 16 * MIB {
        return Err("The partition is too small for NTFS: it needs at least 16 MB.".into());
    }
    // 4 KiB clusters, larger only where 2^32 clusters would not cover the volume.
    let mut cluster = 4096u64.max(sector);
    while bytes / cluster > u64::from(u32::MAX) - 1 {
        cluster *= 2;
    }
    if cluster > 2 * MIB {
        return Err("The partition is too large for NTFS.".into());
    }
    let record = 1024u64.max(sector);
    let total_sectors = bytes / sector - 1; // the last sector holds the backup boot sector
    let clusters = total_sectors / (cluster / sector);
    let in_clusters = |n: u64| n.div_ceil(cluster);

    // Where everything goes, in clusters from the start of the volume.
    let boot_bytes = 8192u64.max(cluster);
    let mft_bytes = RECORDS * record;
    let log_bytes = (bytes / 100).clamp(2 * MIB, 64 * MIB) / cluster * cluster;
    let bitmap_bytes = clusters.div_ceil(8).div_ceil(8) * 8;
    let upcase = system_upcase();
    let attrdef = attribute_definitions();

    // Security descriptors: one shared by the system files, one for the root folder.
    let admins = sid(5, &[32, 544]);
    let system = sid(5, &[18]);
    let users = sid(5, &[32, 545]);
    let authenticated = sid(5, &[11]);
    let sd_system = security_descriptor(&admins, &admins, &[(0, 0x0012_0089, system.clone()), (0, 0x0012_0089, admins.clone())]);
    let sd_root = security_descriptor(&admins, &system, &[
        (0x03, 0x001F_01FF, admins.clone()),
        (0x03, 0x001F_01FF, system.clone()),
        (0x03, 0x0013_01BF, authenticated),
        (0x03, 0x0012_00A9, users),
    ]);
    let mut sds = Vec::new();
    let mut headers = Vec::new();
    for (id, sd) in [(SECURITY_SYSTEM, &sd_system), (SECURITY_ROOT, &sd_root)] {
        let at = sds.len();
        let mut header = vec![0u8; 20];
        put32(&mut header, 0, security_hash(sd));
        put32(&mut header, 4, id);
        put64(&mut header, 8, at as u64);
        put32(&mut header, 16, (20 + sd.len()) as u32);
        sds.extend_from_slice(&header);
        sds.extend_from_slice(sd);
        sds.resize(sds.len().div_ceil(16) * 16, 0);
        headers.push(header);
    }
    let sds_size = 0x40000 + {
        // The stream ends at the end of the last descriptor, not its padding.
        let last = u64::from(u32::from_le_bytes(headers[1][8..12].try_into().unwrap()));
        last + 20 + sd_root.len() as u64
    };

    let mut next = in_clusters(boot_bytes);
    let mut place = |length: u64| {
        let at = next;
        next += in_clusters(length).max(1);
        at
    };
    let mft_lcn = place(mft_bytes);
    let mft_bitmap_lcn = place(8);
    let root_index_lcn = place(INDEX_BLOCK);
    let attrdef_lcn = place(attrdef.len() as u64);
    let bitmap_lcn = place(bitmap_bytes);
    let upcase_lcn = place(upcase.len() as u64);
    let sds_lcn = place(sds_size);
    let log_lcn = place(log_bytes);
    let mirror_bytes = 4 * record;
    let mirror_lcn = (clusters / 2).max(next);
    let used_end = mirror_lcn + in_clusters(mirror_bytes);
    if used_end >= clusters {
        return Err("The partition is too small for NTFS.".into());
    }

    let mut plan = Plan::default();
    let at = |lcn: u64| lcn * cluster;
    let cl = |length: u64| in_clusters(length) * cluster;

    // Boot sector, its backup in the partition's last sector, and the rest of $Boot.
    let mut boot = vec![0u8; sector as usize];
    boot[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    boot[3..11].copy_from_slice(b"NTFS    ");
    put16(&mut boot, 11, sector as u16);
    boot[13] = (cluster / sector) as u8;
    boot[21] = 0xF8;
    put16(&mut boot, 24, 63);
    put16(&mut boot, 26, 255);
    put32(&mut boot, 28, (offset / sector) as u32);
    put32(&mut boot, 36, 0x0080_0080);
    put64(&mut boot, 40, total_sectors);
    put64(&mut boot, 48, mft_lcn);
    put64(&mut boot, 56, mirror_lcn);
    boot[64] = if record >= cluster { (record / cluster) as u8 } else { (-(record.trailing_zeros() as i8)) as u8 };
    boot[68] = if INDEX_BLOCK >= cluster { (INDEX_BLOCK / cluster) as u8 } else { (-(INDEX_BLOCK.trailing_zeros() as i8)) as u8 };
    put64(&mut boot, 72, serial);
    boot[84..510].fill(0xF4); // boot code: halt
    boot[510] = 0x55;
    boot[511] = 0xAA;
    plan.zero(0, boot_bytes);
    plan.block(0, boot.clone());
    plan.block(total_sectors * sector, boot);

    // $LogFile starts blank (all 0xFF); Windows writes its restart area when it mounts.
    plan.fill.push((at(log_lcn), log_bytes, 0xFF));

    // Cluster bitmap.
    let mut bitmap = vec![0u8; bitmap_bytes as usize];
    let mut mark = |from: u64, count: u64| {
        for c in from..from + count {
            bitmap[(c / 8) as usize] |= 1 << (c % 8);
        }
    };
    mark(0, next);
    mark(mirror_lcn, in_clusters(mirror_bytes));
    mark(clusters, bitmap_bytes * 8 - clusters); // past the end of the volume
    plan.zero(at(bitmap_lcn), cl(bitmap_bytes));
    plan.block(at(bitmap_lcn), bitmap);

    plan.zero(at(attrdef_lcn), cl(attrdef.len() as u64));
    plan.block(at(attrdef_lcn), attrdef.clone());
    plan.block(at(upcase_lcn), upcase.clone());
    let mut sds_stream = vec![0u8; sds_size as usize];
    sds_stream[..sds.len()].copy_from_slice(&sds);
    sds_stream[0x40000..0x40000 + (sds_size as usize - 0x40000)].copy_from_slice(&sds[..sds_size as usize - 0x40000]);
    plan.zero(at(sds_lcn), cl(sds_size));
    plan.block(at(sds_lcn), sds_stream);

    // The files and their $FILE_NAMEs, which the directory indexes repeat as keys.
    let name_of = |parent: u64, name: &str, allocated: u64, size: u64, attributes: u32| {
        file_name(parent, name, allocated, size, attributes, time)
    };
    let names: Vec<(u64, u64, &str, u64, u64, u32)> = vec![
        // (record, parent, name, allocated, size, attributes)
        (0, ROOT, "$MFT", cl(mft_bytes), mft_bytes, HIDDEN_SYSTEM),
        (1, ROOT, "$MFTMirr", cl(mirror_bytes), mirror_bytes, HIDDEN_SYSTEM),
        (2, ROOT, "$LogFile", log_bytes, log_bytes, HIDDEN_SYSTEM),
        (3, ROOT, "$Volume", 0, 0, HIDDEN_SYSTEM),
        (4, ROOT, "$AttrDef", cl(attrdef.len() as u64), attrdef.len() as u64, HIDDEN_SYSTEM),
        (5, ROOT, ".", 0, 0, HIDDEN_SYSTEM | DIRECTORY_INDEX),
        (6, ROOT, "$Bitmap", cl(bitmap_bytes), bitmap_bytes, HIDDEN_SYSTEM),
        (7, ROOT, "$Boot", boot_bytes, boot_bytes, HIDDEN_SYSTEM),
        (8, ROOT, "$BadClus", 0, 0, HIDDEN_SYSTEM),
        (9, ROOT, "$Secure", 0, 0, HIDDEN_SYSTEM | VIEW_INDEX),
        (10, ROOT, "$UpCase", cl(upcase.len() as u64), upcase.len() as u64, HIDDEN_SYSTEM),
        (11, ROOT, "$Extend", 0, 0, HIDDEN_SYSTEM | DIRECTORY_INDEX),
        (24, EXTEND, "$Quota", 0, 0, HIDDEN_SYSTEM | VIEW_INDEX),
        (25, EXTEND, "$ObjId", 0, 0, HIDDEN_SYSTEM | VIEW_INDEX),
        (26, EXTEND, "$Reparse", 0, 0, HIDDEN_SYSTEM | VIEW_INDEX),
    ];
    let fname = |record: u64| {
        let (_, parent, name, allocated, size, attributes) = names.iter().find(|n| n.0 == record).unwrap();
        name_of(*parent, name, *allocated, *size, *attributes)
    };
    // Index entries sorted as NTFS collates names: by their capitals.
    let index_of = |parent: u64| {
        let mut list: Vec<&(u64, u64, &str, u64, u64, u32)> = names.iter().filter(|n| n.1 == parent).collect();
        list.sort_by_key(|n| utf16(&n.2.to_uppercase()));
        let mut entries = Vec::new();
        for n in list {
            entries.extend(name_entry(n.0, &fname(n.0)));
        }
        entries
    };

    let r = record as usize;
    let si = |security: u32| standard_information(time, HIDDEN_SYSTEM, security);
    let base = |number: u64, flags: u16| {
        let mut rec = Record::new(r, number, flags, 1);
        let view = if flags & IS_VIEW_INDEX != 0 { VIEW_INDEX } else { 0 };
        rec.resident(STANDARD_INFORMATION, "", &standard_information(time, HIDDEN_SYSTEM | view, if number == ROOT { SECURITY_ROOT } else { SECURITY_SYSTEM }), false);
        rec.resident(FILE_NAME, "", &fname(number), true);
        rec
    };
    let mut records: Vec<Vec<u8>> = Vec::new();

    let mut mft = base(0, IN_USE);
    mft.nonresident(DATA, "", &[(Some(mft_lcn), in_clusters(mft_bytes))], cl(mft_bytes), mft_bytes, mft_bytes);
    mft.nonresident(BITMAP, "", &[(Some(mft_bitmap_lcn), 1)], cluster, 8, 8);
    records.push(mft.finish());

    let mut mirror = base(1, IN_USE);
    mirror.nonresident(DATA, "", &[(Some(mirror_lcn), in_clusters(mirror_bytes))], cl(mirror_bytes), mirror_bytes, mirror_bytes);
    records.push(mirror.finish());

    let mut log = base(2, IN_USE);
    log.nonresident(DATA, "", &[(Some(log_lcn), in_clusters(log_bytes))], log_bytes, log_bytes, log_bytes);
    records.push(log.finish());

    let mut volume = base(3, IN_USE);
    let label_bytes: Vec<u8> = label16.iter().flat_map(|u| u.to_le_bytes()).collect();
    volume.resident(VOLUME_NAME, "", &label_bytes, false);
    let mut info = vec![0u8; 12];
    info[8] = 3;
    info[9] = 1;
    volume.resident(VOLUME_INFORMATION, "", &info, false);
    volume.resident(DATA, "", &[], false);
    records.push(volume.finish());

    let mut defs = base(4, IN_USE);
    defs.nonresident(DATA, "", &[(Some(attrdef_lcn), in_clusters(attrdef.len() as u64))], cl(attrdef.len() as u64), attrdef.len() as u64, attrdef.len() as u64);
    records.push(defs.finish());

    let mut root = base(ROOT, IN_USE | IS_DIRECTORY);
    root.resident(INDEX_ROOT, "$I30", &index_root(FILE_NAME, COLLATE_FILE_NAME, &end_entry(Some(0)), true, cluster), false);
    root.nonresident(INDEX_ALLOCATION, "$I30", &[(Some(root_index_lcn), in_clusters(INDEX_BLOCK))], cl(INDEX_BLOCK), INDEX_BLOCK, INDEX_BLOCK);
    let mut index_bitmap = vec![0u8; 8];
    index_bitmap[0] = 1;
    root.resident(BITMAP, "$I30", &index_bitmap, false);
    records.push(root.finish());
    let mut root_entries = index_of(ROOT);
    root_entries.extend(end_entry(None));
    plan.zero(at(root_index_lcn), cl(INDEX_BLOCK));
    plan.block(at(root_index_lcn), index_block(0, &root_entries));

    let mut bits = base(6, IN_USE);
    bits.nonresident(DATA, "", &[(Some(bitmap_lcn), in_clusters(bitmap_bytes))], cl(bitmap_bytes), bitmap_bytes, bitmap_bytes);
    records.push(bits.finish());

    let mut boot_file = base(7, IN_USE);
    boot_file.nonresident(DATA, "", &[(Some(0), in_clusters(boot_bytes))], boot_bytes, boot_bytes, boot_bytes);
    records.push(boot_file.finish());

    let mut bad = base(8, IN_USE);
    bad.resident(DATA, "", &[], false);
    let volume_bytes = clusters * cluster;
    bad.nonresident(DATA, "$Bad", &[(None, clusters)], volume_bytes, volume_bytes, volume_bytes);
    records.push(bad.finish());

    let mut secure = base(9, IN_USE | IS_VIEW_INDEX);
    secure.nonresident(DATA, "$SDS", &[(Some(sds_lcn), in_clusters(sds_size))], cl(sds_size), sds_size, sds_size);
    // $SDH: by hash, then id; $SII: by id.
    let mut by_hash: Vec<&Vec<u8>> = headers.iter().collect();
    by_hash.sort_by_key(|h| (u32::from_le_bytes(h[0..4].try_into().unwrap()), u32::from_le_bytes(h[4..8].try_into().unwrap())));
    let mut sdh = Vec::new();
    for h in by_hash {
        sdh.extend(view_entry(&h[0..8], h, b"I\0I\0"));
    }
    sdh.extend(end_entry(None));
    let mut sii = Vec::new();
    for h in &headers {
        sii.extend(view_entry(&h[4..8], h, &[]));
    }
    sii.extend(end_entry(None));
    secure.resident(INDEX_ROOT, "$SDH", &index_root(0, COLLATE_SECURITY_HASH, &sdh, false, cluster), false);
    secure.resident(INDEX_ROOT, "$SII", &index_root(0, COLLATE_ULONG, &sii, false, cluster), false);
    records.push(secure.finish());

    let mut up = base(10, IN_USE);
    up.nonresident(DATA, "", &[(Some(upcase_lcn), in_clusters(upcase.len() as u64))], cl(upcase.len() as u64), upcase.len() as u64, upcase.len() as u64);
    records.push(up.finish());

    let mut extend = base(EXTEND, IN_USE | IS_DIRECTORY);
    let mut extend_entries = index_of(EXTEND);
    extend_entries.extend(end_entry(None));
    extend.resident(INDEX_ROOT, "$I30", &index_root(FILE_NAME, COLLATE_FILE_NAME, &extend_entries, false, cluster), false);
    records.push(extend.finish());

    // Records 12-15 are reserved: in use, with no name.
    for number in 12..16 {
        let mut reserved = Record::new(r, number, IN_USE, 0);
        reserved.resident(STANDARD_INFORMATION, "", &si(SECURITY_SYSTEM), false);
        reserved.resident(DATA, "", &[], false);
        records.push(reserved.finish());
    }
    for number in 16..24 {
        records.push(Record::new(r, number, 0, 0).finish());
    }

    // $Quota: default limits (owner 1) and the Administrators' entry (owner 0x100).
    let mut quota = base(24, IN_USE | EXTEND_FILE | IS_VIEW_INDEX);
    let mut owner = vec![0u8; 4];
    put32(&mut owner, 0, 0x100);
    let mut o_index = view_entry(&admins, &owner, &[]);
    o_index.extend(end_entry(None));
    let control = |flags: u32, with: &[u8]| {
        let mut c = vec![0u8; 48];
        put32(&mut c, 0, 2);
        put32(&mut c, 4, flags);
        put64(&mut c, 16, time);
        put64(&mut c, 24, u64::MAX);
        put64(&mut c, 32, u64::MAX);
        c.extend_from_slice(with);
        c
    };
    let mut q_index = view_entry(&1u32.to_le_bytes(), &control(1, &[]), &[]);
    q_index.extend(view_entry(&0x100u32.to_le_bytes(), &control(1, &admins), &[]));
    q_index.extend(end_entry(None));
    quota.resident(INDEX_ROOT, "$O", &index_root(0, COLLATE_SID, &o_index, false, cluster), false);
    quota.resident(INDEX_ROOT, "$Q", &index_root(0, COLLATE_ULONG, &q_index, false, cluster), false);
    records.push(quota.finish());

    let mut object_ids = base(25, IN_USE | EXTEND_FILE | IS_VIEW_INDEX);
    object_ids.resident(INDEX_ROOT, "$O", &index_root(0, COLLATE_ULONGS, &end_entry(None), false, cluster), false);
    records.push(object_ids.finish());

    let mut reparse = base(26, IN_USE | EXTEND_FILE | IS_VIEW_INDEX);
    reparse.resident(INDEX_ROOT, "$R", &index_root(0, COLLATE_ULONGS, &end_entry(None), false, cluster), false);
    records.push(reparse.finish());

    for number in 27..RECORDS {
        records.push(Record::new(r, number, 0, 0).finish());
    }

    let mft_image: Vec<u8> = records.concat();
    plan.zero(at(mft_lcn), cl(mft_bytes));
    plan.block(at(mirror_lcn), pad(mft_image[..mirror_bytes as usize].to_vec(), cluster));
    plan.block(at(mft_lcn), mft_image);

    // MFT bitmap: records 0-15 and 24-26 are in use.
    let mut mft_bitmap = vec![0u8; cluster as usize];
    mft_bitmap[0] = 0xFF;
    mft_bitmap[1] = 0xFF;
    mft_bitmap[3] = 0b0000_0111;
    plan.block(at(mft_bitmap_lcn), mft_bitmap);
    // A raw disk takes whole sectors only.
    for (_, data) in plan.blocks.iter_mut() {
        *data = pad(std::mem::take(data), sector);
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn le16(b: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([b[at], b[at + 1]])
    }
    fn le32(b: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
    }
    fn le64(b: &[u8], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
    }

    /// Undoes the update sequence protection, checking it.
    fn unfix(mut b: Vec<u8>) -> Vec<u8> {
        let (usa, count) = (le16(&b, 4) as usize, le16(&b, 6) as usize);
        let usn = le16(&b, usa);
        for i in 0..count - 1 {
            let end = (i + 1) * 512 - 2;
            assert_eq!(le16(&b, end), usn, "update sequence number in block {i}");
            let saved = [b[usa + 2 + 2 * i], b[usa + 3 + 2 * i]];
            b[end..end + 2].copy_from_slice(&saved);
        }
        b
    }

    /// The attributes of an MFT record: (type, name, resident value or runs offset).
    fn attributes(rec: &[u8]) -> Vec<(u32, String, usize)> {
        let mut at = le16(rec, 20) as usize;
        let mut out = Vec::new();
        while le32(rec, at) != 0xFFFF_FFFF {
            let length = le32(rec, at + 4) as usize;
            assert!(length > 0 && length % 8 == 0);
            let name_len = rec[at + 9] as usize;
            let name_at = at + le16(rec, at + 10) as usize;
            let name = String::from_utf16(&(0..name_len).map(|i| le16(rec, name_at + 2 * i)).collect::<Vec<_>>()).unwrap();
            out.push((le32(rec, at), name, at));
            at += length;
        }
        assert_eq!(le32(rec, 24) as usize, at + 8, "bytes in use");
        out
    }

    #[test]
    fn mapping_pairs_encode_like_windows() {
        assert_eq!(runs(&[(Some(2), 16)]), vec![0x11, 16, 2, 0]);
        assert_eq!(runs(&[(Some(0x12345), 0x80)]), vec![0x32, 0x80, 0x00, 0x45, 0x23, 0x01, 0]);
        assert_eq!(runs(&[(None, 1000)]), vec![0x02, 0xE8, 0x03, 0]);
        assert_eq!(runs(&[(Some(100), 1), (Some(50), 1)]), vec![0x11, 1, 100, 0x11, 1, 0xCE, 0]);
    }

    #[test]
    fn the_volume_is_complete_and_consistent() {
        let bytes = 300 * MIB;
        let plan = ntfs_at(bytes, 1 << 20, 512, "Fresh NTFS", 0x1122_3344_5566_7788, 133_000_000_000_000_000).unwrap();
        let mut disk = Cursor::new(vec![0xEEu8; bytes as usize]);
        crate::fsformat::write(&mut disk, 0, &plan).unwrap();
        let d = disk.into_inner();

        assert_eq!(&d[3..11], b"NTFS    ");
        let (sector, spc) = (le16(&d, 11) as usize, d[13] as usize);
        let cluster = sector * spc;
        assert_eq!((sector, cluster), (512, 4096));
        let total = le64(&d, 40) as usize;
        assert_eq!(total, bytes as usize / 512 - 1);
        assert_eq!(d[..512], d[total * 512..total * 512 + 512], "backup boot sector");
        assert_eq!(d[64], 0xF6, "1 KiB MFT records");
        let mft = le64(&d, 48) as usize * cluster;
        let mirror = le64(&d, 56) as usize * cluster;
        assert_eq!(d[mft..mft + 4096], d[mirror..mirror + 4096], "MFT mirror");

        let record = |n: usize| unfix(d[mft + 1024 * n..mft + 1024 * (n + 1)].to_vec());
        for n in 0..64 {
            let rec = record(n);
            assert_eq!(&rec[..4], b"FILE");
            assert_eq!(le32(&rec, 44) as usize, n);
            let attrs = attributes(&rec);
            let in_use = le16(&rec, 22) & 1 == 1;
            assert_eq!(in_use, n < 16 || (24..27).contains(&n), "record {n} in use");
            // Attributes in type order, then name order.
            let keys: Vec<(u32, String)> = attrs.iter().map(|a| (a.0, a.1.to_uppercase())).collect();
            let mut sorted = keys.clone();
            sorted.sort();
            assert_eq!(keys, sorted, "record {n} attribute order");
        }
        let names: Vec<String> = attributes(&record(9)).iter().map(|a| a.1.clone()).collect();
        assert_eq!(names, ["", "", "$SDS", "$SDH", "$SII"]);

        // $MFT's bitmap marks the records in use; $Bitmap marks every used cluster.
        let mft_bitmap_lcn = {
            let rec = record(0);
            let bitmap_attr = attributes(&rec).into_iter().find(|a| a.0 == BITMAP).unwrap().2;
            let runs_at = bitmap_attr + le16(&rec, bitmap_attr + 32) as usize;
            assert_eq!(rec[runs_at], 0x11);
            rec[runs_at + 2] as usize
        };
        assert_eq!(&d[mft_bitmap_lcn * cluster..mft_bitmap_lcn * cluster + 4], &[0xFF, 0xFF, 0, 0x07]);

        // The root index block lists the system files in name order, then the end.
        let root = record(5);
        let ia = attributes(&root).into_iter().find(|a| a.0 == INDEX_ALLOCATION).unwrap().2;
        let runs_at = ia + le16(&root, ia + 32) as usize;
        let lcn = root[runs_at + 2] as usize;
        let block = unfix(d[lcn * cluster..lcn * cluster + 4096].to_vec());
        assert_eq!(&block[..4], b"INDX");
        let mut at = 24 + le32(&block, 24) as usize;
        let mut listed = Vec::new();
        while le16(&block, at + 12) & 2 == 0 {
            let key = at + 16;
            let n = block[key + 64] as usize;
            listed.push(String::from_utf16(&(0..n).map(|i| le16(&block, key + 66 + 2 * i)).collect::<Vec<_>>()).unwrap());
            at += le16(&block, at + 8) as usize;
        }
        assert_eq!(listed, ["$AttrDef", "$BadClus", "$Bitmap", "$Boot", "$Extend", "$LogFile", "$MFT", "$MFTMirr", "$Secure", "$UpCase", "$Volume", "."]);
        assert_eq!(24 + le32(&block, 28) as usize, at + 16, "index length ends after the end entry");

        // Volume name and version.
        let volume = record(3);
        let name = attributes(&volume).into_iter().find(|a| a.0 == VOLUME_NAME).unwrap().2;
        let value = name + le16(&volume, name + 20) as usize;
        let len = le32(&volume, name + 16) as usize;
        assert_eq!(String::from_utf16(&(0..len / 2).map(|i| le16(&volume, value + 2 * i)).collect::<Vec<_>>()).unwrap(), "Fresh NTFS");
        let info = attributes(&volume).into_iter().find(|a| a.0 == VOLUME_INFORMATION).unwrap().2;
        let value = info + le16(&volume, info + 20) as usize;
        assert_eq!((volume[value + 8], volume[value + 9]), (3, 1));
    }

    #[test]
    fn sizes_and_sectors() {
        assert!(ntfs_at(8 * MIB, 0, 512, "", 1, 0).unwrap_err().contains("too small"));
        assert!(ntfs_at(64 * MIB, 0, 512, &"x".repeat(33), 1, 0).is_err());
        for sector in [512u64, 4096] {
            let plan = ntfs_at(300 * MIB, 0, sector, "x", 1, 0).unwrap();
            for (at, data) in &plan.blocks {
                assert!(at % sector == 0 && data.len() as u64 % sector == 0, "block at {at} of {} bytes", data.len());
            }
            for (at, length, _) in &plan.fill {
                assert!(at % sector == 0 && length % sector == 0, "fill at {at} of {length} bytes");
            }
        }
        let plan = ntfs_at(64 * MIB, 0, 4096, "", 1, 0).unwrap();
        let mut disk = Cursor::new(vec![0u8; 64 * MIB as usize]);
        crate::fsformat::write(&mut disk, 0, &plan).unwrap();
        let d = disk.into_inner();
        assert_eq!((le16(&d, 11), d[13], d[64]), (4096, 1, 1), "4 KiB sectors: 4 KiB records");
    }
}
