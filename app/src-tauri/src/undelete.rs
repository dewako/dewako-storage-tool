//! Lists deleted files on an NTFS, FAT32 or exFAT volume by folder and copies the chosen ones to another
//! drive. The source volume is only ever opened for reading.
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod fat;
mod shadow;
pub use shadow::shadow_storage;

const ALIGN: u64 = 4096;
const ROOT: u64 = 5;
const BITMAP: u64 = 6;

fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2)
        .map_or(0, |s| u16::from_le_bytes(s.try_into().unwrap()))
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()))
}

fn bad(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Raw volumes only allow aligned reads, so read the surrounding blocks and copy out.
fn read_at<R: Read + Seek>(source: &mut R, offset: u64, out: &mut [u8]) -> io::Result<()> {
    let start = offset / ALIGN * ALIGN;
    let skip = (offset - start) as usize;
    let mut buffer = vec![0u8; (skip + out.len()).div_ceil(ALIGN as usize) * ALIGN as usize];
    source.seek(SeekFrom::Start(start))?;
    let mut filled = 0;
    while filled < buffer.len() {
        match source.read(&mut buffer[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    if filled < skip + out.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    out.copy_from_slice(&buffer[skip..skip + out.len()]);
    Ok(())
}

/// A piece of a file: `clusters` long, at `lcn`, or all zeros when `lcn` is None.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    clusters: u64,
    lcn: Option<u64>,
}

fn runs(mut list: &[u8]) -> Vec<Run> {
    let mut out = Vec::new();
    let mut lcn: i64 = 0;
    while let Some((&head, rest)) = list.split_first() {
        let (length, offset) = (usize::from(head & 15), usize::from(head >> 4));
        if head == 0 || length == 0 || length > 8 || offset > 8 || rest.len() < length + offset {
            break;
        }
        let mut bytes = [0u8; 8];
        bytes[..length].copy_from_slice(&rest[..length]);
        let clusters = u64::from_le_bytes(bytes);
        let at = if offset == 0 {
            None
        } else {
            let field = &rest[length..length + offset];
            let mut bytes = [if field[offset - 1] & 0x80 != 0 {
                0xFF
            } else {
                0
            }; 8];
            bytes[..offset].copy_from_slice(field);
            lcn = lcn.saturating_add(i64::from_le_bytes(bytes));
            u64::try_from(lcn).ok()
        };
        out.push(Run { clusters, lcn: at });
        list = &rest[length + offset..];
    }
    out
}

#[derive(Clone, Default)]
struct Data {
    size: u64,
    initialized: u64,
    resident: Option<Vec<u8>>,
    /// Pieces keyed by their first cluster within the file.
    pieces: Vec<(u64, Vec<Run>)>,
    /// Compressed or encrypted content cannot be copied byte for byte.
    unreadable: bool,
}

impl Data {
    /// The runs in file order, up to the first piece that is missing or overlaps: what
    /// follows a gap has no known place in the file.
    fn runs(&self) -> Vec<Run> {
        let mut pieces = self.pieces.clone();
        pieces.sort_by_key(|p| p.0);
        let (mut out, mut next) = (Vec::new(), 0u64);
        for (first, list) in pieces {
            if first != next {
                break;
            }
            next = list.iter().fold(next, |at, r| at.saturating_add(r.clusters));
            out.extend(list);
        }
        out
    }
}

struct Record {
    in_use: bool,
    directory: bool,
    sequence: u16,
    base: u64,
    /// For an extension record, the sequence number its base had.
    base_sequence: u16,
    /// (parent record, parent sequence, name)
    name: Option<(u64, u16, String)>,
    data: Option<Data>,
    /// The record has a named data stream, whose clusters `data` does not describe.
    named_stream: bool,
    /// The record has an attribute list (its attributes may continue in extension records).
    attribute_list: bool,
    /// That list is itself stored in clusters, which is not read.
    list_stored: bool,
}

/// Decodes one MFT record. Returns None for empty or damaged records.
fn parse_record(record: &mut [u8]) -> Option<Record> {
    if record.get(..4) != Some(b"FILE") {
        return None;
    }
    // The last two bytes of each 512-byte block are stored separately; put them back.
    let (at, count) = (
        usize::from(u16_at(record, 4)),
        usize::from(u16_at(record, 6)),
    );
    for i in 1..count {
        let end = i * 512;
        if end > record.len() || at + i * 2 + 2 > record.len() {
            return None;
        }
        if record[end - 2..end] != record[at..at + 2] {
            return None;
        }
        record.copy_within(at + i * 2..at + i * 2 + 2, end - 2);
    }
    let flags = u16_at(record, 0x16);
    let mut out = Record {
        in_use: flags & 1 != 0,
        directory: flags & 2 != 0,
        sequence: u16_at(record, 0x10),
        base: u64_at(record, 0x20) & 0xFFFF_FFFF_FFFF,
        base_sequence: (u64_at(record, 0x20) >> 48) as u16,
        name: None,
        data: None,
        named_stream: false,
        attribute_list: false,
        list_stored: false,
    };
    let mut offset = usize::from(u16_at(record, 0x14));
    let mut name_space = u8::MAX;
    while offset + 24 <= record.len() {
        let kind = u32_at(record, offset);
        let length = u32_at(record, offset + 4) as usize;
        if kind == u32::MAX || length < 24 || length > record.len() - offset {
            break;
        }
        let a = &record[offset..offset + length];
        offset += length;
        let non_resident = a[8] != 0;
        let value = || {
            let start = usize::from(u16_at(a, 0x14));
            a.get(start..start.checked_add(u32_at(a, 0x10) as usize)?)
        };
        if kind == 0x30 && !non_resident {
            let Some(v) = value().filter(|v| v.len() >= 0x42) else {
                continue;
            };
            let (units, space) = (usize::from(v[0x40]), v[0x41]);
            // Prefer the long name over the short 8.3 one (namespace 2).
            if out.name.is_some() && (space == 2 || name_space != 2) {
                continue;
            }
            let Some(raw) = v.get(0x42..0x42 + units * 2) else {
                continue;
            };
            let wide: Vec<u16> = raw.chunks(2).map(|c| u16_at(c, 0)).collect();
            let parent = u64_at(v, 0);
            name_space = space;
            out.name = Some((
                parent & 0xFFFF_FFFF_FFFF,
                (parent >> 48) as u16,
                String::from_utf16_lossy(&wide),
            ));
        } else if kind == 0x20 {
            out.attribute_list = true;
            out.list_stored |= non_resident;
        } else if kind == 0x80 && a[9] != 0 {
            out.named_stream = true;
        } else if kind == 0x80 && a[9] == 0 {
            let data = out.data.get_or_insert_with(Data::default);
            data.unreadable |= u16_at(a, 0x0C) & 0x40FF != 0;
            if !non_resident {
                if let Some(v) = value() {
                    data.size = v.len() as u64;
                    data.initialized = data.size;
                    data.resident = Some(v.to_vec());
                }
            } else if a.len() >= 0x40 {
                let first = u64_at(a, 0x10);
                if first == 0 {
                    data.size = u64_at(a, 0x30);
                    data.initialized = u64_at(a, 0x38);
                }
                let list = a.get(usize::from(u16_at(a, 0x20))..).unwrap_or_default();
                data.pieces.push((first, runs(list)));
            }
        }
    }
    Some(out)
}

#[derive(Clone, Copy)]
struct Volume {
    cluster: u64,
    /// Clusters on the volume; nothing a record says may reach past them.
    clusters: u64,
    /// Byte offset of cluster 0 as used in run lists.
    base: u64,
    record: usize,
    mft: u64,
}

fn boot<R: Read + Seek>(source: &mut R) -> io::Result<Volume> {
    let mut b = [0u8; 512];
    read_at(source, 0, &mut b)?;
    if &b[3..11] != b"NTFS    " {
        return Err(bad("This volume is not NTFS."));
    }
    let sector = u64::from(u16_at(&b, 0x0B));
    let shift = |v: u8| 1u64.checked_shl(u32::from(v.wrapping_neg()));
    let per = if b[0x0D] <= 0x80 {
        Some(u64::from(b[0x0D]))
    } else {
        shift(b[0x0D])
    };
    let cluster = per.and_then(|p| p.checked_mul(sector)).unwrap_or(0);
    let record = if (b[0x40] as i8) < 0 {
        shift(b[0x40])
    } else {
        u64::from(b[0x40]).checked_mul(cluster)
    }
    .unwrap_or(0);
    if !(512..=2 << 20).contains(&cluster) || !(512..=65536).contains(&record) {
        return Err(bad("The NTFS boot sector is damaged."));
    }
    let clusters = u64_at(&b, 0x28).checked_mul(sector).unwrap_or(0) / cluster;
    if clusters == 0 || clusters.checked_mul(cluster).is_none() {
        return Err(bad("The NTFS boot sector is damaged."));
    }
    Ok(Volume {
        cluster,
        clusters,
        base: 0,
        record: record as usize,
        mft: u64_at(&b, 0x30),
    })
}

/// Streams `size` bytes of a file to `target`.
fn copy_data<R: Read + Seek, W: Write>(
    source: &mut R,
    volume: Volume,
    data: &Data,
    target: &mut W,
) -> io::Result<()> {
    if data.unreadable {
        return Err(bad("Compressed or encrypted files are not supported."));
    }
    if impossible(data, volume) {
        return Err(bad("The record is damaged: it describes more than the volume can hold."));
    }
    if let Some(bytes) = &data.resident {
        return target.write_all(bytes);
    }
    let mut buffer = vec![0u8; 1 << 20];
    let mut done = 0u64;
    for run in data.runs() {
        let mut within = 0u64;
        let length = run.clusters.saturating_mul(volume.cluster);
        while within < length && done < data.size {
            let n = (length - within)
                .min(data.size - done)
                .min(buffer.len() as u64) as usize;
            let chunk = &mut buffer[..n];
            // Bytes past the initialised size are zeros, whatever is on the disk.
            let real = data.initialized.saturating_sub(done).min(n as u64) as usize;
            chunk.fill(0);
            if let Some(lcn) = run.lcn.filter(|_| real > 0) {
                let at = lcn
                    .checked_mul(volume.cluster)
                    .and_then(|a| a.checked_add(volume.base)?.checked_add(within))
                    .ok_or_else(|| bad("Bad cluster address."))?;
                read_at(source, at, &mut chunk[..real])?;
            }
            target.write_all(chunk)?;
            within += n as u64;
            done += n as u64;
        }
    }
    if done < data.size {
        return Err(bad("Part of the file's location is no longer recorded."));
    }
    Ok(())
}

/// Whether a record claims a size or clusters that do not fit on the volume. Copying
/// such a record could fill the destination with invented data.
fn impossible(data: &Data, volume: Volume) -> bool {
    if data.resident.is_some() {
        return false;
    }
    let mut stored = 0u64;
    let outside = data.runs().iter().any(|run| {
        let Some(lcn) = run.lcn else { return false };
        stored = stored.saturating_add(run.clusters);
        lcn.saturating_add(run.clusters) > volume.clusters
    });
    outside || stored > volume.clusters || data.size > volume.clusters * volume.cluster
}

/// Share of a deleted file's clusters that now belong to something else. "good" is only
/// said when every cluster of the file was found in the bitmap and is free.
fn condition(data: &Data, volume: Volume, bitmap: &[u8]) -> &'static str {
    if data.unreadable {
        return "unsupported";
    }
    if data.resident.is_some() || data.size == 0 {
        return "good";
    }
    if impossible(data, volume) {
        return "damaged";
    }
    let (mut total, mut used, mut covered, mut unchecked) = (0u64, 0u64, 0u64, false);
    for run in data.runs() {
        covered = covered.saturating_add(run.clusters);
        let Some(lcn) = run.lcn else { continue };
        for c in lcn..lcn + run.clusters {
            let Some(byte) = bitmap.get((c / 8) as usize) else {
                unchecked = true;
                break;
            };
            total += 1;
            used += u64::from(byte >> (c % 8) & 1);
        }
    }
    // Part of the file's location is missing from the records.
    unchecked |= covered < data.size.div_ceil(volume.cluster);
    match used {
        0 if unchecked => "unknown",
        0 => "good",
        n if n < total || unchecked => "partly overwritten",
        _ => "overwritten",
    }
}

#[derive(Serialize, Clone)]
pub struct Deleted {
    id: u32,
    folder: String,
    name: String,
    size: u64,
    condition: &'static str,
}

struct Listing {
    volume: Volume,
    files: Vec<Deleted>,
    data: Vec<Data>,
    /// What could not be read, so an incomplete list is never mistaken for a full one.
    warnings: Vec<String>,
}

/// Builds the folder path of a record. A parent that has since been reused is "lost".
fn path_of(dirs: &HashMap<u64, Record>, mut parent: u64, mut sequence: u16) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut lost = true;
    for _ in 0..64 {
        if parent == ROOT {
            lost = false;
            break;
        }
        let Some(dir) = dirs.get(&parent) else { break };
        // Deleting a folder raises its sequence number by one.
        let same =
            dir.sequence == sequence || (!dir.in_use && dir.sequence == sequence.wrapping_add(1));
        let Some((up, up_sequence, name)) = dir.name.as_ref().filter(|_| same) else {
            break;
        };
        parts.push(name);
        (parent, sequence) = (*up, *up_sequence);
    }
    if lost {
        parts.push("(folder unknown)");
    }
    parts.reverse();
    parts.join("\\")
}

fn list<R: Read + Seek>(source: &mut R) -> io::Result<Listing> {
    let mut start = [0u8; 512];
    read_at(source, 0, &mut start)?;
    if &start[3..11] != b"NTFS    " {
        return fat::list(source);
    }
    let volume = boot(source)?;
    let mut record = vec![0u8; volume.record];
    let first = volume
        .mft
        .checked_mul(volume.cluster)
        .ok_or_else(|| bad("Bad MFT address."))?;
    read_at(source, first, &mut record)?;
    let mft = parse_record(&mut record)
        .and_then(|r| r.data)
        .ok_or_else(|| bad("The file table (MFT) could not be read."))?;

    let mut dirs: HashMap<u64, Record> = HashMap::new();
    let mut deleted: HashMap<u64, Record> = HashMap::new();
    let mut extensions: Vec<(u64, u16, Data)> = Vec::new();
    let (mut unreadable, mut damaged) = (0u64, 0u64);
    let mut warnings = Vec::new();
    let mut bitmap_data = None;
    let mut index = 0u64;
    let mut chunk = vec![0u8; (1 << 20) / volume.record * volume.record];
    let mut left = mft.size;
    for run in mft.runs() {
        let Some(lcn) = run.lcn.filter(|l| *l < volume.clusters) else { continue };
        let mut at = lcn * volume.cluster;
        let mut length = (run.clusters.min(volume.clusters - lcn) * volume.cluster).min(left);
        left -= length;
        while length > 0 {
            let n = length.min(chunk.len() as u64) as usize;
            // An unreadable stretch of the table loses those records, not the whole scan:
            // it is read again record by record and the lost ones are counted.
            if read_at(source, at, &mut chunk[..n]).is_err() {
                for (i, one) in chunk[..n].chunks_mut(volume.record).enumerate() {
                    if read_at(source, at + (i * volume.record) as u64, one).is_err() {
                        one.fill(0);
                        unreadable += 1;
                    }
                }
            }
            for raw in chunk[..n].chunks_exact_mut(volume.record) {
                let number = index;
                index += 1;
                let marked = raw.starts_with(b"FILE") || raw.starts_with(b"BAAD");
                let Some(mut r) = parse_record(raw) else {
                    damaged += u64::from(marked);
                    continue;
                };
                if number == BITMAP {
                    bitmap_data = r.data.take();
                }
                if r.base != 0 {
                    if let Some(data) = r.data {
                        extensions.push((r.base, r.base_sequence, data));
                    }
                } else if r.directory {
                    dirs.insert(number, r);
                } else if !r.in_use && r.name.is_some() {
                    deleted.insert(number, r);
                }
            }
            at += n as u64;
            length -= n as u64;
        }
    }
    // Large or fragmented files keep parts of their location in extra records.
    for (base, sequence, extra) in extensions {
        // Freeing a record raises its sequence number by one. Any other number means the
        // extension belongs to an earlier file that used the same record.
        if let Some(r) = deleted.get_mut(&base).filter(|r| r.sequence == sequence.wrapping_add(1)) {
            let data = r.data.get_or_insert_with(Data::default);
            if extra.pieces.iter().any(|p| p.0 == 0) {
                (data.size, data.initialized) = (extra.size, extra.initialized);
            }
            data.unreadable |= extra.unreadable;
            data.pieces.extend(extra.pieces);
        }
    }

    let mut bitmap = Vec::new();
    let checked = bitmap_data
        .filter(|d| d.size <= 1 << 29)
        .is_some_and(|d| copy_data(source, volume, &d, &mut bitmap).is_ok());
    if !checked || (bitmap.len() as u64) < volume.clusters.div_ceil(8) {
        bitmap.clear();
        warnings.push("The cluster bitmap could not be read, so reuse of the files' space is not known.".into());
    }
    if left > 0 {
        warnings.push(format!(
            "Only part of the file table could be located ({} KB is missing), so deleted files may be missing from the list.",
            left.div_ceil(1024)
        ));
    }
    if unreadable > 0 {
        warnings.push(format!("{unreadable} file records could not be read from the drive, so deleted files may be missing from the list."));
    }
    if damaged > 0 {
        warnings.push(format!("{damaged} file records are damaged and were skipped."));
    }

    let mut numbers: Vec<u64> = deleted.keys().copied().collect();
    numbers.sort_unstable();
    let (mut files, mut datas) = (Vec::new(), Vec::new());
    for number in numbers {
        let Some(r) = deleted.remove(&number) else {
            continue;
        };
        let (Some((parent, sequence, name)), Some(data)) = (r.name, r.data) else {
            continue;
        };
        files.push(Deleted {
            id: files.len() as u32,
            folder: path_of(&dirs, parent, sequence),
            name,
            size: data.size,
            condition: condition(&data, volume, &bitmap),
        });
        datas.push(data);
    }
    Ok(Listing {
        volume,
        files,
        data: datas,
        warnings,
    })
}

/// Whether `folder` is `wanted` or lies inside it. Both are relative to the volume root;
/// an empty `wanted` means the whole volume. Windows names ignore case.
fn under(folder: &str, wanted: &str) -> bool {
    let wanted = wanted.trim_matches('\\').to_lowercase();
    let folder = folder.to_lowercase();
    wanted.is_empty()
        || folder
            .strip_prefix(&wanted)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// Turns a name read from the disk into one that is safe to create.
fn safe_name(name: &str) -> String {
    let mut clean: String = name
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    clean.truncate(clean.trim_end_matches(['.', ' ']).len());
    let stem = clean
        .split('.')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.chars().count() == 4);
    if clean.is_empty() {
        "_".into()
    } else if device {
        format!("_{clean}")
    } else {
        clean
    }
}

/// Never overwrites: a taken name gets a number in front.
fn create_unique(folder: &Path, name: &str) -> io::Result<(File, PathBuf)> {
    for n in 0..1000 {
        let path = folder.join(if n == 0 {
            name.to_string()
        } else {
            format!("({n}) {name}")
        });
        match File::create_new(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(bad("Too many files share this name."))
}

/// Where a recovered file is written.
trait Destination: Write {
    /// Returns only once the drive has confirmed the data is stored.
    fn persist(&mut self) -> io::Result<()>;
}

impl Destination for File {
    fn persist(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

/// Copies a file's content and has it confirmed. "Saved" must mean on the disk: a
/// recovery stick is often unplugged or powered off straight afterwards.
fn write_out<R: Read + Seek, W: Destination>(
    source: &mut R,
    volume: Volume,
    data: &Data,
    target: &mut W,
) -> io::Result<()> {
    copy_data(source, volume, data, target)?;
    target.persist().map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("the destination did not confirm the write: {e}"),
        )
    })
}

/// Hashes what goes into the destination, so the stored file can be compared with it.
struct Hashed<'a, W> {
    inner: &'a mut W,
    hash: sha2::Sha256,
}

impl<W: Write> Write for Hashed<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(bytes)?;
        sha2::Digest::update(&mut self.hash, &bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Destination> Destination for Hashed<'_, W> {
    fn persist(&mut self) -> io::Result<()> {
        self.inner.persist()
    }
}

/// Whether the file now at `path` holds exactly what hashes to `expected`.
fn reads_back(path: &Path, expected: &[u8]) -> io::Result<bool> {
    let mut hash = sha2::Sha256::default();
    let mut file = File::open(path)?;
    let mut buffer = vec![0; 1 << 20];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            n => sha2::Digest::update(&mut hash, &buffer[..n]),
        }
    }
    Ok(sha2::Digest::finalize(hash).as_slice() == expected)
}

