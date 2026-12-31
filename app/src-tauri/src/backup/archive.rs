//! Writing and reading DSB archives on disk: part files, record framing, finalisation,
//! unlocking, random access to chunks, and the verification levels.
//!
//! An archive being written has ".unverified" on every part's name, which older versions
//! cannot continue. Older versions wrote ".partial"; such a backup is still read, and its
//! parts are renamed as soon as it is continued. An archive gets its final names only
//! after the index, the results and the trailer are written, flushed to the device, and the
//! archive has been reopened from disk and found complete; the first part is renamed last.
//! Anything else found on disk is reported as incomplete, never as a backup.
use super::crypto::{self, Key, Keys};
use super::format::*;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// Secrets for a new archive.
pub struct Secrets {
    pub password: Option<Zeroizing<String>>,
    pub recovery: Option<Key>,
    pub kdf: crypto::Kdf,
}

pub struct NewArchive<'a> {
    /// Final path of the first part, such as D:\Backups\Dewako_Backup_2026-12-07.dsb.
    pub path: &'a Path,
    pub split: u64,
    pub chunk_size: u32,
    pub public: serde_json::Value,
    pub secrets: Option<Secrets>,
}

/// Stops a part file from being split in a way the format cannot hold.
#[cfg(not(test))]
pub const MIN_SPLIT: u64 = 64 << 20;
/// Tests use small parts so small images still split.
#[cfg(test)]
pub const MIN_SPLIT: u64 = 4 << 20;

/// The endings of a part that is not a finished backup. Older versions wrote the first and
/// can continue only that one; this version writes the second.
const PARTIAL: &str = ".partial";
const UNVERIFIED: &str = ".unverified";

/// Where a part is. An unfinished one may have either ending (a stop can fall between the
/// renames), the given one first; a finished one has none.
fn part_file(folder: &Path, base: &str, number: u32, end: &str) -> PathBuf {
    let name = part_name(base, number, false);
    let path = folder.join(format!("{name}{end}"));
    if end.is_empty() || path.exists() {
        return path;
    }
    let other = folder.join(format!("{name}{}", if end == PARTIAL { UNVERIFIED } else { PARTIAL }));
    if other.exists() { other } else { path }
}

#[cfg(test)]
thread_local!(static FAILING: std::cell::RefCell<Vec<(u64, u64)>> = Default::default());

/// Test only: reads by this thread that touch one of these (place, length) fail, as on a
/// drive with a bad sector.
#[cfg(test)]
pub fn fail_reads(ranges: Vec<(u64, u64)>) {
    FAILING.set(ranges);
}

struct Parts {
    base: String,
    folder: PathBuf,
    archive_id: [u8; 16],
    split: u64,
    file: File,
    watch: crate::disks::DestinationWatch,
    number: u32,
    /// Logical bytes in the current part.
    in_part: u64,
    buffer: Vec<u8>,
    paths: Vec<PathBuf>,
}

const WRITE_BUFFER: usize = 8 << 20;

impl Parts {
    fn path(&self, number: u32) -> PathBuf {
        self.folder.join(format!("{}{UNVERIFIED}", part_name(&self.base, number, false)))
    }

    fn create(path: &Path) -> std::io::Result<File> {
        // create_new: an archive never silently replaces a file.
        OpenOptions::new().write(true).read(true).create_new(true).open(path)
    }

    fn drain(&mut self) -> std::io::Result<()> {
        if !self.buffer.is_empty() {
            self.watch.check()?;
            self.file.write_all(&self.buffer)?;
            self.buffer.clear();
        }
        Ok(())
    }

    fn write(&mut self, mut data: &[u8], _logical: u64) -> std::io::Result<()> {
        while !data.is_empty() {
            if self.split > 0 && self.in_part == self.split {
                self.drain()?;
                self.file.sync_all()?;
                self.number += 1;
                let path = self.path(self.number);
                self.file = Parts::create(&path)?;
                self.paths.push(path);
                let header = PartHeader { archive_id: self.archive_id, number: self.number, logical_start: u64::from(self.number - 1) * self.split };
                self.file.write_all(&header.encode())?;
                self.in_part = 0;
            }
            let room = if self.split > 0 { (self.split - self.in_part) as usize } else { usize::MAX };
            let take = room.min(data.len());
            self.buffer.extend_from_slice(&data[..take]);
            if self.buffer.len() >= WRITE_BUFFER {
                self.drain()?;
            }
            self.in_part += take as u64;
            data = &data[take..];
        }
        Ok(())
    }

    fn durable(&mut self) -> std::io::Result<()> {
        self.drain()?;
        self.file.sync_all()
    }
}

impl Drop for Parts {
    /// Whatever whole records are buffered still go to the file when writing stops
    /// early (an error or a cancel), so an interrupted backup keeps as much as possible
    /// for resuming. The archive stays `.partial` either way.
    fn drop(&mut self) {
        let _ = self.drain();
        let _ = self.file.sync_all();
    }
}

/// A position the writer has made durable: everything before it is on the device.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, Default)]
pub struct Checkpoint {
    pub logical: u64,
    pub next_seq: u64,
    pub chunks: u64,
}

