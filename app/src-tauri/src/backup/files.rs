//! File-and-folder archives, and extracting files from any archive safely.
//!
//! Backing up: the selection is walked without following links. A symbolic link or
//! junction (a reparse point) is listed with a note and not followed, so a backup never
//! wanders outside what was picked or loops. Each file is cut into chunks like a disk.
//!
//! Extracting: every name from an archive is untrusted. A name is accepted only if each
//! part of it is an ordinary Windows file name: no "..", no drive letters or roots, no
//! alternate data streams (":"), no reserved device names, no control characters. The
//! result must still lie inside the folder chosen, and nothing extracted is ever run.
use super::capture::Extent;
use super::manifest::FileEntry;
use crate::storage::device::Device;
use std::path::{Component, Path, PathBuf};

/// Chunks of files are marked with this partition number.
pub const FILE_PART: u16 = 0xFFFE;

const REPARSE: u32 = 0x400;

pub struct Collected {
    pub entries: Vec<FileEntry>,
    /// Where each file (by its number) is read from.
    pub sources: Vec<(u64, PathBuf)>,
    pub bytes: u64,
}

fn unix(t: std::io::Result<std::time::SystemTime>) -> i64 {
    t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(windows)]
fn attributes(m: &std::fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes()
}
#[cfg(not(windows))]
fn attributes(_: &std::fs::Metadata) -> u32 {
    0
}

/// Walks the picked files and folders. `read_from` maps a real path to where it is read
/// (a VSS snapshot path, or itself).
pub fn collect(roots: &[PathBuf], read_from: &dyn Fn(&Path) -> PathBuf) -> Result<Collected, String> {
    let mut c = Collected { entries: Vec::new(), sources: Vec::new(), bytes: 0 };
    let mut names = std::collections::HashSet::new();
    for root in roots {
        let name = root.file_name().and_then(|n| n.to_str()).map(str::to_string).unwrap_or_else(|| {
            // A drive root such as D:\ is stored under "D".
            root.to_string_lossy().chars().next().map_or("root".into(), |c| c.to_string())
        });
        let mut top = name.clone();
        let mut k = 2;
        // Windows takes names that differ only in case as one.
        while !names.insert(top.to_lowercase()) {
            top = format!("{name} ({k})");
            k += 1;
        }
        walk(root, &top, read_from, &mut c, 0)?;
    }
    Ok(c)
}

fn walk(path: &Path, rel: &str, read_from: &dyn Fn(&Path) -> PathBuf, c: &mut Collected, depth: usize) -> Result<(), String> {
    let src = read_from(path);
    let n = c.entries.len() as u64;
    let meta = match std::fs::symlink_metadata(&src) {
        Ok(m) => m,
        Err(e) => {
            c.entries.push(FileEntry { n, path: rel.into(), dir: false, size: 0, attributes: 0, modified: 0, created: 0, skipped: Some(format!("could not be read: {e}")) });
            return Ok(());
        }
    };
    let attrs = attributes(&meta);
    let mut entry = FileEntry {
        n,
        path: rel.into(),
        dir: meta.is_dir(),
        size: if meta.is_file() { meta.len() } else { 0 },
        attributes: attrs,
        modified: unix(meta.modified()),
        created: unix(meta.created()),
        skipped: None,
    };
    if attrs & REPARSE != 0 && depth > 0 {
        entry.skipped = Some("a link (reparse point): not followed, its target is not in the archive".into());
        entry.size = 0;
        c.entries.push(entry);
        return Ok(());
    }
    if meta.is_file() {
        c.bytes += entry.size;
        c.sources.push((n, src));
        c.entries.push(entry);
        return Ok(());
    }
    c.entries.push(entry);
    if depth > 256 {
        return Err("Folders are nested too deeply.".into());
    }
    let mut children: Vec<_> = match std::fs::read_dir(&src) {
        Ok(r) => r.filter_map(Result::ok).collect(),
        Err(e) => {
            c.entries.last_mut().unwrap().skipped = Some(format!("its contents could not be listed: {e}"));
            return Ok(());
        }
    };
    children.sort_by_key(|d| d.file_name());
    for d in children {
        let child_name = d.file_name().to_string_lossy().to_string();
        // Walk the real path (the snapshot mapping is applied again below it).
        walk(&path.join(&child_name), &format!("{rel}/{child_name}"), read_from, c, depth + 1)?;
    }
    Ok(())
}

/// The extents for a file archive: one per file, split later into chunks.
pub fn extents(c: &Collected) -> Vec<Extent> {
    c.entries
        .iter()
        .filter(|e| !e.dir && e.skipped.is_none() && e.size > 0)
        .map(|e| Extent { offset: e.n, length: e.size, part: FILE_PART, source: e.n as usize + 1, source_offset: 0 })
        .collect()
}

/// A file read like a device, for the capture pipeline.
pub struct FileDev {
    file: std::fs::File,
    len: u64,
}

impl FileDev {
    pub fn open(path: &Path) -> Result<FileDev, String> {
        let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        Ok(FileDev { file, len })
    }
}