/// How one file ended up.
enum Outcome {
    /// Stored, and reads back as what was taken from the source.
    Stored,
    /// Stored, but it does not read back as written; it has been removed.
    Corrupt,
}

/// Copies one deleted file into `output`, keeping its folder path.
fn restore<R: Read + Seek>(
    source: &mut R,
    volume: Volume,
    file: &Deleted,
    data: &Data,
    output: &Path,
) -> io::Result<Outcome> {
    let mut folder = output.to_path_buf();
    folder.extend(
        file.folder
            .split('\\')
            .filter(|p| !p.is_empty())
            .map(safe_name),
    );
    std::fs::create_dir_all(&folder)?;
    let (mut target, path) = create_unique(&folder, &safe_name(&file.name))?;
    let mut hashed = Hashed { inner: &mut target, hash: Default::default() };
    let result = write_out(source, volume, data, &mut hashed);
    let written = sha2::Digest::finalize(hashed.hash);
    drop(target);
    let e = match result {
        Ok(()) => match reads_back(&path, written.as_slice()) {
            Ok(true) => return Ok(Outcome::Stored),
            Ok(false) => {
                std::fs::remove_file(&path)?;
                return Ok(Outcome::Corrupt);
            }
            Err(e) => io::Error::new(e.kind(), format!("the saved file could not be read back: {e}")),
        },
        Err(e) => e,
    };
    // Nothing that was not saved whole stays behind looking like a recovered file.
    match std::fs::remove_file(&path) {
        Ok(()) => Err(e),
        Err(_) => Err(io::Error::new(
            e.kind(),
            format!("{e}. An incomplete file may be left at {}", path.display()),
        )),
    }
}