pub struct Writer {
    parts: Parts,
    pub header: Header,
    pub keys: Option<std::sync::Arc<Keys>>,
    logical: u64,
    root: blake3::Hasher,
    pub index: Vec<IndexEntry>,
    records: u64,
    original: u64,
    final_path: PathBuf,
}

impl Writer {
    pub fn create(n: NewArchive) -> Result<Writer, String> {
        if n.split != 0 && n.split < MIN_SPLIT {
            return Err(format!("Parts must be at least {} MB.", MIN_SPLIT >> 20));
        }
        if n.chunk_size == 0 || n.chunk_size > MAX_CHUNK || n.chunk_size % 4096 != 0 {
            return Err("The chunk size must be a multiple of 4 KiB, up to 64 MiB.".into());
        }
        let folder = n.path.parent().ok_or("The archive needs a folder.")?.to_path_buf();
        let base = n.path.file_name().and_then(|s| s.to_str()).ok_or("The archive name is not valid.")?.to_string();
        if n.path.exists() || [PARTIAL, UNVERIFIED].iter().any(|end| folder.join(format!("{base}{end}")).exists()) {
            return Err(format!("{} already exists. Choose another name; an archive never replaces a file.", n.path.display()));
        }
        let archive_id = crypto::random::<16>();
        let mut slots = Vec::new();
        let mut dek = None;
        if let Some(s) = &n.secrets {
            let key = crypto::new_key();
            let slot_aad = |kind: SlotKind| {
                let mut a = archive_id.to_vec();
                a.push(kind as u8);
                a
            };
            if let Some(p) = &s.password {
                if p.is_empty() {
                    return Err("The password is empty.".into());
                }
                let salt = crypto::random::<32>();
                let kek = crypto::password_key(p, &salt, s.kdf)?;
                slots.push(Slot { kind: SlotKind::Password, kdf: s.kdf, salt, wrapped: crypto::wrap(&kek, &slot_aad(SlotKind::Password), &key) });
            } else {
                return Err("Encryption needs a password.".into());
            }
            if let Some(r) = &s.recovery {
                let kek = crypto::recovery_kek(r);
                slots.push(Slot {
                    kind: SlotKind::RecoveryKey,
                    kdf: crypto::Kdf { m_cost: 0, t_cost: 0, p_cost: 0 },
                    salt: [0; 32],
                    wrapped: crypto::wrap(&kek, &slot_aad(SlotKind::RecoveryKey), &key),
                });
            }
            dek = Some(key);
        }
        let mut header = Header {
            major: MAJOR,
            minor: MINOR,
            required: if dek.is_some() { required::ENCRYPTED } else { 0 } | if n.split > 0 { required::SPLIT } else { 0 },
            optional: if n.secrets.as_ref().is_some_and(|s| s.recovery.is_some()) { optional::RECOVERY_KEY } else { 0 },
            archive_id,
            created: crate::journal::now(),
            split: n.split,
            chunk_size: n.chunk_size,
            slots,
            public: serde_json::to_vec(&n.public).map_err(|e| e.to_string())?,
            mac: [0; 32],
        };
        if header.public.len() > MAX_PUBLIC {
            return Err("The public description is too long.".into());
        }
        let keys = dek.map(|d| std::sync::Arc::new(Keys::from_dek(&d)));
        if let Some(k) = &keys {
            header.mac = k.mac(&header.authenticated());
        }
        let first = folder.join(format!("{base}{UNVERIFIED}"));
        let file = Parts::create(&first).map_err(|e| format!("Could not create {}: {e}", first.display()))?;
        let watch = crate::disks::DestinationWatch::new(&folder.to_string_lossy());
        let mut parts = Parts { base, folder, archive_id, split: n.split, file, watch, number: 1, in_part: 0, buffer: Vec::with_capacity(WRITE_BUFFER), paths: vec![first] };
        let bytes = header.encode();
        parts.write(&bytes, 0).map_err(|e| e.to_string())?;
        Ok(Writer {
            parts,
            logical: bytes.len() as u64,
            header,
            keys,
            root: blake3::Hasher::new(),
            index: Vec::new(),
            records: 0,
            original: 0,
            final_path: n.path.to_path_buf(),
        })
    }

    pub fn archive_id(&self) -> [u8; 16] {
        self.header.archive_id
    }

    pub fn part_paths(&self) -> &[PathBuf] {
        &self.parts.paths
    }

    /// Seals (when encrypted) and frames a record. Returns where it starts.
    pub fn record(&mut self, kind: Kind, seq: u64, plain: &[u8]) -> Result<u64, String> {
        let payload = match &self.keys {
            Some(k) => crypto::seal(&k.records, &aad(&self.header.archive_id, kind, seq), plain),
            None => plain.to_vec(),
        };
        self.framed(kind, seq, &payload)
    }

    /// Frames a payload that is already sealed (by a worker thread).
    pub fn framed(&mut self, kind: Kind, seq: u64, payload: &[u8]) -> Result<u64, String> {
        if payload.len() as u64 > max_payload(kind) {
            return Err("A record is larger than the format allows.".into());
        }
        let h = RecordHeader::new(kind, self.keys.is_some(), seq, payload).encode();
        let at = self.logical;
        self.root.update(&h);
        self.parts.write(&h, at).map_err(|e| format!("Writing the archive failed: {e}"))?;
        self.parts.write(payload, at + RECORD as u64).map_err(|e| format!("Writing the archive failed: {e}"))?;
        self.logical += (RECORD + payload.len()) as u64;
        self.records += 1;
        Ok(at)
    }

