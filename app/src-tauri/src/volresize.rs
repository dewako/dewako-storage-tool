//! Growing and shrinking a mounted NTFS volume through the NTFS driver itself, the way
//! Windows' own tools do, without the storage service.
//!
//! Growing is one call once the partition is bigger. Shrinking first tells NTFS to stop
//! using the space past the new end, moves whatever still lies there into free space
//! below it, and only then commits; if anything cannot be moved, the shrink is cancelled
//! and nothing has changed.
#[cfg(windows)]
use crate::disks::sys;
#[cfg(windows)]
use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::fs::File;

#[cfg(windows)]
const FSCTL_GET_NTFS_VOLUME_DATA: u32 = 0x0009_0064;
#[cfg(windows)]
const FSCTL_GET_VOLUME_BITMAP: u32 = 0x0009_006F;
#[cfg(windows)]
const FSCTL_GET_RETRIEVAL_POINTERS: u32 = 0x0009_0073;
#[cfg(windows)]
const FSCTL_MOVE_FILE: u32 = 0x0009_0074;
#[cfg(windows)]
const FSCTL_EXTEND_VOLUME: u32 = 0x0009_00F0;
#[cfg(windows)]
const FSCTL_SHRINK_VOLUME: u32 = 0x0009_01B0;
const ROOT: u64 = 5;

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}
fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// The runs of a non-resident attribute: (first VCN, first LCN or None if sparse, clusters).
pub(crate) fn runs(pairs: &[u8], first_vcn: u64) -> Vec<(u64, Option<u64>, u64)> {
    let (mut at, mut vcn, mut lcn, mut out) = (0, first_vcn, 0i64, Vec::new());
    while at < pairs.len() && pairs[at] != 0 {
        let (len_bytes, off_bytes) = ((pairs[at] & 15) as usize, (pairs[at] >> 4) as usize);
        if len_bytes == 0 || len_bytes > 8 || off_bytes > 8 || at + 1 + len_bytes + off_bytes > pairs.len() {
            break;
        }
        let mut length = [0u8; 8];
        length[..len_bytes].copy_from_slice(&pairs[at + 1..at + 1 + len_bytes]);
        let length = u64::from_le_bytes(length);
        let start = if off_bytes == 0 {
            None
        } else {
            let raw = &pairs[at + 1 + len_bytes..at + 1 + len_bytes + off_bytes];
            let fill = if raw[off_bytes - 1] & 0x80 != 0 { 0xFF } else { 0 };
            let mut delta = [fill; 8];
            delta[..off_bytes].copy_from_slice(raw);
            lcn += i64::from_le_bytes(delta);
            Some(lcn as u64)
        };
        out.push((vcn, start, length));
        vcn += length;
        at += 1 + len_bytes + off_bytes;
    }
    out
}

/// Undoes a record's update sequence protection; false if the record is torn or not one.
/// The protected stride is the record size divided by the array's entries (512 bytes
/// in practice, also on 4K-sector volumes), not the volume's sector size: `_sector`
/// is kept for the callers but no longer decides it.
pub(crate) fn unfix(record: &mut [u8], _sector: usize) -> bool {
    if record.len() < 48 || &record[..4] != b"FILE" {
        return false;
    }
    let (usa, count) = (le16(record, 4) as usize, le16(record, 6) as usize);
    if count < 2 || usa + 2 * count > record.len() || record.len() % (count - 1) != 0 {
        return false;
    }
    let sector = record.len() / (count - 1);
    if sector < 256 || !sector.is_power_of_two() {
        return false;
    }
    let usn = [record[usa], record[usa + 1]];
    for i in 1..count {
        let end = i * sector - 2;
        if record[end..end + 2] != usn {
            return false;
        }
        let (a, b) = (record[usa + 2 * i], record[usa + 2 * i + 1]);
        record[end] = a;
        record[end + 1] = b;
    }
    true
}

