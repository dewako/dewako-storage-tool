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
/// can. Returns whether it can.
fn sparse(f: &File) -> bool {
    #[cfg(windows)]
    {
        const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
        crate::disks::sys::ioctl(f, FSCTL_SET_SPARSE, &[], 0).is_ok()
    }
    #[cfg(not(windows))]
    {
        let _ = f;
        true
    }
}

/// The next place at or after `from` where a record header reads correctly, going on
/// after any missing part.
fn next_record(a: &mut Archive, mut from: u64, cancel: &AtomicBool) -> Option<u64> {
    let mut buf = vec![0u8; 1 << 20];
    while from + RECORD as u64 <= a.logical_len && !cancel.load(Relaxed) {
        let Some(end) = a.readable_to(from) else {
            from = a.next_part_start(from)?;
            continue;
        };
        let n = (end - from).min(buf.len() as u64) as usize;
        a.read(from, &mut buf[..n]).ok()?;
        for i in 0..n.saturating_sub(RECORD - 1) {
            if &buf[i..i + 4] == b"DSBR" && RecordHeader::decode(&buf[i..i + RECORD]).is_ok() {
                return Some(from + i as u64);
            }
        }
        from = if n < buf.len() { a.next_part_start(from)? } else { from + (n - (RECORD - 1)) as u64 };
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
    Image { file: File, size: u64, sparse: bool },
    Files { root: PathBuf, entries: BTreeMap<u64, FileEntry>, got: BTreeMap<u64, BTreeSet<(u64, u32)>>, names: BTreeMap<u64, PathBuf> },
}

impl Out {
    fn image(folder: &Path, size: u64) -> Result<Out, String> {
        let file = OpenOptions::new().write(true).create_new(true).open(folder.join("disk.img")).map_err(|e| format!("Could not create the image: {e}"))?;
        let sparse = sparse(&file);
        Ok(Out::Image { file, size, sparse })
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
            Out::Files { root, entries, got, names } => {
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
                let target = safe_join(root, &name).map_err(|_| Bad::Chunk)?;
                let first = !names.contains_key(&p.source);
                if first {
                    std::fs::create_dir_all(target.parent().unwrap_or(root)).map_err(|e| Bad::Stop(e.to_string()))?;
                }
                let mut f = OpenOptions::new().write(true).create(first).truncate(false).open(&target).map_err(|e| Bad::Stop(format!("{}: {e}", target.display())))?;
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
            Out::Image { file, size, sparse } => {
                // The image is the disk's size, so tools read its partition table right.
                if sparse && size > 0 && file.metadata().map_err(|e| e.to_string())?.len() < size {
                    file.set_len(size).map_err(|e| e.to_string())?;
                }
                file.sync_all().map_err(|e| e.to_string())?;
                notes.push("disk.img is a raw image of the disk. Stretches no chunk filled read as zeros.".into());
                Ok(Vec::new())
            }
            Out::Files { root, entries, got, mut names } => {
                let mut incomplete = Vec::new();
                for (n, e) in &entries {
                    let Ok(target) = safe_join(&root, &e.path) else { continue };
                    if e.dir {
                        std::fs::create_dir_all(&target).map_err(|x| format!("{}: {x}", target.display()))?;
                        continue;
                    }
                    let have: u64 = got.get(n).map_or(0, |s| s.iter().map(|x| u64::from(x.1)).sum());
                    if e.skipped.is_none() && have == e.size {
                        if e.size == 0 {
                            std::fs::create_dir_all(target.parent().unwrap_or(&root)).map_err(|x| x.to_string())?;
                            OpenOptions::new().write(true).create_new(true).open(&target).map_err(|x| format!("{}: {x}", target.display()))?;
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
    while at + RECORD as u64 <= a.logical_len {
        if cancel.load(Relaxed) {
            return Err("Cancelled.".into());
        }
        // A record that reaches into a missing part, or past the end, cannot be used.
        let readable = a.readable_to(at).unwrap_or(at);
        let header = (at + RECORD as u64 <= readable)
            .then(|| {
                let mut head = [0u8; RECORD];
                a.read(at, &mut head).map(|()| RecordHeader::decode(&head).ok())
            })
            .transpose()?
            .flatten()
            .filter(|h| at + RECORD as u64 + u64::from(h.payload_len) <= readable);
        let Some(rh) = header else {
            // Damaged or cut off (or the trailer): look for the next record.
            match next_record(a, at + 1, cancel) {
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
        a.read(at - u64::from(rh.payload_len), &mut payload)?;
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
                Out::Files { root: folder.join("files"), entries: BTreeMap::new(), got: BTreeMap::new(), names: BTreeMap::new() }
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
