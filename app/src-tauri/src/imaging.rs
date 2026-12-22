//! Drive imaging and sector viewing. The source drive is only ever opened for reading.
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Raw reads must be aligned; 4096 suits both 512 and 4K sector drives.
pub(crate) const BLOCK: usize = 4096;
pub(crate) const CHUNK: usize = 1 << 20;

#[derive(Serialize, Clone, Default)]
pub struct Progress {
    running: bool,
    /// The drive being copied, so the screen can name it.
    source: u32,
    done: u64,
    total: u64,
    bad_bytes: u64,
    output: String,
    message: String,
}

static JOB: Mutex<Option<Progress>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);

fn job() -> std::sync::MutexGuard<'static, Option<Progress>> {
    JOB.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn read_at<R: Read + Seek>(source: &mut R, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
    source.seek(SeekFrom::Start(offset))?;
    source.read_exact(buffer)
}

/// Copies `total` bytes. A failed chunk is retried block by block; blocks that still
/// fail are written as zeros and reported, so offsets in the image stay correct.
pub(crate) fn copy_image<R: Read + Seek, W: Write>(
    source: &mut R,
    target: &mut W,
    total: u64,
    mut on_progress: impl FnMut(u64, u64),
    mut on_bad: impl FnMut(u64, usize),
    cancelled: impl Fn() -> bool,
) -> std::io::Result<bool> {
    let mut buffer = vec![0u8; CHUNK];
    let (mut done, mut bad) = (0u64, 0u64);
    while done < total {
        if cancelled() {
            return Ok(false);
        }
        let length = (total - done).min(CHUNK as u64) as usize;
        let chunk = &mut buffer[..length];
        if read_at(source, done, chunk).is_err() {
            for (i, block) in chunk.chunks_mut(BLOCK).enumerate() {
                if cancelled() {
                    return Ok(false);
                }
                let offset = done + (i * BLOCK) as u64;
                if read_at(source, offset, block).is_err() {
                    block.fill(0);
                    bad += block.len() as u64;
                    on_bad(offset, block.len());
                }
            }
        }
        target.write_all(chunk)?;
        done += length as u64;
        on_progress(done, bad);
    }
    target.flush()?;
    Ok(true)
}

pub fn open_drive(id: u32) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .open(format!(r"\\.\PhysicalDrive{id}"))
        .map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => "Reading raw sectors needs administrator rights.".into(),
            _ => format!("Could not open the drive: {e}"),
        })
}

fn drive_size(drives: &serde_json::Value, id: u32) -> Result<u64, String> {
    drives
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["id"].as_u64() == Some(id.into()))
        .and_then(|d| d["size"].as_u64())
        .ok_or_else(|| "The source drive is no longer connected.".into())
}

fn check_space(drives: &serde_json::Value, folder: &str, needed: u64) -> Result<(), String> {
    let letter = format!(
        "{}:",
        folder.chars().next().unwrap_or(' ').to_ascii_uppercase()
    );
    let volume = drives
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|d| d["volumes"].as_array().into_iter().flatten())
        .find(|v| v["letter"] == letter.as_str())
        .ok_or_else(|| format!("Cannot read the free space on {letter}"))?;
    let free = volume["free"].as_u64().unwrap_or(0);
    if free < needed {
        return Err(format!(
            "Not enough space on {letter} {} GB needed, {} GB free.",
            needed.div_ceil(1_000_000_000),
            free / 1_000_000_000
        ));
    }
    if volume["fs"] == "FAT32" && needed > u64::from(u32::MAX) {
        return Err(format!(
            "{letter} is FAT32, which cannot hold a file over 4 GB."
        ));
    }
    Ok(())
}

#[tauri::command(async)]
pub fn start_image(source: u32, folder: String) -> Result<(), String> {
    let (real, drives) = crate::recovery::destination(source, &folder)?;
    let total = drive_size(&drives, source)?;
    check_space(&drives, &real, total)?;

    // Hold the lock while setting up, so two imaging jobs cannot start together.
    let mut current = job();
    if current.as_ref().is_some_and(|p| p.running) {
        return Err("An image is already being made.".into());
    }
    let mut drive = open_drive(source)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    let output = format!(r"{}\Dewako_image_{stamp}.img", real.trim_end_matches('\\'));
    let mut image = crate::disks::Watched {
        inner: File::create_new(&output).map_err(|e| format!("Could not create {output}: {e}"))?,
        watch: crate::disks::DestinationWatch::new(&real),
    };
    let mut log = File::create_new(format!("{output}.log")).map_err(|e| e.to_string())?;
    CANCEL.store(false, Ordering::SeqCst);
    *current = Some(Progress {
        running: true,
        source,
        total,
        output,
        ..Progress::default()
    });

    std::thread::spawn(move || {
        let update = |change: &dyn Fn(&mut Progress)| {
            if let Some(p) = job().as_mut() {
                change(p);
            }
        };
        let result = copy_image(
            &mut drive,
            &mut image,
            total,
            |done, bad| update(&|p| (p.done, p.bad_bytes) = (done, bad)),
            |offset, length| {
                let _ = writeln!(log, "{offset} {length}");
            },
            || CANCEL.load(Ordering::SeqCst),
        )
        .and_then(|finished| image.sync_all().map(|()| finished));
        update(&|p| {
            p.running = false;
            p.message = match &result {
                Ok(true) if p.bad_bytes == 0 => "Finished with no read errors.".into(),
                Ok(true) => "Finished. Unreadable areas are zeros; see the .log file.".into(),
                Ok(false) => "Cancelled. The image is incomplete.".into(),
                Err(e) => format!("Stopped: {e}"),
            };
        });
    });
    Ok(())
}

