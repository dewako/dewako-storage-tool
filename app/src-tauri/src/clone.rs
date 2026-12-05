//! Drive-to-drive cloning, sector by sector. Everything on the target disk is
//! overwritten, so each request is checked against a freshly read disk layout and the
//! target is taken offline before the first write.
use crate::imaging::{BLOCK, CHUNK, copy_image, open_drive, read_at};
use serde::Serialize;
use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Serialize, Clone, Default)]
pub struct Progress {
    running: bool,
    /// "Copying", "Verifying" or "Finishing".
    phase: String,
    source: u32,
    target: u32,
    done: u64,
    total: u64,
    bad_bytes: u64,
    mismatched: u64,
    message: String,
}

static JOB: Mutex<Option<Progress>> = Mutex::new(None);
static CANCEL: AtomicBool = AtomicBool::new(false);

fn job() -> std::sync::MutexGuard<'static, Option<Progress>> {
    JOB.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, PartialEq)]
struct Pair {
    /// The source's Windows id when it can be taken offline during the copy, so its
    /// volumes cannot change underneath it. The Windows disk itself has to stay online.
    freeze: Option<String>,
    source_size: u64,
    target_size: u64,
    sector: u64,
}

/// Checks that `target` may receive a copy of `source`, using the layout from
/// `partition::disk_layout`.
fn check_pair(
    layout: &Value,
    source: u32,
    target: u32,
    target_id: &str,
    confirm: &str,
) -> Result<Pair, String> {
    let disk = |n: u32| {
        layout
            .as_array()
            .into_iter()
            .flatten()
            .find(|d| d["number"].as_u64() == Some(n.into()))
    };
    let src = disk(source).ok_or("The source drive is no longer connected.")?;
    let dst = disk(target).ok_or("The target drive is no longer connected.")?;
    if source == target {
        return Err("Choose a different drive as the target.".into());
    }
    if target_id.is_empty() || dst["id"] != target_id {
        return Err("The target disk changed. Refresh and try again.".into());
    }
    if dst["system"].as_bool() != Some(false) {
        return Err("The target holds Windows or the boot files, so it is locked.".into());
    }
    if dst["readonly"].as_bool() != Some(false) {
        return Err("The target disk is read-only.".into());
    }
    let size = |d: &Value| d["size"].as_u64().filter(|s| *s > 0);
    let (Some(source_size), Some(target_size)) = (size(src), size(dst)) else {
        return Err("The disk sizes could not be read.".into());
    };
    let (a, b) = (src["sector"].as_u64(), dst["sector"].as_u64());
    let sector = match (a, b) {
        (Some(a), Some(b)) if a == b && [512, 4096].contains(&a) => a,
        (Some(a), Some(b)) => {
            return Err(format!(
                "The drives use different sector sizes ({a} and {b} bytes), so the copied partition table would point to the wrong places."
            ));
        }
        _ => return Err("The sector sizes could not be read.".into()),
    };
    if source_size % sector != 0 || target_size % sector != 0 {
        return Err("A disk size is not a whole number of sectors.".into());
    }
    if target_size < source_size {
        return Err(format!(
            "The target ({} GB) is smaller than the source ({} GB). A sector copy needs a target at least as large.",
            target_size / 1_000_000_000,
            source_size.div_ceil(1_000_000_000)
        ));
    }
    if !confirm.trim().eq_ignore_ascii_case("erase") {
        return Err("Type ERASE to confirm.".into());
    }
    let freeze = match (src["system"].as_bool(), src["id"].as_str()) {
        (Some(false), Some(id)) if !id.is_empty() => Some(id.to_string()),
        _ => None,
    };
    Ok(Pair {
        freeze,
        source_size,
        target_size,
        sector,
    })
}

