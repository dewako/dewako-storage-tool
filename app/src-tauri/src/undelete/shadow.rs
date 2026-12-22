//! The files in which Windows keeps a volume shadow copy's own storage, found exactly from
//! the volume's file table. Read through a snapshot of the volume, those files are not a
//! stable picture: Windows writes to them while the snapshot exists. A backup that reads
//! the snapshot byte for byte therefore cannot verify them, and must say so.
//!
//! Nothing here guesses. A file is included only when its record is found, it sits in
//! `System Volume Information`, and every cluster it owns is described; anything the file
//! table does not let us prove is an error, so the caller stops instead of excluding the
//! wrong clusters (or too few).
use super::{BITMAP, ROOT, Run, bad, boot, parse_record, read_at};
use std::io::{self, Read, Seek};

/// The name every shadow copy storage file ends with: the ID of the system's software
/// shadow copy provider.
pub const STORAGE_TAG: &str = "{3808876b-c176-4e48-b7ae-04046e6cc752}";
const STORAGE_FOLDER: &str = "System Volume Information";
/// Extension records are kept to join them to their base file; this bounds the memory.
const MAX_EXTENSIONS: usize = 4_000_000;

/// One file of the shadow copy service, with every cluster it owns.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StorageFile {
    pub name: String,
    /// Its number in the file table.
    pub record: u64,
    /// (byte offset in the volume, length), one per run of clusters.
    pub ranges: Vec<(u64, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShadowStorage {
    pub files: Vec<StorageFile>,
    /// All the files' ranges together, sorted and merged.
    pub ranges: Vec<(u64, u64)>,
}

/// The shadow copy storage files of the NTFS volume read through `source`, or why that
/// could not be proved.
pub fn shadow_storage<R: Read + Seek>(source: &mut R) -> Result<ShadowStorage, String> {
    find(source).map_err(|e| e.to_string())
}

fn ends_with_tag(name: &str) -> bool {
    name.to_lowercase().ends_with(STORAGE_TAG)
}

fn merge(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (start, length) in ranges {
        match out.last_mut() {
            Some(last) if start <= last.0 + last.1 => last.1 = last.1.max(start + length - last.0),
            _ => out.push((start, length)),
        }
    }
    out
}

fn find<R: Read + Seek>(source: &mut R) -> io::Result<ShadowStorage> {
    let mut head = [0u8; 512];
    read_at(source, 0, &mut head)?;
    if &head[3..11] != b"NTFS    " {
        return Err(bad("This volume is not NTFS."));
    }
    let volume = boot(source)?;
    let mut record = vec![0u8; volume.record];
    let first = volume.mft.checked_mul(volume.cluster).ok_or_else(|| bad("Bad file table address."))?;
    read_at(source, first, &mut record)?;
    let table = parse_record(&mut record).ok_or_else(|| bad("The file table could not be read."))?;
    if table.attribute_list || table.named_stream {
        return Err(bad("The file table is described in more than one record, which is not read."));
    }
    let mft = table.data.ok_or_else(|| bad("The file table could not be read."))?;
    let described: u64 = mft.runs().iter().map(|r| r.clusters).sum();
    if mft.unreadable || mft.resident.is_some() || described.saturating_mul(volume.cluster) < mft.size {
        return Err(bad("The file table is not fully described by its first record."));
    }

    let mut folders: Vec<(u64, u64)> = Vec::new(); // (record, parent) of folders named System Volume Information
    let mut candidates: Vec<(u64, super::Record)> = Vec::new();
    let mut extensions: Vec<(u64, u16, super::Data)> = Vec::new();
    let (mut index, mut left) = (0u64, mft.size);
    let (mut lost, mut damaged) = (0u64, 0u64);
    let mut chunk = vec![0u8; (1 << 20) / volume.record * volume.record];
    for run in mft.runs() {
        let Some(lcn) = run.lcn.filter(|l| *l < volume.clusters) else {
            return Err(bad("The file table lies outside the volume."));
        };
        let mut at = lcn * volume.cluster;
        let mut length = (run.clusters.min(volume.clusters - lcn) * volume.cluster).min(left);
        left -= length;
        while length > 0 {
            let n = length.min(chunk.len() as u64) as usize;
            if read_at(source, at, &mut chunk[..n]).is_err() {
                for (i, one) in chunk[..n].chunks_mut(volume.record).enumerate() {
                    if read_at(source, at + (i * volume.record) as u64, one).is_err() {
                        one.fill(0);
                        lost += 1;
                    }
                }
            }
            for raw in chunk[..n].chunks_exact_mut(volume.record) {
                let number = index;
                index += 1;
                let marked = raw.starts_with(b"FILE") || raw.starts_with(b"BAAD");
                let Some(r) = parse_record(raw) else {
                    damaged += u64::from(marked);
                    continue;
                };
                if number == BITMAP || !r.in_use {
                    continue;
                }
                if r.base != 0 {
                    if let Some(data) = r.data {
                        if extensions.len() >= MAX_EXTENSIONS {
                            return Err(bad("The volume has too many file records to join safely."));
                        }
                        extensions.push((r.base, r.base_sequence, data));
                    }
                } else if let Some((parent, _, name)) = r.name.clone() {
                    if r.directory && name.eq_ignore_ascii_case(STORAGE_FOLDER) {
                        folders.push((number, parent));
                    } else if !r.directory && ends_with_tag(&name) {
                        candidates.push((number, r));
                    }
                }
            }
            at += n as u64;
            length -= n as u64;
        }
    }
    // Any record the scan could not read might have been one of these files.
    if left > 0 || lost > 0 || damaged > 0 {
        return Err(bad(&format!(
            "The file table could not be read completely ({} record(s) unreadable, {} damaged, {} KB not located), so the shadow copy storage cannot be identified exactly.",
            lost,
            damaged,
            left.div_ceil(1024)
        )));
    }
    let folder_records: Vec<u64> = folders.iter().filter(|f| f.1 == ROOT).map(|f| f.0).collect();

    let mut files = Vec::new();
    let mut all = Vec::new();
    for (number, r) in candidates {
        let Some((parent, _, name)) = r.name.clone() else { continue };
        if !folder_records.contains(&parent) {
            continue;
        }
        if r.named_stream || r.list_stored {
            return Err(bad(&format!("{name} has data that is described where it is not read.")));
        }
        let mut data = r.data.clone().unwrap_or_default();
        for (base, sequence, extra) in &extensions {
            if *base == number && *sequence == r.sequence {
                data.unreadable |= extra.unreadable;
                data.pieces.extend(extra.pieces.iter().cloned());
            }
        }
        if data.unreadable {
            return Err(bad(&format!("{name} is compressed or encrypted, so its clusters are not read.")));
        }
        let mut ranges = Vec::new();
        if data.resident.is_none() {
            // Every piece of the file must follow the one before, from the first cluster.
            let mut pieces = data.pieces.clone();
            pieces.sort_by_key(|p| p.0);
            let mut next = 0u64;
            for (first, list) in pieces {
                if first != next {
                    return Err(bad(&format!("{name}: part of the list of its clusters is missing.")));
                }
                for Run { clusters, lcn } in list {
                    next = next.saturating_add(clusters);
                    let Some(lcn) = lcn else { continue };
                    if lcn.checked_add(clusters).is_none_or(|end| end > volume.clusters) {
                        return Err(bad(&format!("{name}: a cluster run lies outside the volume.")));
                    }
                    ranges.push((lcn * volume.cluster, clusters * volume.cluster));
                }
            }
            if next.saturating_mul(volume.cluster) < data.size {
                return Err(bad(&format!("{name}: its clusters do not add up to its size.")));
            }
        }
        all.extend(ranges.iter().copied());
        files.push(StorageFile { name, record: number, ranges: merge(ranges) });
    }
    files.sort_by_key(|f| f.record);
    Ok(ShadowStorage { files, ranges: merge(all) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const CLUSTER: usize = 4096;
    const SIZE: usize = 1024;
    const TAG: &str = STORAGE_TAG;

    fn put(b: &mut [u8], at: usize, bytes: &[u8]) {
        b[at..at + bytes.len()].copy_from_slice(bytes);
    }
    fn attribute(kind: u32, non_resident: bool, body: &[u8]) -> Vec<u8> {
        let length = (16 + body.len()).next_multiple_of(8);
        let mut a = vec![0u8; length];
        put(&mut a, 0, &kind.to_le_bytes());
        put(&mut a, 4, &(length as u32).to_le_bytes());
        a[8] = u8::from(non_resident);
        put(&mut a, 16, body);
        a
    }
    fn resident(kind: u32, value: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8; 8];
        put(&mut body, 0, &(value.len() as u32).to_le_bytes());
        put(&mut body, 4, &24u16.to_le_bytes());
        body.extend_from_slice(value);
        attribute(kind, false, &body)
    }
    fn name(parent: u64, sequence: u16, text: &str) -> Vec<u8> {
        let mut v = vec![0u8; 0x42];
        put(&mut v, 0, &(parent | u64::from(sequence) << 48).to_le_bytes());
        v[0x40] = text.encode_utf16().count() as u8;
        v[0x41] = 1;
        v.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        resident(0x30, &v)
    }
    /// An unnamed data stream stored in clusters; `first` is its first cluster within the file.
    fn stored_from(first: u64, size: u64, list: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8; 48];
        put(&mut body, 0, &first.to_le_bytes());
        put(&mut body, 16, &64u16.to_le_bytes());
        put(&mut body, 32, &size.to_le_bytes());
        put(&mut body, 40, &size.to_le_bytes());
        body.extend_from_slice(list);
        attribute(0x80, true, &body)
    }
    fn stored(size: u64, list: &[u8]) -> Vec<u8> {
        stored_from(0, size, list)
    }
    /// A named data stream (not described by the unnamed one).
    fn named_stream() -> Vec<u8> {
        let mut a = stored(4096, &[0x11, 1, 30, 0]);
        a[9] = 3;
        a
    }
    fn record(flags: u16, sequence: u16, base: u64, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; SIZE];
        put(&mut r, 0, b"FILE");
        put(&mut r, 4, &48u16.to_le_bytes());
        put(&mut r, 6, &3u16.to_le_bytes());
        put(&mut r, 0x10, &sequence.to_le_bytes());
        put(&mut r, 0x14, &56u16.to_le_bytes());
        put(&mut r, 0x16, &flags.to_le_bytes());
        put(&mut r, 0x20, &base.to_le_bytes());
        let mut at = 56;
        for a in attributes {
            put(&mut r, at, a);
            at += a.len();
        }
        put(&mut r, at, &u32::MAX.to_le_bytes());
        put(&mut r, 48, &[7, 0]);
        for i in 1..3 {
            let end = i * 512;
            r.copy_within(end - 2..end, 48 + i * 2);
            put(&mut r, end - 2, &[7, 0]);
        }
        r
    }
    /// A 64-cluster volume whose file table is the 16 records in clusters 4 to 7.
    fn volume(records: Vec<(usize, Vec<u8>)>) -> Vec<u8> {
        let mut image = vec![0u8; 64 * CLUSTER];
        put(&mut image, 3, b"NTFS    ");
        put(&mut image, 0x0B, &512u16.to_le_bytes());
        image[0x0D] = 8;
        put(&mut image, 0x28, &(64 * 8u64).to_le_bytes());
        put(&mut image, 0x30, &4u64.to_le_bytes());
        image[0x40] = (-10i8) as u8;
        let table = record(1, 1, 0, &[stored(16 * SIZE as u64, &[0x11, 4, 4])]);
        for (n, r) in [(0, table)].into_iter().chain(records) {
            put(&mut image, 4 * CLUSTER + n * SIZE, &r);
        }
        image
    }
    fn folder() -> (usize, Vec<u8>) {
        (7, record(3, 2, 0, &[name(5, 5, "System Volume Information")]))
    }
    fn storage_file(number: usize, id: &str, runs: &[u8], size: u64) -> (usize, Vec<u8>) {
        (number, record(1, 1, 0, &[name(7, 2, &format!("{id}{TAG}")), stored(size, runs)]))
    }
    fn find_in(image: Vec<u8>) -> Result<ShadowStorage, String> {
        shadow_storage(&mut Cursor::new(image))
    }

    #[test]
    fn the_files_of_the_shadow_copy_service_are_found_with_every_cluster() {
        // {id}{tag}: 3 clusters at 20 and 2 at 40 (a gap of 1 sparse cluster between); the bare {tag} file: 2 at 50.
        let image = volume(vec![
            folder(),
            storage_file(8, "{11111111-2222-3333-4444-555555555555}", &[0x11, 3, 20, 0x01, 1, 0x11, 2, 20, 0], 6 * CLUSTER as u64),
            storage_file(9, "", &[0x11, 2, 50, 0], 2 * CLUSTER as u64),
            (10, record(1, 1, 0, &[name(7, 2, "WPSettings.dat"), resident(0x80, b"")])),
            (11, record(1, 1, 0, &[name(5, 5, "kept.txt"), resident(0x80, b"x")])),
        ]);
        let found = find_in(image).unwrap();
        let c = CLUSTER as u64;
        assert_eq!(found.files.len(), 2);
        assert_eq!(found.files[0].ranges, [(20 * c, 3 * c), (40 * c, 2 * c)]);
        assert_eq!(found.files[1].ranges, [(50 * c, 2 * c)]);
        assert_eq!(found.ranges, [(20 * c, 3 * c), (40 * c, 2 * c), (50 * c, 2 * c)]);
    }

    #[test]
    fn nothing_else_is_taken_for_one() {
        // The tag in a file outside System Volume Information, a folder of the same name inside another
        // folder, a similar name, and a deleted storage file: none of them counts.
        let image = volume(vec![
            folder(),
            (8, record(1, 1, 0, &[name(5, 5, &format!("copy{TAG}")), stored(8192, &[0x11, 2, 20, 0])])),
            (9, record(3, 2, 0, &[name(7, 2, "System Volume Information")])),
            (10, record(1, 1, 0, &[name(7, 2, "{3808876b-c176-4e48-b7ae-04046e6cc753}"), stored(8192, &[0x11, 2, 30, 0])])),
            (11, record(0, 2, 0, &[name(7, 2, &format!("{{aaaaaaaa-0000-0000-0000-000000000000}}{TAG}")), stored(8192, &[0x11, 2, 40, 0])])),
        ]);
        let found = find_in(image).unwrap();
        assert!(found.files.is_empty() && found.ranges.is_empty());
    }

    #[test]
    fn names_are_matched_without_regard_to_case() {
        let image = volume(vec![
            (7, record(3, 2, 0, &[name(5, 5, "SYSTEM VOLUME INFORMATION")])),
            storage_file(8, "{ABCDEF00-2222-3333-4444-555555555555}", &[0x11, 1, 20, 0], CLUSTER as u64),
        ]);
        let mut image = image;
        // upper-case tag
        let upper = record(1, 1, 0, &[name(7, 2, &format!("{{ABCDEF00-2222-3333-4444-555555555555}}{}", TAG.to_uppercase())), stored(CLUSTER as u64, &[0x11, 1, 20, 0])]);
        put(&mut image, 4 * CLUSTER + 8 * SIZE, &upper);
        assert_eq!(find_in(image).unwrap().ranges, [(20 * CLUSTER as u64, CLUSTER as u64)]);
    }

    #[test]
    fn a_file_whose_list_of_clusters_is_not_complete_is_an_error() {
        // The second piece starts at cluster 5, but the first piece covers only 3.
        let image = volume(vec![
            folder(),
            (8, record(1, 1, 0, &[name(7, 2, &format!("{{aaaaaaaa-0000-0000-0000-000000000000}}{TAG}")), stored(3 * CLUSTER as u64, &[0x11, 3, 20, 0])])),
            (9, record(1, 1, 8 | 1 << 48, &[stored_from(5, 0, &[0x11, 2, 40, 0])])),
        ]);
        let e = find_in(image).unwrap_err();
        assert!(e.contains("missing"), "{e}");
    }

    #[test]
    fn extension_records_complete_a_fragmented_file() {
        let image = volume(vec![
            folder(),
            (8, record(1, 1, 0, &[name(7, 2, &format!("{{aaaaaaaa-0000-0000-0000-000000000000}}{TAG}")), stored(5 * CLUSTER as u64, &[0x11, 3, 20, 0])])),
            (9, record(1, 1, 8 | 1 << 48, &[stored_from(3, 0, &[0x11, 2, 40, 0])])),
        ]);
        // The extension names base record 8 with its sequence number 1.
        let c = CLUSTER as u64;
        assert_eq!(find_in(image).unwrap().ranges, [(20 * c, 3 * c), (40 * c, 2 * c)]);
    }

    #[test]
    fn what_cannot_be_read_exactly_is_an_error_and_not_a_guess() {
        let good = |extra: Vec<(usize, Vec<u8>)>| {
            let mut v = vec![folder(), storage_file(8, "{aaaaaaaa-0000-0000-0000-000000000000}", &[0x11, 2, 20, 0], 2 * CLUSTER as u64)];
            v.extend(extra);
            volume(v)
        };
        assert!(find_in(good(vec![])).is_ok());
        // A damaged record anywhere in the table: it might have been one of the files.
        let mut image = good(vec![]);
        put(&mut image, 4 * CLUSTER + 12 * SIZE, b"FILE");
        put(&mut image, 4 * CLUSTER + 12 * SIZE + 4, &[0xFF; 20]);
        assert!(find_in(image).unwrap_err().contains("completely"));
        // A named data stream on a storage file.
        let image = volume(vec![folder(), (8, record(1, 1, 0, &[name(7, 2, &format!("{{aaaaaaaa-0000-0000-0000-000000000000}}{TAG}")), stored(CLUSTER as u64, &[0x11, 1, 20, 0]), named_stream()]))]);
        assert!(find_in(image).unwrap_err().contains("described where it is not read"));
        // A run outside the volume.
        let image = volume(vec![folder(), storage_file(8, "{aaaaaaaa-0000-0000-0000-000000000000}", &[0x11, 2, 63, 0], 2 * CLUSTER as u64)]);
        assert!(find_in(image).unwrap_err().contains("outside the volume"));
        // Fewer clusters than the file's size.
        let image = volume(vec![folder(), storage_file(8, "{aaaaaaaa-0000-0000-0000-000000000000}", &[0x11, 1, 20, 0], 5 * CLUSTER as u64)]);
        assert!(find_in(image).unwrap_err().contains("do not add up"));
        // Not NTFS at all.
        assert!(find_in(vec![0u8; 64 * CLUSTER]).unwrap_err().contains("not NTFS"));
    }

    #[test]
    fn ranges_are_merged_but_never_widened() {
        let c = CLUSTER as u64;
        assert_eq!(merge(vec![(10 * c, 2 * c), (12 * c, c), (20 * c, c), (11 * c, c)]), [(10 * c, 3 * c), (20 * c, c)]);
        assert_eq!(merge(vec![]), []);
    }
}