    /// Adds a chunk prepared by `seal_chunk`.
    pub fn chunk(&mut self, seq: u64, prelude: Prelude, stored_len: u32, payload: &[u8]) -> Result<(), String> {
        let at = self.framed(Kind::Chunk, seq, payload)?;
        self.original += u64::from(prelude.length);
        self.index.push(IndexEntry { seq, at, record_len: (RECORD + payload.len()) as u32, stored_len, prelude });
        Ok(())
    }

    /// Makes everything written so far durable.
    pub fn checkpoint(&mut self, next_seq: u64) -> Result<Checkpoint, String> {
        self.parts.durable().map_err(|e| format!("Could not flush the archive: {e}"))?;
        Ok(Checkpoint { logical: self.logical, next_seq, chunks: self.index.len() as u64 })
    }

    /// Writes the index, the results and the trailer and gives the parts their final
    /// names: `seal`, then `publish`.
    pub fn finish(self, manifest_at: u64, next_seq: u64, results: &serde_json::Value) -> Result<Vec<PathBuf>, String> {
        self.seal(manifest_at, next_seq, results)?.publish()
    }

    /// Writes the index and the results and makes them durable. The trailer, which is what
    /// makes the archive a finished backup, is only worked out: `publish` writes it, once
    /// whatever the backup has to pass has passed. Until then every reader, older ones
    /// too, finds an incomplete archive.
    pub fn seal(mut self, manifest_at: u64, next_seq: u64, results: &serde_json::Value) -> Result<Sealed, String> {
        let mut index = Vec::with_capacity(self.index.len() * INDEX_ENTRY);
        for e in &self.index {
            e.encode(&mut index);
        }
        let index_at = self.record(Kind::Index, next_seq, &index)?;
        let results_at = self.record(Kind::Results, next_seq + 1, &serde_json::to_vec(results).map_err(|e| e.to_string())?)?;
        let mut t = Trailer {
            archive_id: self.header.archive_id,
            manifest_at,
            index_at,
            results_at,
            chunks: self.index.len() as u64,
            original_bytes: self.original,
            stream_len: self.logical + TRAILER as u64,
            records: self.records,
            parts: 0,
            records_root: *self.root.finalize().as_bytes(),
            mac: [0; 32],
        };
        // The trailer is the last thing in the stream; count the part it lands in.
        let split = self.header.split;
        t.parts = if split == 0 { 1 } else { t.stream_len.div_ceil(split) as u32 };
        t.mac = match &self.keys {
            Some(k) => k.mac(&t.body()),
            None => *blake3::hash(&t.body()).as_bytes(),
        };
        self.parts.durable().map_err(|e| format!("Could not flush the archive: {e}"))?;
        Ok(Sealed { parts: self.parts, trailer: t, keys: self.keys, final_path: self.final_path })
    }
}

/// An archive with everything written but its trailer.
pub struct Sealed {
    parts: Parts,
    trailer: Trailer,
    keys: Option<std::sync::Arc<Keys>>,
    final_path: PathBuf,
}

impl Sealed {
    /// The first part's name while the archive is not finished.
    pub fn first_part(&self) -> &Path {
        &self.parts.paths[0]
    }

    /// The archive as it will be once published, read back from disk, with the trailer
    /// held in memory: what verification runs on.
    pub fn archive(&self) -> Result<Archive, String> {
        let mut a = Archive::open(self.first_part())?;
        if let Some(k) = &self.keys {
            a.keys = Some(Keys::clone(k));
        }
        a.adopt(self.trailer.clone());
        Ok(a)
    }

    /// Writes the trailer, makes it durable, reopens the archive from disk to check it,
    /// and only then gives the parts their final names.
    pub fn publish(mut self) -> Result<Vec<PathBuf>, String> {
        let at = self.trailer.stream_len - TRAILER as u64;
        let written = self.parts.write(&self.trailer.encode(), at).and_then(|()| self.parts.durable()).map_err(|e| format!("Could not write the trailer: {e}"));
        let paths = self.parts.paths.clone();
        drop(self.parts);

        // Reopen from the device and check the structure before calling it complete.
        let check = written.and_then(|()| Archive::open(&paths[0])?.structure(&mut |_, _| {}, &|| false, false).map(drop));
        if let Err(e) = check {
            // Older versions take any file whose trailer reads correctly, whatever it is
            // called, so it must not stay.
            if let Ok(a) = Archive::open(&paths[0]) {
                let _ = truncate_partial(&a, at);
            }
            return Err(format!("The archive was written but failed its final check, so it stays marked incomplete: {e}"));
        }
        let folder = self.final_path.parent().unwrap();
        let base = self.final_path.file_name().unwrap().to_str().unwrap();
        let finals: Vec<PathBuf> = (1..=paths.len() as u32).map(|n| folder.join(part_name(base, n, false))).collect();
        // A rename replaces what is at the new name, so nothing may be there.
        if let Some((_, to)) = paths.iter().zip(&finals).find(|(p, to)| p != to && to.exists()) {
            return Err(format!("{} is already there, so the archive keeps its unfinished name.", to.display()));
        }
        // Last part first: until the first part has its name, the archive is unfinished.
        for (p, to) in paths.iter().zip(&finals).rev().filter(|(p, to)| p != to) {
            std::fs::rename(p, to).map_err(|e| format!("Could not give {} its final name: {e}", p.display()))?;
        }
        if let Ok(d) = File::open(self.final_path.parent().unwrap()) {
            let _ = d.sync_all();
        }
        Ok(finals)
    }
}