/// What one MFT record says that matters here.
#[derive(Default, Debug, PartialEq)]
pub(crate) struct Facts {
    /// The file it belongs to: itself, or its base record for an extension record.
    pub owner: u64,
    /// (parent, long name), from its $FILE_NAME.
    pub name: Option<(u64, String)>,
    /// Non-resident attributes: (type, name, runs).
    pub streams: Vec<(u32, String, Vec<(u64, Option<u64>, u64)>)>,
}

/// Reads an in-use MFT record that `unfix` has already restored.
pub(crate) fn facts(record: &[u8], number: u64) -> Option<Facts> {
    if le16(record, 22) & 1 == 0 {
        return None;
    }
    let base = le64(record, 32) & 0xFFFF_FFFF_FFFF;
    let mut f = Facts { owner: if base == 0 { number } else { base }, ..Facts::default() };
    let mut at = le16(record, 20) as usize;
    while at + 16 <= record.len() && le32(record, at) != 0xFFFF_FFFF {
        let (kind, length) = (le32(record, at), le32(record, at + 4) as usize);
        if length < 16 || at + length > record.len() {
            break;
        }
        let a = &record[at..at + length];
        let name_len = a[9] as usize;
        let name_at = le16(a, 10) as usize;
        let name = (name_at + 2 * name_len <= a.len())
            .then(|| String::from_utf16_lossy(&(0..name_len).map(|i| le16(a, name_at + 2 * i)).collect::<Vec<_>>()))
            .unwrap_or_default();
        if a[8] == 0 {
            // Resident: only the long $FILE_NAME is of use, for the path.
            let value_at = le16(a, 20) as usize;
            if kind == 0x30 && value_at + 66 <= a.len() {
                let v = &a[value_at..];
                let (units, space) = (v[64] as usize, v[65]);
                if space != 2 && 66 + 2 * units <= v.len() {
                    let long = String::from_utf16_lossy(&(0..units).map(|i| le16(v, 66 + 2 * i)).collect::<Vec<_>>());
                    f.name = Some((le64(v, 0) & 0xFFFF_FFFF_FFFF, long));
                }
            }
        } else if a.len() >= 64 {
            let pairs_at = le16(a, 32) as usize;
            if pairs_at < a.len() {
                f.streams.push((kind, name, runs(&a[pairs_at..], le64(a, 16))));
            }
        }
        at += length;
    }
    Some(f)
}

/// How to name an attribute when opening it: `file:name:$TYPE`.
fn attribute_suffix(kind: u32, name: &str) -> Option<String> {
    let type_name = match kind {
        0x20 => "$ATTRIBUTE_LIST",
        0x80 if name.is_empty() => return Some(String::new()),
        0x80 => "$DATA",
        0xA0 => "$INDEX_ALLOCATION",
        0xB0 => "$BITMAP",
        0xC0 => "$REPARSE_POINT",
        0xE0 => "$EA",
        0x100 => "$LOGGED_UTILITY_STREAM",
        _ => return None,
    };
    Some(format!(":{name}:{type_name}"))
}

/// The path of a file below the volume root, from the names its records gave.
fn path_of(file: u64, names: &HashMap<u64, (u64, String)>) -> Option<String> {
    let mut parts = Vec::new();
    let mut at = file;
    while at != ROOT {
        let (parent, name) = names.get(&at)?;
        parts.push(name.as_str());
        at = *parent;
        if parts.len() > 512 {
            return None;
        }
    }
    parts.reverse();
    Some(parts.join("\\"))
}

/// Free runs of the volume bitmap below `boundary`: (first cluster, count).
fn free_below(bitmap: &[u8], boundary: u64) -> Vec<(u64, u64)> {
    let used = |c: u64| bitmap.get((c / 8) as usize).is_none_or(|b| b >> (c % 8) & 1 == 1);
    let mut out = Vec::new();
    let mut c = 0;
    while c < boundary {
        if c % 8 == 0 && c + 8 <= boundary && bitmap.get((c / 8) as usize) == Some(&0xFF) {
            c += 8;
            continue;
        }
        if used(c) {
            c += 1;
            continue;
        }
        let start = c;
        while c < boundary && !used(c) {
            c += 1;
        }
        out.push((start, c - start));
    }
    out
}