/// Compares the first `total` bytes of both disks. Areas the source cannot read are
/// skipped, since the copy wrote zeros there. Returns None if cancelled, otherwise the
/// number of bytes that differ.
fn verify<S: Read + Seek, T: Read + Seek>(
    source: &mut S,
    target: &mut T,
    total: u64,
    mut on_progress: impl FnMut(u64, u64),
    cancelled: impl Fn() -> bool,
) -> std::io::Result<Option<u64>> {
    let (mut a, mut b) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    let (mut done, mut differ) = (0u64, 0u64);
    let count = |x: &[u8], y: &[u8]| x.iter().zip(y).filter(|(p, q)| p != q).count() as u64;
    while done < total {
        if cancelled() {
            return Ok(None);
        }
        let length = (total - done).min(CHUNK as u64) as usize;
        let (ours, theirs) = (&mut a[..length], &mut b[..length]);
        read_at(target, done, theirs)?;
        if read_at(source, done, ours).is_ok() {
            differ += count(ours, theirs);
        } else {
            for (i, (block, copy)) in ours.chunks_mut(BLOCK).zip(theirs.chunks(BLOCK)).enumerate() {
                if read_at(source, done + (i * BLOCK) as u64, block).is_ok() {
                    differ += count(block, copy);
                }
            }
        }
        done += length as u64;
        on_progress(done, differ);
    }
    Ok(Some(differ))
}

// ---- Partition table fix-ups, done on the target after the copy. ----

const GPT_SIGNATURE: &[u8] = b"EFI PART";

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap_or_default())
}
fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or_default())
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn write_at<T: Write + Seek>(disk: &mut T, offset: u64, data: &[u8]) -> std::io::Result<()> {
    disk.seek(SeekFrom::Start(offset))?;
    disk.write_all(data)
}

/// A random version 4 GUID, in the byte order GPT stores it.
fn random_guid() -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut hash = Sha256::new();
    hash.update(now.to_le_bytes());
    hash.update(std::process::id().to_le_bytes());
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    hash.update(CALLS.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let digest = hash.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    id[7] = (id[7] & 0x0F) | 0x40;
    id[8] = (id[8] & 0x3F) | 0x80;
    id
}

/// What `finish` did, for the closing message.
#[derive(Debug, PartialEq)]
enum Table {
    Gpt,
    Mbr,
    /// No partition table that could be checked, so nothing was changed.
    Unknown,
}

/// Puts the GPT backup header and partition entries at the real end of the target
/// (they were copied to where the source disk ended), refreshes the protective MBR,
/// and optionally gives the disk a new ID so Windows can keep both disks online.
fn finish<T: Read + Write + Seek>(
    disk: &mut T,
    sector: u64,
    target_size: u64,
    new_id: Option<[u8; 16]>,
) -> std::io::Result<Table> {
    let ss = sector as usize;
    let mut mbr = vec![0u8; ss];
    read_at(disk, 0, &mut mbr)?;
    let mut primary = vec![0u8; ss];
    read_at(disk, sector, &mut primary)?;

    let header_size = le32(&primary, 12) as usize;
    let sealed = |h: &[u8]| {
        let mut copy = h[..header_size].to_vec();
        copy[16..20].fill(0);
        crc32(&copy) == le32(h, 16)
    };
    if &primary[..8] != GPT_SIGNATURE || !(92..=ss).contains(&header_size) || !sealed(&primary) {
        // Not GPT. A classic MBR disk needs no move, only a new signature if asked.
        if mbr[510..512] != [0x55, 0xAA] {
            return Ok(Table::Unknown);
        }
        if let Some(id) = new_id {
            let signature = le32(&id, 0).max(1);
            put32(&mut mbr, 440, signature);
            write_at(disk, 0, &mbr)?;
        }
        disk.flush()?;
        return Ok(Table::Mbr);
    }

    let entries_lba = le64(&primary, 72);
    let entry_bytes = u64::from(le32(&primary, 80)) * u64::from(le32(&primary, 84));
    if entry_bytes == 0 || entry_bytes > 1 << 20 {
        return Ok(Table::Unknown);
    }
    let entry_sectors = entry_bytes.div_ceil(sector);
    let mut entries = vec![0u8; (entry_sectors * sector) as usize];
    read_at(disk, entries_lba * sector, &mut entries)?;
    if crc32(&entries[..entry_bytes as usize]) != le32(&primary, 88) {
        return Ok(Table::Unknown);
    }

    let last = target_size / sector - 1;
    let old_backup = le64(&primary, 32);
    let backup_entries = last - entry_sectors;
    put64(&mut primary, 32, last);
    put64(&mut primary, 48, backup_entries - 1);
    if let Some(id) = new_id {
        primary[56..72].copy_from_slice(&id);
        // Windows names a GPT volume by its partition GUID; while two match, only one
        // of them gets a drive letter. So each partition in use gets a new one too.
        let size = le32(&primary, 84) as usize;
        for entry in entries[..entry_bytes as usize].chunks_mut(size) {
            if entry[..16].iter().any(|b| *b != 0) {
                entry[16..32].copy_from_slice(&random_guid());
            }
        }
        put32(&mut primary, 88, crc32(&entries[..entry_bytes as usize]));
    }
    let mut backup = primary.clone();
    put64(&mut backup, 24, last);
    put64(&mut backup, 32, 1);
    put64(&mut backup, 72, backup_entries);
    for header in [&mut primary, &mut backup] {
        header[16..20].fill(0);
        let crc = crc32(&header[..header_size]);
        put32(header, 16, crc);
    }

    // A stale backup header in the middle of the disk would confuse repair tools.
    if old_backup != last && old_backup > 1 && old_backup < last {
        write_at(disk, old_backup * sector, &vec![0u8; ss])?;
    }
    write_at(disk, entries_lba * sector, &entries)?;
    write_at(disk, backup_entries * sector, &entries)?;
    write_at(disk, last * sector, &backup)?;
    write_at(disk, sector, &primary)?;
    // The protective MBR entry covers the whole disk, up to the 32-bit limit.
    if mbr[450] == 0xEE {
        put32(&mut mbr, 446 + 12, last.min(u64::from(u32::MAX)) as u32);
        write_at(disk, 0, &mbr)?;
    }
    disk.flush()?;
    Ok(Table::Gpt)
}