/// Compresses, hashes and seals one chunk. Runs on worker threads.
pub fn seal_chunk(
    keys: Option<&Keys>,
    archive_id: &[u8; 16],
    seq: u64,
    source: u64,
    object_offset: u64,
    part: u16,
    data: &[u8],
    compression: &super::codec::Compression,
) -> (Prelude, u32, Vec<u8>) {
    let hash = *blake3::hash(data).as_bytes();
    let (encoding, stored) = super::codec::encode(data, compression);
    let prelude = Prelude { source, object_offset, length: data.len() as u32, encoding: encoding as u8, part, hash };
    let mut plain = Vec::with_capacity(PRELUDE + stored.len());
    plain.extend_from_slice(&prelude.encode());
    plain.extend_from_slice(&stored);
    let payload = match keys {
        Some(k) => crypto::seal(&k.records, &aad(archive_id, Kind::Chunk, seq), &plain),
        None => plain,
    };
    (prelude, stored.len() as u32, payload)
}

// ================================================================ reading

#[derive(Debug, Clone, serde::Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Completeness {
    /// Trailer present and consistent with the parts found.
    Complete,
    /// Being written, or interrupted: no valid trailer.
    Incomplete,
    /// Part files are missing.
    MissingParts,
}

struct PartFile {
    number: u32,
    path: PathBuf,
    file: File,
    /// Logical offset of the part's first data byte.
    start: u64,
    /// Bytes of part header before the data.
    skip: u64,
    /// Logical bytes in this part.
    len: u64,
}

pub struct Archive {
    parts: Vec<PartFile>,
    pub header: Header,
    pub trailer: Option<Trailer>,
    pub completeness: Completeness,
    pub missing_parts: Vec<u32>,
    pub partial: bool,
    pub logical_len: u64,
    pub keys: Option<Keys>,
    pub problems: Vec<String>,
}

/// Gives every part of an unfinished archive the `.unverified` ending, the first one first,
/// so that no older version can continue it: on one that holds an index, continuing fails
/// its final check but leaves a trailer, which older versions restore. Returns where the
/// first part now is.
pub fn hold_back(a: &Archive) -> Result<PathBuf, String> {
    let mut paths = a.paths();
    let (folder, base, _) = base_of(&paths[0])?;
    for (path, part) in paths.iter_mut().zip(&a.parts) {
        let to = folder.join(format!("{}{UNVERIFIED}", part_name(&base, part.number, false)));
        if *path == to {
            continue;
        }
        // Renaming would silently replace a file.
        if to.exists() {
            return Err(format!("{} is already there.", to.display()));
        }
        std::fs::rename(&*path, &to).map_err(|e| format!("Could not rename {}: {e}", path.display()))?;
        *path = to;
    }
    Ok(paths.swap_remove(0))
}

/// The header of a later part, if the file holds one.
fn part_header(path: &Path) -> Option<PartHeader> {
    let mut b = [0u8; PART_HEADER];
    File::open(path).ok()?.read_exact(&mut b).ok()?;
    PartHeader::decode(&b).ok()
}

/// Removes files under this archive's later part names that never got their header: power
/// lost just as a part was made leaves one empty, cut short or all zeros. `last` is the
/// part writing continues in; the cut back may have gone further than one part.
fn remove_stillborn(folder: &Path, base: &str, last: u32) -> Result<(), String> {
    for (number, end) in (last + 1..last + 64).flat_map(|n| [(n, UNVERIFIED), (n, PARTIAL)]) {
        let p = folder.join(format!("{}{end}", part_name(base, number, false)));
        let Ok(meta) = std::fs::metadata(&p) else { continue };
        let mut all_zero = true;
        if meta.len() >= PART_HEADER as u64 {
            let mut f = File::open(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = f.read(&mut buf).map_err(|e| format!("{}: {e}", p.display()))?;
                all_zero &= buf[..n].iter().all(|b| *b == 0);
                if n == 0 || !all_zero {
                    break;
                }
            }
        }
        if meta.is_file() && all_zero {
            std::fs::remove_file(&p).map_err(|e| format!("Could not remove the empty {}: {e}", p.display()))?;
        }
    }
    Ok(())
}

/// The base name and folder of an archive from the path of any of its parts, and whether
/// that part is unfinished.
pub fn base_of(path: &Path) -> Result<(PathBuf, String, bool), String> {
    let name = path.file_name().and_then(|s| s.to_str()).ok_or("Not a valid file name.")?;
    let (name, partial) = match name.strip_suffix(PARTIAL).or_else(|| name.strip_suffix(UNVERIFIED)) {
        Some(n) => (n, true),
        None => (name, false),
    };
    let base = match name.rsplit_once('.') {
        Some((b, n)) if n.len() == 3 && n.bytes().all(|c| c.is_ascii_digit()) => b,
        _ => name,
    };
    Ok((path.parent().unwrap_or(Path::new(".")).to_path_buf(), base.to_string(), partial))
}

