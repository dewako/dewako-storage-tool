//! Getting data out of an archive that is not a finished, verified backup: one that was
//! interrupted, failed its check or is damaged.
//!
//! Salvage is chosen on its own and is never a restore. It writes only new files, inside
//! a new folder whose name says they are unverified: never a disk, never over anything.
//! A disk or partition archive comes out as one raw image file of the disk; a file
//! archive as files, with the incomplete ones renamed. It does not trust the trailer or
//! the index: it reads the records one by one and keeps every chunk that still matches
//! its own hash (and, when encrypted, authenticates). The archive is not changed.
use super::archive::Archive;
use super::files::{FILE_PART, safe_join};
use super::format::{IndexEntry, Kind, Prelude, RECORD, RecordHeader};
use super::manifest::{FileEntry, Manifest};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// An image offset no real disk reaches: a chunk claiming one is damaged.
const MAX_IMAGE: u64 = 1 << 44;

#[derive(Debug, Default, serde::Serialize)]
pub struct Salvaged {
    pub folder: PathBuf,
    /// Chunks recovered and written.
    pub chunks: u64,
    pub bytes: u64,
    /// Records that were damaged and skipped.
    pub damaged: u64,
    /// Chunks the archive's index lists that could not be recovered; None when there is
    /// no index, so that how much is missing cannot be told.
    pub missing: Option<u64>,
    /// Files of which some part is missing; written with ".INCOMPLETE" added.
    pub incomplete: Vec<String>,
    pub notes: Vec<String>,
}

fn new_folder(to: &Path, a: &Archive) -> Result<PathBuf, String> {
    if !to.is_dir() {
        return Err("Choose an existing folder to salvage into. Salvage writes only files, never a disk.".into());
    }
    let base = a.paths().first().and_then(|p| super::archive::base_of(p).ok()).map(|b| b.1).unwrap_or_else(|| "archive".into());
    crate::disks::authorize_path(&to.to_string_lossy())?;
    for n in 1..1000 {
        let name = if n == 1 { format!("SALVAGED-UNVERIFIED {base}") } else { format!("SALVAGED-UNVERIFIED {base} ({n})") };
        let folder = to.join(name);
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("Could not make a folder in {}: {e}", to.display())),
        }
    }
    Err("There are too many salvage folders there already.".into())
}

/// Lets the parts of an image that no chunk fills take no space, where the file system
/// can. Where it cannot (FAT32, exFAT) they take space like the rest.
fn sparse(f: &File) {
    #[cfg(windows)]
    {
        const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
        let _ = crate::disks::sys::ioctl(f, FSCTL_SET_SPARSE, &[], 0);
    }
    #[cfg(not(windows))]
    let _ = f;
}

/// The next place at or after `from` where a record header reads correctly, going on
/// after any missing part, and past any sector the drive will not give back (`unread`
/// is then set).
fn next_record(a: &mut Archive, mut from: u64, cancel: &AtomicBool, unread: &mut bool) -> Option<u64> {
    const BLOCK: u64 = 1 << 20;
    const SECTOR: u64 = 512;
    let mut buf = vec![0u8; BLOCK as usize + RECORD];
    // The bytes before `from` kept for a header that runs on past what was read.
    let mut carried = 0;
    // Where reading a whole block failed, sector by sector up to here.
    let mut by_sector_to = 0;
    while from < a.logical_len && !cancel.load(Relaxed) {
        let Some(end) = a.readable_to(from) else {
            from = a.next_part_start(from)?;
            carried = 0;
            continue;
        };
        let step = if from < by_sector_to { SECTOR - from % SECTOR } else { BLOCK };
        let n = (end - from).min(step) as usize;
        if a.read(from, &mut buf[carried..carried + n]).is_err() {
            *unread = true;
            if from >= by_sector_to {
                by_sector_to = from + n as u64;
            } else {
                // This sector is given up; no header can be read across it.
                from += n as u64;
                carried = 0;
            }
            continue;
        }
        let have = carried + n;
        for i in 0..(have + 1).saturating_sub(RECORD) {
            if &buf[i..i + 4] == b"DSBR" && RecordHeader::decode(&buf[i..i + RECORD]).is_ok() {
                return Some(from - carried as u64 + i as u64);
            }
        }
        from += n as u64;
        carried = have.min(RECORD - 1);
        buf.copy_within(have - carried..have, 0);
    }
    None
}

/// Why a chunk was not written.
enum Bad {
    /// It makes no sense where it claims to belong: it is skipped.
    Chunk,
    /// The destination failed: salvage stops.
    Stop(String),
}