// ---- Windows side ----

fn open_target(id: u32) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!(r"\\.\PhysicalDrive{id}"))
        .map_err(|e| match e.kind() {
            ErrorKind::PermissionDenied => "Writing to a disk needs administrator rights.".into(),
            _ => format!("Could not open the target disk: {e}"),
        })
}

/// Takes the target offline, so Windows unmounts its volumes and lets raw writes through.
fn take_offline(target: u32, id: &str) -> Result<(), String> {
    let script = format!(
        "{}\nSet-Disk -Number $d.Number -IsOffline $true",
        crate::partition::GUARD
    );
    let env = [
        ("P_DISK", target.to_string()),
        ("P_ID", id.to_string()),
        ("P_PART", String::new()),
    ];
    let out = crate::partition::powershell(&script, &env)?;
    if out.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&out.stderr);
    Err(format!(
        "Could not take the target offline: {} (This needs administrator rights.)",
        error.lines().next().unwrap_or("unknown error")
    ))
}

/// Brings the target back online. Windows refuses while another disk has the same ID.
fn bring_online(target: u32) -> bool {
    let script = "$ErrorActionPreference = 'Stop'\n\
        $d = Get-Disk -Number ([int]$env:P_DISK)\n\
        if ($d.IsBoot -or $d.IsSystem) { throw 'locked' }\n\
        Update-Disk -Number $d.Number\n\
        Set-Disk -Number $d.Number -IsOffline $false";
    crate::partition::powershell(script, &[("P_DISK", target.to_string())])
        .is_ok_and(|out| out.status.success())
}