#[tauri::command]
pub fn image_status() -> Option<Progress> {
    job().clone()
}

#[tauri::command]
pub fn cancel_image() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// Returns the 512 bytes of one sector.
#[tauri::command(async)]
pub fn read_sector(source: u32, sector: u64) -> Result<Vec<u8>, String> {
    let offset = sector
        .checked_mul(512)
        .ok_or("Sector number is too large.")?;
    let aligned = offset - offset % BLOCK as u64;
    let mut block = vec![0u8; BLOCK];
    read_at(&mut open_drive(source)?, aligned, &mut block)
        .map_err(|e| format!("Sector {sector} could not be read: {e}"))?;
    let start = (offset - aligned) as usize;
    Ok(block[start..start + 512].to_vec())
}

#[cfg(windows)]
#[link(name = "shell32")]
unsafe extern "system" {
    safe fn IsUserAnAdmin() -> i32;
}

/// Whether the app already runs with administrator rights.
#[tauri::command]
pub fn is_admin() -> bool {
    #[cfg(windows)]
    return IsUserAnAdmin() != 0;
    #[cfg(not(windows))]
    false
}

/// Reopens the app with an administrator prompt, then closes this copy.
#[tauri::command(async)]
pub fn restart_as_admin(app: tauri::AppHandle) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let folder = exe
        .parent()
        .ok_or("No app folder")?
        .to_string_lossy()
        .into_owned();
    crate::recovery::run_elevated(&exe, "", &folder)?;
    app.exit(0);
    Ok(())
}

// ---- Surface map: the same read-only access, timing reads instead of copying. ----

const CELLS: usize = 1000;
/// A 1 MiB read slower than this counts as slow, even with a seek included.
const SLOW: Duration = Duration::from_millis(200);
const UNREAD: u8 = 0;
const GOOD: u8 = 1;
const SLOW_CELL: u8 = 2;
const BAD: u8 = 3;

#[derive(Serialize, Clone, Default)]
pub struct Surface {
    running: bool,
    source: u32,
    full: bool,
    scanned: usize,
    states: Vec<u8>,
    speeds: Vec<f64>,
    message: String,
}

static SURFACE: Mutex<Option<Surface>> = Mutex::new(None);
static STOP: AtomicBool = AtomicBool::new(false);

fn surface() -> std::sync::MutexGuard<'static, Option<Surface>> {
    SURFACE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn classify(failed: bool, slowest: Duration) -> u8 {
    if failed {
        BAD
    } else if slowest >= SLOW {
        SLOW_CELL
    } else {
        GOOD
    }
}

/// Splits the drive into cells. A quick scan reads one chunk per cell; a full scan
/// reads all of it. Reports each cell's state and MB/s.
fn scan<R: Read + Seek>(
    source: &mut R,
    total: u64,
    full: bool,
    mut on_cell: impl FnMut(usize, u8, f64),
    cancelled: impl Fn() -> bool,
) -> bool {
    let blocks = total / BLOCK as u64;
    let mut buffer = vec![0u8; CHUNK];
    for cell in 0..CELLS {
        // Cell edges are block aligned, as raw reads require.
        let start = blocks * cell as u64 / CELLS as u64 * BLOCK as u64;
        let end = blocks * (cell as u64 + 1) / CELLS as u64 * BLOCK as u64;
        let stop = if full {
            end
        } else {
            end.min(start + CHUNK as u64)
        };
        let (mut offset, mut bytes) = (start, 0u64);
        let (mut spent, mut slowest, mut failed) = (Duration::ZERO, Duration::ZERO, false);
        while offset < stop {
            if cancelled() {
                return false;
            }
            let length = (stop - offset).min(CHUNK as u64) as usize;
            let began = Instant::now();
            match read_at(source, offset, &mut buffer[..length]) {
                Ok(()) => bytes += length as u64,
                Err(_) => failed = true,
            }
            let took = began.elapsed();
            spent += took;
            slowest = slowest.max(took);
            offset += length as u64;
        }
        let speed = bytes as f64 / 1e6 / spent.as_secs_f64().max(1e-6);
        let state = if start == stop {
            UNREAD
        } else {
            classify(failed, slowest)
        };
        on_cell(cell, state, speed);
    }
    true
}