enum Out {
    Image { file: File, size: u64 },
    Files { root: PathBuf, entries: BTreeMap<u64, FileEntry>, got: BTreeMap<u64, BTreeSet<(u64, u32)>>, names: BTreeMap<u64, PathBuf>, renamed: Vec<String> },
}

/// Makes a new file at `wanted`, or, where something is there already, beside it under the
/// same name with a number. Two names in an archive can be one name to Windows, and one
/// file must never be written into another.
fn create_beside(wanted: &Path) -> std::io::Result<(PathBuf, File)> {
    let part = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().into_owned());
    let stem = part(wanted.file_stem()).unwrap_or_default();
    let ext = part(wanted.extension()).map(|e| format!(".{e}")).unwrap_or_default();
    let mut path = wanted.to_path_buf();
    for n in 2.. {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(_) if path.exists() && n < 10_000 => path = wanted.with_file_name(format!("{stem} ({n}){ext}")),
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn renamed_note(listed: &str, written: &Path) -> String {
    format!("{listed} was written as {}: another file of that name was there already.", written.file_name().unwrap_or_default().to_string_lossy())
}

impl Out {
    fn image(folder: &Path, size: u64) -> Result<Out, String> {
        let file = OpenOptions::new().write(true).create_new(true).open(folder.join("disk.img")).map_err(|e| format!("Could not create the image: {e}"))?;
        sparse(&file);
        Ok(Out::Image { file, size })
    }

    fn chunk(&mut self, p: &Prelude, data: &[u8]) -> Result<(), Bad> {
        match self {
            Out::Image { file, size, .. } => {
                let limit = if *size > 0 { *size } else { MAX_IMAGE };
                if p.part == FILE_PART || p.source.checked_add(data.len() as u64).is_none_or(|end| end > limit) {
                    return Err(Bad::Chunk);
                }
                file.seek(SeekFrom::Start(p.source))
                    .and_then(|_| file.write_all(data))
                    .map_err(|e| Bad::Stop(format!("Writing the image failed: {e}")))
            }
            Out::Files { root, entries, got, names, renamed } => {
                if p.part != FILE_PART {
                    return Err(Bad::Chunk);
                }
                let entry = entries.get(&p.source);
                if let Some(e) = entry {
                    if e.dir || p.object_offset.checked_add(data.len() as u64).is_none_or(|end| end > e.size) {
                        return Err(Bad::Chunk);
                    }
                }
                let name = entry.map_or_else(|| format!("file-{}.bin", p.source), |e| e.path.clone());
                let (target, mut f) = match names.get(&p.source) {
                    Some(target) => {
                        let f = OpenOptions::new().write(true).open(target).map_err(|e| Bad::Stop(format!("{}: {e}", target.display())))?;
                        (target.clone(), f)
                    }
                    None => {
                        let wanted = safe_join(root, &name).map_err(|_| Bad::Chunk)?;
                        std::fs::create_dir_all(wanted.parent().unwrap_or(root)).map_err(|e| Bad::Stop(e.to_string()))?;
                        let (target, f) = create_beside(&wanted).map_err(|e| Bad::Stop(format!("{}: {e}", wanted.display())))?;
                        if target != wanted {
                            renamed.push(renamed_note(&name, &target));
                        }
                        (target, f)
                    }
                };
                f.seek(SeekFrom::Start(p.object_offset))
                    .and_then(|_| f.write_all(data))
                    .map_err(|e| Bad::Stop(format!("{}: {e}", target.display())))?;
                names.insert(p.source, target);
                got.entry(p.source).or_default().insert((p.object_offset, data.len() as u32));
                Ok(())
            }
        }
    }

    /// Finishes the output; returns the files that are not whole.
    fn finish(self, notes: &mut Vec<String>) -> Result<Vec<String>, String> {
        match self {
            Out::Image { file, size } => {
                // The image is the disk's size, so tools read its partition table right.
                // What was recovered is kept where it cannot be made that long.
                let length = file.metadata().map_err(|e| e.to_string())?.len();
                if length < size {
                    if let Err(e) = file.set_len(size) {
                        notes.push(format!("disk.img is shorter than the disk ({length} of {size} bytes) and could not be made longer: {e}"));
                    }
                }
                file.sync_all().map_err(|e| e.to_string())?;
                notes.push("disk.img is a raw image of the disk. Stretches no chunk filled read as zeros.".into());
                Ok(Vec::new())
            }
            Out::Files { root, entries, got, mut names, mut renamed } => {
                let mut incomplete = Vec::new();
                for (n, e) in &entries {
                    let Ok(target) = safe_join(&root, &e.path) else { continue };
                    if e.dir {
                        std::fs::create_dir_all(&target).map_err(|x| format!("{}: {x}", target.display()))?;
                        continue;
                    }
                    // Whole only if the pieces follow one another from the first byte to the
                    // last: where two overlap, their lengths can add up across a gap.
                    let mut end = 0;
                    let in_order = got.get(n).into_iter().flatten().all(|&(offset, length)| {
                        let next = offset == end;
                        end += u64::from(length);
                        next
                    });
                    if e.skipped.is_none() && in_order && end == e.size {
                        if e.size == 0 {
                            std::fs::create_dir_all(target.parent().unwrap_or(&root)).map_err(|x| x.to_string())?;
                            let (made, _) = create_beside(&target).map_err(|x| format!("{}: {x}", target.display()))?;
                            if made != target {
                                renamed.push(renamed_note(&e.path, &made));
                            }
                        }
                        continue;
                    }
                    incomplete.push(e.path.clone());
                    if let Some(written) = names.remove(n) {
                        // Never over another recovered file: renaming would replace it.
                        let mut marked = written.clone().into_os_string();
                        marked.push(".INCOMPLETE");
                        while Path::new(&marked).exists() {
                            marked.push(".INCOMPLETE");
                        }
                        std::fs::rename(&written, &marked).map_err(|x| format!("{}: {x}", written.display()))?;
                    }
                }
                notes.append(&mut renamed);
                Ok(incomplete)
            }
        }
    }
}

/// Writes what can still be read from the archive into a new folder inside `to`.
pub fn salvage(a: &mut Archive, to: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(u64, u64)) -> Result<Salvaged, String> {
    if a.locked() {
        return Err("Enter the archive's password to salvage it.".into());
    }
    let manifest: Option<Manifest> = a.record_at(a.header.len() as u64).ok().and_then(|(rh, payload)| {
        (rh.kind == Kind::Manifest).then(|| a.open_payload(&rh, &payload).ok()).flatten().and_then(|raw| serde_json::from_slice(&raw).ok())
    });
    let folder = new_folder(to, a)?;
    let mut s = Salvaged { folder: folder.clone(), ..Default::default() };
    let mut out: Option<Out> = match &manifest {
        Some(m) if m.kind == "files" => Some(Out::Files {
            root: folder.join("files"),
            entries: m.files.iter().map(|e| (e.n, e.clone())).collect(),
            got: BTreeMap::new(),
            names: BTreeMap::new(),
            renamed: Vec::new(),
        }),
        Some(m) => Some(Out::image(&folder, m.source.size)?),
        None => {
            s.notes.push("The manifest cannot be read: names and the disk's size are not known.".into());
            None
        }
    };
    let mut recovered = BTreeSet::new();
    let mut index: Option<Vec<IndexEntry>> = None;
    let mut at = a.header.len() as u64;
    let mut unread = false;
    while at + RECORD as u64 <= a.logical_len {
        if cancel.load(Relaxed) {
            return Err("Cancelled.".into());
        }
        // A record that reaches into a missing part, or past the end, cannot be used.
        let readable = a.readable_to(at).unwrap_or(at);
        let header = (at + RECORD as u64 <= readable)
            .then(|| {
                let mut head = [0u8; RECORD];
                match a.read(at, &mut head) {
                    Ok(()) => RecordHeader::decode(&head).ok(),
                    Err(_) => {
                        unread = true;
                        None
                    }
                }
            })
            .flatten()
            .filter(|h| at + RECORD as u64 + u64::from(h.payload_len) <= readable);
        let Some(rh) = header else {
            // Damaged or cut off (or the trailer): look for the next record.
            match next_record(a, at + 1, cancel, &mut unread) {
                Some(next) => {
                    s.damaged += 1;
                    at = next;
                    continue;
                }
                None => break,
            }
        };
        at += RECORD as u64 + u64::from(rh.payload_len);
        progress(at, a.logical_len);
        if !matches!(rh.kind, Kind::Chunk | Kind::Index) {
            continue;
        }
        let mut payload = vec![0u8; rh.payload_len as usize];
        if a.read(at - u64::from(rh.payload_len), &mut payload).is_err() {
            unread = true;
            s.damaged += 1;
            continue;
        }
        if !rh.payload_ok(&payload) {
            s.damaged += 1;
            continue;
        }
        if rh.kind == Kind::Index {
            index = a.open_payload(&rh, &payload).ok().and_then(|raw| IndexEntry::decode_all(&raw).ok());
            continue;
        }
        let chunk = a.open_payload(&rh, &payload).and_then(|plain| Ok((Prelude::decode(&plain)?, a.decode_chunk(&rh, &payload, None)?)));
        let Ok((prelude, data)) = chunk else {
            s.damaged += 1;
            continue;
        };
        if out.is_none() {
            out = Some(if prelude.part == FILE_PART {
                Out::Files { root: folder.join("files"), entries: BTreeMap::new(), got: BTreeMap::new(), names: BTreeMap::new(), renamed: Vec::new() }
            } else {
                Out::image(&folder, 0)?
            });
        }
        match out.as_mut().unwrap().chunk(&prelude, &data) {
            Ok(()) => {
                recovered.insert(rh.seq);
                s.chunks += 1;
                s.bytes += data.len() as u64;
            }
            Err(Bad::Stop(e)) => return Err(e),
            Err(Bad::Chunk) => s.damaged += 1,
        }
    }
    if !a.missing_parts.is_empty() {
        s.notes.push(format!("Parts of the archive are missing: {:?}. What was in them is not here.", a.missing_parts));
    }
    if unread {
        s.notes.push("Parts of the archive could not be read from its drive. What was there is not here.".into());
    }
    if let Some(out) = out {
        s.incomplete = out.finish(&mut s.notes)?;
    }
    s.missing = index.map(|i| i.iter().filter(|e| !recovered.contains(&e.seq)).count() as u64);
    // "none" only where every file is listed and was compared with its size.
    let incomplete = match &manifest {
        Some(m) if m.kind == "files" && s.incomplete.is_empty() => "none".into(),
        Some(m) if m.kind == "files" => s.incomplete.join(", "),
        Some(_) => "not checked (files inside a disk image are not examined)".into(),
        None => "cannot be told (the list of what was backed up cannot be read)".to_string(),
    };
    let report = format!(
        "SALVAGED, UNVERIFIED DATA\r\n\r\nFrom: {}\r\nThis came out of an archive that is not a verified backup. Check it before relying on it.\r\n\r\n\
         Chunks recovered: {} ({} bytes)\r\nDamaged records skipped: {}\r\nMissing chunks: {}\r\nIncomplete files: {}\r\n{}\r\n",
        a.paths().first().map(|p| p.display().to_string()).unwrap_or_default(),
        s.chunks,
        s.bytes,
        s.damaged,
        s.missing.map_or("cannot be told (the archive has no index)".into(), |n| n.to_string()),
        incomplete,
        s.notes.join("\r\n"),
    );
    std::fs::write(folder.join("SALVAGE-REPORT.txt"), report).map_err(|e| format!("Writing the report failed: {e}"))?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dsb-test-salvage-out-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_file_with_a_gap_is_incomplete_even_when_the_chunk_lengths_add_up() {
        let d = folder("gap");
        let entry = FileEntry { n: 1, path: "a.bin".into(), dir: false, size: 10, attributes: 0, modified: 0, created: 0, skipped: None };
        let mut out = Out::Files { root: d.clone(), entries: [(1, entry)].into(), got: BTreeMap::new(), names: BTreeMap::new(), renamed: Vec::new() };
        // Bytes 0..6 and 4..8: 10 bytes of chunks, and nothing for 8..10.
        for (offset, length) in [(0u64, 6u32), (4, 4)] {
            let p = Prelude { source: 1, object_offset: offset, length, encoding: 0, part: FILE_PART, hash: [0; 32] };
            assert!(out.chunk(&p, &vec![7u8; length as usize]).is_ok());
        }
        assert_eq!(out.finish(&mut Vec::new()).unwrap(), vec!["a.bin".to_string()]);
        assert!(d.join("a.bin.INCOMPLETE").exists() && !d.join("a.bin").exists());
    }

    /// Where the file system has no sparse files (FAT32, exFAT) the image must still be
    /// the disk's size.
    #[test]
    fn an_image_that_is_not_sparse_is_still_the_size_of_the_disk() {
        let d = folder("short");
        let path = d.join("disk.img");
        let file = OpenOptions::new().write(true).create(true).truncate(true).open(&path).unwrap();
        Out::Image { file, size: 1 << 20 }.finish(&mut Vec::new()).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 1 << 20);
    }
}