#[tauri::command(async)]
pub fn start_clone(
    source: u32,
    target: u32,
    target_id: String,
    confirm: String,
    new_id: bool,
    verify: bool,
) -> Result<(), String> {
    let layout = crate::partition::disk_layout()?;
    let pair = check_pair(&layout, source, target, &target_id, &confirm)?;

    // Hold the lock while setting up, so two clones cannot start together.
    let mut current = job();
    if current.as_ref().is_some_and(|p| p.running) {
        return Err("A clone is already running.".into());
    }
    if let Some(id) = &pair.freeze {
        take_offline(source, id)?;
    }
    let setup = take_offline(target, &target_id)
        .and_then(|()| Ok((open_drive(source)?, open_target(target)?)));
    let (mut src, mut dst) = match setup {
        Ok(handles) => handles,
        Err(e) => {
            if pair.freeze.is_some() {
                bring_online(source);
            }
            bring_online(target);
            return Err(e);
        }
    };
    CANCEL.store(false, Ordering::SeqCst);
    *current = Some(Progress {
        running: true,
        phase: "Copying".into(),
        source,
        target,
        total: pair.source_size,
        ..Progress::default()
    });
    drop(current);

    std::thread::spawn(move || {
        let update = |change: &dyn Fn(&mut Progress)| {
            if let Some(p) = job().as_mut() {
                change(p);
            }
        };
        let cancelled = || CANCEL.load(Ordering::SeqCst);
        let result = (|| -> std::io::Result<String> {
            let copied = copy_image(
                &mut src,
                &mut dst,
                pair.source_size,
                |done, bad| update(&|p| (p.done, p.bad_bytes) = (done, bad)),
                |_, _| {},
                cancelled,
            )?;
            if !copied {
                return Ok("Cancelled. The target is incomplete and will not open correctly.".into());
            }
            dst.sync_all()?;

            let mut note = String::new();
            if verify {
                update(&|p| (p.phase, p.done) = ("Verifying".into(), 0));
                let checked = self::verify(
                    &mut src,
                    &mut dst,
                    pair.source_size,
                    |done, differ| update(&|p| (p.done, p.mismatched) = (done, differ)),
                    cancelled,
                )?;
                note = match checked {
                    None => " Verification was cancelled.".into(),
                    Some(0) => " Verified: the copy matches the source.".into(),
                    Some(n) => format!(" Verification found {n} bytes that differ."),
                };
            }

            update(&|p| p.phase = "Finishing".into());
            let id = new_id.then(random_guid);
            let table = finish(&mut dst, pair.sector, pair.target_size, id)?;
            dst.sync_all()?;
            let table = match table {
                Table::Gpt if pair.target_size > pair.source_size => {
                    " The GPT backup table was moved to the end of the larger disk."
                }
                Table::Unknown => " No partition table was recognised, so it was copied as is.",
                _ => "",
            };
            Ok(format!("Finished.{note}{table}"))
        })();
        drop((src, dst));
        // The source first: with an unchanged ID, Windows then keeps the copy offline.
        if pair.freeze.is_some() {
            bring_online(source);
        }
        let online = bring_online(target);
        update(&|p| {
            p.running = false;
            let mut message = match &result {
                Ok(text) => text.clone(),
                Err(e) => format!("Stopped: {e}. The target is incomplete."),
            };
            if p.bad_bytes > 0 {
                message.push_str(&format!(
                    " {} bytes could not be read from the source and were written as zeros.",
                    p.bad_bytes
                ));
            }
            if !online {
                message.push_str(
                    " Windows kept the target offline, usually because the original disk with the same ID is still connected. Unplug one of them, or bring it online in Disk Management.",
                );
            }
            p.message = message;
        });
    });
    Ok(())
}

#[tauri::command]
pub fn clone_status() -> Option<Progress> {
    job().clone()
}