struct Last {
    source: u32,
    letter: String,
    listing: Listing,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);

/// Files handled so far and to handle, while a recovery runs; (0, 0) otherwise.
static PROGRESS: Mutex<(u32, u32)> = Mutex::new((0, 0));
static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn set_progress(done: u32, total: u32) {
    *PROGRESS.lock().unwrap_or_else(|p| p.into_inner()) = (done, total);
}
pub fn progress() -> (u32, u32) {
    *PROGRESS.lock().unwrap_or_else(|p| p.into_inner())
}
/// Stops a running recovery after the file it is copying.
pub fn stop() {
    STOP.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn last() -> std::sync::MutexGuard<'static, Option<Last>> {
    LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Opens `E:` for reading, after checking that it is on the chosen drive.
fn open_volume(source: u32, letter: &str) -> Result<File, String> {
    let drives = crate::list_drives()?;
    let ours = drives.as_array().into_iter().flatten().any(|d| {
        d["id"].as_u64() == Some(source.into())
            && d["volumes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| v["letter"] == letter)
    });
    if !ours {
        return Err(format!("{letter} is no longer on the chosen drive."));
    }
    OpenOptions::new()
        .read(true)
        .open(format!(r"\\.\{letter}"))
        .map_err(|e| match e.kind() {
            io::ErrorKind::PermissionDenied => {
                "Listing deleted files needs administrator rights.".into()
            }
            _ => format!("Could not open {letter} {e}"),
        })
}

#[derive(Serialize)]
pub struct Scanned {
    pub files: Vec<Deleted>,
    pub warnings: Vec<String>,
}

#[tauri::command(async)]
pub fn undelete_scan(source: u32, letter: String, within: String) -> Result<Scanned, String> {
    let mut volume = open_volume(source, &letter)?;
    let listing = list(&mut volume).map_err(|e| e.to_string())?;
    let files = listing
        .files
        .iter()
        .filter(|f| under(&f.folder, &within))
        .cloned()
        .collect();
    let warnings = listing.warnings.clone();
    *last() = Some(Last {
        source,
        letter,
        listing,
    });
    Ok(Scanned { files, warnings })
}

#[derive(Serialize)]
pub struct Restored {
    folder: String,
    /// Files stored and read back. Some of them may be among `overwritten` or `unchecked`.
    saved: u32,
    /// Saved files whose space on the source had been reused: their content is not to be
    /// trusted.
    overwritten: Vec<String>,
    /// Saved files the drive's records could not vouch for either way.
    unchecked: u32,
    /// Files that did not read back as written; they were removed.
    corrupt: Vec<String>,
    failed: Vec<String>,
    stopped: bool,
}

impl Restored {
    /// Counts a stored file by what the drive's records said about its space.
    fn count(&mut self, file: &Deleted) {
        self.saved += 1;
        match file.condition {
            "good" => {}
            "unverified" | "unknown" => self.unchecked += 1,
            _ => self.overwritten.push(file.name.clone()),
        }
    }
}

#[tauri::command(async)]
pub fn undelete_recover(
    source: u32,
    letter: String,
    ids: Vec<u32>,
    folder: String,
) -> Result<Restored, String> {
    let (real, _) = crate::recovery::destination(source, &folder)?;
    let guard = last();
    let scanned = guard
        .as_ref()
        .filter(|l| l.source == source && l.letter == letter)
        .ok_or("List the deleted files again first.")?;
    let mut volume = open_volume(source, &letter)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let shown = format!(r"{}\Dewako_undelete_{stamp}", real.trim_end_matches('\\'));
    std::fs::create_dir(&shown).map_err(|e| format!("Could not create {shown}: {e}"))?;
    // The canonical form allows paths longer than 260 characters.
    let output = std::fs::canonicalize(&shown).map_err(|e| e.to_string())?;
    let mut done = Restored {
        folder: shown,
        saved: 0,
        overwritten: Vec::new(),
        unchecked: 0,
        corrupt: Vec::new(),
        failed: Vec::new(),
        stopped: false,
    };
    let listing = &scanned.listing;
    STOP.store(false, std::sync::atomic::Ordering::Relaxed);
    let total = ids.len() as u32;
    for (n, id) in ids.into_iter().enumerate() {
        crate::disks::authorize_path(&real)?;
        set_progress(n as u32, total);
        if STOP.load(std::sync::atomic::Ordering::Relaxed) {
            done.stopped = true;
            break;
        }
        let i = id as usize;
        let (Some(file), Some(data)) = (listing.files.get(i), listing.data.get(i)) else {
            continue;
        };
        match restore(&mut volume, listing.volume, file, data, &output) {
            Ok(Outcome::Stored) => done.count(file),
            Ok(Outcome::Corrupt) => done.corrupt.push(file.name.clone()),
            Err(e) => done.failed.push(format!("{}: {e}", file.name)),
        }
    }
    set_progress(0, 0);
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const CLUSTER: usize = 4096;
    const SIZE: usize = 1024;

    #[test]
    fn a_saved_file_is_counted_by_what_its_space_was() {
        let mut done = Restored { folder: String::new(), saved: 0, overwritten: vec![], unchecked: 0, corrupt: vec![], failed: vec![], stopped: false };
        for (id, condition) in ["good", "unverified", "unknown", "partly overwritten", "overwritten", "damaged"].into_iter().enumerate() {
            done.count(&Deleted { id: id as u32, folder: String::new(), name: condition.into(), size: 1, condition });
        }
        assert_eq!((done.saved, done.unchecked), (6, 2));
        assert_eq!(done.overwritten, ["partly overwritten", "overwritten", "damaged"]);
    }

    #[test]
    fn a_copy_that_does_not_read_back_as_written_is_noticed() {
        let dir = std::env::temp_dir().join(format!("dewako-readback-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("copy.bin");
        std::fs::write(&path, b"what was taken from the source").unwrap();
        let expected = <sha2::Sha256 as sha2::Digest>::digest(b"what was taken from the source");
        assert!(reads_back(&path, expected.as_slice()).unwrap());
        std::fs::write(&path, b"something else on the destination").unwrap();
        assert!(!reads_back(&path, expected.as_slice()).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
        put(
            &mut v,
            0,
            &(parent | u64::from(sequence) << 48).to_le_bytes(),
        );
        v[0x40] = text.encode_utf16().count() as u8;
        v[0x41] = 1;
        v.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        resident(0x30, &v)
    }

    fn stored(size: u64, list: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8; 48];
        put(&mut body, 16, &64u16.to_le_bytes()); // run list at attribute offset 64
        put(&mut body, 32, &size.to_le_bytes());
        put(&mut body, 40, &size.to_le_bytes());
        body.extend_from_slice(list);
        attribute(0x80, true, &body)
    }

    fn record(flags: u16, sequence: u16, attributes: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; SIZE];
        put(&mut r, 0, b"FILE");
        put(&mut r, 4, &48u16.to_le_bytes());
        put(&mut r, 6, &3u16.to_le_bytes());
        put(&mut r, 0x10, &sequence.to_le_bytes());
        put(&mut r, 0x14, &56u16.to_le_bytes());
        put(&mut r, 0x16, &flags.to_le_bytes());
        let mut at = 56;
        for a in attributes {
            put(&mut r, at, a);
            at += a.len();
        }
        put(&mut r, at, &u32::MAX.to_le_bytes());
        // Apply the fixups the way NTFS stores them.
        put(&mut r, 48, &[7, 0]);
        for i in 1..3 {
            let end = i * 512;
            r.copy_within(end - 2..end, 48 + i * 2);
            put(&mut r, end - 2, &[7, 0]);
        }
        r
    }

    /// A tiny volume: folder Photos with a small and a large deleted file, one deleted
    /// file whose cluster was reused, and one existing file.
    fn image() -> Vec<u8> {
        let mut image = vec![0u8; 32 * CLUSTER];
        put(&mut image, 3, b"NTFS    ");
        put(&mut image, 0x0B, &512u16.to_le_bytes());
        image[0x0D] = 8;
        put(&mut image, 0x28, &(32 * 8u64).to_le_bytes()); // total sectors
        put(&mut image, 0x30, &4u64.to_le_bytes());
        image[0x40] = (-10i8) as u8;
        let records = [
            (0, record(1, 1, &[stored(16 * SIZE as u64, &[0x11, 4, 4])])),
            (6, record(1, 6, &[resident(0x80, &[0, 0, 0b0001_0000, 0])])),
            (7, record(3, 2, &[name(5, 5, "Photos")])),
            (
                8,
                record(0, 2, &[name(7, 2, "note.txt"), resident(0x80, b"hello")]),
            ),
            (
                9,
                record(
                    0,
                    2,
                    &[name(7, 2, "big.bin"), stored(5000, &[0x11, 2, 10, 0])],
                ),
            ),
            (
                10,
                record(
                    0,
                    2,
                    &[name(7, 2, "reused.bin"), stored(100, &[0x11, 1, 20, 0])],
                ),
            ),
            (
                11,
                record(1, 1, &[name(5, 5, "kept.txt"), resident(0x80, b"x")]),
            ),
            (
                12,
                record(0, 2, &[name(7, 9, "orphan.txt"), resident(0x80, b"o")]),
            ),
        ];
        for (n, r) in records {
            put(&mut image, 4 * CLUSTER + n * SIZE, &r);
        }
        for (i, byte) in image[10 * CLUSTER..12 * CLUSTER].iter_mut().enumerate() {
            *byte = (i % 251) as u8;
        }
        image
    }

    #[test]
    fn run_lists_allow_gaps_and_backward_jumps() {
        let found = runs(&[0x11, 2, 10, 0x01, 3, 0x11, 1, 0xFC, 0]);
        let run = |clusters, lcn| Run { clusters, lcn };
        assert_eq!(found, [run(2, Some(10)), run(3, None), run(1, Some(6))]);
    }

    #[test]
    fn deleted_files_are_listed_with_their_folder_and_condition() {
        let listing = list(&mut Cursor::new(image())).unwrap();
        let seen: Vec<_> = listing
            .files
            .iter()
            .map(|f| (f.folder.as_str(), f.name.as_str(), f.size, f.condition))
            .collect();
        assert_eq!(
            seen,
            [
                ("Photos", "note.txt", 5, "good"),
                ("Photos", "big.bin", 5000, "good"),
                ("Photos", "reused.bin", 100, "overwritten"),
                ("(folder unknown)", "orphan.txt", 1, "good"),
            ]
        );
    }

    #[test]
    fn restored_files_match_and_nothing_is_overwritten() {
        let mut source = Cursor::new(image());
        let listing = list(&mut source).unwrap();
        let out = std::env::temp_dir().join(format!("dewako undelete {}", std::process::id()));
        std::fs::create_dir_all(&out).unwrap();
        for i in [0, 1, 0] {
            restore(
                &mut source,
                listing.volume,
                &listing.files[i],
                &listing.data[i],
                &out,
            )
            .unwrap();
        }
        let photos = out.join("Photos");
        let note = std::fs::read(photos.join("note.txt")).unwrap();
        let copy = std::fs::read(photos.join("(1) note.txt")).unwrap();
        let big = std::fs::read(photos.join("big.bin")).unwrap();
        std::fs::remove_dir_all(&out).unwrap();
        assert_eq!(note, b"hello");
        assert_eq!(copy, b"hello");
        assert_eq!(big, &image()[10 * CLUSTER..10 * CLUSTER + 5000]);
    }

    /// The test volume with only the file table and `records`.
    fn volume_with(records: Vec<(usize, Vec<u8>)>) -> Vec<u8> {
        let mut image = image();
        image[4 * CLUSTER..8 * CLUSTER].fill(0);
        let table = record(1, 1, &[stored(16 * SIZE as u64, &[0x11, 4, 4])]);
        for (n, r) in [(0, table)].into_iter().chain(records) {
            put(&mut image, 4 * CLUSTER + n * SIZE, &r);
        }
        image
    }

    /// Marks `record` as an extension of `base`, seen at `sequence`.
    fn extension(mut record: Vec<u8>, base: u64, sequence: u16) -> Vec<u8> {
        put(&mut record, 0x20, &(base | u64::from(sequence) << 48).to_le_bytes());
        record
    }

    #[test]
    fn without_a_bitmap_no_file_is_called_good() {
        let image = volume_with(vec![(
            9,
            record(0, 2, &[name(5, 5, "a.bin"), stored(100, &[0x11, 1, 20, 0])]),
        )]);
        let listing = list(&mut Cursor::new(image)).unwrap();
        assert_eq!(listing.files[0].condition, "unknown");
        assert!(listing.warnings.iter().any(|w| w.contains("bitmap")));
    }

    #[test]
    fn only_extensions_of_the_deleted_file_itself_are_joined() {
        let image = volume_with(vec![
            (9, record(0, 5, &[name(5, 5, "new.bin"), stored(4096, &[0x11, 1, 10, 0])])),
            // Left over from an earlier file in record 9, and one from the file just deleted.
            (10, extension(record(0, 2, &[stored(8192, &[0x11, 1, 12, 0])]), 9, 1)),
        ]);
        let listing = list(&mut Cursor::new(image)).unwrap();
        assert_eq!(listing.files[0].size, 4096);
        assert_eq!(listing.data[0].runs(), [Run { clusters: 1, lcn: Some(10) }]);
    }

    #[test]
    fn a_missing_middle_piece_stops_the_copy() {
        let data = Data {
            size: 3 * CLUSTER as u64,
            initialized: 3 * CLUSTER as u64,
            pieces: vec![
                (0, vec![Run { clusters: 1, lcn: Some(1) }]),
                (2, vec![Run { clusters: 1, lcn: Some(3) }]),
            ],
            ..Data::default()
        };
        let volume = boot(&mut Cursor::new(image())).unwrap();
        assert_eq!(condition(&data, volume, &[0; 4]), "unknown");
        assert!(copy_data(&mut Cursor::new(image()), volume, &data, &mut Vec::new()).is_err());
    }

    #[test]
    fn a_record_claiming_more_than_the_volume_holds_writes_nothing() {
        // A sparse run of 2^20 clusters and a 4 GiB size on a 128 KiB volume.
        let image = volume_with(vec![(
            9,
            record(0, 2, &[name(5, 5, "huge.bin"), stored(4 << 30, &[0x03, 0, 0, 0x10])]),
        )]);
        let mut source = Cursor::new(image);
        let listing = list(&mut source).unwrap();
        assert_eq!(listing.files[0].condition, "damaged");
        let mut out = Vec::new();
        assert!(copy_data(&mut source, listing.volume, &listing.data[0], &mut out).is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn unreadable_and_damaged_file_records_are_reported() {
        // The image ends after record 0: the rest of the table cannot be read.
        let mut short = volume_with(Vec::new());
        short.truncate(4 * CLUSTER + SIZE);
        let listing = list(&mut Cursor::new(short)).unwrap();
        assert!(listing.files.is_empty());
        assert!(listing.warnings.iter().any(|w| w.starts_with("15 file records could not be read")));

        let mut torn = record(0, 2, &[name(5, 5, "a"), resident(0x80, b"a")]);
        torn[510] ^= 1;
        let listing = list(&mut Cursor::new(volume_with(vec![(9, torn)]))).unwrap();
        assert!(listing.warnings.iter().any(|w| w.starts_with("1 file records are damaged")));
    }

    /// Takes every byte, then fails to confirm it, as a drive that was pulled out does.
    struct Unconfirmed(Vec<u8>);
    impl Write for Unconfirmed {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Destination for Unconfirmed {
        fn persist(&mut self) -> io::Result<()> {
            Err(io::Error::other("the device is gone"))
        }
    }

    #[test]
    fn a_write_the_destination_does_not_confirm_is_a_failure() {
        let mut source = Cursor::new(image());
        let listing = list(&mut source).unwrap();
        let mut target = Unconfirmed(Vec::new());
        let error = write_out(&mut source, listing.volume, &listing.data[0], &mut target).unwrap_err();
        assert_eq!(target.0, b"hello");
        assert_eq!(
            error.to_string(),
            "the destination did not confirm the write: the device is gone"
        );
    }

    #[test]
    fn a_file_that_was_not_saved_whole_is_removed() {
        let mut source = Cursor::new(image());
        let mut listing = list(&mut source).unwrap();
        listing.data[0].unreadable = true;
        let out = std::env::temp_dir().join(format!("dewako unsaved {}", std::process::id()));
        std::fs::create_dir_all(&out).unwrap();
        let result = restore(&mut source, listing.volume, &listing.files[0], &listing.data[0], &out);
        let left = std::fs::read_dir(out.join("Photos")).unwrap().count();
        std::fs::remove_dir_all(&out).unwrap();
        assert!(result.is_err());
        assert_eq!(left, 0);
    }

    #[test]
    fn names_from_the_disk_cannot_escape_the_output_folder() {
        assert_eq!(safe_name(".."), "_");
        assert_eq!(safe_name(r"..\x"), ".._x");
        assert_eq!(safe_name("C:evil"), "C_evil");
        assert_eq!(safe_name("nul.txt"), "_nul.txt");
        assert_eq!(safe_name("photo.jpg. "), "photo.jpg");
    }

    #[test]
    fn a_chosen_folder_includes_its_subfolders_only() {
        assert!(under(r"Photos\2024", "photos"));
        assert!(under("Photos", r"\Photos\"));
        assert!(under(r"Any\Where", ""));
        assert!(!under("Photos old", "Photos"));
        assert!(!under("(folder unknown)", "Photos"));
    }

    /// Recovers everything deleted on a real volume, for testing/undelete-check.ps1,
    /// which makes the volume on a virtual disk and compares the results. Only reads it.
    #[test]
    #[ignore = "run through testing/undelete-check.ps1"]
    fn real_undelete_volume() {
        let letter = std::env::var("DEWAKO_CHECK_VOLUME").expect("DEWAKO_CHECK_VOLUME");
        let out = PathBuf::from(std::env::var("DEWAKO_CHECK_OUT").expect("DEWAKO_CHECK_OUT"));
        let mut volume = File::open(format!(r"\\.\{letter}:")).unwrap();
        let listing = list(&mut volume).unwrap();
        let mut report = String::new();
        for warning in &listing.warnings {
            report += &format!("warning\t{warning}\n");
        }
        for (file, data) in listing.files.iter().zip(&listing.data) {
            // A folder of its own each, so the script knows which copy is which.
            let to = out.join(file.id.to_string());
            let saved = restore(&mut volume, listing.volume, file, data, &to).is_ok();
            report += &format!(
                "file\t{}\t{}\t{}\t{}\t{saved}\n",
                file.id, file.folder, file.name, file.condition
            );
        }
        std::fs::write(out.join("report.tsv"), report).unwrap();
    }

    #[test]
    fn other_file_systems_are_refused() {
        assert!(list(&mut Cursor::new(vec![0u8; CLUSTER])).is_err());
    }
}