impl Archive {
    pub fn open(path: &Path) -> Result<Archive, String> {
        let (folder, base, partial) = base_of(path)?;
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        let end = [PARTIAL, UNVERIFIED].into_iter().find(|e| name.ends_with(e)).unwrap_or("");
        let first_path = part_file(&folder, &base, 1, end);
        let mut file = File::open(&first_path).map_err(|e| format!("Could not open {}: {e}", first_path.display()))?;
        let mut start = vec![0u8; FIXED];
        file.read_exact(&mut start).map_err(|_| "The file is too short to be a DSB archive.".to_string())?;
        let len = Header::claimed_len(&start)?;
        let mut hb = vec![0u8; len];
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        file.read_exact(&mut hb).map_err(|_| "The archive header is cut short.".to_string())?;
        let header = Header::decode(&hb)?;
        let first_len = file.metadata().map_err(|e| e.to_string())?.len();
        let mut parts = vec![PartFile { number: 1, path: first_path, file, start: 0, skip: 0, len: first_len }];
        let mut missing = Vec::new();
        let mut problems = Vec::new();
        if header.split > 0 {
            // Every part but the last holds exactly `split` logical bytes.
            let mut number = 2;
            // A later part of an unfinished archive may have its final name already: a
            // stop between the renames that publish it.
            let find = |number: u32| {
                let p = part_file(&folder, &base, number, end);
                if end.is_empty() || p.exists() {
                    return p;
                }
                let done = part_file(&folder, &base, number, "");
                if part_header(&done).is_some_and(|h| h.archive_id == header.archive_id) { done } else { p }
            };
            loop {
                let p = find(number);
                if !p.exists() {
                    // A later part present means this one is missing.
                    let later = (number + 1..number + 64).any(|n| find(n).exists());
                    if later {
                        missing.push(number);
                        number += 1;
                        continue;
                    }
                    break;
                }
                let mut f = File::open(&p).map_err(|e| format!("Could not open {}: {e}", p.display()))?;
                let mut ph = [0u8; PART_HEADER];
                let ok = f.read_exact(&mut ph).is_ok();
                let h = if ok { PartHeader::decode(&ph).ok() } else { None };
                let expect = u64::from(number - 1) * header.split;
                match h {
                    Some(h) if h.archive_id == header.archive_id && h.number == number && h.logical_start == expect => {
                        let l = f.metadata().map_err(|e| e.to_string())?.len() - PART_HEADER as u64;
                        parts.push(PartFile { number, path: p, file: f, start: expect, skip: PART_HEADER as u64, len: l });
                    }
                    _ => {
                        problems.push(format!("{} is not part {number} of this archive.", p.display()));
                        missing.push(number);
                    }
                }
                number += 1;
            }
            for w in parts.windows(2) {
                if w[0].len != header.split || w[0].start + w[0].len != w[1].start {
                    problems.push(format!("{} has the wrong length for a part that is not the last.", w[0].path.display()));
                }
            }
        }
        let logical_len = parts.last().map_or(0, |p| p.start + p.len);
        let mut a = Archive {
            parts,
            header,
            trailer: None,
            completeness: Completeness::Incomplete,
            missing_parts: missing,
            partial,
            logical_len,
            keys: None,
            problems,
        };
        if !a.missing_parts.is_empty() || !a.problems.is_empty() {
            a.completeness = Completeness::MissingParts;
            return Ok(a);
        }
        if logical_len >= (a.header.len() + TRAILER) as u64 {
            let mut t = vec![0u8; TRAILER];
            if a.read(logical_len - TRAILER as u64, &mut t).is_ok() {
                if let Ok(tr) = Trailer::decode(&t) {
                    let consistent = tr.archive_id == a.header.archive_id
                        && tr.stream_len == logical_len
                        && tr.parts as usize == a.parts.len()
                        && [tr.manifest_at, tr.index_at, tr.results_at].iter().all(|x| *x >= a.header.len() as u64 && *x < logical_len);
                    if consistent {
                        let plain_ok = a.header.encrypted() || blake3::hash(&tr.body()).as_bytes() == &tr.mac;
                        if plain_ok {
                            a.trailer = Some(tr);
                            a.completeness = Completeness::Complete;
                        } else {
                            a.problems.push("The trailer is damaged.".into());
                        }
                    } else if tr.archive_id == a.header.archive_id && tr.parts as usize > a.parts.len() {
                        a.completeness = Completeness::MissingParts;
                        a.missing_parts = (a.parts.len() as u32 + 1..=tr.parts).collect();
                    }
                }
            }
        }
        if a.completeness == Completeness::Incomplete && a.header.split > 0 && a.parts.last().is_some_and(|p| p.len == a.header.split) {
            a.problems.push("The last part found is full: later parts may be missing.".into());
        }
        Ok(a)
    }

    /// Takes the trailer of a sealed archive, not yet on disk, as this one's.
    fn adopt(&mut self, t: Trailer) {
        self.trailer = Some(t);
        self.completeness = Completeness::Complete;
        self.problems.clear();
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.parts.iter().map(|p| p.path.clone()).collect()
    }