#[tauri::command]
pub fn cancel_clone() {
    CANCEL.store(true, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;

    const SS: u64 = 512;

    fn layout() -> Value {
        json!([
            {"number": 0, "id": "SYS", "size": 1000 * SS, "sector": 512, "system": true, "readonly": false},
            {"number": 1, "id": "SRC", "size": 1000 * SS, "sector": 512, "system": false, "readonly": false},
            {"number": 2, "id": "BIG", "size": 2000 * SS, "sector": 512, "system": false, "readonly": false},
            {"number": 3, "id": "SMALL", "size": 999 * SS, "sector": 512, "system": false, "readonly": false},
            {"number": 4, "id": "4K", "size": 2000 * 4096, "sector": 4096, "system": false, "readonly": false},
            {"number": 5, "id": "RO", "size": 2000 * SS, "sector": 512, "system": false, "readonly": true}
        ])
    }

    #[test]
    fn only_a_safe_large_enough_target_is_accepted() {
        let l = layout();
        assert_eq!(
            check_pair(&l, 1, 2, "BIG", "erase"),
            Ok(Pair { freeze: Some("SRC".into()), source_size: 1000 * SS, target_size: 2000 * SS, sector: 512 })
        );
        // The Windows disk can be the source, staying online, but never the target.
        assert_eq!(check_pair(&l, 0, 2, "BIG", "ERASE").unwrap().freeze, None);
        assert!(check_pair(&l, 1, 0, "SYS", "ERASE").is_err());
        assert!(check_pair(&l, 1, 1, "SRC", "ERASE").is_err());
        assert!(check_pair(&l, 1, 3, "SMALL", "ERASE").is_err());
        assert!(check_pair(&l, 1, 4, "4K", "ERASE").is_err());
        assert!(check_pair(&l, 1, 5, "RO", "ERASE").is_err());
        assert!(check_pair(&l, 1, 2, "SMALL", "ERASE").is_err());
        assert!(check_pair(&l, 1, 2, "BIG", "yes").is_err());
        assert!(check_pair(&l, 1, 9, "BIG", "ERASE").is_err());
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    const ENTRIES: u64 = 32; // 128 entries of 128 bytes

    /// A small GPT disk with one partition filled with 0xAB.
    fn gpt_disk(sectors: u64) -> Vec<u8> {
        let mut disk = vec![0u8; (sectors * SS) as usize];
        let last = sectors - 1;
        disk[450] = 0xEE;
        put32(&mut disk, 446 + 12, (last) as u32);
        disk[510..512].copy_from_slice(&[0x55, 0xAA]);

        let mut entries = vec![0u8; (ENTRIES * SS) as usize];
        entries[..16].fill(0x11); // type
        entries[16..32].fill(0x22); // unique id
        put64(&mut entries, 32, 34);
        put64(&mut entries, 40, 60);
        let at = |lba: u64| (lba * SS) as usize;
        disk[at(34)..at(61)].fill(0xAB);

        let mut header = vec![0u8; SS as usize];
        header[..8].copy_from_slice(GPT_SIGNATURE);
        put32(&mut header, 8, 0x0001_0000);
        put32(&mut header, 12, 92);
        put64(&mut header, 24, 1);
        put64(&mut header, 32, last);
        put64(&mut header, 40, 34);
        put64(&mut header, 48, last - ENTRIES - 1);
        header[56..72].fill(0x33);
        put64(&mut header, 72, 2);
        put32(&mut header, 80, 128);
        put32(&mut header, 84, 128);
        put32(&mut header, 88, crc32(&entries));
        let mut backup = header.clone();
        put64(&mut backup, 24, last);
        put64(&mut backup, 32, 1);
        put64(&mut backup, 72, last - ENTRIES);
        for h in [&mut header, &mut backup] {
            let crc = crc32(&h[..92]);
            put32(h, 16, crc);
        }
        disk[at(1)..at(2)].copy_from_slice(&header);
        disk[at(2)..at(2 + ENTRIES)].copy_from_slice(&entries);
        disk[at(last - ENTRIES)..at(last)].copy_from_slice(&entries);
        disk[at(last)..].copy_from_slice(&backup);
        disk
    }

    fn header_at(disk: &[u8], lba: u64) -> &[u8] {
        let h = &disk[(lba * SS) as usize..((lba + 1) * SS) as usize];
        let mut copy = h[..92].to_vec();
        copy[16..20].fill(0);
        assert_eq!(&h[..8], GPT_SIGNATURE, "no header at LBA {lba}");
        assert_eq!(crc32(&copy), le32(h, 16), "bad header CRC at LBA {lba}");
        h
    }

    fn clone_to(source: &[u8], target_sectors: u64, new_id: Option<[u8; 16]>) -> Vec<u8> {
        let mut src = Cursor::new(source.to_vec());
        let mut dst = Cursor::new(vec![0xEEu8; (target_sectors * SS) as usize]);
        let total = source.len() as u64;
        assert!(copy_image(&mut src, &mut dst, total, |_, _| {}, |_, _| {}, || false).unwrap());
        assert_eq!(verify(&mut src, &mut dst, total, |_, _| {}, || false).unwrap(), Some(0));
        assert_eq!(finish(&mut dst, SS, target_sectors * SS, new_id).unwrap(), Table::Gpt);
        dst.into_inner()
    }

    #[test]
    fn a_gpt_clone_to_a_larger_disk_moves_the_backup_table() {
        let source = gpt_disk(100);
        let disk = clone_to(&source, 200, Some([0x44; 16]));
        let primary = header_at(&disk, 1);
        let backup = header_at(&disk, 199);
        assert_eq!(le64(primary, 32), 199);
        assert_eq!(le64(primary, 48), 199 - ENTRIES - 1);
        assert_eq!(le64(backup, 24), 199);
        assert_eq!(le64(backup, 32), 1);
        assert_eq!(le64(backup, 72), 199 - ENTRIES);
        assert_eq!(&primary[56..72], &[0x44; 16]);
        assert_eq!(&backup[56..72], &[0x44; 16]);
        let entries = |lba: u64| &disk[(lba * SS) as usize..((lba + ENTRIES) * SS) as usize];
        assert_eq!(entries(2), entries(199 - ENTRIES));
        assert_eq!(crc32(entries(2)), le32(primary, 88));
        // The partition keeps its type and extent but gets a new unique GUID.
        let (old, new) = (&source[2 * SS as usize..], entries(2));
        assert_eq!(new[..16], old[..16]);
        assert_ne!(new[16..32], old[16..32]);
        assert_eq!(new[32..128], old[32..128]);
        assert!(new[128..].iter().all(|b| *b == 0));
        // The old backup header is gone, the data is intact, the MBR covers the disk.
        assert!(disk[99 * SS as usize..100 * SS as usize].iter().all(|b| *b == 0));
        assert!(disk[34 * SS as usize..61 * SS as usize].iter().all(|b| *b == 0xAB));
        assert_eq!(le32(&disk, 446 + 12), 199);
    }

    #[test]
    fn a_same_size_clone_keeps_the_table_and_id() {
        let source = gpt_disk(100);
        let disk = clone_to(&source, 100, None);
        assert_eq!(disk, source);
    }

    #[test]
    fn an_mbr_disk_only_gets_a_new_signature() {
        let mut source = vec![0u8; 100 * SS as usize];
        source[510..512].copy_from_slice(&[0x55, 0xAA]);
        put32(&mut source, 440, 0x1234_5678);
        let mut dst = Cursor::new(source.clone());
        assert_eq!(finish(&mut dst, SS, 100 * SS, Some([9; 16])).unwrap(), Table::Mbr);
        let disk = dst.into_inner();
        assert_eq!(le32(&disk, 440), 0x0909_0909);
        assert_eq!(disk[..440], source[..440]);
    }

    #[test]
    fn a_blank_disk_is_left_alone() {
        let mut dst = Cursor::new(vec![0u8; 100 * SS as usize]);
        assert_eq!(finish(&mut dst, SS, 100 * SS, Some([9; 16])).unwrap(), Table::Unknown);
        assert!(dst.into_inner().iter().all(|b| *b == 0));
    }

    /// Clones real disks, start to finish. Run elevated, on spare or virtual disks only:
    /// set DEWAKO_CLONE_SOURCE and DEWAKO_CLONE_TARGET to disk numbers, then
    /// `cargo test real_disk_clone -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_disk_clone() {
        let number = |name: &str| std::env::var(name).expect(name).parse::<u32>().unwrap();
        let (source, target) = (number("DEWAKO_CLONE_SOURCE"), number("DEWAKO_CLONE_TARGET"));
        let layout = crate::partition::disk_layout().unwrap();
        let id = layout
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["number"].as_u64() == Some(target.into()))
            .and_then(|d| d["id"].as_str())
            .unwrap()
            .to_string();
        start_clone(source, target, id, "ERASE".into(), true, true).unwrap();
        let (clock, mut phase) = (std::time::Instant::now(), String::new());
        while let Some(p) = clone_status().filter(|p| p.running) {
            if p.phase != phase {
                println!("{:>6.1}s {}", clock.elapsed().as_secs_f64(), p.phase);
                phase = p.phase;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        println!("{:>6.1}s done", clock.elapsed().as_secs_f64());
        let p = clone_status().unwrap();
        println!("{}", p.message);
        assert_eq!(p.done, p.total);
        assert_eq!((p.bad_bytes, p.mismatched), (0, 0));
        assert!(p.message.starts_with("Finished."));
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
    fn verify_counts_differences_and_skips_unreadable_source_blocks() {
        let total = CHUNK + 2 * BLOCK;
        let mut target = Cursor::new(vec![5u8; total]);
        let mut good = Cursor::new(vec![5u8; total]);
        assert_eq!(verify(&mut good, &mut target, total as u64, |_, _| {}, || false).unwrap(), Some(0));
        target.get_mut()[CHUNK + 10] = 6;
        assert_eq!(verify(&mut good, &mut target, total as u64, |_, _| {}, || false).unwrap(), Some(1));
        // The unreadable block holds zeros on the target; it is not counted.
        target.get_mut()[100..BLOCK].fill(0);
        let mut faulty = Faulty { data: Cursor::new(vec![5u8; total]), bad: 200 };
        assert_eq!(verify(&mut faulty, &mut target, total as u64, |_, _| {}, || false).unwrap(), Some(1));
        assert_eq!(verify(&mut good, &mut target, total as u64, |_, _| {}, || true).unwrap(), None);
    }
}