/// The highest cluster in use, or None if none is. Bits past the last cluster are
/// ignored: NTFS marks them as in use.
fn last_used(bitmap: &[u8], total: u64) -> Option<u64> {
    let end = total.min(bitmap.len() as u64 * 8);
    let mut c = end;
    while c > 0 {
        if c % 8 == 0 && c >= 8 && bitmap[(c / 8 - 1) as usize] == 0 {
            c -= 8;
            continue;
        }
        c -= 1;
        if bitmap[(c / 8) as usize] >> (c % 8) & 1 == 1 {
            return Some(c);
        }
    }
    None
}

#[cfg(windows)]
struct Volume {
    handle: File,
    path: String,
    sector: u64,
    cluster: u64,
    total: u64,
    record: u64,
    mft_lcn: u64,
    mft_bytes: u64,
}

#[cfg(windows)]
fn open(volume: &str) -> Result<Volume, String> {
    use std::os::windows::fs::OpenOptionsExt;
    let path = volume.trim_end_matches('\\').to_string();
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(3)
        .open(&path)
        .map_err(|e| crate::disks::disk_error("Could not open the volume", &e))?;
    let data = sys::ioctl(&handle, FSCTL_GET_NTFS_VOLUME_DATA, &[], 128)
        .map_err(|_| "This partition's file system is not NTFS, so it cannot be resized.".to_string())?;
    Ok(Volume {
        handle,
        path,
        total: le64(&data, 16),
        sector: u64::from(le32(&data, 40)),
        cluster: u64::from(le32(&data, 44)),
        record: u64::from(le32(&data, 48)),
        mft_bytes: le64(&data, 56),
        mft_lcn: le64(&data, 64),
    })
}

/// Makes the NTFS file system fill `sectors` sectors, after its partition has grown.
#[cfg(windows)]
pub fn extend(volume: &str, sectors: u64) -> Result<(), String> {
    let v = open(volume)?;
    // These write through the volume.
    crate::disks::authorize_volume(&v.handle)?;
    sys::ioctl(&v.handle, FSCTL_EXTEND_VOLUME, &sectors.to_le_bytes(), 0)
        .map(drop)
        .map_err(|e| format!("NTFS could not grow into the new space: {e}."))
}

#[cfg(windows)]
fn shrink_request(v: &Volume, kind: u32, sectors: u64) -> std::io::Result<()> {
    let mut request = [0u8; 24];
    request[..4].copy_from_slice(&kind.to_le_bytes());
    request[16..].copy_from_slice(&sectors.to_le_bytes());
    sys::ioctl(&v.handle, FSCTL_SHRINK_VOLUME, &request, 0).map(drop)
}

#[cfg(windows)]
fn bitmap(v: &Volume) -> Result<Vec<u8>, String> {
    let out = sys::ioctl(&v.handle, FSCTL_GET_VOLUME_BITMAP, &0u64.to_le_bytes(), 16 + v.total.div_ceil(8) as usize + 64)
        .map_err(|e| format!("Could not read which space is in use: {e}."))?;
    Ok(out[16.min(out.len())..].to_vec())
}