    pub fn parts_len(&self) -> Vec<(PathBuf, u64)> {
        self.parts.iter().map(|p| (p.path.clone(), p.len + p.skip)).collect()
    }

    /// Where the data readable from `at` without a gap ends; None when `at` is in a
    /// missing part or past the end.
    pub fn readable_to(&self, at: u64) -> Option<u64> {
        let here = self.parts.iter().position(|p| at >= p.start && at < p.start + p.len)?;
        let mut end = self.parts[here].start + self.parts[here].len;
        for p in &self.parts[here + 1..] {
            if p.start != end {
                break;
            }
            end += p.len;
        }
        Some(end)
    }

    /// The first byte of the next part present after `at`.
    pub fn next_part_start(&self, at: u64) -> Option<u64> {
        self.parts.iter().map(|p| p.start).find(|s| *s > at)
    }

    /// Stops relying on the trailer, so a damaged one does not keep an archive from being
    /// unlocked for salvage. It is then an incomplete archive.
    pub fn ignore_trailer(&mut self) {
        self.trailer = None;
        self.completeness = Completeness::Incomplete;
    }

    /// Reads logical bytes.
    pub fn read(&mut self, mut at: u64, mut buf: &mut [u8]) -> Result<(), String> {
        if at.checked_add(buf.len() as u64).is_none_or(|end| end > self.logical_len) {
            return Err("A record points past the end of the archive.".into());
        }
        #[cfg(test)]
        if FAILING.with_borrow(|bad| bad.iter().any(|&(from, length)| from < at + buf.len() as u64 && at < from + length)) {
            return Err("Reading failed: made to fail by a test.".into());
        }
        while !buf.is_empty() {
            let p = self.parts.iter_mut().find(|p| at >= p.start && at < p.start + p.len).ok_or("Archive data is missing.")?;
            let take = ((p.start + p.len - at) as usize).min(buf.len());
            p.file.seek(SeekFrom::Start(at - p.start + p.skip)).map_err(|e| e.to_string())?;
            p.file.read_exact(&mut buf[..take]).map_err(|e| format!("Reading {} failed: {e}", p.path.display()))?;
            at += take as u64;
            buf = &mut buf[take..];
        }
        Ok(())
    }

    /// Unlocks with a password. Wrong password: an error, nothing revealed.
    pub fn unlock_password(&mut self, password: &str) -> Result<(), String> {
        for s in self.header.slots.clone().iter().filter(|s| s.kind == SlotKind::Password) {
            let kek = crypto::password_key(password, &s.salt, s.kdf)?;
            if let Some(dek) = crypto::unwrap(&kek, &self.slot_aad(s.kind), &s.wrapped) {
                return self.set_dek(&dek);
            }
        }
        Err("The password is not correct.".into())
    }

    pub fn unlock_recovery(&mut self, text: &str) -> Result<(), String> {
        let rk = crypto::recovery_parse(text)?;
        let kek = crypto::recovery_kek(&rk);
        for s in self.header.slots.clone().iter().filter(|s| s.kind == SlotKind::RecoveryKey) {
            if let Some(dek) = crypto::unwrap(&kek, &self.slot_aad(s.kind), &s.wrapped) {
                return self.set_dek(&dek);
            }
        }
        Err("This recovery key does not open this archive.".into())
    }

    fn slot_aad(&self, kind: SlotKind) -> Vec<u8> {
        let mut a = self.header.archive_id.to_vec();
        a.push(kind as u8);
        a
    }

    fn set_dek(&mut self, dek: &[u8; 32]) -> Result<(), String> {
        let keys = Keys::from_dek(dek);
        if keys.mac(&self.header.authenticated()) != self.header.mac {
            return Err("The archive header has been altered (its authentication failed).".into());
        }
        if let Some(t) = &self.trailer {
            if keys.mac(&t.body()) != t.mac {
                return Err("The archive trailer has been altered (its authentication failed).".into());
            }
        }
        self.keys = Some(keys);
        Ok(())
    }

    pub fn locked(&self) -> bool {
        self.header.encrypted() && self.keys.is_none()
    }

    pub fn record_at(&mut self, at: u64) -> Result<(RecordHeader, Vec<u8>), String> {
        let mut h = [0u8; RECORD];
        self.read(at, &mut h)?;
        let rh = RecordHeader::decode(&h).map_err(|e| format!("Damaged record at byte {at}: {e}."))?;
        let mut payload = vec![0u8; rh.payload_len as usize];
        self.read(at + RECORD as u64, &mut payload)?;
        if !rh.payload_ok(&payload) {
            return Err(format!("The record at byte {at} is damaged (its checksum does not match)."));
        }
        Ok((rh, payload))
    }

    /// The plaintext of a record payload, authenticated when the archive is encrypted.
    pub fn open_payload(&self, rh: &RecordHeader, payload: &[u8]) -> Result<Vec<u8>, String> {
        if rh.sealed != self.header.encrypted() {
            return Err("A record's encryption does not match the archive.".into());
        }
        if !rh.sealed {
            return Ok(payload.to_vec());
        }
        let k = self.keys.as_ref().ok_or("The archive is locked: enter its password first.")?;
        crypto::open(&k.records, &aad(&self.header.archive_id, rh.kind, rh.seq), payload)
            .map_err(|_| format!("Record {} failed authentication: it was altered or damaged.", rh.seq))
    }