impl Device for FileDev {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let mut done = 0;
            while done < buf.len() {
                let n = self.file.seek_read(&mut buf[done..], offset + done as u64)?;
                if n == 0 {
                    return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the file got shorter while it was read"));
                }
                done += n;
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::FileExt;
            self.file.read_exact_at(buf, offset)
        }
    }
    fn write_at(&self, _: u64, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::PermissionDenied.into())
    }
    fn flush(&self) -> std::io::Result<()> {
        Ok(())
    }
    fn len(&self) -> u64 {
        self.len
    }
    fn sector(&self) -> u64 {
        512
    }
}

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5",
    "LPT6", "LPT7", "LPT8", "LPT9",
];

/// `dest` joined with an archive's '/'-separated name, or an error if the name could
/// reach outside `dest` or is not a plain file name.
pub fn safe_join(dest: &Path, name: &str) -> Result<PathBuf, String> {
    let bad = || format!("Refused an unsafe name in the archive: {name:?}");
    if name.is_empty() || name.len() > 4096 {
        return Err(bad());
    }
    let mut out = dest.to_path_buf();
    for part in name.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.len() > 255 {
            return Err(bad());
        }
        if part.chars().any(|c| c < ' ' || "<>:\"\\|?*".contains(c)) || part.ends_with('.') || part.ends_with(' ') {
            return Err(bad());
        }
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        if RESERVED.contains(&stem.as_str()) {
            return Err(bad());
        }
        let p = Path::new(part);
        if p.components().count() != 1 || !matches!(p.components().next(), Some(Component::Normal(_))) {
            return Err(bad());
        }
        out.push(part);
    }
    if !out.starts_with(dest) {
        return Err(bad());
    }
    Ok(out)
}

#[derive(Debug, Default, serde::Serialize, Clone)]
pub struct Extracted {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    pub skipped: Vec<String>,
}

/// Extracts the entries whose names are `wanted` or lie under them (all if empty) from
/// a file archive into `dest`. Each chunk is authenticated and hash-checked first; a
/// file is written under a temporary name and renamed only when complete.
pub fn extract(
    a: &mut super::archive::Archive,
    entries: &[FileEntry],
    index: &[super::format::IndexEntry],
    wanted: &[String],
    dest: &Path,
    overwrite: bool,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Extracted, String> {
    use std::io::Write;
    let picked = |p: &str| wanted.is_empty() || wanted.iter().any(|w| p == w || p.starts_with(&format!("{w}/")));
    let chosen: Vec<&FileEntry> = entries.iter().filter(|e| picked(&e.path)).collect();
    let total: u64 = chosen.iter().map(|e| e.size).sum();
    let mut by_file: std::collections::HashMap<u64, Vec<&super::format::IndexEntry>> = Default::default();
    for e in index.iter().filter(|e| e.prelude.part == FILE_PART) {
        by_file.entry(e.prelude.source).or_default().push(e);
    }
    let mut r = Extracted::default();
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for e in chosen {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("Cancelled.".into());
        }
        let target = match safe_join(dest, &e.path) {
            Ok(t) => t,
            Err(m) => {
                r.skipped.push(m);
                continue;
            }
        };
        if let Some(why) = &e.skipped {
            r.skipped.push(format!("{}: {why}", e.path));
            continue;
        }
        if e.dir {
            std::fs::create_dir_all(&target).map_err(|x| format!("{}: {x}", target.display()))?;
            r.folders += 1;
            continue;
        }
        if target.exists() && !overwrite {
            r.skipped.push(format!("{}: already exists (not overwritten)", e.path));
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|x| x.to_string())?;
        }
        let tmp = target.with_file_name(format!("{}.dsb-extract", target.file_name().unwrap().to_string_lossy()));
        let mut f = std::fs::File::create(&tmp).map_err(|x| format!("{}: {x}", tmp.display()))?;
        let mut chunks = by_file.get(&e.n).cloned().unwrap_or_default();
        chunks.sort_by_key(|c| c.prelude.object_offset);
        let mut expect = 0u64;
        for c in chunks {
            if c.prelude.object_offset != expect {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("{}: the archive is missing part of this file.", e.path));
            }
            let data = a.read_chunk(c)?;
            f.write_all(&data).map_err(|x| x.to_string())?;
            expect += data.len() as u64;
            r.bytes += data.len() as u64;
            progress(r.bytes, total);
        }
        if expect != e.size {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: the archive holds {expect} of its {} bytes.", e.path, e.size));
        }
        f.sync_all().map_err(|x| x.to_string())?;
        if e.modified > 0 {
            let _ = f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(e.modified as u64));
        }
        drop(f);
        if overwrite && target.exists() {
            std::fs::remove_file(&target).map_err(|x| x.to_string())?;
        }
        std::fs::rename(&tmp, &target).map_err(|x| x.to_string())?;
        r.files += 1;
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_names_are_refused() {
        let d = Path::new(r"C:\out");
        assert_eq!(safe_join(d, "a/b.txt").unwrap(), Path::new(r"C:\out\a\b.txt"));
        for bad in [
            "../x", "a/../../x", "/x", "a//b", "C:/x", "C:x", "a/b:stream", "x\\..\\y", "CON", "a/nul.txt", "a/b.", "a/b ", "a\u{1}b", "",
            "\\\\server\\share\\x", ".", "a/./b",
        ] {
            assert!(safe_join(d, bad).is_err(), "{bad:?}");
        }
    }
}