/// Reads the whole MFT from disk and lists, for every file, its name and the runs of
/// its non-resident attributes.
#[cfg(windows)]
fn scan_mft(v: &Volume) -> Result<(HashMap<u64, (u64, String)>, Vec<(u64, u32, String, Vec<(u64, Option<u64>, u64)>)>), String> {
    use std::os::windows::fs::FileExt;
    let read = |at: u64, length: usize| -> Result<Vec<u8>, String> {
        let mut buffer = vec![0u8; length];
        v.handle.seek_read(&mut buffer, at).map_err(|e| format!("Could not read the file table: {e}."))?;
        Ok(buffer)
    };
    let record = v.record as usize;
    let mut first = read(v.mft_lcn * v.cluster, record.max(v.sector as usize))?;
    first.truncate(record);
    if !unfix(&mut first, v.sector as usize) {
        return Err("The file table could not be read.".into());
    }
    let mft = facts(&first, 0).ok_or("The file table could not be read.")?;
    let extents = mft
        .streams
        .iter()
        .find(|(kind, name, _)| *kind == 0x80 && name.is_empty())
        .map(|s| s.2.clone())
        .ok_or("The file table could not be read.")?;
    let (mut names, mut streams) = (HashMap::new(), Vec::new());
    let mut number = 0u64;
    let total = v.mft_bytes / v.record;
    for (_, lcn, clusters) in extents {
        let Some(lcn) = lcn else { continue };
        let mut done = 0u64;
        let bytes = clusters * v.cluster;
        while done < bytes && number < total {
            let length = (bytes - done).min(4 << 20);
            let chunk = read(lcn * v.cluster + done, length as usize)?;
            for piece in chunk.chunks_exact(record) {
                if number >= total {
                    break;
                }
                let mut r = piece.to_vec();
                if unfix(&mut r, v.sector as usize) {
                    if let Some(f) = facts(&r, number) {
                        if let Some(n) = f.name {
                            names.entry(f.owner).or_insert(n);
                        }
                        for (kind, name, list) in f.streams {
                            streams.push((f.owner, kind, name, list));
                        }
                    }
                }
                number += 1;
            }
            done += length;
        }
    }
    Ok((names, streams))
}

/// The extents of an open file or stream: (first VCN, LCN, clusters), without sparse runs.
#[cfg(windows)]
fn extents(file: &File) -> Vec<(u64, u64, u64)> {
    let mut out = Vec::new();
    let mut vcn = 0u64;
    loop {
        let Ok((buffer, more)) = sys::ioctl_more(file, FSCTL_GET_RETRIEVAL_POINTERS, &vcn.to_le_bytes(), 64 * 1024) else {
            return out;
        };
        if buffer.len() < 16 {
            return out;
        }
        let count = le32(&buffer, 0) as usize;
        let mut start = le64(&buffer, 8);
        for i in 0..count {
            let at = 16 + 16 * i;
            if at + 16 > buffer.len() {
                break;
            }
            let (next, lcn) = (le64(&buffer, at), le64(&buffer, at + 8));
            if lcn != u64::MAX {
                out.push((start, lcn, next - start));
            }
            start = next;
        }
        if !more || start == vcn {
            return out;
        }
        vcn = start;
    }
}

/// The clusters in use on a mounted NTFS volume, as (first byte, bytes) from the
/// volume start, and the cluster size.
#[cfg(windows)]
pub fn used_extents(volume: &str) -> Result<(u64, Vec<(u64, u64)>), String> {
    let v = open(volume)?;
    let bits = bitmap(&v)?;
    let used = |c: u64| bits.get((c / 8) as usize).is_some_and(|b| b & (1 << (c % 8)) != 0);
    let mut out = Vec::new();
    let mut c = 0;
    while c < v.total {
        if used(c) {
            let start = c;
            while c < v.total && used(c) {
                c += 1;
            }
            out.push((start * v.cluster, (c - start) * v.cluster));
        } else {
            c += 1;
        }
    }
    Ok((v.cluster, out))
}