    fn plain_record(&mut self, at: u64, kind: Kind) -> Result<Vec<u8>, String> {
        let (rh, payload) = self.record_at(at)?;
        if rh.kind != kind {
            return Err("The archive's trailer points at the wrong kind of record.".into());
        }
        self.open_payload(&rh, &payload)
    }

    pub fn manifest_raw(&mut self) -> Result<Vec<u8>, String> {
        let at = match &self.trailer {
            Some(t) => t.manifest_at,
            None => self.header.len() as u64, // the manifest is always the first record
        };
        self.plain_record(at, Kind::Manifest)
    }

    pub fn results_raw(&mut self) -> Result<Vec<u8>, String> {
        let at = self.trailer.as_ref().ok_or("The archive is incomplete.")?.results_at;
        self.plain_record(at, Kind::Results)
    }

    pub fn index(&mut self) -> Result<Vec<IndexEntry>, String> {
        let t = self.trailer.clone().ok_or("The archive is incomplete, so it has no index.")?;
        let raw = self.plain_record(t.index_at, Kind::Index)?;
        let entries = IndexEntry::decode_all(&raw)?;
        if entries.len() as u64 != t.chunks {
            return Err("The index does not list every chunk.".into());
        }
        let first = self.header.len() as u64;
        for e in &entries {
            let end = e.at.checked_add(u64::from(e.record_len)).ok_or("index entry out of range")?;
            if e.at < first || end > t.index_at {
                return Err("An index entry points outside the archive's data.".into());
            }
        }
        Ok(entries)
    }

    /// One chunk's original bytes, checked against its hash.
    pub fn read_chunk(&mut self, e: &IndexEntry) -> Result<Vec<u8>, String> {
        let (rh, payload) = self.record_at(e.at)?;
        if rh.kind != Kind::Chunk || rh.seq != e.seq {
            return Err(format!("The index entry for chunk {} does not match the archive.", e.seq));
        }
        self.decode_chunk(&rh, &payload, Some(e))
    }

    pub fn decode_chunk(&self, rh: &RecordHeader, payload: &[u8], expect: Option<&IndexEntry>) -> Result<Vec<u8>, String> {
        let plain = self.open_payload(rh, payload)?;
        let p = Prelude::decode(&plain)?;
        if expect.is_some_and(|e| e.prelude != p) {
            return Err(format!("Chunk {} does not match its index entry.", rh.seq));
        }
        let enc = super::codec::Encoding::from_u8(p.encoding).ok_or("unknown encoding")?;
        let data = super::codec::decode(enc, &plain[PRELUDE..], p.length as usize)?;
        if blake3::hash(&data).as_bytes() != &p.hash {
            return Err(format!("Chunk {} does not match its recorded hash: the data is damaged.", rh.seq));
        }
        Ok(data)
    }

    /// Walks every record from the header to the trailer without the password: record
    /// headers, payload checksums, the records' root hash and the counts. With `chunks`,
    /// also authenticates (when encrypted), decompresses and hashes every chunk.
    pub fn structure(&mut self, progress: &mut dyn FnMut(u64, u64), cancelled: &dyn Fn() -> bool, chunks: bool) -> Result<ScanReport, String> {
        let t = self.trailer.clone().ok_or("The archive is incomplete: it has no trailer, so it is not a finished backup.")?;
        if chunks && self.locked() {
            return Err("Enter the password to check the chunks.".into());
        }
        let end = t.stream_len - TRAILER as u64;
        let r = self.scan(end, progress, cancelled, chunks)?;
        if r.stopped.is_some() {
            return Err(r.stopped.clone().unwrap());
        }
        if r.records != t.records || *r.root.as_bytes() != t.records_root || r.chunks != t.chunks || r.end != end {
            return Err("The archive's records do not match its trailer: records were added, removed or altered.".into());
        }
        if !self.header.encrypted() && blake3::hash(&t.body()).as_bytes() != &t.mac {
            return Err("The trailer is damaged.".into());
        }
        Ok(r)
    }