#[tauri::command(async)]
pub fn start_surface(source: u32, full: bool) -> Result<(), String> {
    let total = drive_size(&crate::list_drives()?, source)?;
    let mut current = surface();
    if current.as_ref().is_some_and(|s| s.running) {
        return Err("A surface scan is already running.".into());
    }
    let mut drive = open_drive(source)?;
    STOP.store(false, Ordering::SeqCst);
    *current = Some(Surface {
        running: true,
        source,
        full,
        states: vec![UNREAD; CELLS],
        speeds: vec![0.0; CELLS],
        ..Surface::default()
    });
    std::thread::spawn(move || {
        let finished = scan(
            &mut drive,
            total,
            full,
            |cell, state, speed| {
                if let Some(s) = surface().as_mut() {
                    (s.states[cell], s.speeds[cell], s.scanned) = (state, speed, cell + 1);
                }
            },
            || STOP.load(Ordering::SeqCst),
        );
        if let Some(s) = surface().as_mut() {
            s.running = false;
            s.message = if finished {
                "Scan finished."
            } else {
                "Scan cancelled."
            }
            .into();
        }
    });
    Ok(())
}

#[tauri::command]
pub fn surface_status() -> Option<Surface> {
    surface().clone()
}

#[tauri::command]
pub fn cancel_surface() {
    STOP.store(true, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn the_surface_scan_marks_only_the_failing_cell() {
        let total = CELLS * BLOCK * 2;
        let mut source = Faulty {
            data: Cursor::new(vec![0u8; total]),
            bad: (5 * 2 * BLOCK) as u64,
        };
        let mut states = vec![UNREAD; CELLS];
        assert!(scan(
            &mut source,
            total as u64,
            true,
            |c, s, _| states[c] = s,
            || false
        ));
        assert_eq!(states[5], BAD);
        assert_eq!(states.iter().filter(|s| **s == BAD).count(), 1);
        assert!(states.iter().all(|s| *s != UNREAD));
    }

    #[test]
    fn slow_reads_are_classified() {
        assert_eq!(classify(false, Duration::from_millis(10)), GOOD);
        assert_eq!(classify(false, Duration::from_millis(500)), SLOW_CELL);
        assert_eq!(classify(true, Duration::ZERO), BAD);
    }

    /// A drive that fails any read touching `bad`.
    struct Faulty {
        data: Cursor<Vec<u8>>,
        bad: u64,
    }
    impl Read for Faulty {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let start = self.data.position();
            if (start..start + buffer.len() as u64).contains(&self.bad) {
                return Err(std::io::Error::other("bad sector"));
            }
            self.data.read(buffer)
        }
    }
    impl Seek for Faulty {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.data.seek(to)
        }
    }

    #[test]
    fn a_bad_block_is_zeroed_and_everything_else_is_copied() {
        let total = CHUNK + 3 * BLOCK;
        let mut source = Faulty {
            data: Cursor::new(vec![7u8; total]),
            bad: 5000,
        };
        let (mut out, mut bad) = (Vec::new(), Vec::new());
        let finished = copy_image(
            &mut source,
            &mut out,
            total as u64,
            |_, _| {},
            |offset, length| bad.push((offset, length)),
            || false,
        )
        .unwrap();
        assert!(finished);
        assert_eq!(out.len(), total);
        assert_eq!(bad, vec![(4096, 4096)]);
        assert!(out[4096..8192].iter().all(|b| *b == 0));
        assert!(out[..4096].iter().chain(&out[8192..]).all(|b| *b == 7));
    }

    #[test]
    fn cancelling_stops_the_copy() {
        let mut out = Vec::new();
        let mut source = Cursor::new(vec![1u8; BLOCK]);
        let finished = copy_image(
            &mut source,
            &mut out,
            BLOCK as u64,
            |_, _| {},
            |_, _| {},
            || true,
        )
        .unwrap();
        assert!(!finished);
        assert!(out.is_empty());
    }

    #[test]
    fn too_little_space_is_refused() {
        let drives =
            serde_json::json!([{"volumes": [{"letter": "D:", "free": 1000, "fs": "NTFS"}]}]);
        assert!(check_space(&drives, r"D:\x", 500).is_ok());
        assert!(check_space(&drives, r"D:\x", 5000).is_err());
    }
}