/// Shrinks the NTFS file system to `bytes`, moving files out of the space it gives up.
/// `report` is told how far moving has got.
#[cfg(windows)]
pub fn shrink(volume: &str, bytes: u64, report: &dyn Fn(String)) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    let v = open(volume)?;
    // These write through the volume.
    crate::disks::authorize_volume(&v.handle)?;
    let sectors = bytes / v.sector;
    // The last sector holds the backup boot sector, outside the clusters.
    let boundary = (sectors - 1) * v.sector / v.cluster;
    if boundary >= v.total {
        return Err("That is not smaller than the file system now.".into());
    }
    let bits = bitmap(&v)?;
    let used = bits.iter().map(|b| u64::from(b.count_ones())).sum::<u64>();
    if used + 1024 > boundary {
        return Err(format!(
            "The files on it need about {} MB, so it cannot shrink to {} MB.",
            (used * v.cluster) >> 20,
            bytes >> 20
        ));
    }
    shrink_request(&v, 1, sectors).map_err(|e| format!("NTFS refused to shrink: {e}."))?;
    let result = (|| {
        for pass in 0..3 {
            let bits = bitmap(&v)?;
            if last_used(&bits, v.total).is_none_or(|c| c < boundary) {
                break;
            }
            report(if pass == 0 { "Finding files in the way".into() } else { "Moving the last files".into() });
            let (names, streams) = scan_mft(&v)?;
            let mut free = free_below(&bits, boundary);
            let mut wanted = HashSet::new();
            for (owner, kind, name, list) in streams {
                if list.iter().any(|(_, lcn, n)| lcn.is_some_and(|l| l + n > boundary)) {
                    wanted.insert((owner, kind, name));
                }
            }
            let (total_moves, mut moved) = (wanted.len(), 0usize);
            for (owner, kind, name) in wanted {
                moved += 1;
                let (Some(path), Some(suffix)) = (path_of(owner, &names), attribute_suffix(kind, &name)) else { continue };
                let full = if owner == ROOT { format!(r"{}\{suffix}", v.path) } else { format!(r"{}\{path}{suffix}", v.path) };
                let Ok(file) = std::fs::OpenOptions::new()
                    .access_mode(0x0010_0080) // SYNCHRONIZE | FILE_READ_ATTRIBUTES
                    .share_mode(7)
                    .custom_flags(0x0200_0000 | 0x0020_0000) // backup semantics, open reparse point
                    .open(&full)
                else {
                    continue;
                };
                report(format!("Moving files out of the way ({moved} of {total_moves})"));
                for (vcn, lcn, count) in extents(&file) {
                    if lcn + count <= boundary {
                        continue;
                    }
                    let skip = boundary.saturating_sub(lcn);
                    let (mut vcn, mut left, mut refused) = (vcn + skip, count - skip, 0);
                    while left > 0 {
                        let Some(slot) = free.iter_mut().find(|f| f.1 > 0) else { break };
                        let take = left.min(slot.1).min(1 << 16);
                        let mut request = [0u8; 32];
                        request[..8].copy_from_slice(&(file.as_raw_handle() as u64).to_le_bytes());
                        request[8..16].copy_from_slice(&vcn.to_le_bytes());
                        request[16..24].copy_from_slice(&slot.0.to_le_bytes());
                        request[24..28].copy_from_slice(&(take as u32).to_le_bytes());
                        if sys::ioctl(&v.handle, FSCTL_MOVE_FILE, &request, 0).is_err() {
                            // That spot or this file would not take it. Skip the spot, but
                            // give up on a file that refuses twice in a row.
                            slot.1 = 0;
                            refused += 1;
                            if refused == 2 {
                                break;
                            }
                            continue;
                        }
                        refused = 0;
                        slot.0 += take;
                        slot.1 -= take;
                        vcn += take;
                        left -= take;
                    }
                }
            }
        }
        report("Shrinking the file system".into());
        // Only Prepare takes the new size; Commit and Abort must leave it 0.
        shrink_request(&v, 2, 0).map_err(|_| {
            let last = bitmap(&v).ok().and_then(|b| last_used(&b, v.total)).unwrap_or(v.total);
            let smallest = ((last + 1) * v.cluster + v.sector).div_ceil(1 << 20);
            format!(
                "Some of its files cannot be moved (Windows keeps a few system files in place). \
                 The smallest size possible now is about {smallest} MB."
            )
        })
    })();
    if result.is_err() {
        let _ = shrink_request(&v, 3, 0);
    }
    // Writes the moved files' records out before the partition table changes.
    let _ = v.handle.sync_all();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_decode_sparse_and_negative_offsets() {
        // 16 clusters at 100, 4 sparse, 8 at 100 - 50 = 50.
        let pairs = [0x11, 16, 100, 0x01, 4, 0x11, 8, 0xCE, 0];
        assert_eq!(runs(&pairs, 0), vec![(0, Some(100), 16), (16, None, 4), (20, Some(50), 8)]);
        assert_eq!(runs(&[0x21, 2, 0x34, 0x12, 0], 7), vec![(7, Some(0x1234), 2)]);
    }

    #[test]
    fn free_space_below_the_new_end_and_the_last_used_cluster() {
        // Clusters 0-9 used, 10-15 free, 16-23 used, 24-31 free, 33 used.
        let bitmap = [0xFF, 0b0000_0011, 0xFF, 0, 0b0000_0010];
        assert_eq!(free_below(&bitmap, 30), vec![(10, 6), (24, 6)]);
        assert_eq!(last_used(&bitmap, 40), Some(33));
        assert_eq!(last_used(&[0, 0], 16), None);
        // The bits past the end are set, as NTFS keeps them.
        assert_eq!(last_used(&[0b0000_0100, 0b1110_0000], 13), Some(2));
    }

    #[test]
    fn paths_and_stream_names() {
        let names: HashMap<u64, (u64, String)> =
            [(40, (5, "Data".to_string())), (41, (40, "file.bin".to_string()))].into();
        assert_eq!(path_of(41, &names).as_deref(), Some("Data\\file.bin"));
        assert_eq!(path_of(99, &names), None);
        assert_eq!(attribute_suffix(0x80, "").as_deref(), Some(""));
        assert_eq!(attribute_suffix(0x80, "Zone.Identifier").as_deref(), Some(":Zone.Identifier:$DATA"));
        assert_eq!(attribute_suffix(0xA0, "$I30").as_deref(), Some(":$I30:$INDEX_ALLOCATION"));
        assert_eq!(attribute_suffix(0x30, ""), None);
    }

    #[test]
    fn records_from_the_formatter_read_back() {
        // A volume this app formats: its MFT records give names and runs.
        let plan = crate::ntfs::ntfs(64 << 20, 0, 512, "T", 1).unwrap();
        let mut disk = std::io::Cursor::new(vec![0u8; 64 << 20]);
        crate::fsformat::write(&mut disk, 0, &plan).unwrap();
        let d = disk.into_inner();
        let mft = le64(&d, 48) as usize * 4096;
        let mut r = d[mft + 1024 * 6..mft + 1024 * 7].to_vec();
        assert!(unfix(&mut r, 512));
        let f = facts(&r, 6).unwrap();
        assert_eq!(f.name, Some((5, "$Bitmap".to_string())));
        assert_eq!(f.streams.len(), 1);
        assert!(f.streams[0].2[0].1.is_some());
    }
}

#[cfg(all(test, windows))]
mod real {
    /// DEWAKO_VOLUME=\?\Volume{...} DEWAKO_MB=200 cargo test real_shrink_volume -- --ignored
    #[test]
    #[ignore]
    fn real_shrink_volume() {
        let volume = std::env::var("DEWAKO_VOLUME").unwrap();
        crate::disks::require_disposable_volume(&volume);
        let mb: u64 = std::env::var("DEWAKO_MB").unwrap().parse().unwrap();
        println!("{:?}", super::shrink(&volume, mb << 20, &|s| println!("{s}")));
    }
}