    /// Reads records from the start up to `end` (or until one fails, for incomplete
    /// archives). Never reads past `end` or the last complete record.
    pub fn scan(&mut self, end: u64, progress: &mut dyn FnMut(u64, u64), cancelled: &dyn Fn() -> bool, chunks: bool) -> Result<ScanReport, String> {
        let mut at = self.header.len() as u64;
        let mut r = ScanReport { root: blake3::Hasher::new().finalize(), ..Default::default() };
        let mut root = blake3::Hasher::new();
        let mut expect_seq = 0u64;
        let total = end - at;
        let started = at;
        while at < end {
            if cancelled() {
                return Err("Cancelled.".into());
            }
            if end - at < RECORD as u64 {
                r.stopped = Some(format!("A partial record header at byte {at}."));
                break;
            }
            let mut h = [0u8; RECORD];
            self.read(at, &mut h)?;
            let rh = match RecordHeader::decode(&h) {
                Ok(x) => x,
                Err(e) => {
                    r.stopped = Some(format!("Damaged record at byte {at}: {e}."));
                    break;
                }
            };
            let next = at + RECORD as u64 + u64::from(rh.payload_len);
            if next > end {
                r.stopped = Some(format!("The record at byte {at} is cut short."));
                break;
            }
            if rh.seq != expect_seq {
                r.stopped = Some(format!("Record {} is out of sequence (expected {expect_seq}).", rh.seq));
                break;
            }
            let mut payload = vec![0u8; rh.payload_len as usize];
            self.read(at + RECORD as u64, &mut payload)?;
            if !rh.payload_ok(&payload) {
                r.stopped = Some(format!("Record {} at byte {at} is damaged (checksum mismatch).", rh.seq));
                r.damaged.push(rh.seq);
                break;
            }
            if rh.kind == Kind::Chunk {
                r.chunks += 1;
                if chunks {
                    match self.decode_chunk(&rh, &payload, None) {
                        Ok(d) => r.original += d.len() as u64,
                        Err(e) => {
                            r.damaged.push(rh.seq);
                            r.stopped = Some(e);
                            break;
                        }
                    }
                }
                r.chunk_records.push((rh.seq, at, rh.payload_len));
            } else if chunks && rh.kind != Kind::Chunk {
                self.open_payload(&rh, &payload)?;
            }
            root.update(&h);
            r.records += 1;
            r.end = next;
            expect_seq += 1;
            at = next;
            progress(at - started, total);
        }
        r.root = root.finalize();
        Ok(r)
    }
}

#[derive(Debug, Clone)]
pub struct ScanReport {
    pub records: u64,
    pub chunks: u64,
    pub original: u64,
    /// Where the last good record ends.
    pub end: u64,
    pub root: blake3::Hash,
    pub stopped: Option<String>,
    pub damaged: Vec<u64>,
    /// (seq, at, payload length) of each chunk record.
    pub chunk_records: Vec<(u64, u64, u32)>,
}

impl Default for ScanReport {
    fn default() -> Self {
        ScanReport { records: 0, chunks: 0, original: 0, end: 0, root: blake3::hash(b""), stopped: None, damaged: vec![], chunk_records: vec![] }
    }
}

/// Cuts an incomplete archive back to its last good record, so a resumed backup can
/// continue after it. Only unfinished archives are ever cut.
pub fn truncate_partial(a: &Archive, end: u64) -> Result<(), String> {
    if !a.partial {
        return Err("Only an incomplete archive can be cut back.".into());
    }
    let gone = |p: &PartFile| p.start >= end && p.start > 0;
    let cut: Vec<&PartFile> = a.parts.iter().filter(|p| gone(p) || end < p.start + p.len).collect();
    // Nothing is removed unless every file the cut touches can be written.
    for p in &cut {
        OpenOptions::new().write(true).open(&p.path).map_err(|e| format!("{}: {e}", p.path.display()))?;
    }
    // Last first, so that a failure leaves an unbroken run of parts from the first.
    for p in cut.iter().rev() {
        if gone(p) {
            std::fs::remove_file(&p.path).map_err(|e| format!("{}: {e}", p.path.display()))?;
        } else {
            let f = OpenOptions::new().write(true).open(&p.path).map_err(|e| e.to_string())?;
            f.set_len(end - p.start + p.skip).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

impl Writer {
    /// Continues an incomplete archive after its last good record: `end` from a scan,
    /// with the index of the chunks before it. The root hash is rebuilt by the caller's
    /// rescan, so the trailer will cover the old records too.
    pub fn resume(a: Archive, dek: Option<&[u8; 32]>, end: u64, index: Vec<IndexEntry>, final_path: &Path) -> Result<Writer, String> {
        if !a.partial {
            return Err("Only an incomplete archive can be continued.".into());
        }
        truncate_partial(&a, end)?;
        let header = a.header.clone();
        let mut a = Archive::open(&a.parts[0].path)?;
        // Rebuild the root over the records kept.
        let mut root = blake3::Hasher::new();
        let mut at = header.len() as u64;
        let mut records = 0;
        while at < end {
            let mut h = [0u8; RECORD];
            a.read(at, &mut h)?;
            let rh = RecordHeader::decode(&h)?;
            root.update(&h);
            records += 1;
            at += RECORD as u64 + u64::from(rh.payload_len);
        }
        let last = a.parts.pop().unwrap();
        let number = a.parts.len() as u32 + 1;
        let mut paths: Vec<PathBuf> = a.parts.iter().map(|p| p.path.clone()).collect();
        paths.push(last.path.clone());
        let mut file = OpenOptions::new().read(true).write(true).open(&last.path).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        let (folder, base, _) = base_of(&last.path)?;
        remove_stillborn(&folder, &base, number)?;
        let original = index.iter().map(|e| u64::from(e.prelude.length)).sum();
        let watch = crate::disks::DestinationWatch::new(&folder.to_string_lossy());
        Ok(Writer {
            parts: Parts {
                base,
                folder,
                archive_id: header.archive_id,
                split: header.split,
                file,
                watch,
                number,
                in_part: last.len,
                buffer: Vec::with_capacity(WRITE_BUFFER),
                paths,
            },
            keys: dek.map(|d| std::sync::Arc::new(Keys::from_dek(d))),
            header,
            logical: end,
            root,
            index,
            records,
            original,
            final_path: final_path.to_path_buf(),
        })
    }
}
